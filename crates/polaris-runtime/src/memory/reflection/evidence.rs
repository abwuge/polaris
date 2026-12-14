//! Compact first look at tool observations. Selection changes transport only.
//! IDs, quote validation and provenance always refer to the original evidence.
use super::query_words;
use crate::executor::truncate;
use polaris_core::{MemoryEvidence, RuntimeTuning};
use serde_json::{json, Value};
use std::collections::HashSet;

// Read the selected batch backwards. Lines that later observations revisit
// and strings actually used in subsequent commands are navigation clues.
// They never give a source more authority or create new evidence.
struct References {
    preview: usize,
    diagnostic: usize,
    lines: HashSet<String>,
    literals: HashSet<String>,
}

impl References {
    fn new(tuning: &RuntimeTuning) -> Self {
        Self {
            preview: tuning.reflection_preview_kib as usize * 1024,
            diagnostic: tuning.reflection_diagnostic_kib as usize * 1024,
            lines: HashSet::new(),
            literals: HashSet::new(),
        }
    }

    fn observe(&mut self, source: &MemoryEvidence) {
        if source.kind != "tool_observation" {
            return;
        }
        let Ok(data) = serde_json::from_str::<Value>(&source.content) else {
            return;
        };
        if let Some(text) = data["observation"].as_str() {
            self.lines.extend(
                text.lines()
                    .map(str::trim)
                    .filter(|s| (24..=self.preview / 2).contains(&s.len()))
                    .map(str::to_owned),
            );
        }
        if let Some(command) = data["step"]["command"].as_str() {
            self.literals.extend(literals(command, self.preview).map(str::to_owned));
        }
    }
}

fn literals(text: &str, preview: usize) -> impl Iterator<Item = &str> {
    text.split(['"', '\'', '`'])
        .filter(move |s| (5..=preview / 2).contains(&s.len()))
}

pub(super) fn refine(
    sources: &[MemoryEvidence],
    views: &mut [Value],
    goal: &str,
    mut free: usize,
    tuning: &RuntimeTuning,
) -> usize {
    let mut references = References::new(tuning);
    let mut total = 0;
    for (source, preview) in sources.iter().zip(views).rev() {
        let mut size = preview.to_string().len();
        if preview["excerpted"] == true && !references.lines.is_empty() {
            let candidate = project(source, goal, &references);
            let bytes = candidate.to_string().len();
            if bytes <= size.saturating_add(free) {
                free = free.saturating_add(size).saturating_sub(bytes);
                *preview = candidate;
                size = bytes;
            }
        }
        total += size;
        references.observe(source);
    }
    total
}

pub(super) fn view(item: &MemoryEvidence, goal: &str, tuning: &RuntimeTuning) -> Value {
    project(item, goal, &References::new(tuning))
}

fn project(item: &MemoryEvidence, goal: &str, references: &References) -> Value {
    let full = || {
        json!({
            "id":item.id, "kind":item.kind, "truncated":item.truncated, "content":item.content
        })
    };
    if item.kind == "user_statement" || item.content.len() <= references.preview.min(references.diagnostic) {
        return full();
    }
    let Ok(data) = serde_json::from_str::<Value>(&item.content) else {
        return full();
    };
    let (mut step, observation, failed) = if let Some(text) = data["observation"].as_str() {
        let failed = text
            .strip_prefix("exit=")
            .and_then(|line| line.split_whitespace().next())
            .and_then(|s| s.parse::<i32>().ok())
            .is_some_and(|code| code != 0);
        (data["step"].clone(), text.to_owned(), failed)
    } else if item.kind == "acceptance_result" && data["exit_code"].is_number() {
        let step = json!({"command":data["command"], "exit_code":data["exit_code"]});
        let text = format!(
            "{}\n{}",
            data["stdout"].as_str().unwrap_or_default(),
            data["stderr"].as_str().unwrap_or_default()
        );
        (step, text, data["exit_code"] != 0)
    } else {
        return full();
    };
    let budget = if failed { references.diagnostic } else { references.preview };
    if item.content.len() <= budget {
        return full();
    }
    // Command bodies can contain entire scripts. Keep intent, paths and other
    // identifying fields, with individual long values explicitly excerpted.
    if let Some(fields) = step.as_object_mut() {
        for value in fields.values_mut() {
            if let Some(text) = value.as_str().filter(|s| s.len() > references.preview / 2) {
                *value = Value::String(excerpt(text, references.preview / 2, &HashSet::new(), references));
            }
        }
    }
    let mut terms: HashSet<_> = query_words(goal).into_iter().collect();
    for key in ["intent", "pattern", "command", "file", "path"] {
        if let Some(text) = step[key].as_str() {
            terms.extend(query_words(text));
        }
    }
    let content = excerpt(&observation, budget, &terms, references);
    let preview = json!({
        "id":item.id, "kind":item.kind, "truncated":item.truncated, "step":step,
        "content":content, "excerpted":true, "original_bytes":item.content.len(),
    });
    if preview.to_string().len() >= item.content.len() {
        return full();
    }
    preview
}

/// Retain boundaries and relevant complete lines from the middle, preserving
/// their order. Never concatenate disjoint passages into a synthetic quote.
fn excerpt(text: &str, room: usize, terms: &HashSet<String>, references: &References) -> String {
    if text.len() <= room {
        return text.to_owned();
    }
    let edge = if terms.is_empty() { room / 2 } else { room / 4 };
    let start = truncate(text, edge);
    let tail_at = truncate(text, text.len() - edge).len();
    let end = &text[tail_at..];
    let mut remaining = room.saturating_sub(start.len() + end.len());
    let mut candidates = Vec::new();
    if !terms.is_empty() {
        for (index, line) in text[start.len()..tail_at].lines().enumerate() {
            if line.len() > remaining || line.trim().is_empty() {
                continue;
            }
            let lower = line.to_lowercase();
            let mut score: usize = terms
                .iter()
                .filter(|word| lower.contains(word.as_str()))
                .map(|word| word.len())
                .sum();
            if references.lines.contains(line.trim()) {
                score += line.trim().len();
                if literals(line, references.preview).any(|s| references.literals.contains(s)) {
                    score += room;
                }
            }
            if score > 0 {
                candidates.push((std::cmp::Reverse(score), index, line));
            }
        }
    }
    candidates.sort_unstable();
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for (_, index, line) in candidates {
        if line.len() + 5 <= remaining && seen.insert(line.trim()) {
            remaining -= line.len() + 5;
            selected.push((index, line));
        }
    }
    selected.sort_unstable();
    let mut output = start.to_owned();
    let mut last = None;
    for (index, line) in selected {
        output.push_str(if last == Some(index) { "\n" } else { "\n…\n" });
        output.push_str(line);
        last = Some(index + 1);
    }
    output.push_str("\n…\n");
    output.push_str(end);
    output
}
