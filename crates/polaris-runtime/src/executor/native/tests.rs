use super::*;
use crate::executor::ExecutorStep;

fn call(name: &str, args: Value) -> FunctionCall {
    FunctionCall {
        call_id: "call_1".into(),
        name: name.into(),
        arguments: args.to_string(),
    }
}

fn builtin_tools(
    role: AgentRole,
    conversations: bool,
    images: bool,
    memory: bool,
) -> Vec<Value> {
    tools(role, conversations, images, memory, true, &[])
}

fn builtin_decision(call: &FunctionCall, tools: &[Value]) -> Result<Value, String> {
    decision(call, tools, &[])
}

#[test]
fn advertised_calls_match_executor_operations() {
    let all = builtin_tools(AgentRole::Assistant, true, true, true);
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
                "collaboration_mode":"auto",
                "launchpad_style":"orbit",
                "daily_token_budget":50000
            }),
        ),
        (
            "autonomous_resolve_item",
            json!({
                "item_id":id,
                "reason":"Proposal already landed on mainline",
                "evidence":"Verified implementation in crates/polaris-runtime",
                "commit_sha":"abcdef1",
                "superseded_by_task_id":id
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
        ("agent_send", json!({"recipient":id,"content":"Pivot to module B"})),
        ("agent_cancel", json!({"agent_id":id,"reason":"No longer needed"})),
        ("agent_status", json!({"agent_id":null})),
        ("agent_merge", json!({"agent_id":id,"action":"merge"})),
        ("idle", json!({"reason":"Waiting for children"})),
        (
            "send_update",
            json!({"message":"初步猜测问题在配置加载，正在核实。"}),
        ),
        (
            "critique",
            json!({
                "problem":"Whether to add a special-case rule",
                "proposed_change":"Remove the special-case rule instead",
                "alternatives":["Keep legacy read-only compatibility"],
                "constraints":["Never block user messages"]
            }),
        ),
    ];

    assert_eq!(all.len(), samples.len());
    for (name, mut args) in samples {
        if !matches!(name, "report" | "send_update" | "done" | "blocked" | "deliver" | "idle") {
            args["intent"] = "verify".into();
        }
        let value = builtin_decision(&call(name, args), &all).unwrap();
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
    let clear = builtin_decision(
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
fn grouped_reads_are_bounded_and_cannot_introduce_another_action_or_role() {
    let tools = builtin_tools(AgentRole::Assistant, false, false, false);
    let mut request = json!({
        "file":"a", "offset":3, "max_bytes":10, "intent":"compare sections", "task_title":"Compare",
        "phase":"Read",
        "also":[{"file":"b","max_bytes":19000},{"file":"c","offset":40},{"file":"d"}]
    });
    let args = builtin_decision(&call("read", request.clone()), &tools).unwrap();
    let reads = args["steps"].as_array().unwrap();
    assert_eq!(reads.len(), 4);
    assert_eq!(reads[0]["max_bytes"], 10);
    assert_eq!(reads[0]["offset"], 3);
    assert_eq!(reads[1]["max_bytes"], 2048);
    assert_eq!(reads[2]["offset"], 40);
    assert_eq!(reads[3]["max_bytes"], 2048);
    for read in reads {
        assert_eq!(read["step"], "read");
        assert_eq!(read["intent"], "compare sections");
        assert!(read.get("task_title").is_none());
    }
    assert_eq!(args["task_title"], "Compare");
    assert_eq!(args["phase"], "Read");
    assert!(args.get("step").is_none());
    assert!(args.get("file").is_none());
    request["also"].as_array_mut().unwrap().push(json!({"file":"e"}));
    assert!(builtin_decision(&call("read", request.clone()), &tools).is_err());
    for extra in [
        json!({"file":"a","step":"run","command":"test"}),
        json!({"file":"a","task_title":"spoof"}),
        json!({"file":"a","offset":-1}),
        json!({"file":""}),
    ] {
        request["also"] = json!([extra]);
        assert!(builtin_decision(&call("read", request.clone()), &tools).is_err());
    }
    let shared = discovery_tools();
    assert_eq!(shared.len(), 2);
    let read = call("read", json!({"file":"a","intent":"compare","also":[{"file":"b"}]}));
    assert!(builtin_decision(&read, &shared).is_err());
}

#[test]
fn grouped_inspections_and_probes_keep_scope_and_cannot_embed_another_action() {
    let all = builtin_tools(AgentRole::Assistant, true, false, false);
    let inspect = call("inspect", json!({
        "path":".","pattern":"first","intent":"compare","phase":"Search",
        "also":[{"path":"src","pattern":"next","offset":12,"max_bytes":7}]
    }));
    let plan = builtin_decision(&inspect, &all).unwrap();
    assert_eq!(plan["phase"], "Search");
    assert_eq!(plan["steps"][0]["step"], "inspect");
    assert_eq!(plan["steps"][0]["pattern"], "first");
    assert_eq!(plan["steps"][0]["max_bytes"], 4096);
    assert_eq!(plan["steps"][1]["offset"], 12);
    assert_eq!(plan["steps"][1]["max_bytes"], 7);
    assert!(builtin_decision(&inspect, &discovery_tools()).is_err());
    let probe = "autonomous_probe_workspace";
    let mut args = json!({
        "workspace":"/project","mode":"list","path":".","intent":"compare",
        "also":[{"mode":"search","pattern":"next"},{"mode":"read","path":"src/lib.rs"}]
    });
    let plan = builtin_decision(&call(probe, args.clone()), &all).unwrap();
    assert!(!plan.as_object().unwrap().contains_key("workspace"));
    assert_eq!(plan["steps"][0]["mode"], "list");
    assert!(plan["steps"][1].get("path").is_none());
    assert_eq!(plan["steps"][2]["path"], "src/lib.rs");
    for step in plan["steps"].as_array().unwrap() {
        assert_eq!(step["intent"], "compare");
        assert_eq!(step["max_bytes"], 8192 / 3);
        assert_eq!(step["step"], "conversation");
        assert_eq!(step["action"], probe);
        assert_eq!(step["workspace"], "/project");
        serde_json::from_value::<ExecutorStep>(step.clone()).unwrap();
    }
    let worker = builtin_tools(AgentRole::Executor, true, false, false);
    assert!(builtin_decision(&call(probe, args.clone()), &worker).is_err());
    for extra in [
        json!({"mode":"list","workspace":"/other"}),
        json!({"mode":"list","action":"autonomous_publish_item"}),
        json!({"mode":"overview"}), json!({}),
        json!({"mode":"read","path":"   "}), json!({"mode":"search","pattern":" "}),
        json!({"mode":"list","also":[{"mode":"list"}]}),
    ] {
        args["also"] = json!([extra]);
        assert!(builtin_decision(&call(probe, args.clone()), &all).is_err());
    }
    args["also"] = json!([{"mode":"list"}]);
    args["mode"] = "overview".into();
    assert!(builtin_decision(&call(probe, args), &all).is_err());
}

#[test]
fn native_tools_are_scoped_to_available_capabilities() {
    let limited = builtin_tools(AgentRole::Executor, false, false, false);
    let names: Vec<_> = limited
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["read", "inspect", "edit", "replace", "run", "critique", "report", "done", "blocked", "agent_send"]
    );
    for t in limited {
        let fields = &t["parameters"]["properties"];
        for property in ["memory_reflection", "project_rules", "task_title"] {
            assert!(fields.get(property).is_none());
        }
    }

    let child = builtin_tools(AgentRole::Executor, true, false, true);
    assert!(child.iter().any(|t| t["name"] == "conversation_read"));
    assert!(child.iter().any(|t| t["name"] == "recall"));
    assert!(!child.iter().any(|t| t["name"] == "conversation_start_task"));
    let active = builtin_tools(AgentRole::Assistant, true, true, true);
    let handoff = call("handoff", json!({"reply":"ready","handoffs":[]}));
    assert!(builtin_decision(&handoff, &active).is_err());
    let await_task = call("conversation_await_task", json!({"task_id": uuid::Uuid::new_v4(), "intent": "wait"}));
    assert!(builtin_decision(&await_task, &active).is_err());

    let technical = builtin_tools(AgentRole::TechDirector, true, true, true);
    for name in [
        "delegate",
        "agent_send",
        "agent_cancel",
        "agent_status",
        "agent_merge",
        "idle",
        "list_models",
        "conversation_start_task",
    ] {
        assert!(technical.iter().any(|tool| tool["name"] == name));
    }
    for tool in &technical {
        assert_ne!(tool["name"], "deliver");
        assert_ne!(tool["name"], "generate_image");
        assert_ne!(tool["name"], "autonomous_publish_item");
        assert_ne!(tool["name"], "autonomous_update_settings");
        assert_ne!(tool["name"], "autonomous_resolve_item");
        assert_ne!(tool["name"], "autonomous_probe_workspace");
        assert_ne!(tool["name"], "autonomous_set_workspace_policy");
        assert_ne!(tool["name"], "autonomous_set_long_term_task");
        let fields = &tool["parameters"]["properties"];
        assert!(fields.get("task_title").is_none());
        assert!(fields.get("project_rules").is_none());
    }
    assert!(builtin_decision(&handoff, &technical).is_err());
    let delivery = call("deliver", json!({"summary":"Ready","files":["out.txt"]}));
    assert!(builtin_decision(&delivery, &technical).is_err());
    assert!(builtin_decision(&delivery, &active).is_ok());
}

#[test]
fn metadata_accompanies_the_operation_without_changing_its_arguments() {
    let available = builtin_tools(AgentRole::Assistant, true, true, true);
    let mut expected = json!({
        "need":{"lookup":"read","memory_id":"hit","version":2},
        "intent":"verify","phase":"Read",
        "task_title":"Review",
        "project_rules":[{"message_id":"msg","quote":"Always","rule":"Always"}],
        "memory_reflection":{"checkpoint":"token","changes":[]}
    });
    let value = builtin_decision(&call("recall", expected.clone()), &available).unwrap();
    expected["step"] = "recall".into();
    assert_eq!(value, expected);
    serde_json::from_value::<ExecutorStep>(value).unwrap();
}

#[test]
fn reject_spoofed_or_invalid_calls_before_dispatch() {
    let available = builtin_tools(AgentRole::Assistant, true, true, true);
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
        assert!(builtin_decision(&call(name, args), &available).is_err(), "{name}");
    }
    let mut malformed = call("done", json!({"summary":"done"}));
    malformed.call_id.clear();
    assert!(builtin_decision(&malformed, &available).is_err());
    malformed.call_id = "call_2".into();
    malformed.arguments.push('}');
    assert!(builtin_decision(&malformed, &available).is_err());
}

#[test]
fn plugin_tools_strip_confirmed_and_map_to_executor_step() {
    let plugin_tools = vec![crate::tools::RegisteredTool {
        plugin_id: "computer-use".into(),
        namespace: "computer_use".into(),
        raw_name: "scroll".into(),
        exposed_name: "computer_use_scroll".into(),
        spec: crate::tools::ToolSpec {
            name: "scroll".into(),
            description: "Scroll at coordinates".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "x": {"type": "number"},
                    "delta_y": {"type": "integer"},
                    "confirmed": {"type": "boolean"}
                },
                "required": ["x", "delta_y", "confirmed"]
            }),
            risk: crate::tools::ToolRiskLevel::Standard,
            supports_multimodal: false,
            allowed_roles: vec![],
        },
    }];

    let defs = tools(AgentRole::Assistant, false, false, false, false, &plugin_tools);
    let def = defs
        .iter()
        .find(|t| t["name"] == "computer_use_scroll")
        .expect("plugin tool definition exposed");
    let props = def["parameters"]["properties"].as_object().unwrap();
    assert!(props.contains_key("x"));
    assert!(props.contains_key("delta_y"));
    assert!(props.contains_key("intent"));
    assert!(props.contains_key("phase"));
    assert!(props.contains_key("task_title"));
    assert!(!props.contains_key("confirmed"), "confirmed must never be exposed to model");

    // Model attempting to supply `confirmed: true` must be rejected by schema.
    assert!(decision(
        &call(
            "computer_use_scroll",
            json!({"x": 120.5, "delta_y": -300, "confirmed": true, "intent": "scroll down"})
        ),
        &defs,
        &plugin_tools
    )
    .is_err());

    // Valid call maps cleanly to ExecutorStep::PluginTool with envelope stripped from arguments.
    let mapped = decision(
        &call(
            "computer_use_scroll",
            json!({"x": 120.5, "delta_y": -300, "intent": "scroll down", "phase": "Operate", "task_title": "Scroll page"})
        ),
        &defs,
        &plugin_tools,
    )
    .unwrap();
    assert_eq!(mapped["phase"], "Operate");
    assert_eq!(mapped["task_title"], "Scroll page");
    let step: ExecutorStep = serde_json::from_value(mapped).unwrap();
    match step {
        ExecutorStep::PluginTool {
            plugin,
            tool,
            exposed_name,
            arguments,
            intent,
        } => {
            assert_eq!(plugin, "computer-use");
            assert_eq!(tool, "scroll");
            assert_eq!(exposed_name, "computer_use_scroll");
            assert_eq!(arguments, json!({"x": 120.5, "delta_y": -300}));
            assert_eq!(intent, "scroll down");
        }
        other => panic!("expected PluginTool, got {other:?}"),
    }
}

