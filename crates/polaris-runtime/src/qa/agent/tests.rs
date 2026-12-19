use super::*;
use crate::{
    llm::{
        agent_evidence::fixture::{finish, open, Script},
        FunctionCall, ReasoningEffort,
    },
    qa::{AcceptanceEvidence, QualityGate, ReviewContext, ReviewStep},
    CheckResult, Store,
};
use polaris_core::{AgentId, TaskId, Verification};
use polaris_plugin_sdk::agent::{
    AgentEvent::{self, Failed, Text, Tool},
    AgentInput,
};
use serde_json::Value;
use std::sync::Arc;

async fn gate(client: Arc<Script>) -> (tempfile::TempDir, QualityGate, TaskId) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("review.db")).await.unwrap());
    let task = store
        .queue_task("review".into(), dir.path().to_str().unwrap(), true)
        .await
        .unwrap();
    let gate = QualityGate::new(client, ModelId::new("reviewer"), store, AgentId::new());
    (dir, gate, task)
}

#[tokio::test]
async fn agent_opens_only_this_delivery_and_receives_a_fresh_snapshot_on_revision() {
    let outputs = [format!("{}ORIGINAL BODY", "check\n".repeat(12_000))];
    let output_id = format!("output:{}", crate::util::hash(&outputs[0]));
    let check = CheckResult {
        command: "verify".into(),
        review_intent: Some("verify independent work".into()),
        exit_code: 0,
        stdout: "verified".into(),
        stderr: "warning".into(),
        truncated: false,
    };
    let check_id = format!(
        "check:{}",
        crate::util::hash(&serde_json::to_value(&check).unwrap().to_string())
    );
    let client = Script::new(vec![
        vec![
            Text("I will open the originals.".into()),
            open("read", &[&output_id, &check_id, &output_id]),
            Text("```JSON\r\n{\"passed\":true,".into()),
            Text("\"reason\":\"Verified the original output.\"}\n```".into()),
            finish(),
        ],
        vec![
            Text(
                r#"```json{"passed":false,"reason":"Missing proof for revised output."}```"#.into(),
            ),
            finish(),
        ],
        vec![open("stale", &[&check_id]), finish(), finish(), finish()],
    ]);
    let (_dir, gate, task) = gate(client.clone()).await;
    let subject = Some(AgentId::new());
    let dod = Verification {
        criteria: vec!["original proof".into()],
        checks: vec!["verify".into()],
    };
    let evidence = |proposal| AcceptanceEvidence {
        subject,
        goal: "Review latest",
        dod: &dod,
        proposal,
        workspace_changes: None,
        tool_output: &outputs,
        events: &[],
    };

    let checks = [check];
    let (first, usage) = gate
        .evaluate(task, evidence("first"), &checks)
        .await
        .unwrap();
    assert!(first.passed && first.independent_reviewed);
    assert_eq!(usage.total(), 43);
    assert_eq!(usage.cached_input_tokens, Some(12));
    let (cached, usage) = gate
        .evaluate(task, evidence("first"), &checks)
        .await
        .unwrap();
    assert!(cached.passed);
    assert_eq!(usage.total(), 0);
    let (second, _) = gate
        .evaluate(task, evidence("revised"), &checks)
        .await
        .unwrap();
    assert!(!second.passed);
    // A third assessment without this check cannot retrieve its previous ID.
    assert!(gate.evaluate(task, evidence("third"), &[]).await.is_err());

    let assignments = client.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 3);
    for assignment in &*assignments {
        assert_eq!(assignment.tools.len(), 1);
        assert_eq!(assignment.tools[0]["name"], "open_evidence");
        assert!(assignment.instructions.contains("copy the exact evidence_id value"));
        let request = r#"{"open_evidence":["evidence_id"]}"#;
        assert!(!assignment.instructions.contains(request));
        assert!(crate::qa::PROMPT.contains(request));
        let payload: Value = serde_json::from_str(&assignment.goal).unwrap();
        assert_eq!(payload["new_review_subject"], true);
        if payload["executor_summary"] != "third" {
            let receipt = &payload["check_results"][0];
            assert_eq!(receipt["review_intent"], "verify independent work");
            assert_eq!(receipt["stdout_tail"], "verified");
        }
        assert_eq!(payload["goal"], "Review latest");
        assert_eq!(
            payload["new_tool_output_excerpts"][0]["evidence_id"],
            output_id
        );
        assert!(!assignment.goal.contains("ORIGINAL BODY"));
    }
    let replies = client.replies.lock().unwrap();
    let [
        AgentInput::ToolResult { call_id, content, is_error: false },
        AgentInput::ToolResult { call_id: rejected, content: denial, is_error: true },
        AgentInput::Message { text: first_retry, .. },
        AgentInput::Message { text: second_retry, .. },
    ] = replies.as_slice()
    else {
        panic!("expected the authorized response, scope denial, and bounded continuation prompts");
    };
    assert!(first_retry.contains("ended without a final review decision"));
    assert!(second_retry.contains("ended without a final review decision"));
    assert_eq!(rejected, "stale");
    assert!(denial.contains("evidence_not_in_scope") && !denial.contains(&check_id));
    assert_eq!(call_id, "read");
    let body: Value = serde_json::from_str(content).unwrap();
    assert_eq!(body["opened_evidence"].as_array().unwrap().len(), 2);
    assert_eq!(body["opened_evidence"][0]["excerpt"], outputs[0]);
    assert_eq!(body["opened_evidence"][1]["stdout"], "verified");
    assert_eq!(body["opened_evidence"][1]["stderr"], "warning");
}

