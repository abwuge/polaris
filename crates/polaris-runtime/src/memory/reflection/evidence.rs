//! Compact first look at tool observations. Selection changes transport only.
//! IDs, quote validation and provenance always refer to the original evidence.
use super::super::retrieval::line_scorer;
use super::query_words;
use crate::executor::truncate;
use polaris_core::{MemoryEvidence, RuntimeTuning};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::RangeInclusive;

// Read the selected batch backwards. Lines that later observations revisit
// and strings actually used in subsequent commands are navigation clues.
// They never give a source more authority or create new evidence.
struct References {
    preview: usize,
    diagnostic: usize,
    edge_pct: usize,
    line_bytes: RangeInclusive<usize>,
    literal_bytes: RangeInclusive<usize>,
    lines: HashSet<String>,
    literals: HashSet<String>,
}

impl References {
    fn new(tuning: &RuntimeTuning) -> Self {
        let preview = tuning.reflection_preview_kib as usize * 1024;
        let edge_pct = tuning.reflection_edge_pct as usize;
        let middle = preview.saturating_sub(2 * (preview * edge_pct / 100));
        Self {
            preview,
            diagnostic: tuning.reflection_diagnostic_kib as usize * 1024,
            edge_pct,
            line_bytes: tuning.reflection_repeat_min_bytes as usize..=middle,
            literal_bytes: tuning.reflection_literal_min_bytes as usize..=middle,
            lines: HashSet::new(),
            literals: HashSet::new(),
        }
    }

    fn edge(&self, room: usize) -> usize {
        room * self.edge_pct / 100
    }

    fn observe(&mut self, data: &Value) {
        if let Some(text) = data["observation"].as_str() {
            self.lines.extend(
                text.lines()
                    .map(str::trim)
                    .filter(|s| self.line_bytes.contains(&s.len()))
                    .map(str::to_owned),
            );
        }
        if let Some(command) = data["step"]["command"].as_str() {
            self.literals
                .extend(literals(command, &self.literal_bytes).map(str::to_owned));
        }
    }
}

fn literals<'a>(text: &'a str, bytes: &'a RangeInclusive<usize>) -> impl Iterator<Item = &'a str> {
    text.split(['"', '\'', '`'])
        .filter(move |s| bytes.contains(&s.len()))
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
    let first = views
        .iter()
        .position(|v| v["excerpted"] == true)
        .unwrap_or(views.len());
    for (index, (source, preview)) in sources.iter().zip(views).enumerate().rev() {
        let size = preview.to_string().len();
        total += size;
        let observe =
            index > first && !references.line_bytes.is_empty() && source.kind == "tool_observation";
        let revisit = preview["excerpted"] == true && !references.lines.is_empty();
        if !observe && !revisit {
            continue;
        }
        let Ok(data) = serde_json::from_str::<Value>(&source.content) else {
            continue;
        };
        if revisit {
            if let Some(candidate) = project(source, goal, &references, &data) {
                let bytes = candidate.to_string().len();
                if bytes <= size.saturating_add(free) {
                    free = free.saturating_add(size).saturating_sub(bytes);
                    total = total - size + bytes;
                    *preview = candidate;
                }
            }
        }
        if observe {
            references.observe(&data);
        }
    }
    total
}

fn full(item: &MemoryEvidence) -> Value {
    json!({
        "id":item.id, "kind":item.kind, "truncated":item.truncated, "content":item.content
    })
}

pub(super) fn view(item: &MemoryEvidence, goal: &str, tuning: &RuntimeTuning) -> Value {
    let references = References::new(tuning);
    if item.kind == "user_statement"
        || item.content.len() <= references.preview.min(references.diagnostic)
    {
        return full(item);
    }
    let Ok(data) = serde_json::from_str::<Value>(&item.content) else {
        return full(item);
    };
    project(item, goal, &references, &data).unwrap_or_else(|| full(item))
}

