use super::*;
use crate::llm::agent_evidence::fixture::Script;

#[test]
fn only_the_transport_selects_syntax_and_only_the_role_selects_actions() {
    let policy = Policy::default();
    let advertised = format!("{} UTF-8 bytes", policy.replace_bytes);
    for format in [Format::Json, Format::Functions, Format::Agent] {
        let controller = policy.render(format, AgentRole::Assistant, true, true);
        let technical = policy.render(format, AgentRole::TechDirector, true, true);
        let worker = policy.render(format, AgentRole::Executor, false, false);
        assert!(controller.contains("integration_checks"));
        assert!(controller.contains("memory_reflection"));
        assert!(!worker.contains("memory_reflection"));
        assert!(!worker.contains("delegate"));
        assert!(!worker.contains("handoff"));
        assert!(!worker.contains("conversation_send"));
        assert!(!worker.contains("Use deliver"));
        assert!(controller.contains("project_rules"));
        assert!(controller.contains("send_update"));
        assert!(technical.contains("integration_checks"));
        assert!(technical.contains("to the parent with done"));
        for child in [&technical, &worker] {
            for field in [
                "Use deliver",
                "project_rules",
                "task_title",
                "preserve_prior",
                "send_update",
            ] {
                assert!(!child.contains(field), "{field} leaked into a child prompt");
            }
        }
        for prompt in [&controller, &technical, &worker] {
            assert_eq!(prompt.contains("\"step\""), format == Format::Json);
            assert_eq!(
                prompt.contains("functions directly"),
                format == Format::Functions
            );
            assert_eq!(
                prompt.contains("done/deliver/blocked/idle acknowledgement"),
                format == Format::Agent
            );
            assert!(!prompt.contains("call_mcp_tool"));
            assert!(!prompt.contains("conversation_await_task"));
            assert!(!prompt.contains("stop and await"));
            assert!(!prompt.contains("handoff"));
            assert_eq!(prompt.matches(&advertised).count(), 1);
            assert!(!prompt.contains("Limit phase labels"));
        }
        if format != Format::Json {
            assert!(controller.contains("plain assistant message"));
            assert!(controller.contains("conversation_send"));
            assert!(controller.contains("agent_cancel"));
        }
        assert!(controller.contains("agent_merge"));
        assert!(controller.contains("idle"));
    }
}

#[tokio::test]
async fn decision_profile_tracks_model_and_transport_across_restores() {
    let build = || {
        Executor::new(
            Script::new(vec![]),
            "provider/model-alpha".into(),
            ".".into(),
            "task".into(),
            vec![],
        )
    };
    async fn act(executor: &mut Executor) {
        let selected = executor.decision_profile();
        executor
            .execute_step(
                super::super::ExecutorStep::Done {
                    summary: "OK".into(),
                    commit_message: None,
                },
                None,
            )
            .await
            .unwrap();
        executor.record_decision(selected, None);
    }
    let settings = AppSettings::default();
    let mut first = build();
    first.configure_prompt(&settings);
    let selected = first.decision_profile();
    assert_eq!(selected.model.id, "provider/model-alpha");
    assert_eq!(selected.transport, Format::Agent);
    act(&mut first).await;
    let state = serde_json::to_string(&first.save_state()).unwrap();

    let mut resumed = build();
    resumed.restore_state(serde_json::from_str(&state).unwrap());
    act(&mut resumed).await;
    resumed.model = "provider/model-beta".into();
    resumed.configure_prompt(&settings);
    assert_eq!(resumed.decision_profile().model.id, "provider/model-beta");
    act(&mut resumed).await;

    let recorded: Vec<Option<String>> = resumed
        .history
        .iter()
        .map(|row| row.decision_profile.as_ref().map(|p| p.model.id.clone()))
        .collect();
    assert_eq!(
        recorded,
        [
            Some("provider/model-alpha".into()),
            None,
            Some("provider/model-beta".into())
        ]
    );
    assert!(!serde_json::to_string(&resumed.pending_messages())
        .unwrap()
        .contains("decision_profile"));
}