#[tokio::test]
async fn only_a_fresh_check_decision_reaches_the_orchestrator() {
    let check = r#"{"run_check":{"command":"verify-file","intent":"verify the candidate"}}"#;
    let client = Script::new(vec![
        vec![Text(check.into()), finish()],
        vec![
            Text(r#"{"passed":false,"reason":"result still missing"}"#.into()),
            finish(),
        ],
        vec![
            Text(check.into()),
            finish(),
            Text(check.into()),
            finish(),
            Text(check.into()),
            finish(),
        ],
    ]);
    let (dir, gate, task) = gate(client.clone()).await;
    let subject = Some(AgentId::new());
    let dod = Verification {
        criteria: vec![],
        checks: vec![],
    };
    let evidence = |proposal| AcceptanceEvidence {
        subject,
        goal: "verify-file",
        dod: &dod,
        proposal,
        workspace_changes: None,
        tool_output: &[],
        events: &[],
    };
    let model = ModelId::new("assigned").with_effort(ReasoningEffort::new("custom-extra").unwrap());
    let context = |left| {
        Some(ReviewContext {
            model: &model,
            workspace: dir.path(),
            task_tokens_left: left,
            information_need: "review", review_reasons: &[],
            accepted: None,
            preferred_language: None,
            prior_published: &[],
        })
    };
    let err = gate
        .evaluate_at(task, evidence("candidate"), &[], context(Some(1000)), &mut None)
        .await
        .unwrap_err();
    assert!(err.budget_blocked);
    assert!(client.assignments.lock().unwrap().is_empty());
    let (step, _) = gate
        .evaluate_at(task, evidence("candidate"), &[], context(None), &mut None)
        .await
        .unwrap();
    assert!(matches!(step, ReviewStep::Check(c) if c.command == "verify-file"));
    // The prior command has no receipt. Re-assess even on an identical snapshot.
    let (step, _) = gate
        .evaluate_at(task, evidence("candidate"), &[], context(None), &mut None)
        .await
        .unwrap();
    assert!(matches!(step, ReviewStep::Verdict(v) if !v.passed));
    assert!(gate
        .evaluate(task, evidence("no workspace"), &[])
        .await
        .is_err());
    let assignments = client.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 3);
    assert_eq!(assignments[0].model, model);
    assert_eq!(assignments[1].model, model);
    assert!(assignments[..2].iter().all(|a| a.tools.len() == 1 && a.tools[0]["name"] == "open_evidence"));
    assert!(assignments[2].tools.is_empty());
}

#[tokio::test]
async fn orchestrator_sends_real_check_back_to_the_same_native_reviewer() {
    use crate::orchestrator::{Orchestrator, OrchestratorConfig, RoleClient, RoleClients};
    use polaris_core::TaskStatus;
    use serde_json::json;

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("review.db")).await.unwrap());
    let assistant = Script::new(vec![vec![
        Tool(FunctionCall {
            name: "edit".into(),
            arguments: json!({
                "file": "report.txt", "contents": "measurement-log", "intent": "write report"
            }).to_string(),
            call_id: "write".into(),
        }),
        Text("Report written".into()),
        finish(),
    ]]);
    let command = if cfg!(windows) { "type report.txt" } else { "cat report.txt" };
    let reviewer = Script::new(vec![vec![
        Text(json!({"run_check":{"command":command,"intent":"verify report contents"}}).to_string()),
        finish(),
        Text(r#"{"passed":true,"reason":"The receipt confirms the expected contents"}"#.into()),
        finish(),
    ]]);
    let role = |client| RoleClient { client, model: ModelId::new("test-agent") };
    let runner = Orchestrator::new(store.clone(), OrchestratorConfig {
        workspace: work.path().to_owned(),
        budget: Default::default(),
        context: Default::default(),
        files: Default::default(),
        preview_formats: vec![],
        max_revisions: None,
        roles: RoleClients::static_roles(
            role(assistant), role(Script::new(vec![])),
            role(Script::new(vec![])), role(reviewer.clone()),
        ),
    });
    let task = runner.prepare("Write report.txt and check it".into()).await.unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let verification = report.verification.unwrap();
    assert!(verification.independent_reviewed && verification.passed);
    assert_eq!(verification.check_results.len(), 1);
    assert_eq!(verification.check_results[0].stdout.trim(), "measurement-log");
    let nodes = store.agents(task).await.unwrap();
    let root = nodes.iter().find(|node| node.role == polaris_core::AgentRole::Assistant).unwrap();
    let qa = nodes.iter().find(|node| node.role == polaris_core::AgentRole::QualityGate).unwrap();
    let control = store.context_state::<Value>(task, root.id, "execution").await.unwrap().unwrap();
    let history = store.context_state::<Value>(task, qa.id, &format!("review:{}", root.id))
        .await.unwrap().unwrap();
    assert!(control["review"].get("acceptance_checks").is_none());
    let receipts = store.context_state::<Value>(task, root.id, crate::store::CHECK_STREAM).await.unwrap().unwrap();
    assert_eq!(receipts[0]["stdout"], verification.check_results[0].stdout);
    for verdict in [&control["review"]["outcome"], &history["last_verdict"][1]] {
        assert_eq!(verdict["passed"], true);
        assert!(verdict.get("check_results").is_none() && verdict.get("failed_checks").is_none());
    }
    assert_eq!(reviewer.assignments.lock().unwrap().len(), 1);
    let replies = reviewer.replies.lock().unwrap();
    assert!(matches!(&replies[..], [AgentInput::Message { text, .. }]
        if text.contains("measurement-log") && !text.contains("Report written")
            && !text.contains("Write report.txt and check it") && text.contains("independent workspace check")));
}

