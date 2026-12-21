use super::*;
use crate::llm::agent_evidence::fixture::Script;
use polaris_core::PromptProfile::*;

#[test]
fn selection_uses_family_boundaries_and_vendor_protocols_for_aliases() {
    for (name, protocol, expected) in [
        ("openai/GPT-6.3-astra", "openai_cc", Gpt),
        ("models/gemini-4-neon", "openai", Gemini),
        ("another/claude-sonnet", "antigravity", Claude),
        ("deepseek-chat", "openai_cc", Deepseek),
        ("xai/grok-4", "openai_cc", Grok),
        ("llama3:latest", "ollama", Local),
        ("opaque", "anthropic", Claude),
        ("opaque", "gemini", Gemini),
        ("opaque", "xai", Grok),
        ("opaque", "deepseek", Deepseek),
        ("unknown-gpt-6", "openai_cc", Generic),
        ("gptish", "openai", Generic),
        ("opaque", "antigravity", Generic),
    ] {
        assert_eq!(
            automatic(name, Some(protocol)),
            expected,
            "{name} via {protocol}"
        );
    }
    assert_ne!(guidance(Gpt, "gpt-6.3-astra"), guidance(Gpt, "gpt-6.2-sol"));
    assert_ne!(
        guidance(Gemini, "gemini-4-neon"),
        guidance(Gemini, "gemini-other")
    );
}

#[test]
fn exact_variants_change_only_the_hint_and_respect_profile_overrides() {
    for (name, profile, signal) in [
        ("vendor/GPT-6.2-SOL", Gpt, "active checkout"),
        ("vendor/GEMINI-4-HYDROGEN", Gemini, "this checkout"),
        ("claude-sonnet-5-5", Claude, "trigger or plan"),
        ("vendor/claude-opus-5-5", Claude, "distinctive nearby line"),
    ] {
        let hint = guidance(profile, model_name(name));
        assert!(hint.contains(signal));
        assert_ne!(hint, guidance(profile, &format!("{}-preview", model_name(name))));
        for format in [Format::Json, Format::Functions, Format::Agent] {
            let render = |profile| Policy { profile, ..Default::default() }
                .render(name, format, AgentRole::Assistant, true, true, None);
            let prompt = render(profile);
            assert_eq!(prompt.matches(hint).count(), 1);
            assert_eq!(prompt.replace(hint, ""), render(Generic));
            let other = if profile == Gpt { Gemini } else { Gpt };
            assert!(!render(other).contains(signal));
            assert_eq!(prompt.contains("read.also"), format != Format::Json);
        }
    }
}

#[test]
fn only_the_transport_selects_syntax_and_only_the_role_selects_actions() {
    for profile in [Generic, Gpt, Gemini, Claude, Deepseek, Grok, Local] {
        let policy = Policy {
            profile,
            ..Default::default()
        };
        let advertised = format!("{} UTF-8 bytes", policy.replace_bytes);
        for format in [Format::Json, Format::Functions, Format::Agent] {
            let controller = policy.render("model", format, AgentRole::Assistant, true, true, None);
            let technical = policy.render("model", format, AgentRole::TechDirector, true, true, None);
            let worker = policy.render("model", format, AgentRole::Executor, false, false, None);
            assert!(controller.contains("integration_checks"));
            assert!(controller.contains("memory_reflection"));
            assert!(!worker.contains("memory_reflection"));
            assert!(!worker.contains("delegate"));
            assert!(!worker.contains("handoff"));
            assert!(!worker.contains("conversation_send"));
            assert!(!worker.contains("Use deliver"));
            assert!(controller.contains("project_rules"));
            assert!(controller.contains("Respond promptly to the human user"));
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
                    "Respond promptly to the human user",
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
                    prompt.contains("submission acknowledgement"),
                    format == Format::Agent
                );
                assert!(!prompt.contains("call_mcp_tool"));
                assert_eq!(prompt.matches(&advertised).count(), 1);
                assert!(!prompt.contains("Limit phase labels"));
            }
            if format != Format::Json {
                assert!(controller.contains("plain assistant message"));
                assert!(controller.contains("conversation_send"));
            }
            assert_eq!(
                controller.contains("conversation_await_task"),
                format == Format::Agent
            );
        }
    }
}

#[tokio::test]
async fn selected_guidance_tracks_executed_operations_across_settings_and_restores() {
    let build = || Executor::new(
        Script::new(vec![]),
        "google/gemini-4-neon".into(),
        ".".into(), "task".into(), vec![],
    );
    async fn act(executor: &mut Executor) {
        let selected = executor.decision_profile();
        executor.execute_step(super::super::ExecutorStep::Done { summary: "OK".into(), commit_message: None }, None).await.unwrap();
        executor.record_decision(selected, None);
    }
    let mut settings = AppSettings::default();
    let mut first = build();
    first.configure_prompt(&settings);
    let selected = first.decision_profile();
    assert_eq!(selected.preset, Gemini);
    assert_eq!(selected.guidance, Guidance::Model);
    assert_eq!(selected.revision.unwrap(), crate::util::hash(guidance(Gemini,"gemini-4-neon"))[..16]);
    act(&mut first).await;
    let state = serde_json::to_string(&first.save_state()).unwrap();
    assert!(!state.contains("short unique anchor"));
    let mut resumed = build();
    resumed.restore_state(serde_json::from_str(&state).unwrap());
    act(&mut resumed).await;
    resumed.model = "google/gemini-next".into();
    resumed.configure_prompt(&settings);
    assert_eq!(resumed.decision_profile().guidance, Guidance::Family);
    act(&mut resumed).await;
    settings.tuning.prompt_profile = Generic;
    resumed.configure_prompt(&settings);
    let generic = resumed.decision_profile();
    assert_eq!(generic.guidance, Guidance::Shared);
    assert!(generic.revision.is_none());
    act(&mut resumed).await;
    let selected = resumed.history.iter().map(|row| row.decision_profile.as_ref().map(|p| p.guidance)).collect::<Vec<_>>();
    assert_eq!(selected, [Some(Guidance::Model),None,Some(Guidance::Family),Some(Guidance::Shared)]);
    assert!(!serde_json::to_string(&resumed.pending_messages()).unwrap().contains("decision_profile"));
}

