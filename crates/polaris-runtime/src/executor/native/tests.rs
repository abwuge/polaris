use super::*;
use crate::{chat::ChatReply, executor::ExecutorStep};

fn call(name: &str, args: Value) -> FunctionCall {
    FunctionCall {
        call_id: "call_1".into(),
        name: name.into(),
        arguments: args.to_string(),
    }
}

#[test]
fn advertised_calls_match_executor_operations() {
    let all = tools(AgentRole::Assistant, true, true, true, true);
    let id = uuid::Uuid::new_v4();
    let samples = [
        ("inspect", json!({"path":"."})),
        ("read", json!({"file":"README"})),
        ("replace", json!({"file":"README","old":"a","new":"b"})),
        ("edit", json!({"file":"README","contents":"new"})),
        ("run", json!({"command":"cargo test"})),
        (
            "report",
            json!({"current_action":"testing","completed":[],"self_assessment":"OK"}),
        ),
        ("blocked", json!({"reason":"Need access"})),
        ("done", json!({"summary":"Complete"})),
        ("deliver", json!({"summary":"Here","files":["image.png"]})),
        (
            "generate_image",
            json!({"prompt":"sky","filename":"image.png","size":"auto"}),
        ),
        ("list_models", json!({})),
        (
            "delegate",
            json!({"tasks":[{
                "title":"Tests","instruction":"Add coverage","role":"technical","model":"chosen-model",
                "resume_agent":id,"activity_ids":[id],"dod":{"criteria":["new test"],"checks":["cargo test"]}
            }]}),
        ),
        ("recall", json!({"need":{"lookup":"search","query":"test"}})),
        ("conversation_search", json!({})),
        (
            "conversation_read",
            json!({"task_id":id,"cursor":{"seq":2,"offset":1,"through_seq":10},"view":"observation"}),
        ),
        (
            "conversation_locate_messages",
            json!({"task_id":id,"query":"topic"}),
        ),
        ("conversation_find_activity", json!({"query":"README"})),
        (
            "conversation_ancestor_sources",
            json!({"after":{"node":"agent","source":1}}),
        ),
        (
            "conversation_trace_publication",
            json!({"task_id":id,"report_id":id}),
        ),
        (
            "conversation_send",
            json!({"task_id":id,"recipient":id,"content":"Ready"}),
        ),
        (
            "conversation_record_todo",
            json!({"id":id,"title":"Later","description":"Details"}),
        ),
        ("conversation_get_todo", json!({"id":id})),
        (
            "conversation_update_todo",
            json!({"id":id,"title":"Later","description":"Details","closed":true}),
        ),
        (
            "conversation_start_task",
            json!({"request_id":id,"goal":"Tests","workspace":"/tmp"}),
        ),
        ("conversation_owned_tasks", json!({})),
        ("conversation_await_task", json!({"task_id":id})),
        ("conversation_stop_task", json!({"task_id":id})),
        (
            "autonomous_publish_item",
            json!({
                "kind":"preview",
                "title":"Draft refactor",
                "summary":"Interactive preview ready",
                "opportunity_key":"open_todo:demo",
                "quick_replies":["Accept","Dismiss"],
                "preview_html":"<div>Preview</div>"
            }),
        ),
        (
            "autonomous_update_settings",
            json!({
                "enabled":true,
                "host_telemetry_enabled":false,
                "launchpad_style":"orbit",
                "daily_token_budget":50000
            }),
        ),
        (
            "autonomous_probe_workspace",
            json!({
                "workspace":"/tmp",
                "mode":"overview"
            }),
        ),
        (
            "autonomous_set_workspace_policy",
            json!({
                "workspace":"/tmp/fixture",
                "status":"ignored",
                "note":"Temporary fixture directory"
            }),
        ),
        (
            "autonomous_set_long_term_task",
            json!({
                "enabled":true,
                "focus":"Monitor cache hit rate after rollout",
                "task_id":null
            }),
        ),
        (
            "handoff",
            json!({"reply":"Assigned","handoffs":[{"recipients":[id],"content":"Test"}]}),
        ),
    ];

    assert_eq!(all.len(), samples.len());
    for (name, mut args) in samples {
        if !matches!(name, "report" | "done" | "blocked" | "deliver" | "handoff") {
            args["intent"] = "verify".into();
        }
        let value = decision(&call(name, args), &all).unwrap();
        if name == "handoff" {
            assert!(value.get("step").is_none());
            serde_json::from_value::<ChatReply>(value).unwrap();
            continue;
        }
        if let Some(action) = name.strip_prefix("conversation_") {
            assert_eq!(value["action"], action);
            assert_eq!(value["step"], "conversation");
        } else if name.starts_with("autonomous_") {
            assert_eq!(value["action"], name);
            assert_eq!(value["step"], "conversation");
        } else {
            assert_eq!(value["step"], name);
        }
        serde_json::from_value::<ExecutorStep>(value).unwrap();
    }
    // Clearing daily_token_budget with explicit null must also validate.
    let clear = decision(
        &call(
            "autonomous_update_settings",
            json!({"daily_token_budget": null, "intent": "clear budget"}),
        ),
        &all,
    )
    .unwrap();
    serde_json::from_value::<ExecutorStep>(clear).unwrap();
}

