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
        ..
    } = &replies[0]
    else {
        panic!("expected tool receipt")
    };
    assert_eq!(call_id, "shell");
    assert!(!is_error);
    assert!(content.contains("exit=0 stdout=output"));
    assert!(!content.contains(command));
}

#[tokio::test]
async fn preview_publication_returns_status_before_the_page_boundary_and_keeps_the_original() {
    use crate::llm::agent_evidence::fixture::{finish, Script};
    use polaris_plugin_sdk::agent::AgentEvent;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("preview.db")).await.unwrap());
    let task = store.queue_task("prepare alternatives".into(), dir.path().to_str().unwrap(), false).await.unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let access = ConversationAccess { store: &store, current: task, agent, dispatch: None };
    let html = format!("<div>{}</div>", "choice 演示".repeat(2000));
    let model = Script::new(vec![vec![
        AgentEvent::Tool(crate::llm::FunctionCall {
            name: "autonomous_publish_item".into(),
            call_id: "card".into(),
            arguments: json!({
                "title":"Next steps", "kind":"preview", "summary":"Pick a route",
                "intent":"share", "preview_html":html, "quick_replies":["A", "B"]
            }).to_string(),
        }),
        AgentEvent::Text("done".into()),
        finish(),
    ]]);
    let mut live = Executor::new(model, "agent".into(), dir.path().into(), "design".into(), vec![])
        .with_role(AgentRole::Assistant)
        .with_agent(agent)
        .with_durable_context(store.clone(), task, agent)
        .with_conversations();
    let (mut plan, _) = live.decide_step(None).await.unwrap();
    live.execute_step(plan.steps.remove(0), Some(&access)).await.unwrap();
    let full = live.history.last().unwrap().clone();
    assert!(full.observation.contains(&html), "{:.100}", full.observation);
    assert!(full.action_json().contains(&html));
    assert!(live.latest_chat().unwrap().1.contains(&html));
    let original = store.list_active_autonomous_items().await.unwrap();
    assert_eq!(original.len(), 1);
    assert_eq!(original[0].preview_html.as_deref(), Some(html.as_str()));

    let batch = live.freeze_input(None).await.unwrap();
    let output = &batch.output.as_ref().unwrap()["output"];
    let text = output.as_str().unwrap();
    assert!(text.len() < 1024, "live preview receipt: {} bytes", text.len());
    assert!(text.contains("published") && text.contains(&original[0].id.to_string()));
    assert!(text.contains("quick_replies") && text.contains("preview_html_bytes"));
    assert!(live.state.inflight.as_ref().unwrap().output.as_ref().unwrap()["output"]
        .as_str().unwrap().contains(&html));

    let mut changed = full.clone();
    let mut result: serde_json::Value = serde_json::from_str(&full.observation).unwrap();
    result["item"]["preview_html"] = "<div>redacted</div>".into();
    changed.observation = result.to_string();
    let status = live.observation_message(0, &changed, changed.receipt_action());
    assert!(status.content.contains("<div>redacted</div>"));
    result["item"]["preview_html"] = html.clone().into();
    result["verified"] = false.into();
    changed.observation = result.to_string();
    assert!(live.observation_message(0, &changed, changed.receipt_action()).content.contains(&html));
}

