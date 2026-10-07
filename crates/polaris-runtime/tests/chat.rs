use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use polaris_core::*;
use polaris_runtime::{
    chat::{respond_pending, scoped_client},
    llm::*,
    orchestrator::RoleClient,
    Orchestrator, OrchestratorConfig, RuleConfig, SandboxConfig, Store,
};
use serde_json::json;
use uuid::Uuid;

struct Capture {
    requests: Mutex<Vec<LlmRequest>>,
    reply: String,
}
#[async_trait]
impl LlmClient for Capture {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(request);
        Ok(LlmResponse {
            text: self.reply.clone(),
            usage: TokenUsage {
                input_tokens: 7,
                output_tokens: 3,
            },
        })
    }
}
fn capture(reply: serde_json::Value) -> Arc<Capture> {
    Arc::new(Capture {
        requests: Mutex::new(vec![]),
        reply: reply.to_string(),
    })
}
async fn task(store: &Store) -> TaskId {
    let goal = Goal {
        id: GoalId::new(),
        text: "Fix the login".into(),
        dod: DefinitionOfDone {
            criteria: vec![],
            checks: vec![],
        },
    };
    store.put_goal(&goal).await.unwrap();
    let id = TaskId::new();
    store
        .put_task(
            &TaskState {
                id,
                goal_id: goal.id,
                branch: "test".into(),
                status: TaskStatus::Running,
            },
            "/tmp",
        )
        .await
        .unwrap();
    id
}
fn request() -> LlmRequest {
    LlmRequest {
        context_items: vec![],
        model: "mock".into(),
        system: None,
        messages: vec![],
        temperature: None,
        max_tokens: None,
    }
}

#[tokio::test]
async fn delivery_defaults_private_routing_broadcast_and_retry_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let store = Store::open(&path).await.unwrap();
    let id = task(&store).await;
    let default = store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Check progress".into(),
            vec![],
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(default.recipients, vec![AgentRole::GoalKeeper]);
    let private = store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Private review detail".into(),
            vec![AgentRole::QualityGate],
            false,
            None,
        )
        .await
        .unwrap();
    store
        .send_user_message(
            id,
            private.id,
            private.content.clone(),
            private.recipients.clone(),
            false,
            None,
        )
        .await
        .unwrap();
    assert!(store
        .send_user_message(
            id,
            private.id,
            "changed".into(),
            vec![AgentRole::Executor],
            false,
            None
        )
        .await
        .is_err());
    for confirmation in [None, Some("yes"), Some(" YES ")] {
        assert!(store
            .send_user_message(
                id,
                Uuid::new_v4(),
                "Broadcast".into(),
                vec![],
                true,
                confirmation
            )
            .await
            .is_err());
    }
    assert!(store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Bypass".into(),
            TASK_ROLES.to_vec(),
            false,
            None
        )
        .await
        .is_err());
    let broadcast = store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Broadcast".into(),
            vec![],
            true,
            Some("YES"),
        )
        .await
        .unwrap();
    assert_eq!(broadcast.deliveries.len(), 4);
    store
        .finish_delivery(private.id, AgentRole::QualityGate, None)
        .await
        .unwrap();
    drop(store);
    let store = Store::open(path).await.unwrap();
    let messages = store.chat_messages(id).await.unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1].deliveries[0].status, DeliveryStatus::Delivered);
    let executor = store.role_chat(id, AgentRole::Executor).await.unwrap();
    assert_eq!(executor.len(), 1);
    assert_eq!(executor[0].id, broadcast.id);
    let quality = store.role_chat(id, AgentRole::QualityGate).await.unwrap();
    assert_eq!(quality.len(), 2);
    assert!(messages.windows(2).all(|w| w[0].seq < w[1].seq));
}

