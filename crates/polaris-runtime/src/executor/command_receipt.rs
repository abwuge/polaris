//! Keep a long list of routine test successes from pushing the first failure
//! or final counts off the live tool page. Other consumers retain the original.
use polaris_core::TaskId;
use std::fmt::Write;

fn progress(line: &str) -> Option<&'static str> {
    let line = line.trim_end_matches(['\n', '\r']);
    let passed = line
        .strip_prefix("test ")
        .and_then(|s| s.strip_suffix(" ... ok"))
        .is_some_and(|name| !name.is_empty() && !name.contains(char::is_whitespace));
    if passed || (line.starts_with("  ✓  ") && line.ends_with(')')) {
        return Some("passing test");
    }
    let crate_line = line
        .strip_prefix("   Compiling ")
        .or_else(|| line.strip_prefix("    Checking "))?;
    let (name, version) = crate_line.split_once(" v")?;
    (!name.is_empty()
        && !name.contains(char::is_whitespace)
        && version.starts_with(|c: char| c.is_ascii_digit()))
    .then_some("build progress")
}

pub(super) fn fold_progress(text: &str, task: TaskId, seq: u64) -> Option<String> {
    if text.len() < 2048 {
        return None;
    }
    let mut lines = text.split_inclusive('\n').peekable();
    let mut result = String::new();
    let mut unchanged = 0;
    let mut offset = 0;
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        let Some(kind) = progress(line) else { continue };
        let mut count = 1;
        while let Some(next) = lines.next_if(|s| progress(s) == Some(kind)) {
            offset += next.len();
            count += 1;
        }
        if count >= 4 {
            result.push_str(&text[unchanged..start]);
            writeln!(&mut result, "[{count} {kind} lines folded]").unwrap();
            unchanged = offset;
        }
    }
    if unchanged == 0 {
        return None;
    }
    result.push_str(&text[unchanged..]);
    let args = serde_json::json!({
        "task_id": task, "view": "observation", "cursor": {"seq": seq, "offset": 0}
    });
    let header = format!("For individual lines use conversation_read {args} without rerunning.\n");
    (header.len() + result.len() < text.len()).then(|| header + &result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_routine_runs_fold_and_every_other_line_stays_verbatim() {
        let passed = "test ui::case ... ok\r\n".repeat(128);
        let build = "    Checking example v1.0.0\n".repeat(48);
        let diagnostic =
            "test auth::retry ... FAILED\r\ntest cli ... ignored\r\nwarning: 还没结束\n";
        let report = "test result: FAILED. 128 passed; 1 failed; 1 ignored\n";
        let observation = format!("exit=1 stdout=\n{passed}{diagnostic}{build}{report}stderr=错误");
        let task = TaskId(uuid::Uuid::new_v4());
        let folded = fold_progress(&observation, task, 38).unwrap();
        assert!(folded.contains(&task.to_string()));
        assert!(folded.contains(r#""seq":38"#));
        assert!(folded.ends_with(&format!(
            "exit=1 stdout=\n[128 passing test lines folded]\n{diagnostic}[48 build progress lines folded]\n{report}stderr=错误"
        )));
        assert!(fold_progress(&diagnostic.repeat(256), task, 2).is_none());
        assert!(fold_progress(&"test small ... ok\n".repeat(8), task, 2).is_none());
        assert!(fold_progress(&"test hidden ... FAILED ... ok\n".repeat(256), task, 2).is_none());
    }
}