fn check_result(command: &str) -> CheckResult {
    CheckResult {
        command: command.into(),
        review_intent: Some(format!("verify {command}")),
        exit_code: 0,
        stdout: format!("confirmed {command}"),
        stderr: String::new(),
        truncated: false,
    }
}

#[tokio::test]
async fn first_independent_check_can_supply_the_sessions_first_receipt() {
    let check = check_result("verify");
    let id = format!("check:{}", crate::util::hash(&serde_json::to_value(&check).unwrap().to_string()));
    let client = Script::new(vec![vec![
        Text(r#"{"run_check":{"command":"verify","intent":"verify"}}"#.into()),
        finish(),
        open("first-receipt", &[&id]),
        Text(r#"{"passed":true,"reason":"Checked the first original"}"#.into()),
        finish(),
    ]]);
    let (dir, gate, task) = gate(client.clone()).await;
    let model = ModelId::new("reviewer");
    let subject = Some(AgentId::new());
    let dod = Verification::default();
    let mut pending = None;
    let mut results = Vec::new();
    for pass in 0..2 {
        let (step, _) = gate.evaluate_at(task, AcceptanceEvidence {
            subject, goal: "validate existing result", dod: &dod, proposal: "ready",
            workspace_changes: None, tool_output: &[], events: &[],
        }, &results, Some(ReviewContext {
            model: &model, workspace: dir.path(), task_tokens_left: None,
            information_need: "validate existing result", review_reasons: &[], accepted: None,
            preferred_language: None,
            prior_published: &[],
        }), &mut pending).await.unwrap();
        if pass == 0 {
            assert!(matches!(step, ReviewStep::Check(_)));
            results.push(check.clone());
        } else {
            assert!(matches!(step, ReviewStep::Verdict(v) if v.passed));
        }
    }
    assert_eq!(client.assignments.lock().unwrap().len(), 1);
    let replies = client.replies.lock().unwrap();
    assert!(matches!(&replies[0], AgentInput::Message { text, .. } if text.contains(&id)));
    assert!(matches!(&replies[1], AgentInput::ToolResult { content, is_error: false, .. }
        if content.contains("confirmed verify")));
}

#[tokio::test]
async fn agent_continues_after_each_check_and_opens_each_original_once() {
    let checks = [check_result("first"), check_result("second")];
    let original = format!("Original\n{}", "evidence".repeat(10_000));
    let original_id = format!("output:{}", crate::util::hash(&original));
    let check_id = format!(
        "check:{}",
        crate::util::hash(&serde_json::to_value(&checks[0]).unwrap().to_string())
    );
    let client = Script::new(vec![vec![
        open("initial", &[&original_id]),
        Text(r#"{"run_check":{"command":"first","intent":"verify first"}}"#.into()),
        finish(),
        open("after-check", &[&original_id, &check_id]),
        Text(r#"{"run_check":{"command":"second","intent":"verify second"}}"#.into()),
        finish(),
        Text("I will check the earlier evidence again.".into()),
        open("repeat", &[&original_id, &check_id]),
        Text(r#"{"passed":true,"reason":"Verified both results"}"#.into()),
        finish(),
    ]]);
    let (dir, gate, task) = gate(client.clone()).await;
    let model = ModelId::new("reviewer");
    let subject = Some(AgentId::new());
    let dod = Verification::default();
    let mut pending = None;
    let mut outputs = vec![original, "descendant report".to_owned()];
    for index in 0..=checks.len() {
        let (step, usage) = gate
            .evaluate_at(
                task,
                AcceptanceEvidence {
                    subject,
                    goal: "Review current work",
                    dod: &dod,
                    proposal: "candidate answer",
                    workspace_changes: Some("changed files"),
                    tool_output: &outputs,
                    events: &[],
                },
                &checks[..index],
                Some(ReviewContext {
                    model: &model,
                    workspace: dir.path(),
                    task_tokens_left: None,
                    information_need: "actual request", review_reasons: &[],
                    accepted: None,
                    preferred_language: None,
                    prior_published: &[],
                }),
                &mut pending,
            )
            .await
            .unwrap();
        assert_eq!(usage.total(), 43);
        if let Some(result) = checks.get(index) {
            assert!(matches!(step, ReviewStep::Check(c) if c.command == result.command));
            assert!(pending.is_some());
            // The query places new QA observations before descendant reports.
            outputs.insert(index + 1, format!("observation {index}"));
        } else {
            assert!(matches!(step, ReviewStep::Verdict(v) if v.passed));
            assert!(pending.is_none());
        }
    }
    assert_eq!(client.assignments.lock().unwrap().len(), 1);
    let replies = client.replies.lock().unwrap();
    assert_eq!(replies.len(), 5);
    let AgentInput::ToolResult {
        call_id,
        content,
        is_error: true,
    } = &replies[4] else {
        panic!("expected a recoverable duplicate receipt");
    };
    assert_eq!(call_id, "repeat");
    let repeated: Value = serde_json::from_str(content).unwrap();
    assert_eq!(repeated["already_opened"], serde_json::json!([original_id, check_id]));
    assert!(repeated.get("opened_evidence").is_none());
    assert!(!content.contains("Original") && !content.contains(&checks[0].stdout));
    let AgentInput::ToolResult { content, .. } = &replies[2] else {
        panic!("expected check result");
    };
    let opened: Value = serde_json::from_str(content).unwrap();
    assert_eq!(opened["opened_evidence"].as_array().unwrap().len(), 1);
    assert_eq!(opened["opened_evidence"][0]["evidence_id"], check_id);
    for (i, reply) in [&replies[1], &replies[3]].into_iter().enumerate() {
        let AgentInput::Message { text, .. } = reply else {
            panic!("expected continuation");
        };
        let message: Value = serde_json::from_str(text).unwrap();
        assert_eq!(message["new_review_subject"], false);
        assert!(message.get("goal").is_none() && message.get("executor_summary").is_none());
        assert!(!text.contains("descendant report") && !text.contains(&original_id));
        let added = message["new_tool_output_excerpts"].as_array().unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0]["excerpt"], format!("observation {i}"));
        assert_eq!(message["check_results"][i]["stdout_tail"], checks[i].stdout);
        if i > 0 {
            assert_eq!(message["check_results"][0]["evidence_id"], check_id);
            assert!(!text.contains(&checks[0].stdout));
        }
    }
}

#[tokio::test]
async fn agent_discards_pending_review_when_scope_or_receipts_change() {
    for change in ["candidate", "subject", "goal", "model", "withdrawn", "missing check"] {
        let client = Script::new(vec![
            vec![
                Text(r#"{"run_check":{"command":"probe","intent":"verify probe"}}"#.into()),
                finish(),
            ],
            vec![Text(r#"{"passed":true,"reason":"New assessment"}"#.into()), finish()],
        ]);
        let (dir, gate, task) = gate(client.clone()).await;
        let model = ModelId::new("reviewer");
        let other = ModelId::new("other");
        let subject = Some(AgentId::new());
        let dod = Verification::default();
        let mut pending = None;
        let checks = [check_result("probe")];
        let outputs = ["original".to_owned()];
        for revised in [false, true] {
            let changed = |kind| revised && change == kind;
            gate.evaluate_at(
                task,
                AcceptanceEvidence {
                    subject: if changed("subject") { Some(AgentId::new()) } else { subject },
                    goal: if changed("goal") { "Review new work" } else { "Review current work" },
                    dod: &dod,
                    proposal: if changed("candidate") { "revision" } else { "first" },
                    workspace_changes: None,
                    tool_output: if changed("withdrawn") { &[] } else { &outputs },
                    events: &[],
                },
                if revised && !changed("missing check") { &checks } else { &[] },
                Some(ReviewContext {
                    model: if changed("model") { &other } else { &model },
                    workspace: dir.path(),
                    task_tokens_left: None,
                    information_need: "request", review_reasons: &[],
                    accepted: None,
                    preferred_language: None,
                    prior_published: &[],
                }),
                &mut pending,
            )
            .await
            .unwrap();
        }
        assert!(pending.is_none());
        assert!(client.replies.lock().unwrap().is_empty());
        let assignments = client.assignments.lock().unwrap();
        assert_eq!(assignments.len(), 2, "{change}");
        let next: Value = serde_json::from_str(&assignments[1].goal).unwrap();
        assert_eq!(next["new_review_subject"], true);
        if change == "withdrawn" {
            assert!(!assignments[1].goal.contains("original"));
        }
    }
}

#[tokio::test]
async fn unfinished_ambiguous_or_unauthorized_review_never_passes() {
    let fake = r#"{"passed":true,"reason":"ok","run_check":{"command":"x","intent":"verify"}}"#;
    let scripts = vec![
        vec![finish()],
        vec![Text(fake.into()), finish()],
        vec![Text(r#"{"passed":true,"reason":"   "}"#.into()), finish()],
        vec![
            Text(r#"{"passed":true,"reason":"ok"}"#.into()),
            Failed("interrupted".into()),
        ],
        vec![Text(r#"{"open_evidence":["id"]}"#.into()), finish()],
        vec![
            Text("prose\n```json\n{\"passed\":true,\"reason\":\"ok\"}\n```".into()),
            finish(),
        ],
        vec![Tool(FunctionCall {
            name: "run_check".into(),
            arguments: "{}".into(),
            call_id: "x".into(),
        })],
        vec![open("first", &["id"]), open("first", &["id"])],
        vec![open("first", &["id"]), open("new", &["id", "unknown"]), finish()],
    ];
    let count = scripts.len();
    let client = Script::new(scripts);
    let no_repairs = polaris_core::RuntimeTuning {
        format_repairs: 0,
        ..Default::default()
    };
    for _ in 0..count {
        let outputs = [("id".into(), "current")];
        let result = review(
            &*client,
            &ModelId::new("reviewer"),
            |_| Message {
                role: crate::llm::Role::User,
                content: "review".into(),
                images: vec![],
            },
            Receipts {
                outputs: &outputs,
                checks: &[],
            },
            Some(Frame::default()),
            &mut None,
            no_repairs,
            None,
        )
        .await;
        assert!(result.is_err());
    }
    assert_eq!(client.replies.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn mixed_native_evidence_denial_recovers_in_one_session_without_consuming_valid_id() {
    let client = Script::new(vec![vec![
        open("first", &["listed-first"]),
        open(
            "mixed",
            &["listed-first", "listed-next", "foreign-id-sentinel"],
        ),
        open("corrected", &["listed-next", "listed-next"]),
        open("repeated", &["listed-first", "listed-next"]),
        Text(r#"{"passed":true,"reason":"Both supplied originals verified."}"#.into()),
        finish(),
    ]]);
    let outputs = [
        ("listed-first".into(), "ORIGINAL-A"),
        ("listed-next".into(), "ORIGINAL-B"),
    ];
    let (result, usage) = review(
        &*client,
        &ModelId::new("synthetic-reviewer"),
        |_| Message {
            role: crate::llm::Role::User,
            content: "Synthetic assignment lists evidence_id values listed-first and listed-next."
                .into(),
            images: vec![],
        },
        Receipts {
            outputs: &outputs,
            checks: &[],
        },
        Some(Frame::default()),
        &mut None,
        polaris_core::RuntimeTuning::default(),
        None,
    )
    .await
    .expect("an out-of-snapshot ID must not abort an otherwise valid review");
    assert!(matches!(result, ReviewDecision::Verdict(v) if v.passed));
    assert_eq!(usage.total(), 43);
    assert_eq!(usage.cached_input_tokens, Some(12));
    assert_eq!(
        client.assignments.lock().unwrap().len(),
        1,
        "recovery stays in the same assignment"
    );
    let replies = client.replies.lock().unwrap();
    assert_eq!(replies.len(), 4);
    let tool_result = |item: &AgentInput| {
        let AgentInput::ToolResult {
            call_id,
            content,
            is_error,
        } = item
        else {
            panic!("expected a scoped tool result");
        };
        (
            call_id.clone(),
            serde_json::from_str::<Value>(content).unwrap(),
            *is_error,
        )
    };
    let (id, body, error) = tool_result(&replies[0]);
    assert_eq!(id, "first");
    assert!(!error);
    assert_eq!(body["opened_evidence"][0]["excerpt"], "ORIGINAL-A");
    let (id, body, error) = tool_result(&replies[1]);
    assert_eq!(id, "mixed");
    assert!(error);
    assert_eq!(body["error"], "evidence_not_in_scope");
    assert!(!body.to_string().contains("foreign-id-sentinel"));
    assert!(!body.to_string().contains("listed-"));
    assert!(
        body.get("opened_evidence").is_none(),
        "mixed denial is atomic"
    );
    let (id, body, error) = tool_result(&replies[2]);
    assert_eq!(id, "corrected");
    assert!(!error);
    assert_eq!(body["opened_evidence"].as_array().unwrap().len(), 1);
    assert_eq!(body["opened_evidence"][0]["excerpt"], "ORIGINAL-B");
    let (id, body, error) = tool_result(&replies[3]);
    assert_eq!(id, "repeated");
    assert!(error);
    assert_eq!(body["already_opened"].as_array().unwrap().len(), 2);
    assert!(
        body.get("opened_evidence").is_none(),
        "already opened IDs do not reopen"
    );
}

#[tokio::test]
async fn native_empty_evidence_denial_does_not_carry_forward_a_pre_tool_verdict() {
    let client = Script::new(vec![vec![
        Text(r#"{"passed":true,"reason":"This progress text is not the final decision."}"#.into()),
        open("invalid", &["wrong-type:attachment-sha"]),
        finish(),
    ]]);
    let no_repairs = polaris_core::RuntimeTuning {
        format_repairs: 0,
        ..Default::default()
    };
    let failure = review(
        &*client,
        &ModelId::new("synthetic-reviewer"),
        |_| Message {
            role: crate::llm::Role::User,
            content: "No independently opened receipts yet.".into(),
            images: vec![],
        },
        Receipts {
            outputs: &[],
            checks: &[],
        },
        Some(Frame::default()),
        &mut None,
        no_repairs,
        None,
    )
    .await
    .err()
    .expect("pre-tool text is not a final verdict");
    assert_eq!(
        failure.usage.total(),
        43,
        "the independently observed Finished usage must not be lost"
    );
    let replies = client.replies.lock().unwrap();
    assert!(matches!(&replies[..],
        [AgentInput::ToolResult {call_id, content,is_error:true}]
        if call_id=="invalid" && !content.contains("wrong-type:attachment-sha")
            && content.contains("evidence_not_in_scope") && !content.contains("opened_evidence")));
}

#[tokio::test]
async fn native_repeated_out_of_scope_lookups_can_be_corrected() {
    let client = Script::new(vec![vec![
        open("wrong-first", &["not-listed"]),
        open("wrong-again", &["not-listed", "also-not-listed"]),
        open("corrected", &["listed"]),
        Text(r#"{"passed":true,"reason":"The listed original supports the verdict."}"#.into()),
        finish(),
    ]]);
    let outputs = [("listed".into(), "AUTHORIZED_ORIGINAL")];
    let (result, usage) = review(
        &*client,
        &ModelId::new("synthetic-reviewer"),
        |_| Message {
            role: crate::llm::Role::User,
            content: "Only one receipt is listed.".into(),
            images: vec![],
        },
        Receipts {
            outputs: &outputs,
            checks: &[],
        },
        Some(Frame::default()),
        &mut None,
        polaris_core::RuntimeTuning::default(),
        None,
    )
    .await
    .expect("scope denials must not abort the native assignment before it corrects the lookup");
    assert!(matches!(result, ReviewDecision::Verdict(v) if v.passed));
    assert_eq!(usage.input_tokens, 40);
    assert_eq!(usage.output_tokens, 3);
    assert_eq!(usage.cached_input_tokens, Some(12));
    assert_eq!(client.assignments.lock().unwrap().len(), 1);

    let replies = client.replies.lock().unwrap();
    assert_eq!(replies.len(), 3);
    for (reply, id) in replies.iter().zip(["wrong-first", "wrong-again"]) {
        assert!(matches!(reply,
            AgentInput::ToolResult { call_id, content, is_error: true }
            if call_id==id && content.contains("evidence_not_in_scope")
                && !content.contains("not-listed") && !content.contains("AUTHORIZED_ORIGINAL")
                && !content.contains("already_opened")));
    }
    assert!(matches!(&replies[2],
        AgentInput::ToolResult { call_id, content, is_error: false }
        if call_id=="corrected" && content.contains("AUTHORIZED_ORIGINAL")));
}

#[tokio::test]
async fn agent_continues_in_same_session_when_first_turn_has_no_clear_decision() {
    let outputs = [("id".into(), "ORIGINAL-RECEIPT")];
    let cases: Vec<(&str, Option<Frame>, Vec<AgentEvent>, &str)> = vec![
        (
            "prose_around_json",
            Some(Frame::default()),
            vec![
                Text("核对完毕，结果如下：\n```json\n{\"passed\":true,\"reason\":\"ok\"}\n```".into()),
                finish(),
                Text(r#"{"passed":true,"reason":"核对通过"}"#.into()),
                finish(),
            ],
            "not accepted as a clear review decision",
        ),
        (
            "text_open_evidence_then_tool",
            Some(Frame::default()),
            vec![
                Text(r#"{"open_evidence":["id"]}"#.into()),
                finish(),
                open("open-1", &["id"]),
                Text(r#"{"passed":true,"reason":"Opened via tool and verified"}"#.into()),
                finish(),
            ],
            "call the open_evidence tool",
        ),
        (
            "empty_turn_after_tool",
            Some(Frame::default()),
            vec![
                Text(r#"{"passed":true,"reason":"pre-tool text"}"#.into()),
                open("bad", &["unknown"]),
                finish(),
                Text(r#"{"passed":true,"reason":"Final verdict after continuation"}"#.into()),
                finish(),
            ],
            "ended without a final review decision",
        ),
        (
            "empty_reason",
            Some(Frame::default()),
            vec![
                Text(r#"{"passed":true,"reason":"   "}"#.into()),
                finish(),
                Text(r#"{"passed":true,"reason":"Verified specific output"}"#.into()),
                finish(),
            ],
            "empty `reason`",
        ),
        (
            "run_check_without_workspace",
            None,
            vec![
                Text(r#"{"run_check":{"command":"cargo test","intent":"verify"}}"#.into()),
                finish(),
                Text(r#"{"passed":true,"reason":"Verified from receipts"}"#.into()),
                finish(),
            ],
            "No workspace is available",
        ),
        (
            "empty_run_check_fields",
            Some(Frame::default()),
            vec![
                Text(r#"{"run_check":{"command":"  ","intent":""}}"#.into()),
                finish(),
                Text(r#"{"run_check":{"command":"cargo test","intent":"verify suite"}}"#.into()),
                finish(),
            ],
            "missing a non-empty `command` or `intent`",
        ),
    ];

    for (name, frame, script, expected_hint) in cases {
        let client = Script::new(vec![script]);
        let mut session = None;
        let (decision, usage) = review(
            &*client,
            &ModelId::new("reviewer"),
            |_| Message {
                role: crate::llm::Role::User,
                content: "review".into(),
                images: vec![],
            },
            Receipts {
                outputs: &outputs,
                checks: &[],
            },
            frame,
            &mut session,
            polaris_core::RuntimeTuning::default(),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{name} should recover via continuation: {e}"));
        assert_eq!(client.assignments.lock().unwrap().len(), 1, "{name}: stays in one session");
        assert!(session.is_some(), "{name}: live session retained");
        assert_eq!(usage.total(), 86, "{name}: accumulates usage across both turns");
        if name == "empty_run_check_fields" {
            assert!(matches!(decision, ReviewDecision::Check { ref run_check } if run_check.command == "cargo test"));
        } else {
            assert!(matches!(decision, ReviewDecision::Verdict(ref v) if v.passed), "{name}");
        }
        let replies = client.replies.lock().unwrap();
        assert!(
            replies.iter().any(|r| matches!(r, AgentInput::Message { text, .. } if text.contains(expected_hint))),
            "{name}: expected follow-up containing {expected_hint:?}, got {replies:?}"
        );
    }
}

#[tokio::test]
async fn agent_fails_closed_after_exhausting_continuations_and_never_retries_fatal_errors() {
    // Exhausted unclear responses fail closed, accumulate all usage, and drop the session.
    let client = Script::new(vec![vec![
        Text("我先看了一下改动，整体不错。".into()),
        finish(),
        Text("好的，我再确认一下。".into()),
        finish(),
        Text("看起来没问题。".into()),
        finish(),
    ]]);
    let mut session = None;
    let err = review(
        &*client,
        &ModelId::new("reviewer"),
        |_| Message {
            role: crate::llm::Role::User,
            content: "review".into(),
            images: vec![],
        },
        Receipts {
            outputs: &[],
            checks: &[],
        },
        Some(Frame::default()),
        &mut session,
        polaris_core::RuntimeTuning::default(),
        None,
    )
    .await
    .err()
    .expect("repeated unclear responses must still fail closed");
    assert!(err.message.contains("质检代理未给出明确的验收决定"), "{}", err.message);
    assert_eq!(err.usage.total(), 129);
    assert!(session.is_none());
    assert_eq!(client.assignments.lock().unwrap().len(), 1);
    assert_eq!(client.replies.lock().unwrap().len(), 2);

    // Provider failure and unauthorized tools abort immediately with zero continuation prompts.
    for fatal in [
        vec![Text("ok".into()), Failed("transport interrupted".into())],
        vec![Tool(FunctionCall {
            name: "run_check".into(),
            arguments: "{}".into(),
            call_id: "unauth".into(),
        })],
    ] {
        let client = Script::new(vec![fatal]);
        let mut session = None;
        let err = review(
            &*client,
            &ModelId::new("reviewer"),
            |_| Message {
                role: crate::llm::Role::User,
                content: "review".into(),
                images: vec![],
            },
            Receipts {
                outputs: &[],
                checks: &[],
            },
            Some(Frame::default()),
            &mut session,
            polaris_core::RuntimeTuning::default(),
            None,
        )
        .await
        .err()
        .expect("fatal agent error must abort immediately");
        assert!(!err.message.is_empty());
        assert!(session.is_none());
        assert!(client.replies.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn orchestrator_succeeds_after_qa_agent_continues_from_unclear_decision() {
    use crate::orchestrator::{Orchestrator, OrchestratorConfig, RoleClient, RoleClients};
    use polaris_core::TaskStatus;
    use serde_json::json;

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("review.db")).await.unwrap());
    let assistant = Script::new(vec![vec![
        Tool(FunctionCall {
            name: "edit".into(),
            arguments: json!({
                "file": "result.txt", "contents": "verified-content", "intent": "write result"
            })
            .to_string(),
            call_id: "write".into(),
        }),
        Text("Result written".into()),
        finish(),
    ]]);
    let reviewer = Script::new(vec![vec![
        Text("我已核对 result.txt 的改动，确认符合要求。".into()),
        finish(),
        Text(r#"{"passed":true,"reason":"已核对 result.txt 写入回执，内容完整准确"}"#.into()),
        finish(),
    ]]);
    let role = |client| RoleClient {
        client,
        model: ModelId::new("test-agent"),
    };
    let runner = Orchestrator::new(
        store.clone(),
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
    let task = runner.prepare("Write result.txt".into()).await.unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let verification = report.verification.unwrap();
    assert!(verification.independent_reviewed && verification.passed);
    assert_eq!(reviewer.assignments.lock().unwrap().len(), 1);
    let replies = reviewer.replies.lock().unwrap();
    assert!(matches!(
        replies.as_slice(),
        [AgentInput::Message { text, .. }] if text.contains("not accepted as a clear review decision")
    ));
}

#[tokio::test]
async fn chinese_task_propagates_preferred_language_to_delegated_child_and_quality_gate() {
    use crate::orchestrator::{Orchestrator, OrchestratorConfig, RoleClient, RoleClients};
    use polaris_core::TaskStatus;
    use serde_json::json;

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("review.db")).await.unwrap());
    let assistant = Script::new(vec![vec![
        Tool(FunctionCall {
            name: "delegate".into(),
            arguments: json!({
                "tasks": [{
                    "title": "Update module_a",
                    "instruction": "Write module_a.txt with ok and return done.",
                    "role": "executor",
                    "dod": { "criteria": ["module_a.txt updated"], "checks": [] }
                }],
                "intent": "派发子任务更新模块 A"
            })
            .to_string(),
            call_id: "del-1".into(),
        }),
        finish(),
        Tool(FunctionCall {
            name: "done".into(),
            arguments: json!({ "summary": "已完成模块 A 更新。" }).to_string(),
            call_id: "root-done".into(),
        }),
        finish(),
    ]]);
    let executor = Script::new(vec![vec![
        Tool(FunctionCall {
            name: "edit".into(),
            arguments: json!({
                "file": "module_a.txt",
                "contents": "ok",
                "intent": "写入 module_a.txt"
            })
            .to_string(),
            call_id: "child-edit".into(),
        }),
        Tool(FunctionCall {
            name: "done".into(),
            arguments: json!({ "summary": "已写入 module_a.txt。" }).to_string(),
            call_id: "child-done".into(),
        }),
        finish(),
    ]]);
    let check_cmd = if cfg!(windows) {
        "type module_a.txt"
    } else {
        "cat module_a.txt"
    };
    let reviewer = Script::new(vec![
        // Child review: requests a workspace check, emits empty reason once, then passes.
        vec![
            Text(
                json!({"run_check":{"command":check_cmd,"intent":"核对 module_a.txt 内容"}})
                    .to_string(),
            ),
            finish(),
            Text(r#"{"passed":true,"reason":"   "}"#.into()),
            finish(),
            Text(r#"{"passed":true,"reason":"已核对 module_a.txt 内容为 ok"}"#.into()),
            finish(),
        ],
        // Root review: passes directly.
        vec![
            Text(r#"{"passed":true,"reason":"子任务结果已合并并完成交付"}"#.into()),
            finish(),
        ],
    ]);
    let role = |client| RoleClient {
        client,
        model: ModelId::new("test-agent"),
    };
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().to_owned(),
            budget: Default::default(),
            context: Default::default(),
            files: Default::default(),
            preview_formats: vec![],
            max_revisions: None,
            roles: RoleClients::static_roles(
                role(assistant),
                role(executor.clone()),
                role(Script::new(vec![])),
                role(reviewer.clone()),
            ),
        },
    );
    let task = runner
        .prepare("帮我更新 module_a.txt 并核验内容".into())
        .await
        .unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    // 1. Delegated child received the user's preferred language even though its assignment was English.
    let child_assignments = executor.assignments.lock().unwrap();
    assert_eq!(child_assignments.len(), 1);
    assert!(
        child_assignments[0]
            .goal
            .contains("Preferred user language: 中文 (Chinese)."),
        "child goal missing preferred language: {}",
        child_assignments[0].goal
    );

    // 2. Quality gate for both child and root received preferred_language in JSON and repair prompt.
    let qa_assignments = reviewer.assignments.lock().unwrap();
    assert_eq!(qa_assignments.len(), 2);
    for (idx, assignment) in qa_assignments.iter().enumerate() {
        assert!(assignment.instructions.contains("`preferred_language`"));
        assert!(assignment.instructions.contains("`run_check.intent`"));
        let payload: Value = serde_json::from_str(&assignment.goal).unwrap();
        assert_eq!(
            payload["preferred_language"], "中文 (Chinese)",
            "qa assignment {idx} missing preferred_language"
        );
    }
    let qa_replies = reviewer.replies.lock().unwrap();
    assert_eq!(qa_replies.len(), 2);
    let AgentInput::Message { text: after_check, .. } = &qa_replies[0] else {
        panic!("expected post-check continuation message");
    };
    let after_check_json: Value = serde_json::from_str(after_check).unwrap();
    assert_eq!(after_check_json["preferred_language"], "中文 (Chinese)");
    let AgentInput::Message { text: repair_msg, .. } = &qa_replies[1] else {
        panic!("expected empty-reason repair prompt");
    };
    assert!(
        repair_msg.contains("中文 (Chinese)"),
        "repair prompt should name preferred language: {repair_msg}"
    );
}

#[tokio::test(start_paused = true)]
async fn transient_error_retries_qa_agent_and_succeeds() {
    use polaris_plugin_sdk::llm::TransientKind;

    let client = Script::new(vec![
        vec![AgentEvent::Transient {
            kind: TransientKind::Timeout,
            message: "检查 Antigravity 登录状态超时".into(),
            retry_after: Some(std::time::Duration::from_millis(10)),
        }],
        vec![
            Text(r#"{"passed":true,"reason":"verified after retry"}"#.into()),
            finish(),
        ],
    ]);
    let mut session = None;
    let (decision, usage) = review(
        &*client,
        &ModelId::new("reviewer"),
        |_| Message {
            role: crate::llm::Role::User,
            content: "review".into(),
            images: vec![],
        },
        Receipts {
            outputs: &[],
            checks: &[],
        },
        Some(Frame::default()),
        &mut session,
        polaris_core::RuntimeTuning::default(),
        None,
    )
    .await
    .expect("transient QA error should recover automatically");
    assert!(matches!(decision, ReviewDecision::Verdict(v) if v.passed && v.reason == "verified after retry"));
    assert_eq!(usage.total(), 43);
    assert_eq!(client.assignments.lock().unwrap().len(), 2);
}
