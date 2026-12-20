use super::*;
use crate::llm::{FunctionCall, LlmResponse};
use polaris_plugin_sdk::agent::{
    AgentAssignment, AgentClient, AgentEvent, AgentInput, AgentSession,
};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, Default)]
enum Mode {
    #[default]
    Json,
    Native,
    Agent,
}

#[derive(Default, Clone)]
struct Probe {
    mode: Mode,
    requests: Arc<Mutex<Vec<Frame>>>,
    propose_check: bool,
}

impl Probe {
    fn capture(&self) {
        self.requests
            .lock()
            .unwrap()
            .push(crate::acquisition::FRAME.with(Clone::clone));
    }

    fn executor(&self, root: &Path) -> Executor {
        let mut ex = Executor::new(
            Arc::new(self.clone()),
            ModelId::new("offline"),
            root.into(),
            "继续处理这个问题。".into(),
            vec![],
        )
        .with_role(AgentRole::Assistant);
        ex.enable_memory();
        ex
    }

    fn run(&self) -> Option<FunctionCall> {
        (self.propose_check && self.requests.lock().unwrap().len() == 1).then(|| FunctionCall {
            call_id: "local-check".into(),
            name: "run".into(),
            arguments:
                r#"{"command":"echo RECEIPT_ONLY","intent":"确认合并后的回归","required":true}"#
                    .into(),
        })
    }
}

#[async_trait::async_trait]
impl LlmClient for Probe {
    fn agent(&self) -> Option<&dyn AgentClient> {
        matches!(self.mode, Mode::Agent).then_some(self)
    }

    fn supports_native_tools(&self) -> bool {
        matches!(self.mode, Mode::Native)
    }

    async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        self.capture();
        let (tool_calls, text) = match (self.run(), request.tools.is_empty()) {
            (Some(call), true) => {
                let mut v = serde_json::from_str::<serde_json::Value>(&call.arguments).unwrap();
                v["step"] = "run".into();
                (vec![], v.to_string())
            }
            (Some(call), false) => (vec![call], String::new()),
            (None, true) => (vec![], r#"{"step":"done","summary":"ok"}"#.into()),
            (None, false) => (vec![], "ok".into()),
        };
        Ok(LlmResponse {
            tool_calls,
            text,
            replay: None,
            usage: Default::default(),
        })
    }
}

#[async_trait::async_trait]
impl AgentClient for Probe {
    async fn start(&self, _: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
        self.capture();
        Ok(Box::new(self.clone()))
    }
}

#[async_trait::async_trait]
impl AgentSession for Probe {
    async fn input(&self, input: AgentInput) -> anyhow::Result<()> {
        assert!(
            matches!(input, AgentInput::ToolResult { ref content, .. } if content.contains("RECEIPT_ONLY"))
        );
        self.capture();
        Ok(())
    }
    async fn poll(&self) -> anyhow::Result<Vec<AgentEvent>> {
        Ok(match self.run() {
            Some(call) => vec![AgentEvent::Tool(call)],
            None => vec![
                AgentEvent::Text("ok".into()),
                AgentEvent::Finished { usage: None },
            ],
        })
    }
}

fn run(intent: &str, code: i32, required: bool) -> ExecutorStep {
    ExecutorStep::Run {
        command: format!("echo PRIVATE_RESULT&& exit {code}"),
        intent: intent.into(),
        required,
    }
}

fn read(name: &str) -> ExecutorStep {
    ExecutorStep::Read {
        file: name.into(),
        intent: "read".into(),
        offset: 0,
        max_bytes: None,
    }
}