#[tokio::test]
async fn long_check_receipt_reopens_the_exact_observation_without_rerunning_or_memory() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        crate::Store::open(dir.path().join("checks.db"))
            .await
            .unwrap(),
    );
    let task = store
        .queue_task("verify".into(), dir.path().to_str().unwrap(), false)
        .await
        .unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let make = || {
        Executor::new(
            Scripted::new(vec![]),
            "fixture".into(),
            dir.path().into(),
            "verify".into(),
            vec![],
        )
        .with_agent(agent)
        .with_durable_context(store.clone(), task, agent)
        .with_conversations()
    };
    let mut ex = make();
    ex.state.initialized = true;
    let passes = (0..360)
        .map(|n| format!("test suite::check_{n} ... ok\n"))
        .collect::<String>();
    std::fs::write(
        dir.path().join("log"),
        format!("{passes}test suite::broken ... FAILED\n错误\n"),
    )
    .unwrap();
    let command = if cfg!(windows) {
        "echo check>>marker & type log & exit /b 1"
    } else {
        "echo check>>marker; cat log; exit 1"
    };
    ex.execute_step(
        ExecutorStep::Run {
            command: command.into(),
            intent: "verify".into(),
            required: true,
        },
        None,
    )
    .await
    .unwrap();
    let (kind, original) = ex.latest_chat().unwrap();
    assert!(original.contains("suite::check_90"));
    let message = store
        .role_draft(task, agent, vec![], kind, original.clone(), None)
        .await;
    ex.set_latest_activity_id(message.id);
    // A UUID alone is insufficient until the transaction commits.
    let full = ex.pending_messages().pop().unwrap().content;
    assert!(full.contains("suite::check_90"));
    ex.checkpoint(
        None::<&()>,
        Some(crate::chat::ExecutionMessage {
            message,
            acquisition: None,
        }),
    )
    .await
    .unwrap();
    let live = ex.pending_messages().pop().unwrap().content;
    assert!(live.contains("suite::broken ... FAILED"));
    assert!(live.contains("exit=1"));
    assert!(!live.contains("suite::check_90"));
    assert!(live.len() < full.len() / 5);
    let args = live
        .split_once("use conversation_read ")
        .unwrap()
        .1
        .split_once(" without rerunning")
        .unwrap()
        .0;
    let mut action: serde_json::Value = serde_json::from_str(args).unwrap();
    action["action"] = json!("read");
    let access = ConversationAccess {
        store: &store,
        current: task,
        agent,
        dispatch: None,
    };
    let reopened = access
        .execute(&serde_json::from_value(action).unwrap())
        .await
        .unwrap();
    assert_eq!(reopened["messages"][0]["content"], original);
    assert_eq!(reopened["messages"].as_array().unwrap().len(), 1);
    let mut restored = make();
    assert!(restored.restore_context().await.unwrap());
    assert_eq!(restored.pending_messages().pop().unwrap().content, full);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("marker"))
            .unwrap()
            .lines()
            .count(),
        1
    );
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

#[test]
fn raw_plans_cannot_mix_probes_with_effects_or_different_workspaces() {
    let executor = |role| Executor::new(
        Scripted::new(vec![]), "fixture".into(), ".".into(), "check".into(), vec![]
    ).with_role(role).with_conversations();
    let root = executor(AgentRole::Assistant).with_autonomous_patrol();
    let ordinary_root = executor(AgentRole::Assistant);
    let probe = json!({"step":"conversation","action":"autonomous_probe_workspace","intent":"compare",
        "workspace":"/project","mode":"list","max_bytes":4096});
    let grouped = |last: serde_json::Value| json!({"steps":[probe,last]}).to_string();
    assert!(root.decode(&grouped(probe.clone()), false).is_ok());
    assert!(ordinary_root.decode(&grouped(probe.clone()), false).is_err());
    assert!(executor(AgentRole::Executor).decode(&grouped(probe.clone()), false).is_err());
    for (field, value) in [
        ("workspace", json!("/other")), ("mode", json!("overview")), ("max_bytes", json!(4097)),
    ] {
        let mut invalid = probe.clone();
        invalid[field] = value;
        assert!(root.decode(&grouped(invalid), false).is_err(), "{field}");
    }
    let effect = json!({"step":"run","command":"echo hello","intent":"check"});
    assert!(root.decode(&grouped(effect), false).is_err());
    assert!(root.decode(&json!({"steps": vec![probe; 5]}).to_string(), false).is_err());
}