#[test]
fn native_tools_are_scoped_to_available_capabilities() {
    let limited = tools(AgentRole::Executor, false, false, false, false);
    let names: Vec<_> = limited
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["read", "inspect", "edit", "replace", "run", "report", "done", "blocked"]
    );
    for t in limited {
        let fields = &t["parameters"]["properties"];
        for property in ["memory_reflection", "project_rules", "task_title"] {
            assert!(fields.get(property).is_none());
        }
    }

    let child = tools(AgentRole::Executor, true, false, true, false);
    assert!(child.iter().any(|t| t["name"] == "conversation_read"));
    assert!(child.iter().any(|t| t["name"] == "recall"));
    assert!(!child.iter().any(|t| t["name"] == "conversation_start_task"));
    let active = tools(AgentRole::Assistant, true, true, true, false);
    let handoff = call("handoff", json!({"reply":"ready","handoffs":[]}));
    assert!(decision(&handoff, &active).is_err());

    let technical = tools(AgentRole::TechDirector, true, true, true, true);
    for name in [
        "delegate",
        "list_models",
        "conversation_start_task",
        "handoff",
    ] {
        assert!(technical.iter().any(|tool| tool["name"] == name));
    }
    for tool in &technical {
        assert_ne!(tool["name"], "deliver");
        assert_ne!(tool["name"], "generate_image");
        assert_ne!(tool["name"], "autonomous_publish_item");
        assert_ne!(tool["name"], "autonomous_update_settings");
        assert_ne!(tool["name"], "autonomous_probe_workspace");
        assert_ne!(tool["name"], "autonomous_set_workspace_policy");
        assert_ne!(tool["name"], "autonomous_set_long_term_task");
        let fields = &tool["parameters"]["properties"];
        assert!(fields.get("task_title").is_none());
        assert!(fields.get("project_rules").is_none());
    }
    assert!(decision(&handoff, &technical).is_ok());
    let delivery = call("deliver", json!({"summary":"Ready","files":["out.txt"]}));
    assert!(decision(&delivery, &technical).is_err());
    assert!(decision(&delivery, &active).is_ok());
}

#[test]
fn metadata_accompanies_the_operation_without_changing_its_arguments() {
    let available = tools(AgentRole::Assistant, true, true, true, false);
    let mut expected = json!({
        "need":{"lookup":"read","memory_id":"hit","version":2},
        "intent":"verify","phase":"Read","review_criteria":["Verified"],"review_reasoning_effort":"vendor-deep",
        "task_title":"Review",
        "project_rules":[{"message_id":"msg","quote":"Always","rule":"Always"}],
        "memory_reflection":{"checkpoint":"token","changes":[]}
    });
    let value = decision(&call("recall", expected.clone()), &available).unwrap();
    expected["step"] = "recall".into();
    assert_eq!(value, expected);
    serde_json::from_value::<ExecutorStep>(value).unwrap();
}

#[test]
fn reject_spoofed_or_invalid_calls_before_dispatch() {
    let available = tools(AgentRole::Assistant, true, true, true, true);
    for (name, args) in [
        ("unknown", json!({})),
        ("read", json!({"file":"a","intent":"read","step":"run"})),
        (
            "conversation_search",
            json!({"intent":"find","action":"stop_task"}),
        ),
        ("done", json!({"summary":"done","steps":[]})),
        ("done", json!({"summary":"done","files":["note"]})),
        ("run", json!({"command":"false"})),
        (
            "run",
            json!({"command":"false","intent":"test","required":"false"}),
        ),
        (
            "recall",
            json!({"intent":"read","need":{"lookup":"read","query":"q"}}),
        ),
        (
            "handoff",
            json!({"reply":"hello","handoffs":[{"content":"check","recipients":[],"action":"stop"}]}),
        ),
        ("conversation_owned_tasks", json!([])),
    ] {
        assert!(decision(&call(name, args), &available).is_err(), "{name}");
    }
    let mut malformed = call("done", json!({"summary":"done"}));
    malformed.call_id.clear();
    assert!(decision(&malformed, &available).is_err());
    malformed.call_id = "call_2".into();
    malformed.arguments.push('}');
    assert!(decision(&malformed, &available).is_err());
}
