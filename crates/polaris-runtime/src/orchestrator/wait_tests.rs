use super::*;
use crate::llm::{LlmClient, LlmError, LlmRequest, LlmResponse, ModelId, TokenUsage};
use crate::orchestrator::RoleClient;
use crate::{Orchestrator, OrchestratorConfig, RoleClients, Store, TaskDispatch};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex as StdMutex};

struct ScriptClient {
    actions: StdMutex<VecDeque<Value>>,
}

impl ScriptClient {
    fn new(actions: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            actions: StdMutex::new(actions.into()),
        })
    }
}

#[async_trait]
impl LlmClient for ScriptClient {
    async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        let system = request.system.as_deref().unwrap_or_default();
        let value = if system.contains("speaking directly") {
            json!({"reply": "ok", "handoffs": []})
        } else if system.starts_with("You are the Assistant reviewing") {
            json!({"level": "allow", "confidence": 0.9, "rationale": "ok"})
        } else {
            self.actions
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| panic!("unexpected LLM call for system={system}"))
        };
        Ok(LlmResponse {
            text: value.to_string(),
            tool_calls: vec![],
            replay: None,
            usage: TokenUsage {
                input_tokens: 5,
                output_tokens: 3,
                ..TokenUsage::default()
            },
        })
    }
}

fn role_client(client: Arc<dyn LlmClient>, model: &str) -> RoleClient {
    RoleClient {
        client,
        model: ModelId {
            id: model.into(),
            effort: ReasoningEffort::default(),
        },
    }
}

fn check_file_cmd(file: &str) -> String {
    if cfg!(windows) {
        format!("if not exist {file} exit /b 1")
    } else {
        format!("test -f {file}")
    }
}