#[tokio::test]
async fn live_probe_group_fits_one_page_and_keeps_complete_recovery_observations() {
    use crate::autonomous::AutonomousWorkspaceStatus;
    use crate::llm::agent_evidence::fixture::{finish, Script};
    use polaris_plugin_sdk::agent::AgentEvent;
    let work = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("probe.db")).await.unwrap());
    let folder = work.path().canonicalize().unwrap();
    let workspace = folder.to_str().unwrap();
    let note = "Use only confirmed settings. ".repeat(9);
    store.set_autonomous_workspace_policy(workspace, AutonomousWorkspaceStatus::Active, &note, "user").await.unwrap();
    let hub = store.ensure_autonomous_hub_dir().await.unwrap();
    let task = store.create_submitted_autonomous_task_with_options(
        polaris_core::TaskId::new(),
        "digest-live-probe",
        "[AUTONOMOUS_CYCLE]\ncompare".into(),
        &hub.to_string_lossy(),
        false,
        false,
        polaris_core::TaskStatus::Running,
        crate::store::InitialImages::Pasted(&[]),
        None,
        crate::autonomous::AutonomousTaskOptions::global_patrol(None),
    ).await.unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let access = ConversationAccess { store: &store, current: task, agent, dispatch: None };
    let files = ["one", "two", "three", "four"];
    for file in files {
        std::fs::write(folder.join(file), format!("{file}{}", "甲".repeat(1200))).unwrap();
    }
    let model = Script::new(vec![vec![
        AgentEvent::Tool(crate::llm::FunctionCall {
            name: "autonomous_probe_workspace".into(), call_id: "compare".into(),
            arguments: json!({"workspace": workspace, "mode":"read", "path":"one",
                "intent":"Compare four separate settings",
                "also":[{"mode":"read","path":"two"},{"mode":"read","path":"three"},{"mode":"read","path":"four"}]
            }).to_string(),
        }), AgentEvent::Text("done".into()), finish(),
    ]]);
    let mut live = Executor::new(model, "agent".into(), folder, "check".into(), vec![])
        .with_role(AgentRole::Assistant).with_agent(agent)
        .with_durable_context(store.clone(), task, agent).with_conversations()
        .with_autonomous_patrol();
    let (plan, _) = live.decide_step(None).await.unwrap();
    let mut ids = Vec::new();
    for step in plan.steps {
        live.execute_step(step, Some(&access)).await.unwrap();
        let id = uuid::Uuid::new_v4();
        live.set_latest_activity_id(id);
        ids.push(id);
    }
    let batch = live.freeze_input(None).await.unwrap();
    let content = batch.output.as_ref().unwrap()["output"].as_str().unwrap();
    let full = live.state.inflight.as_ref().unwrap().output.as_ref().unwrap()["output"].as_str().unwrap();
    eprintln!("four probes in one callback: {} -> {} bytes", full.len(), content.len());
    assert!(content.len() <= 10_240 && full.len() > 10_240);
    assert_eq!(full.matches(note.trim()).count(), 4);
    assert_eq!(content.matches(note.trim()).count(), 1);
    let body: serde_json::Value = serde_json::from_str(content).unwrap();
    for key in ["workspace", "workspace_policy", "has_active_foreground_task", "long_term_tasks"] {
        let mut changed = live.history.clone();
        let mut other: serde_json::Value = serde_json::from_str(&changed[1].observation).unwrap();
        other[key] = json!("changed");
        changed[1].observation = other.to_string();
        assert!(probe_receipt::grouped(&changed, 0).is_none());
    }
    let mut failed = live.history.clone();
    failed[2].observation = json!({"error":"missing"}).to_string();
    assert!(probe_receipt::grouped(&failed, 0).is_none());
    for (index, file) in files.iter().enumerate() {
        let item = &body["lookups"][index];
        assert_eq!(item["activity_id"], json!(ids[index]));
        assert_eq!(item["step"], index+1);
        assert_eq!(item["path"], *file);
        assert_eq!(item["mode"], "read");
        let original: serde_json::Value = serde_json::from_str(&live.history[index].observation).unwrap();
        assert!(!original["eof"].as_bool().unwrap());
        for (key, value) in original.as_object().unwrap() {
            assert_eq!(item.get(key).or_else(|| body.get(key)), Some(value), "{key}");
        }
    }
}