#[tokio::test]
async fn before_next_action_without_phase_all_executor_transports() {
    for mode in [Mode::Json, Mode::Native, Mode::Agent] {
        let dir = tempfile::tempdir().unwrap();
        let probe = Probe {
            mode,
            propose_check: true,
            ..Default::default()
        };
        let mut ex = probe.executor(dir.path());
        assert!(
            matches!(ex.step().await.unwrap().kind, EventKind::ToolCall(ref t) if t.exit_code == Some(0))
        );
        assert!(matches!(
            ex.step().await.unwrap().kind,
            EventKind::ExecutorExited { .. }
        ));
        let requests = probe.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].decision_topic.is_none() && requests[0].decision_facts.is_none());
        let topic = requests[1].decision_topic.as_deref().unwrap();
        let facts = requests[1].decision_facts.as_deref().unwrap();
        assert!(topic.contains("确认合并后的回归") && !topic.contains("RECEIPT_ONLY"));
        assert!(
            facts.contains("退出码为 0")
                && !facts.contains("确认合并")
                && !facts.contains("RECEIPT_ONLY")
        );
        println!(
            "transport={mode:?} calls={} pre_terminal_topic_bytes={} facts_bytes={}",
            requests.len(),
            topic.len(),
            facts.len()
        );
    }
}

#[tokio::test]
async fn supervision_waits_are_not_new_user_messages() {
    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::default();
    let mut ex = probe.executor(dir.path());
    ex.begin_waiting_request(serde_json::json!({}), None);
    ex.execute_step(run("真实回读", 0, true), None)
        .await
        .unwrap();
    ex.begin_waiting_request(serde_json::json!({}), Some("另一个问题"));
    ex.decide_during_delegation(WaitingRequest::Addressed)
        .await
        .unwrap();
    ex.execute_step(run("私有追问", 5, true), None)
        .await
        .unwrap();
    ex.decide_during_delegation(WaitingRequest::Addressed)
        .await
        .unwrap();
    ex.begin_waiting_request(serde_json::json!({}), None);
    ex.decide_during_delegation(WaitingRequest::Supervision)
        .await
        .unwrap();
    ex.decide_during_delegation(WaitingRequest::Supervision)
        .await
        .unwrap();
    let requests = probe.requests.lock().unwrap();
    assert_eq!(requests[0].need, "另一个问题");
    assert!(requests[0].decision_topic.is_none());
    assert!(requests[1]
        .decision_facts
        .as_ref()
        .unwrap()
        .contains("退出码为 5"));
    assert!(requests[2]
        .decision_facts
        .as_ref()
        .unwrap()
        .contains("监督"));
    assert!(requests[2]
        .decision_topic
        .as_ref()
        .unwrap()
        .contains("真实回读"));
    assert!(!requests[2]
        .decision_topic
        .as_ref()
        .unwrap()
        .contains("私有追问"));
    assert_eq!(requests[3].decision_facts, requests[2].decision_facts);
}

#[tokio::test]
async fn no_action_heuristics_and_cross_assignment_leaks() {
    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::default();
    let mut ex = probe.executor(dir.path());
    ex.execute_step(run("make a release and restart", 0, false), None)
        .await
        .unwrap();
    ex.decide_step(None).await.unwrap();
    ex.execute_step(read("state"), None).await.unwrap();
    ex.execute_step(
        ExecutorStep::Edit {
            file: "state".into(),
            contents: "2".into(),
            intent: "edit".into(),
        },
        None,
    )
    .await
    .unwrap();
    ex.decide_step(None).await.unwrap();
    ex.execute_step(run("counter", 0, true), None)
        .await
        .unwrap();
    let mut resumed = probe.executor(dir.path());
    resumed.restore_state(ex.save_state());
    resumed.decide_step(None).await.unwrap();
    resumed
        .execute_step(run("counter", 0, true), None)
        .await
        .unwrap();
    resumed.decide_step(None).await.unwrap();
    resumed
        .execute_step(run("counter", 1, true), None)
        .await
        .unwrap();
    resumed.decide_step(None).await.unwrap();
    resumed
        .execute_step(run("old topic", 0, true), None)
        .await
        .unwrap();
    resumed.continue_from_state("new subject".into());
    resumed.decide_step(None).await.unwrap();
    let requests = probe.requests.lock().unwrap();
    assert_eq!(requests.len(), 6);
    assert!(requests[0].decision_facts.is_none() && requests[1].decision_facts.is_none());
    assert!(requests[2]
        .decision_facts
        .as_ref()
        .unwrap()
        .contains("逐字节"));
    assert_eq!(requests[3].decision_topic, requests[2].decision_topic);
    assert!(requests[4]
        .decision_facts
        .as_ref()
        .unwrap()
        .contains("退出码为 1"));
    assert!(requests[5].decision_topic.is_none());
}