#[tokio::test]
async fn private_messages_enter_only_recipient_business_calls_and_handoffs_are_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("chat.db")).await.unwrap());
    let id = task(&store).await;
    store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "PRIVATE_ONLY_QUALITY".into(),
            vec![AgentRole::QualityGate],
            false,
            None,
        )
        .await
        .unwrap();
    let raw = capture(json!({"reply":"Understood","handoffs":[]}));
    for role in TASK_ROLES {
        scoped_client(raw.clone(), store.clone(), id, role)
            .complete(request())
            .await
            .unwrap();
    }
    let calls = raw.requests.lock().unwrap().clone();
    for (role, call) in TASK_ROLES.into_iter().zip(calls.iter()) {
        assert_eq!(
            serde_json::to_string(call)
                .unwrap()
                .contains("PRIVATE_ONLY_QUALITY"),
            role == AgentRole::QualityGate
        );
    }
    drop(calls);
    let root = store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Use the existing login helper".into(),
            vec![],
            false,
            None,
        )
        .await
        .unwrap();
    let model: Arc<dyn LlmClient> = capture(
        json!({"reply":"I will ask the executor to use the helper","handoffs":[{"recipients":["executor"],"content":"Use the existing helper"}]}),
    );
    let (_, usage) = respond_pending(&store, id, AgentRole::GoalKeeper, &model, &"mock".into())
        .await
        .unwrap();
    assert_eq!(usage.total(), 10);
    assert!(store
        .pending_chat(id, AgentRole::GoalKeeper)
        .await
        .unwrap()
        .is_none());
    let executor = store.role_chat(id, AgentRole::Executor).await.unwrap();
    assert_eq!(executor.len(), 1);
    assert_eq!(executor[0].kind, ChatKind::Handoff);
    assert_eq!(executor[0].reply_to, Some(root.id));
    assert!(store
        .role_chat(id, AgentRole::QualityGate)
        .await
        .unwrap()
        .iter()
        .all(|m| !m.content.contains("existing helper")));
    let observer = capture(json!({}));
    scoped_client(observer.clone(), store.clone(), id, AgentRole::Executor)
        .complete(request())
        .await
        .unwrap();
    assert!(observer.requests.lock().unwrap()[0]
        .messages
        .last()
        .unwrap()
        .content
        .contains("Use the existing helper"));
}

#[tokio::test]
async fn malformed_chat_reply_is_visible_without_losing_usage_or_other_deliveries() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("chat.db")).await.unwrap());
    let id = task(&store).await;
    let message = store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Review".into(),
            vec![AgentRole::Executor, AgentRole::QualityGate],
            false,
            None,
        )
        .await
        .unwrap();
    let model: Arc<dyn LlmClient> = capture(json!({"invalid":true}));
    let (_, usage) = respond_pending(&store, id, AgentRole::Executor, &model, &"mock".into())
        .await
        .unwrap();
    assert_eq!(usage.total(), 10);
    let m = store
        .chat_messages(id)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.id == message.id)
        .unwrap();
    assert_eq!(m.deliveries[0].status, DeliveryStatus::Failed);
    assert!(m.deliveries[0].error.is_some());
    assert_eq!(m.deliveries[1].status, DeliveryStatus::Pending);
    assert_eq!(
        store.get_task(id).await.unwrap().0.status,
        TaskStatus::Running
    );
}

struct CorrectedExecutor {
    step: Mutex<usize>,
}
#[async_trait]
impl LlmClient for CorrectedExecutor {
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let text = if req
            .system
            .as_ref()
            .is_some_and(|s| s.contains("speaking directly"))
        {
            json!({"reply":"I will write the corrected value","handoffs":[]})
        } else {
            let mut step = self.step.lock().unwrap();
            *step += 1;
            if *step == 1 {
                let corrected = req
                    .messages
                    .iter()
                    .any(|m| m.content.contains("write corrected"));
                json!({"step":"edit","file":"result.txt","contents":if corrected { "corrected" } else { "wrong" },"intent":"apply user guidance"})
            } else {
                json!({"step":"done","summary":"result.txt updated"})
            }
        };
        Ok(LlmResponse {
            text: text.to_string(),
            usage: TokenUsage {
                input_tokens: 7,
                output_tokens: 3,
            },
        })
    }
}
#[tokio::test]
async fn user_chat_changes_actual_execution_and_is_accounted_in_task_budget() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let binding = |client: Arc<dyn LlmClient>| RoleClient {
        client,
        model: "mock".into(),
    };
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget::default(),
            context: ContextSettings::default(),
            rule_config: RuleConfig::default(),
            supervisor_every_n_steps: 100,
            checkpoint_every_n_steps: 5,
            max_revisions: None,
            executor: binding(Arc::new(CorrectedExecutor {
                step: Mutex::new(0),
            })),
            quality_gate: binding(capture(
                json!({"passed":true,"reason":"actual file contains corrected"}),
            )),
            goal_keeper: binding(capture(
                json!({"level":"allow","rationale":"verified","confidence":0.9}),
            )),
            tech_director: binding(capture(json!({"instruction":"unused"}))),
            sandbox: SandboxConfig::local(work.path()),
        },
    );
    let id = runner
        .prepare(
            "Write a value".into(),
            DefinitionOfDone {
                criteria: vec!["result.txt exists".into()],
                checks: vec!["test \"$(cat result.txt)\" = corrected".into()],
            },
        )
        .await
        .unwrap();
    store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Please write corrected".into(),
            vec![AgentRole::Executor],
            false,
            None,
        )
        .await
        .unwrap();
    let result = runner.run_prepared(id).await.unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("result.txt")).unwrap(),
        "corrected"
    );
    assert_eq!(result.usage.tokens_used, 50);
    let messages = store.chat_messages(id).await.unwrap();
    assert_eq!(messages[0].deliveries[0].status, DeliveryStatus::Delivered);
    assert!(messages
        .iter()
        .any(|m| m.kind == ChatKind::Tool && m.content.contains("退出码：0")));
}