#[test]
fn ordinary_root_assistant_hides_patrol_tools_and_cross_task_long_term_target() {
    let ordinary = tools(AgentRole::Assistant, true, false, false, false, &[]);
    assert!(ordinary.iter().all(|t| t["name"] != "autonomous_probe_workspace"));
    assert!(ordinary.iter().all(|t| t["name"] != "autonomous_set_workspace_policy"));
    let lt = ordinary
        .iter()
        .find(|t| t["name"] == "autonomous_set_long_term_task")
        .expect("ordinary root assistant still gets self long-term task tool");
    let lt_props = lt["parameters"]["properties"].as_object().unwrap();
    assert!(lt_props.contains_key("enabled"));
    assert!(lt_props.contains_key("focus"));
    assert!(!lt_props.contains_key("task_id"));

    assert!(builtin_decision(
        &call(
            "autonomous_probe_workspace",
            json!({"workspace": "/tmp", "mode": "overview", "intent": "probe"})
        ),
        &ordinary
    )
    .is_err());
    assert!(builtin_decision(
        &call(
            "autonomous_set_workspace_policy",
            json!({"workspace": "/tmp", "status": "ignored", "note": "x", "intent": "policy"})
        ),
        &ordinary
    )
    .is_err());
    assert!(builtin_decision(
        &call(
            "autonomous_set_long_term_task",
            json!({"enabled": true, "focus": "monitor", "intent": "track self"})
        ),
        &ordinary
    )
    .is_ok());
    assert!(builtin_decision(
        &call(
            "autonomous_set_long_term_task",
            json!({"enabled": true, "task_id": uuid::Uuid::new_v4(), "intent": "cross task"})
        ),
        &ordinary
    )
    .is_err());

    let patrol = tools(AgentRole::Assistant, true, false, false, true, &[]);
    assert!(patrol.iter().any(|t| t["name"] == "autonomous_probe_workspace"));
    assert!(patrol.iter().any(|t| t["name"] == "autonomous_set_workspace_policy"));
    let patrol_lt = patrol
        .iter()
        .find(|t| t["name"] == "autonomous_set_long_term_task")
        .unwrap();
    assert!(patrol_lt["parameters"]["properties"]
        .as_object()
        .unwrap()
        .contains_key("task_id"));
}