#[test]
fn configured_limits_are_stable_across_checkpoint_restore() {
    let build = || {
        Executor::new(
            Script::new(vec![]),
            "provider/model-alpha".into(),
            ".".into(),
            "task".into(),
            vec![],
        )
        .with_role(AgentRole::Assistant)
        .with_conversations()
    };
    let mut settings = AppSettings::default();
    settings.tuning.replace_kib = 2;
    settings.tuning.task_title_chars = 4;
    settings.tuning.phase_chars = 3;
    let mut first = build();
    first.configure_prompt(&settings);
    let initial = first.instructions();
    assert!(initial.contains("2048 UTF-8 bytes"));
    assert!(initial.contains("phase labels to 3 characters"));
    first.append_context("follow-up evidence".into());
    assert_eq!(
        initial,
        first.request(first.pending_messages()).system.unwrap()
    );
    let saved = serde_json::to_string(&first.save_state()).unwrap();

    settings.tuning.replace_kib = 1;
    settings.tuning.task_title_chars = 8;
    settings.tuning.phase_chars = 9;
    let mut restored = build();
    restored.configure_prompt(&settings);
    assert!(restored.instructions().contains("1024 UTF-8 bytes"));
    restored.restore_state(serde_json::from_str(&saved).unwrap());
    assert_eq!(initial, restored.instructions());
    assert_eq!(restored.state.prompt.title_chars, 4);
    assert_eq!(restored.state.prompt.phase_chars, 3);
    assert!(!initial.contains("provider/model-alpha"));
}

#[test]
fn restored_context_cannot_grant_root_authority_to_a_technical_child() {
    let build = |role| {
        Executor::new(
            Script::new(vec![]),
            "test".into(),
            ".".into(),
            "task".into(),
            vec![],
        )
        .with_role(role)
    };
    let root = build(AgentRole::Assistant);
    let mut child = build(AgentRole::TechDirector);
    child.restore_state(root.save_state());
    let delivery = r#"{"step":"deliver","summary":"Ready","files":["result.txt"]}"#;
    assert!(root.decode(delivery).is_ok());
    assert!(child
        .decode(delivery)
        .is_err_and(|error| error.contains("Use done")));
    assert!(!child.instructions().contains("project_rules"));
    assert!(child.instructions().contains("integration_checks"));
}

#[test]
fn prompts_require_user_language_for_inter_role_communication_without_leaking_tools() {
    let policy = Policy::default();
    let root = policy.render(Format::Functions, AgentRole::Assistant, true, true);
    let tech = policy.render(Format::Functions, AgentRole::TechDirector, true, true);
    let worker = policy.render(Format::Functions, AgentRole::Executor, false, false);

    for prompt in [&root, &tech, &worker] {
        assert!(prompt.contains("Use the user's language for all natural-language communication across roles and tools"));
    }
    for controller in [&root, &tech] {
        assert!(controller.contains("in the user's language"));
        assert!(controller.contains("shared_context"));
        assert!(controller.contains("writing its goal in the user's language"));
    }
    assert!(worker.contains("Return results and any file paths to the parent in the user's language."));
    assert!(!worker.contains("delegate"));
    assert!(!worker.contains("handoff"));
}

#[test]
fn prompts_advertise_optional_ui_formatting_and_readable_labels_without_hardcoded_vendor_rules() {
    let policy = Policy::default();
    let root = policy.render(Format::Functions, AgentRole::Assistant, true, true);
    let worker = policy.render(Format::Functions, AgentRole::Executor, false, false);

    assert!(root.contains("Optional Polaris UI formatting"));
    assert!(root.contains("polaris-summary"));
    assert!(root.contains("polaris-card"));
    for prompt in [&root, &worker] {
        assert!(prompt.contains("readable titles or links"));
        assert!(!prompt.contains("polaris-server update"));
        assert!(!prompt.contains("economy worker"));
    }
}
