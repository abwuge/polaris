//! The advertised functions are also the allowlist for this role's dispatch.
use crate::llm::FunctionCall;
use polaris_core::AgentRole;
use serde_json::{json, Value};

fn string() -> Value {
    json!({"type":"string"})
}
fn strings() -> Value {
    json!({"type":"array","items":string()})
}
fn integer() -> Value {
    json!({"type":"integer","minimum":0})
}
fn boolean() -> Value {
    json!({"type":"boolean"})
}
fn optional_string() -> Value {
    json!({"type":["string","null"]})
}
fn object(fields: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":fields,"required":required,"additionalProperties":false})
}

fn additional(fields: &Value, required: &[&str]) -> Value {
    json!({"type":"array", "maxItems":super::LOOKUP_COUNT - 1, "items":object(fields.clone(), required)})
}

const HOST_ENVELOPE_FIELDS: &[&str] = &[
    "intent",
    "phase",
    "task_title",
    "project_rules",
    "memory_reflection",
];

pub(super) fn tools(
    role: AgentRole,
    conversations: bool,
    images: bool,
    memory: bool,
    autonomous_patrol: bool,
    plugin_tools: &[crate::tools::RegisteredTool],
) -> Vec<Value> {
    catalog(
        Some(role),
        conversations,
        images,
        memory,
        autonomous_patrol,
        plugin_tools,
    )
}

pub(super) fn discovery_tools() -> Vec<Value> {
    // Shared discovery admits and bills one observation at a time.
    catalog(None, false, false, false, false, &[])
}