#[tokio::test]
async fn measured_read_and_delegation_do_not_need_a_check() {
    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::default();
    let mut ex = probe.executor(dir.path());
    std::fs::write(dir.path().join("sample"), "private contents").unwrap();
    ex.state.current_phase = Some("核对接触读数稳定性".into());
    ex.execute_step(read("missing"), None).await.unwrap();
    ex.decide_step(None).await.unwrap();
    for _ in 0..2 {
        ex.execute_step(read("sample"), None).await.unwrap();
        ex.decide_step(None).await.unwrap();
    }
    ex.execute_step(
        ExecutorStep::Delegate {
            tasks: vec![],
            shared_context: None,
            integration_checks: vec![],
            intent: "比较两份答卷".into(),
        },
        None,
    )
    .await
    .unwrap();
    let position = ex.begin_delegation();
    ex.decide_step(None).await.unwrap();
    ex.finish_delegation(position, DelegationResult {
        observations: "CHILD_BODY".into(),
        merged: 0,
        workspace_changed: false,
    });
    ex.decide_step(None).await.unwrap();
    let requests = probe.requests.lock().unwrap();
    assert!(requests[0].decision_topic.is_none());
    assert_eq!(
        requests[1].decision_topic.as_deref(),
        Some("核对接触读数稳定性")
    );
    assert!(requests[1]
        .decision_facts
        .as_ref()
        .unwrap()
        .contains("完整读回"));
    assert_eq!(requests[2].decision_topic, requests[1].decision_topic);
    assert_eq!(requests[3].decision_topic, requests[1].decision_topic);
    assert!(requests[4]
        .decision_topic
        .as_ref()
        .unwrap()
        .contains("比较两份答卷"));
    assert!(!requests[4]
        .decision_facts
        .as_ref()
        .unwrap()
        .contains("CHILD_BODY"));
}

#[tokio::test]
async fn ordinary_steps_hold_focus_but_new_request_or_phase_invalidates_it() {
    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::default();
    let mut ex = probe.executor(dir.path());
    ex.observe_request(3).await;
    ex.accept_phase("measure");
    ex.execute_step(run("计数", 0, true), None).await.unwrap();
    ex.decide_step(None).await.unwrap();
    ex.execute_step(read("sample"), None).await.unwrap();
    ex.execute_step(
        ExecutorStep::Edit {
            file: "sample".into(),
            contents: "2".into(),
            intent: "edit".into(),
        },
        None,
    )
    .await
    .unwrap();
    ex.execute_step(read("sample"), None).await.unwrap();
    ex.observe_request(3).await;
    ex.decide_step(None).await.unwrap();
    ex.accept_phase("inspect");
    ex.decide_step(None).await.unwrap();
    ex.execute_step(read("sample"), None).await.unwrap();
    ex.decide_step(None).await.unwrap();
    ex.observe_request(4).await;
    ex.decide_step(None).await.unwrap();
    let rows = probe.requests.lock().unwrap();
    assert!(rows[0].decision_topic.is_some());
    assert_eq!(rows[1].decision_topic, rows[0].decision_topic);
    assert_eq!(rows[1].decision_facts, rows[0].decision_facts);
    assert!(rows[2].decision_topic.is_none());
    assert_eq!(rows[3].decision_topic.as_deref(), Some("inspect"));
    assert!(rows[4].decision_topic.is_none());
}

