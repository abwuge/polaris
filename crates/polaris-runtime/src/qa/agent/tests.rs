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
    AgentEvent::{Failed, Text, Tool},
    AgentInput,
};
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
        vec![open("stale", &[&check_id])],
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
        assert!(assignment.instructions.contains("call the open_evidence tool"));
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
    let [AgentInput::ToolResult {
        call_id,
        content,
        is_error: false,
    }] = replies.as_slice()
    else {
        panic!("expected a single authorized response");
    };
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
        vec![Text(check.into()), finish()],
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
            information_need: "review",
            accepted: None,
        })
    };
    let err = gate
        .evaluate_at(task, evidence("candidate"), &[], context(Some(1000)))
        .await
        .unwrap_err();
    assert!(err.budget_blocked);
    assert!(client.assignments.lock().unwrap().is_empty());
    let (step, _) = gate
        .evaluate_at(task, evidence("candidate"), &[], context(None))
        .await
        .unwrap();
    assert!(matches!(step, ReviewStep::Check(c) if c.command == "verify-file"));
    // The prior command has no receipt. Re-assess even on an identical snapshot.
    let (step, _) = gate
        .evaluate_at(task, evidence("candidate"), &[], context(None))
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
    assert!(assignments.iter().all(|a| a.tools.is_empty()));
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
        vec![open("first", &["id"]), open("repeat", &["id"])],
    ];
    let count = scripts.len();
    let client = Script::new(scripts);
    for _ in 0..count {
        let outputs = [("id".into(), Value::String("current".into()))];
        let result = review(
            &*client,
            &ModelId::new("reviewer"),
            Message {
                role: crate::llm::Role::User,
                content: "review".into(),
                images: vec![],
            },
            Receipts {
                outputs: &outputs,
                checks: &[],
            },
            Some(Frame::default()),
        )
        .await;
        assert!(result.is_err());
    }
    assert_eq!(client.replies.lock().unwrap().len(), 1);
}