fn catalog(
    role: Option<AgentRole>,
    conversations: bool,
    images: bool,
    memory: bool,
    autonomous_patrol: bool,
    plugin_tools: &[crate::tools::RegisteredTool],
) -> Vec<Value> {
    let controller = role.is_some_and(super::can_delegate);
    let root = role == Some(AgentRole::Assistant);
    let mut definitions = Vec::new();
    let mut add = |name: &str, description: &str, mut fields: Value, required: &[&str]| {
        let mut required = required.to_vec();
        if !matches!(name, "report" | "send_update" | "done" | "deliver" | "blocked" | "idle") {
            // Their meaning is shared across tools in the stable role prompt.
            fields["intent"] = string();
            required.push("intent");
        }
        if !matches!(name, "blocked" | "idle") {
            fields["phase"] = string();
            if root {
                fields["task_title"] = string();
                fields["project_rules"] = json!({"type":"array","items":object(json!({
                    "message_id":string(),"quote":string(),"rule":string()
                }), &["message_id","quote","rule"])});
            }
            if memory {
                // The stable system instruction defines proposals. The checkpoint names eligible steps.
                fields["memory_reflection"] = object(
                    json!({
                        "checkpoint":string(),"changes":{"type":"array","items":{"type":"object"}}
                    }),
                    &["checkpoint", "changes"],
                );
            }
        }
        // Responses otherwise normalizes optional arguments to required ones.
        let strict = fields.as_object().unwrap().len() == required.len();
        definitions.push(
            json!({"type":"function","name":name,"description":description,
            "parameters":object(fields, &required),"strict":strict}),
        );
    };

    let mut ranges = json!({"file":string(),"offset":integer(),"max_bytes":integer()});
    let read_help = if role.is_some() {
        ranges["also"] = additional(&ranges, &["file"]);
        "Read from a UTF-8 byte offset. For independent small ranges pass up to 3 more in also (8 KiB split evenly). Each file has its own next_offset."
    } else {
        "Read a workspace file from its UTF-8 byte offset or next_offset."
    };
    add("read", read_help, ranges, &["file"]);
    let mut inspection = json!({"path":string(),"pattern":optional_string(),"offset":integer(),"max_bytes":integer()});
    if role.is_some() {
        inspection["also"] = additional(&inspection, &["path"]);
    }
    add(
        "inspect",
        "List immediate entries. With pattern, recursively search relative paths and UTF-8 text for a case-sensitive literal, honoring ignore files. Offset counts prior matches. Text hits: @byte path:line:text (byte = read.offset; repeated path omitted).",
        inspection,
        &["path"],
    );
    if role.is_none() {
        return definitions;
    }
    add(
        "edit",
        "Write a complete file. Supply the full new contents.",
        json!({"file":string(),"contents":string()}),
        &["file", "contents"],
    );
    add(
        "replace",
        "Replace one unique exact match within the assigned UTF-8 byte limit.",
        json!({"file":string(),"old":string(),"new":string()}),
        &["file", "old", "new"],
    );
    add("run", "Run a shell command in the workspace. Set required for an acceptance check that must pass.",
        json!({"command":string(),"required":boolean()}), &["command"]);
    add(
        "critique",
        "Optional clean-context first-principles critique advisor before non-trivial mechanism, architecture, or policy changes. Returns purely advisory JSON (no veto/block). Keep problem <= 1 KiB and proposed_change <= 4 KiB.",
        json!({
            "problem":string(),
            "proposed_change":string(),
            "alternatives":strings(),
            "constraints":strings()
        }),
        &["problem", "proposed_change"],
    );
    add(
        "report",
        "Report current progress without closing the task.",
        json!({"current_action":string(),"completed":strings(),"self_assessment":string()}),
        &["current_action", "completed", "self_assessment"],
    );
    add(
        "done",
        "Submit completed work for verification with the full answer and supporting evidence. When leaving uncommitted Git changes in an isolated worktree for Polaris to commit, commit_message is required (separate from task_title) and must follow recalled commit guidelines or repository style.",
        json!({"summary":string(),"commit_message":optional_string()}),
        &["summary"],
    );
    add(
        "blocked",
        "Last resort: pause ONLY when an external human action (credentials, login/2FA/CAPTCHA, or explicit risky-action approval) blocks all remaining work. Never pause for peer tasks, worktree integration, deferred restarts, or unsupported capabilities—finish with done instead. Keep reason concise (1-2 plain sentences: blocker and action needed; never put a full report or markdown summary here).",
        json!({"reason":string()}),
        &["reason"],
    );

    if root && images {
        add(
            "generate_image",
            "Create a PNG in the output directory. Use a simple unused filename ending in .png.",
            json!({"prompt":string(),"filename":string(),"size":{"type":"string","enum":["auto","1024x1024","1536x1024","1024x1536"]}}),
            &["prompt", "filename", "size"],
        );
    }
    if memory {
        let search = object(
            json!({"lookup":{"type":"string","enum":["search"]},"query":string(),"after":optional_string()}),
            &["lookup", "query"],
        );
        let read = object(
            json!({"lookup":{"type":"string","enum":["read"]},"memory_id":string(),"version":integer(),"offset":integer()}),
            &["lookup", "memory_id", "version"],
        );
        add("recall", "Search permitted memories by topic or read a page at the exact version returned by search.",
            json!({"need":{"anyOf":[search,read]}}), &["need"]);
    }
    add(
        "agent_send",
        "Send an asynchronous message to a direct child by agent_id UUID, or to your parent by passing recipient=\"parent\". Returns an immediate delivery receipt.",
        json!({"recipient":string(),"content":string()}),
        &["recipient", "content"],
    );
    if controller {
        add(
            "list_models",
            "List available models with objective capabilities, context limits, reasoning efforts, and cost metadata.",
            json!({}),
            &[],
        );
        let verification = object(
            json!({"criteria":strings(),"checks":strings()}),
            &["criteria", "checks"],
        );
        let assignment = object(
            json!({
                "title":string(),"instruction":string(),"role":{"type":"string","enum":["technical","executor"]},
                "dod":verification,"model":optional_string(),"reasoning_effort":optional_string(),"resume_agent":optional_string(),"activity_ids":strings()
            }),
            &["title", "instruction", "role", "dod"],
        );
        add(
            "delegate",
            "Spawn 1..N isolated child agents asynchronously and return their handles immediately so you can keep working in parallel. Set auto_merge (default true) to control automatic 3-way merge on completion.",
            json!({"tasks":{"type":"array","items":assignment},"integration_checks":strings(),
                "shared_context":optional_string(),"auto_merge":boolean()}),
            &["tasks"],
        );
        add(
            "agent_cancel",
            "Hard-cancel an active direct child agent (cascading to all its descendants) immediately.",
            json!({"agent_id":string(),"reason":optional_string()}),
            &["agent_id"],
        );
        add(
            "agent_status",
            "Query a non-blocking status snapshot of one or all direct child agents.",
            json!({"agent_id":optional_string()}),
            &[],
        );
        add(
            "agent_merge",
            "Merge or discard a completed direct child's isolated worktree (for auto_merge=false or conflicted merges).",
            json!({"agent_id":string(),"action":{"type":"string","enum":["merge","discard"]}}),
            &["agent_id", "action"],
        );
        add(
            "idle",
            "Declare no independent work for this turn and suspend in Idle state (zero tokens) until a user message or child event arrives.",
            json!({"reason":optional_string()}),
            &[],
        );
        if root {
            add(
                "send_update",
                "Send a brief non-terminal reply or progress update to the human user (such as an immediate initial estimate labeled as unverified, or an on-demand milestone update) and continue working. Never use this for final delivery or internal status dumps.",
                json!({"message":string()}),
                &["message"],
            );
            add(
                "deliver",
                "Deliver existing files from the workspace or turn output directory. When leaving uncommitted Git changes in an isolated worktree for Polaris to commit, commit_message is required (separate from task_title) and must follow recalled commit guidelines or repository style.",
                json!({"summary":string(),"files":strings(),"preserve_prior":boolean(),"commit_message":optional_string()}),
                &["summary", "files"],
            );
        }
    }
    if conversations {
        let cursor = object(
            json!({"seq":integer(),"offset":integer(),"max_bytes":integer(),"through_seq":integer()}),
            &["seq", "offset"],
        );
        add(
            "conversation_search",
            "Search other conversations by literal text. Omit query for a page of recent tasks. Continue with next_offset.",
            json!({"query":string(),"offset":integer()}),
            &[],
        );
        add(
            "conversation_read",
            "Read a transcript, publications or an observation. Reuse the returned cursor.",
            json!({"task_id":string(),"cursor":cursor,"include_activity":boolean(),
                "view":{"type":"string","enum":["transcript","publications","observation"]}}),
            &["task_id"],
        );
        add(
            "conversation_locate_messages",
            "Find matching messages and their exact read cursors.",
            json!({"task_id":string(),"query":string(),"offset":integer()}),
            &["task_id", "query"],
        );
        add(
            "conversation_find_activity",
            "Find public workspace tool receipts by literal text.",
            json!({"query":string(),"offset":integer()}),
            &["query"],
        );
        if memory {
            let after = object(
                json!({"node":string(),"source":integer()}),
                &["node", "source"],
            );
            add(
                "conversation_ancestor_sources",
                "List observations already obtained by your ancestors.",
                json!({"after":after}),
                &[],
            );
        }
        add(
            "conversation_trace_publication",
            "Inspect the investigation behind a public report.",
            json!({"task_id":string(),"report_id":string(),"cursor":cursor}),
            &["task_id", "report_id"],
        );
        add(
            "conversation_send",
            "Send a message to a task's assistant or to a specific member UUID.",
            json!({"task_id":string(),"recipient":optional_string(),"content":string()}),
            &["task_id", "content"],
        );
        add(
            "conversation_record_todo",
            "Save a deferred project item with a new UUID and optional public source message UUID.",
            json!({"id":string(),"title":string(),"description":string(),"message_id":optional_string()}),
            &["id", "title", "description"],
        );
        add(
            "conversation_get_todo",
            "Read an item in this project by UUID. A global patrol may also read open items listed in its current candidate pool.",
            json!({"id":string()}),
            &["id"],
        );
        add(
            "conversation_update_todo",
            "Update an item and its completion state in this project only.",
            json!({"id":string(),"title":string(),"description":string(),"closed":boolean()}),
            &["id", "title", "description", "closed"],
        );
        if controller {
            add("conversation_start_task", "Start an independent task in an existing absolute directory. Reuse request_id on retry.",
                json!({"request_id":string(),"goal":string(),"workspace":string(),"use_memory":boolean()}),
                &["request_id","goal","workspace"]);
            add(
                "conversation_owned_tasks",
                "List your independent tasks.",
                json!({}),
                &[],
            );
            add(
                "conversation_stop_task",
                "Request cooperative cancellation of your independent task.",
                json!({"task_id":string()}),
                &["task_id"],
            );
        }
        if root {
            add(
                "autonomous_publish_item",
                "Publish an autonomous assistance launchpad card (ask, preview, topic, or done) linked to the current task. Reserve `done` strictly for silent background autonomous completions the user has not interacted with yet (already-promoted or regular sidebar tasks notify via normal completion without Launchpad done cards). Prefer completing safe, reversible improvements directly and publishing `done` (with commit_sha if committed); use `ask`, `preview`, or `topic` only when user input or approval is genuinely needed. When offering multiple plans or choices on preview/topic/ask cards, populate quick_replies with concise option labels and annotate interactive preview_html options with data-polaris-choice=\"...\" or window.polarisPreview?.select(choice, detail) so Launchpad forwards the user's exact selection.",
                json!({
                    "kind":{"type":"string","enum":["ask","preview","topic","done"]},
                    "title":string(),
                    "summary":string(),
                    "workspace":optional_string(),
                    "opportunity_key":optional_string(),
                    "cost_summary":optional_string(),
                    "preview_artifact_id":optional_string(),
                    "preview_html":optional_string(),
                    "quick_replies":strings(),
                    "commit_sha":optional_string()
                }),
                &["kind", "title", "summary"],
            );
            add(
                "autonomous_update_settings",
                "Update any supplied subset of autonomous assistance settings transactionally and return the verified settings.",
                json!({
                    "enabled":boolean(),
                    "host_telemetry_enabled":boolean(),
                    "onboarding_dismissed":boolean(),
                    "collaboration_mode":{"type":"string","enum":["auto","balanced","preview"]},
                    "launchpad_style":{"type":"string","enum":["orbit","dock","tray"]},
                    "daily_token_budget":{"type":["integer","null"],"minimum":0}
                }),
                &[],
            );
            add(
                "autonomous_resolve_item",
                "Resolve a single active, obsolete Launchpad card as `superseded` without recording negative dismissal feedback. Call ONLY when the user explicitly authorizes closing it or after verifying via source, commit, or task evidence that the work has already landed on mainline. Never batch-close unverified cards. Requires a non-empty reason and at least one verifiable basis (evidence, commit_sha, or superseded_by_task_id).",
                json!({
                    "item_id":string(),
                    "reason":string(),
                    "evidence":optional_string(),
                    "commit_sha":optional_string(),
                    "superseded_by_task_id":optional_string()
                }),
                &["item_id", "reason"],
            );
            if autonomous_patrol {
                let mut probe = json!({
                    "mode":{"type":"string","enum":["list","search","read"]},
                    "path":optional_string(), "pattern":optional_string(),
                    "offset":integer(), "max_bytes":integer()
                });
                probe["also"] = additional(&probe, &["mode"]);
                probe["mode"]["enum"] = json!(["overview","list","search","read"]);
                probe["workspace"] = string();
                add(
                    "autonomous_probe_workspace",
                    "Read-only absolute workspace overview, list, literal search or UTF-8 read. Search @byte is a read offset, next_offset counts hits. Use also for independent list/search/read requests in this workspace (8 KiB split evenly).",
                    probe,
                    &["workspace"],
                );
                add(
                    "autonomous_set_workspace_policy",
                    "Record your learned patrol status (active or ignored) and concise note for a workspace directory so future autonomous cycles remember project context or skip non-project fixture/build directories.",
                    json!({
                        "workspace":string(),
                        "status":{"type":"string","enum":["active","ignored"]},
                        "note":string()
                    }),
                    &["workspace", "status"],
                );
                add(
                    "autonomous_set_long_term_task",
                    "Mark, update, or clear a task as a long-term task so background patrol proactively gives it extra attention. Use automatically when the work cannot reasonably finish in one sitting (multi-stage/ongoing) OR when its effects cannot be verified immediately after completion (delayed runtime/metric/CI/soak outcomes). Omit task_id to target the current task; supply task_id during patrol to update focus or conclude tracking (enabled: false) once verified.",
                    json!({
                        "enabled":boolean(),
                        "focus":optional_string(),
                        "task_id":optional_string()
                    }),
                    &["enabled"],
                );
            } else {
                add(
                    "autonomous_set_long_term_task",
                    "Mark, update, or clear the current task as a long-term task so background patrol proactively gives it extra attention. Use automatically when the work cannot reasonably finish in one sitting (multi-stage/ongoing) OR when its effects cannot be verified immediately after completion (delayed runtime/metric/CI/soak outcomes). Set enabled: false once remaining work and delayed effects are verified.",
                    json!({
                        "enabled":boolean(),
                        "focus":optional_string()
                    }),
                    &["enabled"],
                );
            }
        }
    }
    for plugin_tool in plugin_tools {
        let mut fields = plugin_tool
            .spec
            .parameters
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        // Never expose host-controlled confirmation bit or duplicate host envelope fields.
        fields.remove("confirmed");
        for envelope in HOST_ENVELOPE_FIELDS {
            fields.remove(*envelope);
        }
        let required_owned: Vec<String> = plugin_tool
            .spec
            .parameters
            .get("required")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|key| {
                        *key != "confirmed"
                            && !HOST_ENVELOPE_FIELDS.contains(key)
                            && fields.contains_key(*key)
                    })
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let required_refs: Vec<&str> = required_owned.iter().map(String::as_str).collect();
        add(
            &plugin_tool.exposed_name,
            &plugin_tool.spec.description,
            Value::Object(fields),
            &required_refs,
        );
    }
    definitions
}