#[tokio::test]
async fn durable_guidance_is_actor_scoped_and_private_input_stays_on_the_original_role() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        crate::Store::open(dir.path().join("actor.sqlite"))
            .await
            .unwrap(),
    );
    let task = store
        .queue_task(
            "inspect a document".into(),
            dir.path().to_str().unwrap(),
            true,
        )
        .await
        .unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    let probe = Probe::default();
    let mut ex = probe
        .executor(dir.path())
        .with_durable_context(store.clone(), task, root.id);
    let opening = store.latest_root_request(task, root.id).await.unwrap();
    ex.observe_request(opening).await;
    ex.accept_phase("校验反馈");
    std::fs::write(dir.path().join("sample"), "TOOL_DATA").unwrap();
    ex.execute_step(read("sample"), None).await.unwrap();
    let amendment = store
        .send_user_message(
            task,
            uuid::Uuid::new_v4(),
            "暂不提交".into(),
            vec![root.id],
            false,
            None,
        )
        .await
        .unwrap();
    ex.observe_request(amendment.seq).await;
    ex.observe_request(opening).await;
    let mut frame = Frame::default();
    ex.decision_frame(&mut frame, None).await.unwrap();
    let first = frame.decision_facts.unwrap();
    assert_eq!(first.matches("暂不提交").count(), 1);
    assert!(!first.contains("TOOL_DATA"));
    let saved = serde_json::to_string(&ex.state.frontier).unwrap();
    assert!(!saved.contains("暂不提交"));
    ex.state.frontier = serde_json::from_str(&saved).unwrap();
    ex.observe_request(amendment.seq).await;
    let mut resumed = Frame::default();
    ex.decision_frame(&mut resumed, None).await.unwrap();
    assert_eq!(resumed.decision_facts.as_deref(), Some(first.as_str()));
    let private = store
        .submit_user_message(crate::chat::UserMessage {
            task,
            id: uuid::Uuid::new_v4(),
            content: "PRIVATE_CHANGE".into(),
            recipients: vec![root.id],
            broadcast: false,
            confirmation: None,
            private: true,
            quote: None,
            images: vec![],
            files: Vec::new(),
        })
        .await
        .unwrap();
    ex.observe_request(private.seq).await;
    assert!(ex
        .decision_frame(&mut Frame::default(), None)
        .await
        .is_none());
    let sealed = serde_json::to_string(&ex.state.frontier).unwrap();
    assert!(!sealed.contains("PRIVATE_CHANGE"));
    ex.state.frontier = serde_json::from_str(&sealed).unwrap();
    assert!(ex
        .decision_frame(&mut Frame::default(), None)
        .await
        .is_none());
    ex.start_assignment().await.unwrap();
    assert!(ex.state.frontier.active.is_none() && !ex.state.frontier.restricted);
    let latest = store
        .send_user_message(
            task,
            uuid::Uuid::new_v4(),
            "再确认".into(),
            vec![root.id],
            false,
            None,
        )
        .await
        .unwrap();
    let (requests, _) = store.followup_context(task, root.id).await.unwrap();
    assert!(!requests.last().unwrap().private);
    ex.set_root_need(&Executor::root_need(&requests).unwrap());
    ex.observe_request(latest.seq).await;
    ex.accept_phase("确认结果");
    ex.execute_step(read("sample"), None).await.unwrap();
    assert!(ex.state.assignment_private);
    assert!(ex
        .decision_frame(&mut Frame::default(), None)
        .await
        .is_none());
    ex.set_root_need(&Executor::root_need(&[latest]).unwrap());
    assert!(ex
        .decision_frame(&mut Frame::default(), None)
        .await
        .is_some());
}
#[tokio::test]
async fn root_return_distinguishes_integrated_children_from_success_of_the_parent() {
    use crate::workspace::{ChildWorkspace, Snapshot};
    for (merged, child_edit, already_applied) in [
        (0, false, false),
        (1, false, false),
        (1, true, true),
        (1, true, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let probe = Probe::default();
        let mut ex = probe.executor(dir.path());
        let step: ExecutorStep=serde_json::from_value(serde_json::json!({"step":"delegate","tasks":[{"title":"review","role":"executor","instruction":"compare observations","dod":{"criteria":[],"checks":[]}}],"integration_checks":[],"intent":"Compare two samples"})).unwrap();
        ex.execute_step(step, None).await.unwrap();
        let step = ex.begin_delegation();
        ex.execute_step(run("previous test", 0, true), None)
            .await
            .unwrap();
        let snapshot = Snapshot::capture(dir.path()).unwrap();
        let mut child = ChildWorkspace::create(dir.path(), &snapshot).unwrap();
        if child_edit {
            std::fs::write(child.path().join("report.txt"), "report").unwrap();
        }
        if already_applied {
            std::fs::write(dir.path().join("report.txt"), "report").unwrap();
        }
        let workspace_changed = merged > 0 && child.integrate_async(dir.path().into()).await.unwrap();
        let expected = child_edit && !already_applied;
        assert_eq!(workspace_changed, expected);
        ex.finish_delegation(step, DelegationResult {
            observations: "NOT_A_RECEIPT".into(),
            merged,
            workspace_changed,
        });
        let mut frame = Frame::default();
        ex.decision_frame(&mut frame, None).await.unwrap();
        assert_eq!(frame.decision_topic.unwrap().contains("根角色恢复"), expected);
        assert_eq!(frame.delivery, expected);
        let facts = frame.decision_facts.unwrap();
        assert!(facts.contains(&format!("合并 {merged}/1")));
        assert_eq!(facts.contains("实际改动了父工作区"), expected);
        assert!(facts.contains("不代表父任务") && facts.contains("不能证明合并后状态"));
        assert!(!facts.contains("NOT_A_RECEIPT"));
    }
}

#[tokio::test]
async fn ordinary_read_focus_needs_complete_in_scope_host_evidence() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("new-state"),
        "the first current observation",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("duplicate"),
        "the first current observation",
    )
    .unwrap();
    let mut ex = Probe::default().executor(dir.path());
    let limited = ExecutorStep::Read {
        file: "new-state".into(),
        intent: "partial".into(),
        offset: 0,
        max_bytes: Some(5),
    };
    for step in [limited, read("missing"), read("../unapproved")] {
        ex.execute_step(step, None).await.unwrap();
        assert!(
            ex.decision_frame(&mut Frame::default(), None)
                .await
                .is_none()
        );
    }
    ex.state.assignment_private = true;
    ex.execute_step(read("new-state"), None).await.unwrap();
    assert!(
        ex.decision_frame(&mut Frame::default(), None)
            .await
            .is_none()
    );
    ex.state.assignment_private = false;

    ex.execute_step(read("new-state"), None).await.unwrap();
    let mut frame = Frame::default();
    ex.decision_frame(&mut frame, None).await.unwrap();
    assert!(frame.local_read_decision);
    assert_eq!(frame.decision_topic.as_deref(), Some("read"));
    assert_eq!(
        frame.decision_facts.as_deref(),
        Some("the first current observation")
    );
    assert_eq!(ex.state.frontier.active.as_ref().unwrap().index, 4);
    ex.execute_step(read("duplicate"), None).await.unwrap();
    assert_eq!(ex.state.frontier.active.as_ref().unwrap().index, 4);
    assert!(
        ex.decision_frame(&mut Frame::default(), Some(WaitingRequest::Addressed))
            .await
            .is_none()
    );

    std::fs::write(
        dir.path().join("new-state"),
        "a changed current observation",
    )
    .unwrap();
    ex.execute_step(read("new-state"), None).await.unwrap();
    ex.decision_frame(&mut frame, None).await.unwrap();
    assert_eq!(
        frame.decision_facts.as_deref(),
        Some("a changed current observation")
    );
}
