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

pub(super) fn tools(
    role: AgentRole,
    conversations: bool,
    images: bool,
    memory: bool,
    waiting: bool,
) -> Vec<Value> {
    let controller = super::can_delegate(role);
    let root = role == AgentRole::Assistant;
    let mut definitions = Vec::new();
    let mut add = |name: &str, description: &str, mut fields: Value, required: &[&str]| {
        let mut required = required.to_vec();
        if !matches!(name, "report" | "done" | "deliver" | "blocked" | "handoff") {
            // Their meaning is shared across tools in the stable role prompt.
            fields["intent"] = string();
            required.push("intent");
        }
        if !matches!(name, "blocked" | "handoff") {
            fields["phase"] = string();
            fields["review_criteria"] = strings();
            if controller {
                fields["review_reasoning_effort"] = optional_string();
            }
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

    add(
        "read",
        "Read a workspace file. Page from a UTF-8 byte offset using the returned next_offset.",
        json!({"file":string(),"offset":integer(),"max_bytes":integer()}),
        &["file"],
    );
    add(
        "inspect",
        "List immediate entries. With pattern, recursively search relative paths and UTF-8 text for a case-sensitive literal, honoring ignore files. Offset counts prior matches. Text hits: @byte path:line:text (byte = read.offset; repeated path omitted).",
        json!({"path":string(),"pattern":optional_string(),"offset":integer(),"max_bytes":integer()}),
        &["path"],
    );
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
        "report",
        "Report current progress without closing the task.",
        json!({"current_action":string(),"completed":strings(),"self_assessment":string()}),
        &["current_action", "completed", "self_assessment"],
    );
    add(
        "done",
        "Submit completed work for verification with the full answer and supporting evidence.",
        json!({"summary":string()}),
        &["summary"],
    );
    add("blocked", "Pause only if all remaining necessary work depends on an external action. Explain how to proceed.",
        json!({"reason":string()}), &["reason"]);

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
    if controller {
        add(
            "list_models",
            "Discover available models for an explicit delegation request.",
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
                "dod":verification,"model":optional_string(),"economy":boolean(),"reasoning_effort":optional_string(),"resume_agent":optional_string(),"activity_ids":strings()
            }),
            &["title", "instruction", "role", "dod"],
        );
        add(
            "delegate",
            "Assign isolated work to direct children. Reserve integration_checks for merged work.",
            json!({"tasks":{"type":"array","items":assignment},"integration_checks":strings(),
                "shared_context":optional_string()}),
            &["tasks"],
        );
        if root {
            add(
                "deliver",
                "Deliver existing files from the workspace or turn output directory.",
                json!({"summary":string(),"files":strings(),"preserve_prior":boolean()}),
                &["summary", "files"],
            );
        }
        if waiting {
            let message = object(
                json!({"recipients":strings(),"content":string()}),
                &["recipients", "content"],
            );
            add("handoff", "Reply to the addressed message during delegation. Use exact member IDs for instructions or stops.",
                json!({"reply":string(),"handoffs":{"type":"array","items":message},"complete":boolean(),
                    "stop_children":strings(),"blocked_reason":optional_string()}), &["reply","handoffs"]);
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
            "Read a project item by UUID.",
            json!({"id":string()}),
            &["id"],
        );
        add(
            "conversation_update_todo",
            "Update a project item and its completion state.",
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
                "conversation_await_task",
                "Wait for your independent task and inspect its result.",
                json!({"task_id":string()}),
                &["task_id"],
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
                "Publish an autonomous assistance launchpad card (ask, preview, topic, or done) linked to the current task. Reserve `done` strictly for silent background autonomous completions the user has not interacted with yet (already-promoted or regular sidebar tasks notify via normal completion without Launchpad done cards). When offering multiple plans or choices on preview/topic/ask cards, populate quick_replies with concise option labels and annotate interactive preview_html options with data-polaris-choice=\"...\" or window.polarisPreview?.select(choice, detail) so Launchpad forwards the user's exact selection.",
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
                    "launchpad_style":{"type":"string","enum":["orbit","dock","tray"]},
                    "daily_token_budget":{"type":["integer","null"],"minimum":0}
                }),
                &[],
            );
            add(
                "autonomous_probe_workspace",
                "Read-only bounded reconnaissance across any existing absolute workspace directory (overview with git status/commits/entries, directory list, literal search, or UTF-8 file read) plus its current patrol policy and foreground activity.",
                json!({
                    "workspace":string(),
                    "mode":{"type":"string","enum":["overview","list","search","read"]},
                    "path":optional_string(),
                    "pattern":optional_string(),
                    "offset":integer(),
                    "max_bytes":integer()
                }),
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
        }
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
    match schema["type"].as_str() {
        Some("object") => {
            let Some(args) = value.as_object() else {
                return false;
            };
            let Some(properties) = schema["properties"].as_object() else {
                // Live memory proposals have their own domain-specific decoder.
                return true;
            };
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|key| args.contains_key(key.as_str().unwrap()))
                && args.iter().all(|(key, value)| {
                    properties
                        .get(key)
                        .is_some_and(|field| accepts(field, value))
                })
        }
        Some("array") => value
            .as_array()
            .is_some_and(|values| values.iter().all(|entry| accepts(&schema["items"], entry))),
        Some("integer") => value.is_u64(),
        Some("boolean") => value.is_boolean(),
        Some("string") => value.is_string(),
        None => schema["type"].as_array().is_some_and(|types| {
            types.iter().any(|kind| match kind.as_str() {
                Some("string") => value.is_string(),
                Some("integer") => value.is_u64(),
                Some("boolean") => value.is_boolean(),
                Some("null") => value.is_null(),
                _ => false,
            })
        }),
        _ => false,
    }
}

pub(super) fn decision(call: &FunctionCall, tools: &[Value]) -> Result<Value, String> {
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

    // Dispatch is determined by the advertised function, never by its arguments.
    if let Some(action) = call.name.strip_prefix("conversation_") {
        args["step"] = "conversation".into();
        args["action"] = action.into();
    } else if call.name.starts_with("autonomous_") {
        args["step"] = "conversation".into();
        args["action"] = call.name.as_str().into();
    } else if call.name != "handoff" {
        args["step"] = call.name.as_str().into();
    }
    Ok(args)
}

#[cfg(test)]
mod tests;