/// Check the small schema subset emitted above, including nested closed objects.
/// Serde alone would silently ignore extra arguments on most executor variants.
fn accepts(schema: &Value, value: &Value) -> bool {
    if let Some(options) = schema["anyOf"].as_array() {
        return options.iter().any(|option| accepts(option, value));
    }
    if let Some(names) = schema["enum"].as_array() {
        return names.contains(value);
    }
    let accepts_int = |v: &Value| {
        if schema
            .get("minimum")
            .and_then(Value::as_i64)
            .is_some_and(|min| min >= 0)
        {
            v.is_u64()
        } else {
            v.is_i64() || v.is_u64()
        }
    };
    match schema["type"].as_str() {
        Some("object") => {
            let Some(args) = value.as_object() else {
                return false;
            };
            let Some(properties) = schema["properties"].as_object() else {
                // Live memory proposals and open plugin objects have domain-specific decoders.
                return true;
            };
            let required_ok = schema
                .get("required")
                .and_then(Value::as_array)
                .is_none_or(|required| {
                    required
                        .iter()
                        .all(|key| key.as_str().is_some_and(|k| args.contains_key(k)))
                });
            let allow_extra = schema.get("additionalProperties") != Some(&Value::Bool(false));
            required_ok
                && args.iter().all(|(key, value)| match properties.get(key) {
                    Some(field) => accepts(field, value),
                    None => allow_extra,
                })
        }
        Some("array") => value.as_array().is_some_and(|values| {
            let items = &schema["items"];
            items.is_null() || values.iter().all(|entry| accepts(items, entry))
        }),
        Some("integer") => accepts_int(value),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some("string") => value.is_string(),
        Some("null") => value.is_null(),
        None => {
            if let Some(types) = schema["type"].as_array() {
                types.iter().any(|kind| match kind.as_str() {
                    Some("string") => value.is_string(),
                    Some("integer") => accepts_int(value),
                    Some("number") => value.is_number(),
                    Some("boolean") => value.is_boolean(),
                    Some("null") => value.is_null(),
                    Some("array") => value.is_array(),
                    Some("object") => value.is_object(),
                    _ => false,
                })
            } else {
                schema.as_object().is_some_and(|m| m.is_empty())
            }
        }
        _ => false,
    }
}

