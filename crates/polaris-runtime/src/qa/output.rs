//! Keep each original addressable. Index repeated child origins once per
//! submission so the review sees the actual operation before any clipping.
use crate::executor::truncate;
use serde_json::{json, Value};
use std::collections::HashMap;
use uuid::Uuid;

fn receipt(text: &str) -> Option<Value> {
    // Only decode the envelopes produced by the store. An ordinary text
    // observation can itself be JSON and must remain intact.
    if !text.starts_with('{') {
        return None;
    }
    let body: Value = serde_json::from_str(text).ok()?;
    let message = body["source_message_id"].is_string()
        && body["observation"].is_string()
        && body["seq"].is_u64();
    let event = body["event_seq"].is_u64()
        && body["event"]["type"] == "tool_call"
        && body["timestamp"].is_string()
        && body["task_id"].is_string();
    (body["agent_id"].is_string() && (message || event)).then_some(body)
}

pub(super) fn open_output(id: &str, text: &str) -> Value {
    if let Some(Value::Object(mut body)) = receipt(text) {
        if let Some(observation) = body.remove("observation") {
            body.insert("excerpt".into(), observation);
        }
        body.insert("evidence_id".into(), id.into());
        return body.into();
    }
    json!({"evidence_id":id, "excerpt":text})
}

#[derive(Default)]
pub(super) struct Sources {
    names: HashMap<(Uuid, Uuid), String>,
}

impl Sources {
    pub(super) fn reference(&mut self, id: &str, text: &str, limit: usize) -> Value {
        let record = receipt(text).unwrap_or_default();
        let mut entry = json!({"evidence_id":id, "source_bytes":text.len()});
        let uuid = |key: &str| Uuid::parse_str(record[key].as_str()?).ok();
        if let (Some(task), Some(agent)) = (uuid("task_id"), uuid("agent_id")) {
            // O numbers are unique within this review. An incremental update
            // can define another alias without reassigning an earlier one.
            let name = self
                .names
                .entry((task, agent))
                .or_insert_with(|| format!("S{}", id.trim_start_matches('O')));
            entry["source"] = name.as_str().into();
        } else if record.is_object() {
            entry["source_message_id"] = record["source_message_id"].clone();
            entry["agent_id"] = record["agent_id"].clone();
        }
        if let Some(event) = record["event"].as_object() {
            entry["timestamp"] = record["timestamp"].clone();
            entry["event_seq"] = record["event_seq"].clone();
            for key in [
                "tool",
                "file",
                "command",
                "lines_changed",
                "exit_code",
                "error",
                "required",
                "timeout",
            ] {
                let Some(value) = event.get(key).filter(|v| !v.is_null()) else {
                    continue;
                };
                if let Some(s) = value.as_str().filter(|s| s.len() > limit) {
                    entry[key] = truncate(s, limit).into();
                    entry["truncated"] = true.into();
                } else {
                    entry[key] = value.clone();
                }
            }
        } else {
            let observation = record["observation"].as_str().unwrap_or(text);
            let line = observation.lines().next().unwrap_or_default();
            entry["operation"] = truncate(line, limit).into();
            if let Some(seq) = record.get("seq") {
                entry["seq"] = seq.clone();
            }
            if let Some(preview) = record["change_preview"].as_str() {
                entry["change_preview_bytes"] = preview.len().into();
            }
        }
        entry
    }

    pub(super) fn attach(self, message: &mut Value) {
        if !self.names.is_empty() {
            let sources = self
                .names
                .into_iter()
                .map(|((task, agent), name)| (name, json!({"task_id":task, "agent_id":agent})));
            message["evidence_sources"] = Value::Object(sources.collect());
        }
    }
}