#[tokio::test]
async fn completion_cannot_skip_unanswered_or_newly_arrived_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("test.db")).await.unwrap();
    let id = task(&store).await;
    let first = store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Use the existing helper".into(),
            vec![],
            false,
            None,
        )
        .await
        .unwrap();
    let reviewed = store.latest_user_message(id).await.unwrap();
    assert!(!store.complete_task_after_chat(id, reviewed).await.unwrap());
    store
        .finish_delivery(first.id, AgentRole::GoalKeeper, None)
        .await
        .unwrap();
    let late = store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Also verify cancellation".into(),
            vec![AgentRole::Executor],
            false,
            None,
        )
        .await
        .unwrap();
    store
        .finish_delivery(late.id, AgentRole::Executor, None)
        .await
        .unwrap();
    assert!(!store.complete_task_after_chat(id, reviewed).await.unwrap());
    assert_eq!(
        store.get_task(id).await.unwrap().0.status,
        TaskStatus::Running
    );
    let updated = store.latest_user_message(id).await.unwrap();
    assert!(store.complete_task_after_chat(id, updated).await.unwrap());
    assert_eq!(
        store.get_task(id).await.unwrap().0.status,
        TaskStatus::Succeeded
    );
}

struct Reviewing {
    entered: Arc<tokio::sync::Notify>,
    resume: Arc<tokio::sync::Notify>,
    calls: std::sync::atomic::AtomicUsize,
}
#[async_trait]
impl LlmClient for Reviewing {
    async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        Ok(LlmResponse {
            text: json!({"passed":true,"reason":"reviewed actual file"}).to_string(),
            usage: TokenUsage {
                input_tokens: 7,
                output_tokens: 3,
            },
        })
    }
}
struct RevisingExecutor {
    step: Mutex<usize>,
}
#[async_trait]
impl LlmClient for RevisingExecutor {
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let response = if req
            .system
            .as_ref()
            .is_some_and(|s| s.contains("speaking directly"))
        {
            json!({"reply":"I will revise it","handoffs":[]})
        } else {
            let mut n = self.step.lock().unwrap();
            *n += 1;
            if *n == 1 {
                json!({"step":"edit","file":"result.txt","contents":"initial","intent":"write initial value"})
            } else if *n == 3 {
                assert!(req
                    .messages
                    .iter()
                    .any(|m| m.content.contains("late correction")));
                json!({"step":"edit","file":"result.txt","contents":"corrected","intent":"apply late correction"})
            } else {
                json!({"step":"done","summary":"result.txt written"})
            }
        };
        Ok(LlmResponse {
            text: response.to_string(),
            usage: TokenUsage {
                input_tokens: 7,
                output_tokens: 3,
            },
        })
    }
}
#[tokio::test]
async fn message_received_during_acceptance_changes_work_before_task_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let quality = Arc::new(Reviewing {
        entered: entered.clone(),
        resume: resume.clone(),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let role = |client: Arc<dyn LlmClient>| RoleClient {
        client,
        model: "mock".into(),
    };
    let runner = Arc::new(Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget::default(),
            context: ContextSettings::default(),
            rule_config: RuleConfig::default(),
            supervisor_every_n_steps: 100,
            checkpoint_every_n_steps: 5,
            max_revisions: None,
            executor: role(Arc::new(RevisingExecutor {
                step: Mutex::new(0),
            })),
            quality_gate: role(quality.clone()),
            goal_keeper: role(capture(
                json!({"level":"allow","rationale":"verified","confidence":0.9}),
            )),
            tech_director: role(capture(json!({"instruction":"unused"}))),
            sandbox: SandboxConfig::local(work.path()),
        },
    ));
    let id = runner
        .prepare(
            "Write a value".into(),
            DefinitionOfDone {
                criteria: vec!["result.txt exists".into()],
                checks: vec!["test -f result.txt".into()],
            },
        )
        .await
        .unwrap();
    let background = tokio::spawn(async move { runner.run_prepared(id).await });
    entered.notified().await;
    let message = store
        .send_user_message(
            id,
            Uuid::new_v4(),
            "Apply this late correction".into(),
            vec![AgentRole::Executor],
            false,
            None,
        )
        .await
        .unwrap();
    resume.notify_one();
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), background)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("result.txt")).unwrap(),
        "corrected"
    );
    assert_eq!(quality.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(
        store
            .chat_messages(id)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.id == message.id)
            .unwrap()
            .deliveries[0]
            .status,
        DeliveryStatus::Delivered
    );
}