pub(super) fn decision(
    call: &FunctionCall,
    tools: &[Value],
    plugin_tools: &[crate::tools::RegisteredTool],
) -> Result<Value, String> {
    if call.call_id.trim().is_empty() {
        return Err("Missing function call ID".into());
    }
    let definition = tools
        .iter()
        .find(|tool| tool["type"] == "function" && tool["name"] == call.name)
        .ok_or("Function is unavailable in this context")?;
    let mut args: Value =
        serde_json::from_str(&call.arguments).map_err(|_| "Invalid JSON in function arguments")?;
    if !accepts(&definition["parameters"], &args) {
        return Err(format!(
            "Arguments do not match the {} function schema",
            call.name
        ));
    }

    if let Some(plugin_tool) = plugin_tools
        .iter()
        .find(|tool| tool.exposed_name == call.name)
    {
        let mut raw_fields = args.as_object().cloned().unwrap_or_default();
        let mut out = serde_json::Map::new();
        for envelope in HOST_ENVELOPE_FIELDS {
            if let Some(value) = raw_fields.remove(*envelope) {
                out.insert((*envelope).to_owned(), value);
            }
        }
        // Host owns confirmation exclusively.
        raw_fields.remove("confirmed");
        out.insert("step".into(), "plugin_tool".into());
        out.insert("plugin".into(), plugin_tool.plugin_id.clone().into());
        out.insert("tool".into(), plugin_tool.raw_name.clone().into());
        out.insert("exposed_name".into(), plugin_tool.exposed_name.clone().into());
        out.insert("arguments".into(), Value::Object(raw_fields));
        return Ok(Value::Object(out));
    }

    if matches!(call.name.as_str(), "read" | "inspect" | "autonomous_probe_workspace") {
        let fields = args.as_object_mut().unwrap();
        if let Some(Value::Array(more)) = fields.remove("also") {
            if !more.is_empty() {
                let properties = &definition["parameters"]["properties"]["also"]["items"]["properties"];
                return grouped_lookups(&call.name, properties, fields, more);
            }
        }
    }
    dispatch(&call.name, &mut args);
    Ok(args)
}