fn project(
    item: &MemoryEvidence,
    goal: &str,
    references: &References,
    data: &Value,
) -> Option<Value> {
    let (mut step, observation, failed) = if let Some(text) = data["observation"].as_str() {
        let failed = text
            .strip_prefix("exit=")
            .and_then(|line| line.split_whitespace().next())
            .and_then(|s| s.parse::<i32>().ok())
            .is_some_and(|code| code != 0);
        // Replacement arguments are proposed text, never an observed
        // result. Keep the path, intent and receipt here. The complete
        // arguments stay in the original available through open_evidence.
        let step = &data["step"];
        let projected = match step.as_object() {
            Some(fields) if step["step"] == "replace" => Value::Object(
                fields.iter()
                    .filter(|(name, _)| !matches!(name.as_str(), "old" | "new"))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect()
            ),
            _ => step.clone(),
        };
        (projected, Cow::Borrowed(text), failed)
    } else if item.kind == "acceptance_result" && data["exit_code"].is_number() {
        let step = json!({"command":data["command"], "exit_code":data["exit_code"]});
        let text = format!(
            "{}\n{}",
            data["stdout"].as_str().unwrap_or_default(),
            data["stderr"].as_str().unwrap_or_default()
        );
        (step, Cow::Owned(text), data["exit_code"] != 0)
    } else {
        return None;
    };
    let budget = if failed {
        references.diagnostic
    } else {
        references.preview
    };
    if item.content.len() <= budget {
        return None;
    }
    // A later literal can only boost a line also seen again verbatim.
    // Check the exact same middle slice (including its boundary fragments)
    // before rebuilding all goal and tool terms for an unrelated excerpt.
    if !references.lines.is_empty()
        && (observation.len() <= budget
            || !parts(&observation, references.edge(budget))
                .1
                .lines()
                .any(|line| references.lines.contains(line.trim())))
    {
        return None;
    }
    // Command bodies can contain entire scripts. Keep intent, paths and other
    // identifying fields, with individual long values explicitly excerpted.
    if let Some(fields) = step.as_object_mut() {
        for value in fields.values_mut() {
            if let Some(text) = value.as_str().filter(|s| s.len() > references.preview / 2) {
                *value = Value::String(excerpt(text, references.preview / 2, &[], references));
            }
        }
    }
    let mut terms = query_words(goal);
    for key in ["intent", "pattern", "command", "file", "path"] {
        if let Some(text) = step[key].as_str() {
            terms.extend(query_words(text));
        }
    }
    terms.sort_unstable();
    terms.dedup();
    let content = excerpt(&observation, budget, &terms, references);
    let preview = json!({
        "id":item.id, "kind":item.kind, "truncated":item.truncated, "step":step,
        "content":content, "excerpted":true, "original_bytes":item.content.len(),
    });
    if preview.to_string().len() >= item.content.len() {
        return Some(full(item));
    }
    Some(preview)
}

fn parts(text: &str, edge: usize) -> (&str, &str, &str) {
    let start = truncate(text, edge);
    let tail_at = truncate(text, text.len() - edge).len();
    (start, &text[start.len()..tail_at], &text[tail_at..])
}

