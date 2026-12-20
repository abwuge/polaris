//! The current agent already sent the grouped request. Give it one copy of
//! identical workspace state so later results stay on the same callback page.
//! History, review and a new session still have every original observation.
use super::{ConversationAction, ExecutorStep, HistoryEntry};
use serde_json::{Map, Value};

pub(super) fn grouped(entries: &[HistoryEntry], start: usize) -> Option<String> {
    let mut common = Map::new();
    let mut rows = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let ExecutorStep::Conversation {
            action: ConversationAction::AutonomousProbeWorkspace { path, offset, mode, .. },
            ..
        } = &entry.step else {
            return None;
        };
        if entry.truncated || entry.recovery_hint.is_some() {
            return None;
        }
        let mut item: Map<String, Value> = serde_json::from_str(&entry.observation).ok()?;
        if item.contains_key("error") || item.get("mode")? != &serde_json::to_value(mode).ok()? {
            return None;
        }
        // Every probe was checked separately. A policy change or a new
        // foreground task between two of them is evidence in its own right.
        for key in ["workspace", "workspace_policy", "has_active_foreground_task", "long_term_tasks"] {
            let value = item.remove(key)?;
            if index == 0 {
                common.insert(key.into(), value);
            } else if common.get(key)? != &value {
                return None;
            }
        }
        item.entry("path").or_insert_with(|| {
            path.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(".").into()
        });
        item.entry("offset").or_insert((*offset).into());
        item.insert("step".into(), (start + index + 1).into());
        if let Some(id) = entry.activity_id {
            item.insert("activity_id".into(), id.to_string().into());
        }
        rows.push(item);
    }
    common.insert("lookups".into(), rows.into());
    Some(Value::Object(common).to_string())
}