#[tokio::test]
async fn subtasks_merge_and_quality_review_wait_reasons_persist_and_clear() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());

    let root_script = ScriptClient::new(vec![
        json!({
            "step": "delegate",
            "tasks": [
                {"title": "API", "role": "executor", "instruction": "write api.txt", "dod": {"criteria": ["write api.txt"], "checks": [check_file_cmd("api.txt")]}},
                {"title": "UI", "role": "executor", "instruction": "write ui.txt", "dod": {"criteria": ["write ui.txt"], "checks": [check_file_cmd("ui.txt")]}},
                {"title": "Docs", "role": "executor", "instruction": "write docs.txt", "dod": {"criteria": ["write docs.txt"], "checks": [check_file_cmd("docs.txt")]}}
            ],
            "intent": "delegate three subtasks"
        }),
        json!({"step": "done", "summary": "first draft summary"}),
        json!({"step": "done", "summary": "revised final summary"}),
    ]);

    let worker_script = Arc::new(WorkerByFile);
    let qa_script = ScriptClient::new(vec![
        json!({"passed": true, "reason": "child 1 verified"}),
        json!({"passed": true, "reason": "child 2 verified"}),
        json!({"passed": true, "reason": "child 3 verified"}),
        json!({"passed": false, "reason": "please clarify summary"}),
        json!({"passed": true, "reason": "revised summary verified"}),
    ]);

    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget {
                max_steps: Some(60),
                max_tokens: None,
                max_wall_clock_secs: Some(30),
            },
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            max_revisions: Some(2),
            roles: RoleClients::static_roles(
                role_client(root_script.clone(), "assistant-model"),
                role_client(worker_script, "worker-model"),
                role_client(root_script, "director-model"),
                role_client(qa_script, "qa-verifier-v1"),
            ),
        },
    );

    let task = runner.prepare("Deliver API, UI and Docs".into()).await.unwrap();
    let mut root = store.agents(task).await.unwrap().remove(0);
    root.verification = Some(Verification {
        criteria: vec!["all three files exist".into()],
        checks: vec![],
    });
    store.put_agent(&root).await.unwrap();

    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    let agents = store.agents(task).await.unwrap();
    let children: Vec<_> = agents.iter().filter(|a| a.parent_id == Some(root.id)).collect();
    assert_eq!(children.len(), 3);
    let qa_node = agents
        .iter()
        .find(|a| a.role == AgentRole::QualityGate)
        .expect("quality gate node");

    // Final persisted states have no lingering wait fields.
    for agent in &agents {
        assert_eq!(agent.status, AgentStatus::Succeeded, "agent={agent:?}");
        assert_eq!(agent.wait_reason, None, "agent={agent:?}");
        assert_eq!(agent.wait_target, None, "agent={agent:?}");
    }

    let events = store.events_after(task, EventSeq::ZERO).await.unwrap();
    let changes_for = |id: AgentId| -> Vec<AgentNode> {
        events
            .iter()
            .filter_map(|ev| match &ev.kind {
                EventKind::AgentChanged { node } if node.id == id => Some(node.clone()),
                _ => None,
            })
            .collect()
    };

    // 1. Subtasks waiting reason & formatted summary target on root, cleared when resumed.
    let root_changes = changes_for(root.id);
    let subtasks_idx = root_changes
        .iter()
        .position(|n| {
            n.status == AgentStatus::Waiting
                && n.wait_reason == Some(AgentWaitReason::Subtasks)
                && n.wait_target.as_deref() == Some("API, UI (+1)")
        })
        .expect("root should enter Waiting(Subtasks, \"API, UI (+1)\")");
    assert!(
        root_changes[subtasks_idx + 1..].iter().any(|n| {
            n.status == AgentStatus::Running && n.wait_reason.is_none() && n.wait_target.is_none()
        }),
        "root should clear waiting fields when returning to Running after delegation"
    );

    // 2. QualityReview waiting reason & QA model target on root, cleared on rejection revision.
    let qa_wait_indices: Vec<usize> = root_changes
        .iter()
        .enumerate()
        .filter_map(|(idx, n)| {
            (n.status == AgentStatus::Waiting
                && n.wait_reason == Some(AgentWaitReason::QualityReview)
                && n.wait_target.as_deref() == Some("qa-verifier-v1"))
            .then_some(idx)
        })
        .collect();
    assert!(
        qa_wait_indices.len() >= 2,
        "root should wait on QA twice (initial + after rejection), got {qa_wait_indices:?}"
    );
    assert!(
        root_changes[qa_wait_indices[0] + 1..qa_wait_indices[1]]
            .iter()
            .any(|n| n.status == AgentStatus::Running
                && n.wait_reason.is_none()
                && n.wait_target.is_none()),
        "root should clear QualityReview wait fields when QA rejects and revision starts"
    );
    let final_root_event = root_changes.last().expect("final root AgentChanged");
    assert_eq!(final_root_event.status, AgentStatus::Succeeded);
    assert_eq!(final_root_event.wait_reason, None);
    assert_eq!(final_root_event.wait_target, None);

    // 3. Each child enters QualityReview then Merge(target = parent title) then clears to Succeeded.
    for child in &children {
        let child_changes = changes_for(child.id);
        let child_qa_idx = child_changes
            .iter()
            .position(|n| {
                n.status == AgentStatus::Waiting
                    && n.wait_reason == Some(AgentWaitReason::QualityReview)
                    && n.wait_target.as_deref() == Some("qa-verifier-v1")
            })
            .expect("child should wait on QualityReview");
        let child_merge_idx = child_changes
            .iter()
            .position(|n| {
                n.status == AgentStatus::Waiting
                    && n.wait_reason == Some(AgentWaitReason::Merge)
                    && n.wait_target.as_deref() == Some("助理")
            })
            .expect("child should wait on Merge with parent title");
        assert!(child_qa_idx < child_merge_idx);
        let child_final = child_changes.last().expect("child final event");
        assert_eq!(child_final.status, AgentStatus::Succeeded);
        assert_eq!(child_final.wait_reason, None);
        assert_eq!(child_final.wait_target, None);
    }

    // 4. QualityGate node itself must never be set to Waiting.
    let qa_changes = changes_for(qa_node.id);
    assert!(
        qa_changes.iter().all(|n| n.status != AgentStatus::Waiting && n.wait_reason.is_none()),
        "quality_gate node itself should never enter Waiting: {qa_changes:?}"
    );
}

struct WorkerByFile;