/// Retain boundaries and relevant complete lines from the middle, preserving
/// their order. Never concatenate disjoint passages into a synthetic quote.
fn excerpt(text: &str, room: usize, terms: &[String], references: &References) -> String {
    if text.len() <= room {
        return text.to_owned();
    }
    let edge = if terms.is_empty() {
        room / 2
    } else {
        references.edge(room)
    };
    let (start, middle, end) = parts(text, edge);
    let mut remaining = room.saturating_sub(start.len() + end.len());
    let mut candidates = Vec::new();
    if !terms.is_empty() {
        let eligible = middle
            .lines()
            .enumerate()
            .filter(|(_, line)| line.len() <= remaining && !line.trim().is_empty());
        // Only index words if later eligible lines can amortize building
        // the index. Large goals with a few short matches stay on direct search.
        let reuse_bytes: usize = eligible.clone().skip(1).map(|(_, line)| line.len()).sum();
        let mut score_line = line_scorer(terms, reuse_bytes);
        for (index, line) in eligible {
            let mut score = score_line(line);
            if references.lines.contains(line.trim()) {
                score += line.trim().len();
                if literals(line, &references.literal_bytes)
                    .any(|s| references.literals.contains(s))
                {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(id: &str, observation: &str, command: &str) -> MemoryEvidence {
        MemoryEvidence {
            id: id.into(),
            task_id: polaris_core::TaskId::new(),
            kind: "tool_observation".into(),
            content: json!({"step":{"command":command},"observation":observation}).to_string(),
            content_hash: String::new(),
            truncated: false,
            created_at: String::new(),
        }
    }

    #[test]
    fn long_replacements_keep_observed_results_and_openable_originals() {
        let mut source = tool("change", "", "");
        let body = "line outside the requested range\n".repeat(250);
        let observation = "wrote 8100 bytes to src/文件; exact byte read-back verified";
        source.content = json!({
            "step": {"step": "replace", "intent":"update table", "file":"src/文件",
                     "old": body, "new": format!("new\n{body}")},
            "observation": observation,
        }).to_string();
        let first = view(&source, "table", &RuntimeTuning::default());
        println!("replacement first look: {} bytes", first.to_string().len());
        assert_eq!(first["excerpted"], true);
        assert_eq!(first["id"], "change");
        assert_eq!(first["content"], observation);
        assert_eq!(first["step"], json!({
            "step": "replace", "intent":"update table", "file":"src/文件",
        }));
        let original: Value = serde_json::from_str(&source.content).unwrap();
        assert_eq!(original["step"]["old"], body);
        assert_eq!(original["step"]["new"], format!("new\n{body}"));
        assert_eq!(super::super::witnessed_text(&source).as_deref(), Some(observation));
    }

    fn selected(
        tuning: &RuntimeTuning,
        text: &str,
        later: &str,
        command: &str,
        free: usize,
    ) -> String {
        let sources = [tool("a", text, "read palette"), tool("b", later, command)];
        let mut views = sources
            .iter()
            .map(|s| view(s, "palette", tuning))
            .collect::<Vec<_>>();
        let before: usize = views.iter().map(|v| v.to_string().len()).sum();
        let bytes = refine(&sources, &mut views, "palette", free, tuning);
        assert_eq!(
            bytes,
            views.iter().map(|v| v.to_string().len()).sum::<usize>()
        );
        assert!(bytes <= before + free);
        assert_eq!(views[0]["id"], "a");
        assert_eq!(views[0]["original_bytes"], sources[0].content.len());
        assert_eq!(views[0]["excerpted"], true);
        views[0]["content"].as_str().unwrap().into()
    }

    #[test]
    fn direct_and_indexed_scoring_count_each_overlapping_substring_once_per_line() {
        let terms = query_words("AB AB bc ABC 南极星");
        for reuse in [0, usize::MAX] {
            let mut score = line_scorer(&terms, reuse);
            assert_eq!(score("xABCabc南极星南极星"), 2 + 2 + 3 + 6 + 6 + 9);
            assert_eq!(score("unrelated"), 0);
            assert_eq!(score("prefixAbSuffix"), 2);
        }
    }

    #[test]
    fn repeated_lines_use_utf8_bytes_and_only_later_observations() {
        let mut tuning = RuntimeTuning::default();
        let line = "候".repeat(7); // 21 UTF-8 bytes
        let text = format!("{}\n{line}\n{}", "前文\n".repeat(160), "后文\n".repeat(160));
        assert!(!selected(&tuning, &text, &line, "", 1024).contains(&line));
        tuning.reflection_repeat_min_bytes = 21;
        assert!(selected(&tuning, &text, &line, "", 1024).contains(&line));
        assert!(!selected(&tuning, &text, &line, "", 0).contains(&line));
        assert!(!selected(&tuning, &text, "ok", &format!("check '{line}'"), 1024).contains(&line));
        tuning.reflection_edge_pct = 50;
        assert!(!selected(&tuning, &text, &line, "", 1024).contains(&line));
    }

    #[test]
    fn command_clues_rank_repeated_lines_in_the_available_middle() {
        let mut tuning = RuntimeTuning::default();
        let other = "palette ".repeat(62);
        let line = "unique-repeated-identifier 'abcd' tail";
        let text = format!(
            "{}\n{other}\n{line}\n{}",
            "prefix\n".repeat(140),
            "end\n".repeat(230)
        );
        let later = format!("{other}\n{line}");
        assert!(!selected(&tuning, &text, &later, "check 'abcd'", 1024).contains(line));
        tuning.reflection_literal_min_bytes = 4;
        assert!(selected(&tuning, &text, &later, "check 'abcd'", 1024).contains(line));
    }

    #[test]
    fn refinement_and_projection_share_exact_boundaries() {
        let mut tuning = RuntimeTuning::default();
        let line = "boundary-interest-marker";
        let text = format!("{}{line}\r\n{}", "x".repeat(256), "z\n".repeat(900));
        assert_eq!(References::new(&tuning).edge(13), 3);
        // Only the middle slice starts with this exact line, not the full text.
        assert!(selected(&tuning, &text, line, "", 1024).contains(line));
        assert!(!selected(&tuning, &text, "different", "", 1024).contains(line));
        tuning.reflection_edge_pct = 30;
        assert!(selected(&tuning, &text, "different", "", 1024).contains(line));
    }
}