#[test]
fn send_update_is_root_only_and_rejects_empty_message() {
    assert!(crate::tools::is_reserved_tool_name("send_update"));

    let root_tools = builtin_tools(AgentRole::Assistant, true, false, false);
    assert!(root_tools.iter().any(|t| t["name"] == "send_update"));
    for role in [AgentRole::Executor, AgentRole::TechDirector] {
        let non_root = builtin_tools(role, true, false, false);
        assert!(
            non_root.iter().all(|t| t["name"] != "send_update"),
            "non-root role {role:?} must not expose send_update"
        );
    }

    let decoded = builtin_decision(
        &call(
            "send_update",
            json!({"message": "初步估计是缓存未刷新（猜测，正在核实）。"}),
        ),
        &root_tools,
    )
    .unwrap();
    assert_eq!(decoded["step"], "send_update");
    assert!(matches!(
        serde_json::from_value::<ExecutorStep>(decoded).unwrap(),
        ExecutorStep::SendUpdate { message } if message.contains("初步估计")
    ));

    let dir = tempfile::tempdir().unwrap();
    let client: std::sync::Arc<dyn crate::llm::LlmClient> = std::sync::Arc::new(DummyClient);
    let root_ex = crate::Executor::new(
        client.clone(),
        crate::llm::ModelId::new("mock"),
        dir.path().to_path_buf(),
        "root".into(),
        vec![],
    )
    .with_role(AgentRole::Assistant);
    assert!(root_ex
        .validate_step(&ExecutorStep::SendUpdate {
            message: "初步猜测，正在核实".into(),
        })
        .is_ok());
    assert!(root_ex
        .validate_step(&ExecutorStep::SendUpdate {
            message: "   ".into(),
        })
        .is_err());

    let child_ex = crate::Executor::new(
        client,
        crate::llm::ModelId::new("mock"),
        dir.path().to_path_buf(),
        "worker".into(),
        vec![],
    )
    .with_role(AgentRole::Executor);
    assert!(child_ex
        .validate_step(&ExecutorStep::SendUpdate {
            message: "worker update".into(),
        })
        .is_err());
}

struct DummyClient;
#[async_trait::async_trait]
impl crate::llm::LlmClient for DummyClient {
    async fn complete(
        &self,
        _request: crate::llm::LlmRequest,
    ) -> std::result::Result<crate::llm::LlmResponse, crate::llm::LlmError> {
        unreachable!("not called in schema validation test")
    }
}
