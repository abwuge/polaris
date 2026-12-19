use super::*;
use serde_json::json;

#[tokio::test]
async fn text_receipt_keeps_one_copy_of_the_replace_after_restart_and_compaction() {
    for compact in [false, true] {
        let db = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let store = Arc::new(
            crate::Store::open(db.path().join("executor.db"))
                .await
                .unwrap(),
        );
        let task = store
            .queue_task("verify".into(), work.path().to_str().unwrap(), false)
            .await
            .unwrap();
        let agent = store.agents(task).await.unwrap()[0].id;
        let replacement = format!("唯一标记{}", "x".repeat(32 * 1024));
        let action = json!({"step":"replace","file":"file","old":"before","new":replacement,"intent":"change one block"});
        let mut replies = vec![response(&action.to_string(), 100)];
        if compact {
            replies.push(response("Earlier file read.", 20));
        }
        replies.push(response(r#"{"step":"done","summary":"verified"}"#, 50));
        let model = Scripted::new(replies);
        let make = || {
            let client = crate::llm::durable::scoped(model.clone(), store.clone(), task, agent);
            Executor::new(
                client,
                "text".into(),
                work.path().into(),
                "verify".into(),
                vec![],
            )
            .with_agent(agent)
            .with_durable_context(store.clone(), task, agent)
            .with_context(polaris_core::ContextSettings {
                enabled: true,
                trigger_bytes: compact.then_some(1),
                keep_recent_steps: 1,
            })
        };
        std::fs::write(work.path().join("file"), "before").unwrap();
        let mut first = make();
        first
            .execute_step(
                ExecutorStep::Read {
                    file: "file".into(),
                    offset: 0,
                    max_bytes: None,
                    intent: "read".into(),
                },
                None,
            )
            .await
            .unwrap();
        first.step().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(work.path().join("file")).unwrap(),
            replacement
        );
        let activity = uuid::Uuid::new_v4();
        first.set_latest_activity_id(activity);
        first.checkpoint(None::<&()>, None).await.unwrap();
        drop(first);

        let mut resumed = make();
        assert!(resumed.restore_context().await.unwrap());
        let (evidence, truncated) = resumed.latest_evidence().unwrap();
        assert!(!truncated);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&evidence).unwrap()["step"],
            action
        );
        resumed.step().await.unwrap();
        assert_eq!(resumed.take_context_changed(), compact);
        let calls = model.requests.lock().unwrap();
        let request = calls.last().unwrap();
        let original = request
            .messages
            .iter()
            .find(|m| m.role == Role::Assistant)
            .unwrap();
        assert_eq!(original.content, action.to_string());
        let receipt = &request.messages.last().unwrap().content;
        assert!(receipt.contains("exact byte read-back verified"));
        assert!(receipt.contains(&activity.to_string()));
        assert!(receipt.contains("change one block"));
        assert!(receipt.contains("file"));
        let wire = serde_json::to_string(request).unwrap();
        assert_eq!(wire.matches("唯一标记").count(), 1);
    }
}

#[tokio::test]
async fn live_agent_receipt_keeps_the_result_and_recovery_retains_the_command() {
    use crate::llm::agent_evidence::fixture::{finish, Script};
    use polaris_plugin_sdk::agent::{AgentEvent, AgentInput};
    let db = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let store = Arc::new(
        crate::Store::open(db.path().join("agent.db"))
            .await
            .unwrap(),
    );
    let task = store
        .queue_task("verify".into(), work.path().to_str().unwrap(), false)
        .await
        .unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let command = "echo output && echo script-once>>marker";
    let model = Script::new(vec![vec![
        AgentEvent::Tool(crate::llm::FunctionCall {
            name: "run".into(),
            call_id: "shell".into(),
            arguments: json!({"command":command,"intent":"check"}).to_string(),
        }),
        AgentEvent::Text("done".into()),
        finish(),
    ]]);
    let make = || {
        Executor::new(
            model.clone(),
            "agent".into(),
            work.path().into(),
            "verify".into(),
            vec![],
        )
        .with_agent(agent)
        .with_durable_context(store.clone(), task, agent)
    };
    let mut live = make();
    live.step().await.unwrap();
    live.checkpoint(None::<&()>, None).await.unwrap();
    let mut restored = make();
    assert!(restored.restore_context().await.unwrap());
    let recovery = restored.freeze_input(None).await.unwrap();
    assert!(recovery.output.unwrap()["output"]
        .as_str()
        .unwrap()
        .contains(command));
    live.step().await.unwrap();
    // The checkpoint preceding the live callback still has to work if the
    // process disappears after freezing the input but before delivery.
    let mut interrupted = make();
    assert!(interrupted.restore_context().await.unwrap());
    let frozen = interrupted.state.inflight.unwrap();
    assert!(frozen.output.unwrap()["output"]
        .as_str()
        .unwrap()
        .contains(command));
    let replies = model.replies.lock().unwrap();
    let AgentInput::ToolResult {
        call_id,
        content,
        is_error,
    } = &replies[0]
    else {
        panic!("expected tool receipt")
    };
    assert_eq!(call_id, "shell");
    assert!(!is_error);
    assert!(content.contains("exit=0 stdout=output"));
    assert!(!content.contains(command));
}

#[test]
fn receipt_projection_only_removes_the_original_instruction_bodies() {
    let entries = [
        (
            json!({
                "step":"delegate", "intent":"coordinate", "shared_context":"shared brief",
                "tasks":[{"title":"Index", "instruction":"long input", "role":"executor",
                    "dod":{"criteria":["verify index"],"checks":[]}}],
                "integration_checks":["check --all"]
            }),
            json!({
                "step":"delegate", "intent":"coordinate", "titles":["Index"],
                "integration_checks":["check --all"]
            }),
        ),
        (
            json!({
                "step":"generate_image", "intent":"draw", "prompt":"long input",
                "filename":"diagram.png", "size":"auto"
            }),
            json!({
                "step":"generate_image", "intent":"draw", "filename":"diagram.png", "size":"auto"
            }),
        ),
    ];
    for (action, expected) in entries {
        let entry: HistoryEntry = serde_json::from_value(json!({
            "step": action, "observation":"saved", "truncated":false
        }))
        .unwrap();
        let receipt = entry.receipt_action().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&receipt).unwrap(),
            expected
        );
        assert!(entry.action_json().contains("long input"));
    }
}