#[tokio::test]
async fn lookup_headers_distinguish_each_file_search_and_page_for_review() {
    use crate::autonomous::WorkspaceProbeMode::*;
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let folder = work.path().to_string_lossy().into_owned();
    std::fs::write(work.path().join("样例.txt"), "text\nsecond line\n").unwrap();
    let store = crate::Store::open(db.path().join("review.db")).await.unwrap();
    store
        .set_autonomous_workspace_policy(
            &folder,
            crate::autonomous::AutonomousWorkspaceStatus::Active,
            "",
            "user",
        )
        .await
        .unwrap();
    let hub = store.ensure_autonomous_hub_dir().await.unwrap();
    let task = store
        .create_submitted_autonomous_task_with_options(
            polaris_core::TaskId::new(),
            "digest-probe-label",
            "[AUTONOMOUS_CYCLE]\ncheck".into(),
            &hub.to_string_lossy(),
            false,
            false,
            polaris_core::TaskStatus::Running,
            crate::store::InitialImages::Pasted(&[]),
            None,
            crate::autonomous::AutonomousTaskOptions::global_patrol(None),
        )
        .await
        .unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let access = ConversationAccess { store: &store, current: task, agent, dispatch: None };
    let mut executor = Executor::new(
        Scripted::new(vec![]), "fixture".into(), work.path().into(), "review".into(), vec![]
    ).with_role(AgentRole::Assistant).with_conversations().with_autonomous_patrol();
    let long = format!("first\n{}\nlast", "中文".repeat(120));
    let clipped = inspect_label(".", Some(&long), 4);
    assert_eq!(clipped.lines().count(), 1);
    assert!(clipped.contains("offset=4") && clipped.contains('…') && !clipped.contains("last"));
    let mut labels = std::collections::HashSet::new();
    for (mode, path, pattern, offset, detail) in [
        (List, ".", None, 0, "目录"),
        (Read, "样例.txt", None, 0, "样例.txt"),
        (Read, "样例.txt", None, 5, "@5"),
        (Search, ".", Some("line"), 0, "line"),
        (Search, ".", Some("text"), 1, "offset=1"),
    ] {
        let action = ConversationAction::AutonomousProbeWorkspace {
            workspace: folder.clone(), mode, path: Some(path.into()),
            pattern: pattern.map(str::to_owned), offset, max_bytes: Some(1024)
        };
        executor.execute_step(ExecutorStep::Conversation {
            action, intent: "compare".into(),
        }, Some(&access)).await.unwrap();
        let (_, text) = executor.latest_chat().unwrap();
        let (label, original) = text.split_once('\n').unwrap();
        let visible = executor.latest_chat_tool().unwrap();
        assert_eq!(visible.target.as_deref(), Some(label));
        assert!(label.contains(&folder) && label.contains(detail), "{label}");
        assert!(labels.insert(label.to_string()));
        assert_eq!(serde_json::from_str::<serde_json::Value>(original).unwrap()["mode"], json!(mode));
    }
    for step in [
        ExecutorStep::Inspect { path:".".into(), pattern:Some("line".into()), offset:0, max_bytes:None, intent:"find".into() },
        ExecutorStep::Read { file:"样例.txt".into(), offset:5, max_bytes:None, intent:"read".into() },
    ] {
        let needle = if matches!(step, ExecutorStep::Read { .. }) { "@5" } else { "line" };
        executor.execute_step(step, None).await.unwrap();
        let (_, text) = executor.latest_chat().unwrap();
        assert!(text.lines().next().unwrap().contains(needle));
    }
}

