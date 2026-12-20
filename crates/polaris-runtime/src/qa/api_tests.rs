use super::*;
use crate::llm::{native_fixture::NativeFixture, LlmRequest, LlmResponse};
use serde_json::{json, Value};
use std::{collections::VecDeque, sync::Mutex};

const FIRST: &str = r#"{"run_check":{"command":"first","intent":"verify first"}}"#;
const SECOND: &str = r#"{"run_check":{"command":"second","intent":"verify second"}}"#;
const VERDICT: &str = r#"{"passed":true,"reason":"Checked the actual results"}"#;

struct Provider {
    replies: Mutex<VecDeque<Result<&'static str, LlmError>>>,
    requests: Mutex<Vec<LlmRequest>>,
    bills: Mutex<VecDeque<TokenUsage>>,
}

impl Provider {
    fn new(replies: impl IntoIterator<Item = &'static str>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().map(Ok).collect()),
            requests: Mutex::default(),
            bills: Mutex::default(),
        })
    }
}

#[async_trait::async_trait]
impl LlmClient for Provider {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(request);
        let text = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected API request")?;
        Ok(LlmResponse {
            text: text.into(),
            replay: None,
            tool_calls: vec![],
            usage: self.bills.lock().unwrap().pop_front().unwrap_or_default(),
        })
    }
}

struct Delivery {
    subject: AgentId,
    goal: String,
    dod: Verification,
    proposal: String,
    changes: String,
    published: Vec<String>,
    outputs: Vec<String>,
    checks: Vec<CheckResult>,
    pending: Option<Box<PendingReview>>,
}

impl Delivery {
    fn new() -> Self {
        Self {
            subject: AgentId::new(),
            goal: "Validate the proposed changes".into(),
            dod: Verification {
                criteria: vec!["Inspect the layout and regression coverage".into()],
                checks: vec!["first".into(), "second".into()],
            },
            proposal: "Revised layout and keyboard navigation. ".repeat(200),
            changes: "src/panel.rs: removed the extra horizontal margin.\n".repeat(360),
            published: vec!["Already published explanation. ".repeat(200)],
            outputs: vec!["initial tool receipt".into()],
            checks: vec![],
            pending: None,
        }
    }

    async fn try_evaluate(
        &mut self,
        gate: &QualityGate,
        task: TaskId,
        workspace: &Path,
    ) -> RoleResult<ReviewStep> {
        let evidence = AcceptanceEvidence {
            subject: Some(self.subject),
            goal: &self.goal,
            dod: &self.dod,
            proposal: &self.proposal,
            workspace_changes: Some(&self.changes),
            tool_output: &self.outputs,
            events: &[],
        };
        let context = ReviewContext {
            root_delivery: true,
            model: &gate.model,
            workspace,
            task_tokens_left: None,
            information_need: &self.goal,
            review_reasons: &[],
            accepted: None,
            preferred_language: Some("English"),
            prior_published: &self.published,
        };
        gate.evaluate_at(
            task,
            evidence,
            &self.checks,
            Some(context),
            &mut self.pending,
        )
        .await
    }

    async fn evaluate(&mut self, gate: &QualityGate, task: TaskId, workspace: &Path) -> ReviewStep {
        self.try_evaluate(gate, task, workspace).await.unwrap().0
    }

    async fn check(&mut self, gate: &QualityGate, task: TaskId, workspace: &Path) {
        let ReviewStep::Check(request) = self.evaluate(gate, task, workspace).await else {
            panic!("expected an independent check");
        };
        self.checks.push(CheckResult {
            stdout: format!("{} result. ", request.command).repeat(100),
            command: request.command,
            review_intent: Some(request.intent),
            exit_code: 0,
            stderr: String::new(),
            truncated: false,
        });
    }

    fn assert_complete(&self, input: &Value) {
        assert_eq!(input["executor_summary"], self.proposal);
        assert_eq!(input["workspace_evidence"], self.changes);
        assert_eq!(input["dod"], json!(self.dod));
        assert_eq!(input["prior_published_replies"], json!(self.published));
        for (index, result) in self.checks.iter().enumerate() {
            assert_eq!(input["check_results"][index]["command"], result.command);
            assert_eq!(input["check_results"][index]["exit_code"], result.exit_code);
        }
    }

    fn assert_rebuilt(&self, request: &LlmRequest) {
        let full = update(request);
        self.assert_complete(&full);
        assert_eq!(full["goal"], self.goal);
        assert_eq!(
            full["new_tool_output_excerpts"].as_array().unwrap().len(),
            self.outputs.len()
        );
    }
}