#[test]
fn exact_override_and_limit_are_stable_across_checkpoint_restore() {
    let build = || {
        Executor::new(
            Script::new(vec![]),
            "google/gemini-4-neon".into(),
            ".".into(),
            "task".into(),
            vec![],
        )
        .with_role(AgentRole::Assistant)
        .with_conversations()
    };
    let mut settings = AppSettings::default();
    settings.tuning.prompt_profile = Generic;
    settings.tuning.replace_kib = 2;
    settings.tuning.task_title_chars = 4;
    settings.tuning.phase_chars = 3;
    settings
        .prompt_overrides
        .insert("google/gemini-4-neon".into(), Auto);
    let mut first = build();
    first.configure_prompt(&settings);
    let initial = first.instructions();
    assert!(initial.contains("short unique anchor"));
    assert!(initial.contains("2048 UTF-8 bytes"));
    assert!(initial.contains("phase labels to 3 characters"));
    first.append_context("follow-up evidence".into());
    assert_eq!(
        initial,
        first.request(first.pending_messages()).system.unwrap()
    );
    let saved = serde_json::to_string(&first.save_state()).unwrap();

    settings.prompt_overrides.clear();
    settings.tuning.replace_kib = 1;
    settings.tuning.task_title_chars = 8;
    settings.tuning.phase_chars = 9;
    let mut restored = build();
    restored.configure_prompt(&settings);
    assert!(!restored.instructions().contains("short unique anchor"));
    assert!(restored.instructions().contains("1024 UTF-8 bytes"));
    restored.restore_state(serde_json::from_str(&saved).unwrap());
    assert_eq!(initial, restored.instructions());
    assert_eq!(restored.state.prompt.title_chars, 4);
    assert_eq!(restored.state.prompt.phase_chars, 3);
    assert!(!initial.contains("google/gemini"));
}

#[test]
fn restored_prompt_advertises_only_the_live_economy_binding() {
    let build = |enabled: bool| {
        let mut executor = Executor::new(
            Script::new(vec![]),
            "gemini-4-neon".into(),
            ".".into(),
            "task".into(),
            vec![],
        )
        .with_role(AgentRole::Assistant);
        executor.set_economy_worker(enabled.then(|| polaris_core::RoleSettings {
            profile_id: "selected".into(),
            model_override: "gemini-4-hydrogen".into(),
            ..Default::default()
        }));
        executor
    };
    for enabled in [true, false] {
        let previous = build(!enabled);
        let mut restored = build(enabled);
        restored.restore_state(previous.save_state());
        let prompt = restored.instructions();
        assert_eq!(prompt.contains("An economy worker is available"), enabled);
        assert_eq!(prompt.contains("gemini-4-hydrogen"), enabled);
        assert_eq!(prompt.contains("set economy: true in delegate and omit model"), enabled);
        assert_eq!(prompt, build(enabled).instructions());
    }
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
    assert!(root.decode(delivery, false).is_ok());
    assert!(child
        .decode(delivery, false)
        .is_err_and(|error| error.contains("Use done")));
    assert!(!child.instructions().contains("project_rules"));
    assert!(child.instructions().contains("integration_checks"));
}

#[test]
fn prompts_require_user_language_for_inter_role_communication_without_leaking_tools() {
    let policy = Policy::default();
    let root = policy.render("model", Format::Functions, AgentRole::Assistant, true, true, None);
    let tech = policy.render("model", Format::Functions, AgentRole::TechDirector, true, true, None);
    let worker = policy.render("model", Format::Functions, AgentRole::Executor, false, false, None);

    for prompt in [&root, &tech, &worker] {
        assert!(prompt.contains("Prefer the user's language for all natural-language communication across roles and tools"));
    }
    for controller in [&root, &tech] {
        assert!(controller.contains("writing title, instruction and criteria in the user's language"));
        assert!(controller.contains("delegate.shared_context in the user's language"));
        assert!(controller.contains("Write replies, handoffs and blocked_reason in the user's language."));
        assert!(controller.contains("writing its goal in the user's language"));
    }
    assert!(worker.contains("Return results and any file paths to the parent in the user's language."));
    assert!(!worker.contains("delegate"));
    assert!(!worker.contains("handoff"));
}

#[test]
fn prompts_forbid_raw_hashes_and_machine_ids_in_human_facing_prose() {
    let policy = Policy::default();
    let root = policy.render("model", Format::Functions, AgentRole::Assistant, true, true, None);
    let worker = policy.render("model", Format::Functions, AgentRole::Executor, false, false, None);

    assert!(root.contains("never wrapped in backticks"));
    assert!(root.contains("Never put raw machine IDs or hashes"));
    for prompt in [&root, &worker] {
        assert!(prompt.contains("name tasks, conversations, and commits by readable titles or descriptions rather than bare hashes or internal machine IDs"));
    }
}