#[async_trait]
impl LlmClient for WorkerByFile {
    async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        let prompt = request
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let file = if prompt.contains("api.txt") {
            "api.txt"
        } else if prompt.contains("ui.txt") {
            "ui.txt"
        } else {
            "docs.txt"
        };
        let has_edit = prompt.contains("wrote ");
        let has_check = prompt.contains("exit=0");
        let step = if !has_edit {
            json!({"step": "edit", "file": file, "contents": "ok", "intent": format!("write {file}")})
        } else if !has_check {
            json!({"step": "run", "required": true, "command": check_file_cmd(file), "intent": format!("verify {file}")})
        } else {
            json!({"step": "done", "summary": format!("finished {file}")})
        };
        Ok(LlmResponse {
            text: step.to_string(),
            tool_calls: vec![],
            replay: None,
            usage: TokenUsage {
                input_tokens: 5,
                output_tokens: 3,
                ..TokenUsage::default()
            },
        })
    }
}

#[tokio::test]
async fn owned_task_wait_reason_records_title_and_clears_after_completion() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());

    let dispatch_store = store.clone();
    let observed_waiting = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed_waiting_bg = observed_waiting.clone();

    let owned_id_holder: Arc<StdMutex<Option<TaskId>>> = Arc::new(StdMutex::new(None));
    let owned_id_for_script = owned_id_holder.clone();
    let owned_id_for_dispatch = owned_id_holder.clone();
    let title_ready = Arc::new(tokio::sync::Notify::new());
    let title_ready_for_script = title_ready.clone();
    let title_ready_for_dispatch = title_ready.clone();

    struct OwnedTaskScript {
        step: std::sync::atomic::AtomicUsize,
        owned_id: Arc<StdMutex<Option<TaskId>>>,
        title_ready: Arc<tokio::sync::Notify>,
        workspace: String,
    }

    #[async_trait]
    impl LlmClient for OwnedTaskScript {
        async fn complete(&self, _request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            let idx = self.step.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let value = match idx {
                0 => json!({
                    "step": "conversation",
                    "action": "start_task",
                    "request_id": TaskId::new(),
                    "goal": "Run independent verification task",
                    "workspace": self.workspace,
                    "intent": "launch owned task"
                }),
                1 => {
                    self.title_ready.notified().await;
                    let id = self
                        .owned_id
                        .lock()
                        .unwrap()
                        .expect("owned task should have been dispatched");
                    json!({
                        "step": "conversation",
                        "action": "await_task",
                        "task_id": id,
                        "intent": "wait for owned task"
                    })
                }
                _ => json!({"step": "done", "summary": "owned task completed"}),
            };
            Ok(LlmResponse {
                text: value.to_string(),
                tool_calls: vec![],
                replay: None,
                usage: TokenUsage {
                    input_tokens: 4,
                    output_tokens: 2,
                    ..TokenUsage::default()
                },
            })
        }
    }

    let root_script = Arc::new(OwnedTaskScript {
        step: std::sync::atomic::AtomicUsize::new(0),
        owned_id: owned_id_for_script,
        title_ready: title_ready_for_script,
        workspace: work.path().display().to_string(),
    });
    let qa_script = ScriptClient::new(vec![json!({"passed": true, "reason": "verified"})]);

    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget {
                max_steps: Some(30),
                max_tokens: None,
                max_wall_clock_secs: Some(20),
            },
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            max_revisions: Some(1),
            roles: RoleClients::static_roles(
                role_client(root_script.clone(), "assistant-model"),
                role_client(root_script.clone(), "worker-model"),
                role_client(root_script, "director-model"),
                role_client(qa_script, "qa-model"),
            ),
        },
    )
    .with_chat_dispatch(move |child_task_id, dispatch| {
        if !matches!(dispatch, TaskDispatch::Wake) {
            return;
        }
        *owned_id_for_dispatch.lock().unwrap() = Some(child_task_id);
        let store = dispatch_store.clone();
        let observed = observed_waiting_bg.clone();
        let title_ready = title_ready_for_dispatch.clone();
        tokio::spawn(async move {
            let seq = store.last_event_seq(child_task_id).await.unwrap().next();
            store
                .append_event(&Event {
                    seq,
                    task_id: child_task_id,
                    agent_id: None,
                    timestamp: chrono::Utc::now(),
                    kind: EventKind::TaskTitleChanged {
                        title: "独立构建任务".into(),
                    },
                    executor_intent: None,
                })
                .await
                .unwrap();
            title_ready.notify_one();
            let owner = store.task_owner(child_task_id).await.unwrap().unwrap();
            for _ in 0..200 {
                let agent = store.agent(owner.task_id, owner.agent_id).await.unwrap();
                if agent.status == AgentStatus::Waiting
                    && agent.wait_reason == Some(AgentWaitReason::OwnedTask)
                    && agent.wait_target.as_deref() == Some("独立构建任务")
                {
                    observed.store(true, std::sync::atomic::Ordering::SeqCst);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            store
                .set_task_status(child_task_id, TaskStatus::Succeeded)
                .await
                .unwrap();
            let seq = store.last_event_seq(child_task_id).await.unwrap().next();
            store
                .append_event(&Event {
                    seq,
                    task_id: child_task_id,
                    agent_id: None,
                    timestamp: chrono::Utc::now(),
                    kind: EventKind::ExecutorExited {
                        exit_code: 0,
                        reason: "done".into(),
                    },
                    executor_intent: None,
                })
                .await
                .unwrap();
        });
    });

    let task = runner.prepare("Launch and wait on owned task".into()).await.unwrap();
    let root = store.agents(task).await.unwrap().remove(0);

    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(
        observed_waiting.load(std::sync::atomic::Ordering::SeqCst),
        "owner should be observed in Waiting(OwnedTask, \"独立构建任务\") while awaiting owned task"
    );

    let owned_id = owned_id_holder.lock().unwrap().expect("owned task id");
    let chat = store.chat_messages(task).await.unwrap();
    assert!(
        chat.iter()
            .any(|m| m.kind == ChatKind::Tool && m.content.starts_with(&format!("等待独立任务 {owned_id}"))),
        "AwaitTask tool message should use '等待独立任务' prefix"
    );

    let events = store.events_after(task, EventSeq::ZERO).await.unwrap();
    let root_changes: Vec<AgentNode> = events
        .iter()
        .filter_map(|ev| match &ev.kind {
            EventKind::AgentChanged { node } if node.id == root.id => Some(node.clone()),
            _ => None,
        })
        .collect();
    let wait_idx = root_changes
        .iter()
        .position(|n| {
            n.status == AgentStatus::Waiting
                && n.wait_reason == Some(AgentWaitReason::OwnedTask)
                && n.wait_target.as_deref() == Some("独立构建任务")
        })
        .expect("root should emit Waiting(OwnedTask, \"独立构建任务\")");
    assert!(
        root_changes[wait_idx + 1..].iter().any(|n| {
            n.status == AgentStatus::Running && n.wait_reason.is_none() && n.wait_target.is_none()
        }),
        "root should clear wait fields when returning to Running after owned task completes"
    );

    let saved_root = store.agent(task, root.id).await.unwrap();
    assert_eq!(saved_root.status, AgentStatus::Succeeded);
    assert_eq!(saved_root.wait_reason, None);
    assert_eq!(saved_root.wait_target, None);
}

#[tokio::test]
async fn put_agent_clears_stale_wait_fields_for_non_waiting_status() {
    let db = tempfile::tempdir().unwrap();
    let store = Store::open(db.path().join("test.db")).await.unwrap();
    let task_id = store.queue_task("test invariant".into(), "/tmp", false).await.unwrap();
    let mut root = store.agents(task_id).await.unwrap().remove(0);

    root.set_waiting(AgentWaitReason::Merge, Some("Parent".into()));
    store.put_agent(&root).await.unwrap();
    let waiting = store.agent(task_id, root.id).await.unwrap();
    assert_eq!(waiting.status, AgentStatus::Waiting);
    assert_eq!(waiting.wait_reason, Some(AgentWaitReason::Merge));
    assert_eq!(waiting.wait_target.as_deref(), Some("Parent"));

    // Mutate only status without clearing wait fields and persist via put_agent.
    root.status = AgentStatus::Running;
    store.put_agent(&root).await.unwrap();
    let running = store.agent(task_id, root.id).await.unwrap();
    assert_eq!(running.status, AgentStatus::Running);
    assert_eq!(running.wait_reason, None);
    assert_eq!(running.wait_target, None);
}