fn update(request: &LlmRequest) -> Value {
    serde_json::from_str(&request.messages.last().unwrap().content).unwrap()
}

#[tokio::test]
async fn orchestrator_submits_a_real_check_receipt_to_the_same_api_review() {
    use crate::{
        llm::{
            agent_evidence::fixture::{finish, Script},
            FunctionCall,
        },
        orchestrator::{Orchestrator, OrchestratorConfig, RoleClient, RoleClients},
    };
    use polaris_plugin_sdk::agent::AgentEvent::{Text, Tool};

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(
        crate::Store::open(db.path().join("review.db"))
            .await
            .unwrap(),
    );
    let assistant = Script::new(vec![vec![
        Tool(FunctionCall {
            name: "edit".into(),
            arguments: json!({
                "file": "report.txt", "contents": "measurement-log", "intent": "write report"
            })
            .to_string(),
            call_id: "write".into(),
        }),
        Text("Report written".into()),
        finish(),
    ]]);
    let command = if cfg!(windows) {
        "type report.txt"
    } else {
        "cat report.txt"
    };
    let reviewer = Arc::new(NativeFixture::default());
    reviewer.answers.lock().unwrap().extend([
        json!({"run_check":{"command":command,"intent":"verify report"}}).to_string(),
        VERDICT.to_owned(),
    ]);
    let role = |client| RoleClient {
        client,
        model: ModelId::new("test"),
    };
    let runner = Orchestrator::new(
        store,
        OrchestratorConfig {
            workspace: work.path().to_owned(),
            budget: Default::default(),
            context: Default::default(),
            files: Default::default(),
            preview_formats: vec![],
            max_revisions: None,
            roles: RoleClients::static_roles(
                role(assistant),
                role(Script::new(vec![])),
                role(Script::new(vec![])),
                role(reviewer.clone()),
            ),
        },
    );
    let task = runner
        .prepare("Write report.txt and check it".into())
        .await
        .unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    let verification = report.verification.unwrap();
    assert!(verification.independent_reviewed && verification.passed);
    assert_eq!(verification.check_results.len(), 1);
    assert_eq!(
        verification.check_results[0].stdout.trim(),
        "measurement-log"
    );
    let requests = reviewer.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].replay.as_ref().unwrap(),
        &reviewer.windows.lock().unwrap()[0]
    );
    let delta = update(&requests[1]);
    assert_eq!(delta["check_results"][0]["command"], command);
    assert!(delta["check_results"][0]["stdout_tail"]
        .as_str()
        .unwrap()
        .contains("measurement-log"));
    assert!(delta.get("executor_summary").is_none(), "{delta}");
}