#[tokio::test]
async fn patrol_todo_details_stay_in_the_calling_role_across_restart() {
    use crate::autonomous::{AutonomousTaskOptions, AutonomousWorkspaceStatus};
    use crate::conversations::ConversationView;
    use polaris_core::{ProjectTodo, TaskId, TaskStatus};

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("patrol.db")).await.unwrap());
    let hub = store.ensure_autonomous_hub_dir().await.unwrap();
    let project = dir.path().to_str().unwrap();
    let marker = "project_only_tail";
    let id = uuid::Uuid::new_v4();
    store.create_project_todo(ProjectTodo {
        id, workspace: project.into(), title: "Check".into(), closed: false, source: None,
        description: format!(r#"{{"patrol_read_only":true}} {} {marker}"#, "x".repeat(400)),
    }).await.unwrap();
    let task = store.create_submitted_autonomous_task_with_options(
        TaskId::new(), "patrol", "Review candidates".into(), hub.to_str().unwrap(),
        true, false, TaskStatus::Running, crate::store::InitialImages::Pasted(&[]), None,
        AutonomousTaskOptions {
            patrol_todos: &[id],
            ..AutonomousTaskOptions::global_patrol(None)
        },
    ).await.unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let access = ConversationAccess { store: &store, current: task, agent, dispatch: None };
    let make = || Executor::new(
        Scripted::new(vec![]), "fixture".into(), hub.clone(), "Review candidates".into(), vec![],
    ).with_role(AgentRole::Assistant).with_agent(agent)
        .with_durable_context(store.clone(), task, agent).with_conversations();
    let step = || ExecutorStep::Conversation {
        action: ConversationAction::GetTodo { id }, intent: "Review details".into(),
    };
    let mut patrol = make();
    patrol.execute_step(step(), Some(&access)).await.unwrap();
    assert!(patrol.pending_messages().last().unwrap().content.contains(marker));
    assert!(patrol.latest_evidence().is_none());
    assert!(patrol.tool_acquisition().is_none());
    let (kind, text) = patrol.latest_chat().unwrap();
    let mut message = store.role_draft(task, agent, vec![], kind, text, None).await;
    let tool = patrol.latest_chat_tool().unwrap();
    assert!(tool.error.is_none() && tool.output.is_none());
    store.attach_tool_step(&mut message, tool).await;
    patrol.set_latest_activity_id(message.id);
    patrol.checkpoint(None::<&()>, Some(crate::chat::ExecutionMessage {
        message, acquisition: None,
    })).await.unwrap();
    drop(patrol);

    let mut resumed = make();
    assert!(resumed.restore_context().await.unwrap());
    assert!(resumed.pending_messages().last().unwrap().content.contains(marker));
    assert!(!resumed.latest_chat().unwrap().1.contains(marker));
    let qa = store.recent_tool_output(task, agent, 0).await.unwrap();
    assert_eq!(qa.len(), 1);
    assert!(!qa[0].contains(marker));

    let other = store.queue_task("ordinary".into(), project, true).await.unwrap();
    let peer = ConversationAccess {
        store: &store, current: other, agent: store.agents(other).await.unwrap()[0].id, dispatch: None,
    };
    let transcript = peer.execute(&ConversationAction::Read {
        task_id: task, cursor: Default::default(), include_activity: true, view: ConversationView::Transcript,
    }).await.unwrap();
    assert!(transcript.to_string().contains(&id.to_string()));
    assert!(!transcript.to_string().contains(marker));
    let found = peer.execute(&ConversationAction::LocateMessages {
        task_id: task, query: marker.into(), offset: 0,
    }).await.unwrap();
    assert_eq!(found["matches"], json!([]));

    store.set_autonomous_workspace_policy(project, AutonomousWorkspaceStatus::Ignored, "", "user")
        .await.unwrap();
    resumed.execute_step(step(), Some(&access)).await.unwrap();
    let denied = resumed.latest_chat_tool().unwrap();
    assert!(denied.error.is_some());
    assert!(!resumed.latest_chat().unwrap().1.contains(marker));
    // The project itself can still read its own todo and retain its ordinary receipt.
    let mut local = Executor::new(
        Scripted::new(vec![]), "fixture".into(), dir.path().into(), "Review".into(), vec![],
    ).with_role(AgentRole::Assistant).with_agent(peer.agent).with_conversations();
    local.execute_step(step(), Some(&peer)).await.unwrap();
    assert!(local.latest_chat_tool().unwrap().output.unwrap().contains(marker));
    assert!(local.latest_chat().unwrap().1.contains(marker));
}