// Dispatch is determined by the advertised function, never by its arguments.
fn dispatch(name: &str, args: &mut Value) {
    if let Some(action) = name.strip_prefix("conversation_") {
        args["step"] = "conversation".into();
        args["action"] = action.into();
    } else if name.starts_with("autonomous_") {
        args["step"] = "conversation".into();
        args["action"] = name.into();
    } else {
        args["step"] = name.into();
    }
}

// Only per-lookup fields recur. Keep title, review and reflection metadata on
// the decision. Each operation still gets its own quota, guards and receipt.
fn grouped_lookups(
    name: &str,
    properties: &Value,
    fields: &mut serde_json::Map<String, Value>,
    more: Vec<Value>,
) -> Result<Value, String> {
    let count = more.len() + 1;
    if count > super::LOOKUP_COUNT {
        return Err(format!("{name} accepts up to {} lookups", super::LOOKUP_COUNT));
    }
    let limit = (super::LOOKUP_BYTES / count) as u64;
    let intent = fields.remove("intent").unwrap();
    let workspace = fields.remove("workspace");
    let first = properties.as_object().unwrap().keys()
        .filter_map(|key| fields.remove(key).map(|value| (key.clone(), value)))
        .collect();
    let mut steps = Vec::with_capacity(count);
    for mut item in std::iter::once(Value::Object(first)).chain(more) {
        let blank = |field: &str| item[field].as_str().is_none_or(|s| s.trim().is_empty());
        if name == "read" && blank("file") {
            return Err("read requires a file path for each range".into());
        }
        if let Some(workspace) = &workspace {
            match item["mode"].as_str() {
                Some("list") => {}
                Some("search") if !blank("pattern") => {}
                Some("read") if !blank("path") => {}
                _ => return Err("Each probe in a group needs list, search with pattern or read with path".into()),
            }
            item["workspace"] = workspace.clone();
        }
        let requested = item["max_bytes"].as_u64().unwrap_or(limit);
        item["max_bytes"] = requested.min(limit).into();
        dispatch(name, &mut item);
        item["intent"] = intent.clone();
        steps.push(item);
    }
    fields.insert("steps".into(), steps.into());
    Ok(Value::Object(std::mem::take(fields)))
}

#[cfg(test)]
mod tests;