#[tokio::test]
async fn review_opens_only_authorized_public_change_previews_on_request() {
    use polaris_core::ChatKind;

    let client = Provider::new([r#"{"open_evidence":["O1"]}"#, VERDICT]);
    let (dir, gate, task) = tests::gate(client.clone(), "review").await;
    let store = &gate.store;
    let root = store.agents(task).await.unwrap().remove(0).id;
    let patch = "@@ -1 +1 @@\n-before\n+新内容\n... (其余 2 行变更已省略)";
    let mut parent = store.role_draft(task,root,vec![],ChatKind::Reply,"private parent".into(),None).await;
    parent.private = true;
    let private = store.append_chat(parent).await.unwrap();
    for (diff, hidden, reply_to, role) in [
        ("private body", true, None, root),
        ("private reply", false, Some(private.id), root),
        ("unrelated write", false, None, AgentId::new()),
        (patch, false, None, root),
    ] {
        let mut msg = store.role_draft(task,role,vec![],ChatKind::Tool,"Modified panel\nwrote 5 bytes".into(),reply_to).await;
        msg.private = hidden;
        let step = serde_json::from_value(json!({
            "kind":"replace","intent":"fix panel","target":"panel","diff":diff
        })).unwrap();
        store.attach_tool_step(&mut msg,step).await;
        store.append_chat(msg).await.unwrap();
    }
    let mut delivery = Delivery::new();
    delivery.subject = root;
    delivery.outputs = store.recent_tool_output(task, root, 0).await.unwrap();
    assert_eq!(delivery.outputs.len(),1);
    let verdict = delivery.evaluate(&gate,task,dir.path()).await;
    assert!(matches!(verdict,ReviewStep::Verdict(outcome) if outcome.passed));
    let requests = client.requests.lock().unwrap();
    assert_eq!(requests.len(),2);
    let first = update(&requests[0]);
    let head = &first["new_tool_output_excerpts"][0];
    assert_eq!(head["operation"],"Modified panel");
    assert_eq!(head["change_preview_bytes"],patch.len());
    assert!(!first.to_string().contains("新内容"));
    let opened = update(&requests[1]);
    let receipt = &opened["opened_evidence"][0];
    assert_eq!(receipt["evidence_id"],"O1");
    assert_eq!(receipt["change_preview"],patch);
    assert_eq!(receipt["excerpt"],"Modified panel\nwrote 5 bytes");
    for marker in ["unrelated write", "private reply", "private body"] {
        assert!(!opened.to_string().contains(marker));
    }
}

#[tokio::test]
async fn nested_review_indexes_sources_once_and_reopens_the_original_child_records() {
    let client = Provider::new([r#"{"open_evidence":["O1","O2","O4"]}"#, VERDICT]);
    let (dir, gate, task) = tests::gate(client.clone(), "review").await;
    let mut delivery = Delivery::new();
    let child = TaskId::new();
    let sibling = TaskId::new();
    let role = AgentId::new();
    let another = AgentId::new();
    let message = uuid::Uuid::new_v4();
    let patch = "@@ -1 +1 @@\n-before\n+after";
    let command = format!("verify {}", "分支".repeat(120));
    let timestamp = "2026-12-19T17:09:23.026Z";
    let receipt = |task_id: TaskId, agent_id: AgentId, seq: u64| {
        json!({
            "source_message_id":message, "seq":seq, "task_id":task_id, "agent_id":agent_id,
            "observation":"Modified child panel\napplied", "change_preview":patch
        }).to_string()
    };
    let event = |agent_id: AgentId, seq: u64| {
        json!({
            "task_id":child, "event_seq":seq, "agent_id":agent_id, "timestamp":timestamp,
            "event":{"type":"tool_call","tool":"run","command":command,"exit_code":-2,
                     "timeout":{"seconds":60,"shell_exit":null},"error":"timeout","required":true}
        }).to_string()
    };
    delivery.outputs = vec![
        receipt(child, role, 100), event(role, 21),
        event(another, 22), receipt(sibling, role, 107),
    ];
    assert!(matches!(delivery.evaluate(&gate,task,dir.path()).await, ReviewStep::Verdict(r) if r.passed));
    let requests = client.requests.lock().unwrap();
    let first = update(&requests[0]);
    let rows = &first["new_tool_output_excerpts"];
    let origins = first["evidence_sources"].as_object().unwrap();
    assert_eq!(origins.len(), 3);
    assert_eq!(rows[0]["source"], rows[1]["source"]);
    assert_ne!(rows[0]["source"], rows[2]["source"]);
    assert_ne!(rows[0]["source"], rows[3]["source"]);
    let origin = &origins[rows[0]["source"].as_str().unwrap()];
    assert_eq!(*origin, json!({"task_id":child,"agent_id":role}));
    assert_eq!(rows[0]["operation"], "Modified child panel");
    assert_eq!(rows[0]["change_preview_bytes"], patch.len());
    assert_eq!(rows[0]["seq"], 100);
    let check = &rows[1];
    assert_eq!(check["event_seq"], 21);
    assert_eq!(check["timestamp"], timestamp);
    assert_eq!(check["tool"], "run");
    assert_eq!(check["exit_code"], -2);
    assert_eq!(check["timeout"]["seconds"], 60);
    assert_eq!(check["required"], true);
    assert_eq!(check["error"], "timeout");
    assert_eq!(check["truncated"], true);
    assert!(command.starts_with(check["command"].as_str().unwrap()));
    for hidden in [child.to_string(), role.to_string(), message.to_string(), command.clone(), patch.into()] {
        assert!(!rows.to_string().contains(&hidden));
    }
    let opened = &update(&requests[1])["opened_evidence"];
    assert_eq!(opened[0]["source_message_id"], message.to_string());
    assert_eq!(opened[0]["change_preview"], patch);
    assert_eq!(opened[0]["excerpt"], "Modified child panel\napplied");
    assert_eq!(opened[1]["evidence_id"], "O2");
    assert_eq!(opened[1]["task_id"], child.to_string());
    assert_eq!(opened[1]["event"]["command"], command);
    assert_eq!(opened[2]["task_id"], sibling.to_string());
}

#[tokio::test]
async fn api_checks_append_only_new_evidence_and_keep_original_receipts_available() {
    let client = Provider::new([FIRST, SECOND, r#"{"open_evidence":["C1"]}"#, VERDICT]);
    let (dir, gate, task) = tests::gate(client.clone(), "review").await;
    let mut delivery = Delivery::new();
    delivery.check(&gate, task, dir.path()).await;
    delivery.outputs.push("new tool receipt".into());
    delivery.check(&gate, task, dir.path()).await;
    let verdict = delivery.evaluate(&gate, task, dir.path()).await;
    assert!(matches!(verdict, ReviewStep::Verdict(outcome) if outcome.passed));

    let requests = client.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    for pair in requests.windows(2) {
        assert!(pair[1]
            .response_input()
            .starts_with(&pair[0].response_input()));
    }
    let original_bytes = requests[0].messages[0].content.len();
    for request in &requests[1..=2] {
        assert!(request.messages.last().unwrap().content.len() < original_bytes / 4);
    }
    let start = update(&requests[0]);
    assert_eq!(start["executor_summary"], delivery.proposal);
    assert_eq!(start["workspace_evidence"], delivery.changes);
    assert_eq!(start["prior_published_replies"], json!(delivery.published));
    let first = update(&requests[1]);
    assert_eq!(first["new_tool_output_excerpts"][0]["evidence_id"], "O2");
    assert_eq!(first["checks_without_current_receipt"], json!(["second"]));
    assert_eq!(first["check_results"][0]["command"], "first");
    let second = update(&requests[2]);
    assert_eq!(second["check_results"][1]["command"], "second");
    assert!(second["check_results"][1]["stdout_tail"]
        .as_str()
        .unwrap()
        .contains("second result"));
    assert_eq!(
        update(&requests[3])["opened_evidence"][0]["stdout"],
        delivery.checks[0].stdout
    );
    for delta in [&first, &second] {
        for field in [
            "dod",
            "executor_summary",
            "workspace_evidence",
            "prior_published_replies",
        ] {
            assert!(delta.get(field).is_none(), "duplicated {field}");
        }
    }
    assert_eq!(
        second["check_results"][0],
        json!({"evidence_id":"C1","exit_code":0})
    );
}

#[tokio::test]
async fn api_check_delta_requires_the_same_delivery_receipts_and_live_owner() {
    for changed in [
        "goal",
        "proposal",
        "workspace",
        "criteria",
        "published",
        "withdrawn",
        "command",
        "restart",
    ] {
        let client = Provider::new([FIRST, VERDICT]);
        let (dir, mut gate, task) = tests::gate(client.clone(), "review").await;
        let mut delivery = Delivery::new();
        delivery.check(&gate, task, dir.path()).await;
        match changed {
            "goal" => delivery.goal.push_str(" and the user's correction"),
            "proposal" => delivery.proposal = "new proposal".into(),
            "workspace" => delivery.changes = "changed workspace".into(),
            "criteria" => delivery
                .dod
                .criteria
                .push("new acceptance requirement".into()),
            "published" => delivery.published.push("additional prior reply".into()),
            "withdrawn" => delivery.outputs.clear(),
            "command" => delivery.checks[0].command = "other".into(),
            "restart" => {
                delivery.pending = None;
                let fresh = crate::llm::durable::scoped(
                    client.clone(),
                    gate.store.clone(),
                    task,
                    gate.quality,
                );
                gate = QualityGate::new(fresh, gate.model, gate.store, gate.quality);
            }
            _ => unreachable!(),
        }
        let step = delivery.evaluate(&gate, task, dir.path()).await;
        assert!(matches!(step, ReviewStep::Verdict(_)));
        let requests = client.requests.lock().unwrap();
        let current = update(&requests[1]);
        delivery.assert_complete(&current);
        if changed == "goal" {
            assert_eq!(current["goal"], delivery.goal);
        }
    }
}

#[tokio::test]
async fn responses_api_replays_unchanged_history_and_rebuilds_after_native_compaction() {
    let client = Arc::new(NativeFixture::default());
    client
        .answers
        .lock()
        .unwrap()
        .extend([FIRST.into(), SECOND.into(), VERDICT.into()]);
    let (dir, mut gate, task) = tests::gate(client.clone(), "review").await;
    let mut delivery = Delivery::new();
    delivery.check(&gate, task, dir.path()).await;
    // A routine follow-up can lower effort without switching the reviewer model.
    gate.model.effort = polaris_core::ReasoningEffort::new("low").unwrap();
    delivery.check(&gate, task, dir.path()).await;
    gate.context = Some(polaris_core::ContextSettings {
        trigger_bytes: Some(1),
        ..Default::default()
    });
    let step = delivery.evaluate(&gate, task, dir.path()).await;
    assert!(matches!(step, ReviewStep::Verdict(_)));
    let requests = client.requests.lock().unwrap();
    assert_eq!(
        requests[1].replay.as_ref().unwrap(),
        &client.windows.lock().unwrap()[0]
    );
    assert_eq!(requests[1].model.effort.as_str(), "low");
    assert!(update(&requests[1]).get("executor_summary").is_none());
    assert_eq!(
        requests[2].replay.as_ref().unwrap().input[0]["type"],
        "compaction"
    );
    delivery.assert_rebuilt(&requests[2]);
}

#[tokio::test]
async fn incomplete_review_keeps_the_unsent_check_delta_and_accounts_for_both_attempts() {
    let client = Provider::new([FIRST, VERDICT]);
    client.replies.lock().unwrap().insert(
        1,
        Err(LlmError::Incomplete {
            usage: Some(TokenUsage {
                input_tokens: 28,
                output_tokens: 9,
                ..Default::default()
            }),
        }),
    );
    let (dir, gate, task) = tests::gate(client.clone(), "review").await;
    let mut delivery = Delivery::new();
    delivery.check(&gate, task, dir.path()).await;
    let (step, billed) = delivery
        .try_evaluate(&gate, task, dir.path())
        .await
        .unwrap();
    assert!(matches!(step, ReviewStep::Verdict(outcome) if outcome.passed));
    assert_eq!(billed.total(), 37);
    let requests = client.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(update(&requests[1])["check_results"][0]["command"], "first");
    assert!(requests[2]
        .response_input()
        .starts_with(&requests[1].response_input()));
    assert_eq!(requests[2].messages.len(), requests[1].messages.len() + 1);
    assert!(requests[2]
        .messages
        .last()
        .unwrap()
        .content
        .contains("review decision"));
    assert_eq!(delivery.checks.len(), 1);
}

#[tokio::test]
async fn incomplete_api_review_has_one_repair_budget_and_refusals_are_terminal() {
    for refused in [false, true] {
        let client = Provider::new([]);
        let attempts = if refused { 1 } else { 3 };
        for _ in 0..attempts {
            let usage = Some(TokenUsage {
                input_tokens: 17,
                output_tokens: 4,
                ..Default::default()
            });
            client.replies.lock().unwrap().push_back(Err(if refused {
                LlmError::Refused { usage }
            } else {
                LlmError::Incomplete { usage }
            }));
        }
        let (dir, gate, task) = tests::gate(client.clone(), "review").await;
        let mut delivery = Delivery::new();
        let Err(error) = delivery.try_evaluate(&gate, task, dir.path()).await else {
            panic!("no review decision was returned");
        };
        assert_eq!(error.usage.total(), 21 * attempts);
        assert!(delivery.pending.is_none());
        assert_eq!(client.requests.lock().unwrap().len(), attempts as usize);
    }
}

#[tokio::test]
async fn resumed_review_reuses_evidence_or_repair_without_billing_its_decision_twice() {
    for first in [r#"{"open_evidence":["O1"]}"#, "invalid JSON"] {
        let client = Provider::new([first, VERDICT]);
        let bill = |input_tokens| TokenUsage { input_tokens, ..Default::default() };
        client.bills.lock().unwrap().extend([bill(10), bill(7)]);
        client.replies.lock().unwrap().insert(1, Err(LlmError::Refused { usage: Some(bill(5)) }));
        let (dir, gate, task) = tests::gate(client.clone(), "review").await;
        let mut delivery = Delivery::new();
        let Err(error) = delivery.try_evaluate(&gate, task, dir.path()).await else {
            panic!("a refusal cannot complete review");
        };
        assert_eq!(error.usage.total(), 15);

        let fresh = crate::llm::durable::scoped(client.clone(), gate.store.clone(), task, gate.quality);
        let gate = QualityGate::new(fresh, gate.model, gate.store, gate.quality);
        let (step, usage) = delivery.try_evaluate(&gate, task, dir.path()).await.unwrap();
        assert!(matches!(step, ReviewStep::Verdict(outcome) if outcome.passed));
        assert_eq!(usage.total(), 7);
        let sent = client.requests.lock().unwrap();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[1].messages.last().unwrap().content, sent[2].messages.last().unwrap().content);
    }
}

#[tokio::test]
async fn interrupted_after_new_receipt_keeps_its_decision_and_only_unreported_usage() {
    struct Interrupt(Arc<dyn LlmClient>, bool);
    #[async_trait::async_trait]
    impl LlmClient for Interrupt {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let response = self.0.complete(request).await?;
            if response.text == VERDICT {
                return Err(LlmError::Incomplete {
                    usage: self.1.then_some(response.usage),
                });
            }
            Ok(response)
        }
    }
    for reported in [false, true] {
        let client = Provider::new([r#"{"open_evidence":["O1"]}"#, VERDICT]);
        client.bills.lock().unwrap().extend([10, 7].map(|input_tokens| TokenUsage {
            input_tokens,
            ..Default::default()
        }));
        let (dir, mut gate, task) = tests::gate(client.clone(), "review").await;
        let mut delivery = Delivery::new();
        gate.client = Arc::new(Interrupt(gate.client.clone(), reported));
        let Err(error) = delivery.try_evaluate(&gate, task, dir.path()).await else {
            panic!("wrapper interrupted after committing a verdict");
        };
        assert_eq!(error.usage.total(), if reported { 17 } else { 10 });
        let (step, usage) = delivery.try_evaluate(&gate, task, dir.path()).await.unwrap();
        assert!(matches!(step, ReviewStep::Verdict(outcome) if outcome.passed));
        assert_eq!(error.usage.total() + usage.total(), 17);
        assert_eq!(client.requests.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn an_interrupted_api_decision_does_not_authorize_another_check() {
    struct Interrupt(Arc<dyn LlmClient>);
    #[async_trait::async_trait]
    impl LlmClient for Interrupt {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            // The durable response committed, but the reviewer never consumed it.
            self.0.complete(request).await?;
            Err(LlmError::Incomplete { usage: None })
        }
    }
    let client = Provider::new([FIRST, VERDICT]);
    let (dir, mut gate, task) = tests::gate(client.clone(), "review").await;
    let mut delivery = Delivery::new();
    let inner = gate.client.clone();
    gate.client = Arc::new(Interrupt(inner.clone()));
    assert!(delivery
        .try_evaluate(&gate, task, dir.path())
        .await
        .is_err());
    assert!(delivery.pending.is_none());
    gate.client = inner;
    let step = delivery.evaluate(&gate, task, dir.path()).await;
    assert!(matches!(step, ReviewStep::Verdict(_)));
    let requests = client.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let current = update(&requests[1]);
    assert!(current.get("interrupted_review").is_some());
    delivery.assert_complete(&current);
}

#[tokio::test]
async fn context_length_retry_after_a_delta_restores_the_complete_review() {
    let client = Provider::new([FIRST, "working summary", VERDICT]);
    let (dir, gate, task) = tests::gate(client.clone(), "review").await;
    let mut delivery = Delivery::new();
    delivery.check(&gate, task, dir.path()).await;
    client
        .replies
        .lock()
        .unwrap()
        .push_front(Err(LlmError::ContextLength));
    let step = delivery.evaluate(&gate, task, dir.path()).await;
    assert!(matches!(step, ReviewStep::Verdict(_)));
    let requests = client.requests.lock().unwrap();
    assert!(update(&requests[1]).get("executor_summary").is_none());
    assert!(requests[2].prompt_cache_key.is_none());
    assert!(requests[3].messages[0].content.contains("working summary"));
    delivery.assert_rebuilt(&requests[3]);
}

#[tokio::test]
async fn revoking_the_window_before_dispatch_cannot_send_an_orphaned_check_delta() {
    struct Revoke(Arc<dyn LlmClient>);
    #[async_trait::async_trait]
    impl LlmClient for Revoke {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            crate::llm::durable::revoke("access changed");
            self.0.complete(request).await
        }
    }
    let client = Provider::new([FIRST, VERDICT]);
    let (dir, mut gate, task) = tests::gate(client.clone(), "review").await;
    let mut delivery = Delivery::new();
    delivery.check(&gate, task, dir.path()).await;
    gate.client = Arc::new(Revoke(gate.client.clone()));
    let step = delivery.evaluate(&gate, task, dir.path()).await;
    assert!(matches!(step, ReviewStep::Verdict(_)));
    let requests = client.requests.lock().unwrap();
    assert_eq!(requests[1].messages.len(), 1);
    delivery.assert_rebuilt(&requests[1]);
}
