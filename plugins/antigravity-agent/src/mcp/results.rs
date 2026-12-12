//! agy 1.5.29 and 1.5.30 replace MCP text over 10 KiB with a local path.
//! A scoped agent has no filesystem tool. Keep large, already redacted replies
//! inside this endpoint so a later read never repeats the original operation.
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

pub(super) const NAME: &str = "read_tool_result";
const INLINE: usize = 10 * 1024;
const PAGE: usize = INLINE - 256; // room for the ID, offsets and instructions

pub(super) fn tool() -> Value {
    json!({
        "name": NAME,
        "description": "Read another page of one tool result from this session without running the original operation. Optional literal pattern returns matching excerpts from the whole result, including the first page. Offset is a UTF-8 byte position in this result.",
        "inputSchema":{
            "type":"object",
            "properties":{
                "result_id":{"type":"string"},
                "offset":{"type":"integer","minimum":0},
                "pattern":{"type":"string","minLength":1}
            },
            "required":["result_id"],
            "additionalProperties":false
        }
    })
}

pub(super) fn response(content: String, is_error: bool) -> Value {
    json!({"content":[{"type":"text","text":content}], "isError":is_error})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    result_id: String,
    #[serde(default)]
    offset: usize,
    pattern: Option<String>,
}

#[derive(Default)]
pub(super) struct Pages(Mutex<HashMap<String, Arc<String>>>);

impl Pages {
    pub(super) fn first(&self, id: &str, text: String) -> String {
        if text.len() <= INLINE {
            return text;
        }
        let first = page(id, &text, 0, None);
        self.0.lock().unwrap().insert(id.to_owned(), Arc::new(text));
        first
    }

    pub(super) fn forget(&self, id: &str) {
        self.0.lock().unwrap().remove(id);
    }

    pub(super) fn read(&self, arguments: &Value) -> Value {
        let Ok(Read {
            result_id,
            offset,
            pattern,
        }) = serde_json::from_value(arguments.clone())
        else {
            return response(
                "Expected result_id, optional offset and literal pattern.".into(),
                true,
            );
        };
        let Some(text) = self.0.lock().unwrap().get(&result_id).cloned() else {
            return response("Result unavailable in this session.".into(), true);
        };
        if !text.is_char_boundary(offset) || pattern.as_deref() == Some("") {
            return response(
                "Use a valid UTF-8 byte offset and a nonempty pattern.".into(),
                true,
            );
        }
        response(page(&result_id, &text, offset, pattern.as_deref()), false)
    }
}

fn prefix(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn page(id: &str, text: &str, offset: usize, pattern: Option<&str>) -> String {
    let mut cursor = offset;
    let mut body = String::new();
    let label = if let Some(needle) = pattern {
        // Evidence can be a single long JSON line with many separate hits.
        // Each excerpt gives its source position for lossless paging.
        cursor = text.len();
        let mut shown = 0;
        for (relative, _) in text[offset..].match_indices(needle) {
            let at = relative + offset;
            let end = at + needle.len();
            if end <= shown {
                continue;
            }
            let left = prefix(text, at.saturating_sub(160)).len();
            let start = text[left..at].rfind('\n').map_or(left, |i| left + i + 1);
            let right = prefix(&text[end..], 480)
                .split('\n')
                .next()
                .unwrap_or_default();
            let excerpt = prefix(&text[start..end + right.len()], PAGE - 64);
            let hit = format!("[byte {start}] {excerpt}\n");
            if body.len() + hit.len() > PAGE {
                cursor = at;
                break;
            }
            shown = start + excerpt.len();
            body.push_str(&hit);
        }
        if body.is_empty() {
            body.push_str("No matching lines.");
        }
        "matching excerpts"
    } else {
        body.push_str(prefix(&text[offset..], PAGE));
        cursor += body.len();
        "bytes"
    };
    let next = if cursor < text.len() {
        format!("next_offset={cursor}, continue with {NAME}")
    } else {
        "end".to_owned()
    };
    format!(
        "[Polaris result_id={id}, {label} from offset={offset}, total_bytes={}, {next}]\n{body}",
        text.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn large_results_are_lossless_across_unicode_boundaries_and_scoped_to_one_session() {
        let pages = Pages::default();
        let id = Uuid::new_v4().to_string();
        let short = "a".repeat(INLINE);
        assert_eq!(pages.first(&id, short.clone()), short);
        let text = "⚡项目ab".repeat(4000);
        let mut page = pages.first(&id, text.clone());
        let unrelated = Pages::default().read(&json!({"result_id":id}));
        assert_eq!(unrelated["isError"], true);
        assert_eq!(
            pages.read(&json!({"result_id":id,"offset":1}))["isError"],
            true
        );
        let mut joined = String::new();
        loop {
            assert!(page.len() <= INLINE);
            let (header, chunk) = page.split_once('\n').unwrap();
            joined.push_str(chunk);
            if joined.len() == text.len() {
                assert!(header.ends_with("end]"));
                break;
            }
            assert!(!chunk.is_empty());
            assert!(header.contains(&format!("next_offset={}", joined.len())));
            let reply = pages.read(&json!({"result_id":id,"offset":joined.len()}));
            page = reply["content"][0]["text"].as_str().unwrap().to_owned();
        }
        assert_eq!(joined, text);
        pages.forget(&id);
        assert_eq!(pages.read(&json!({"result_id":id}))["isError"], true);
    }

    #[test]
    fn search_handles_long_lines_and_returns_all_matching_lines_across_pages() {
        let pages = Pages::default();
        let id = "stored";
        pages.first(
            id,
            format!(
                "{}needle A {}needle B\n",
                "文".repeat(8000),
                "x".repeat(8000)
            ),
        );
        let result = pages.read(&json!({"result_id":id, "pattern":"needle"}));
        let page = result["content"][0]["text"].as_str().unwrap();
        assert!(page.len() <= INLINE && page.contains("needle A") && page.contains("needle B"));
        pages.first(id, "needle\n".repeat(2000));
        let mut offset = 0;
        let mut seen = 0;
        loop {
            let result = pages.read(&json!({"result_id":id, "pattern":"needle", "offset":offset}));
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.len() <= INLINE);
            seen += text.matches("needle").count();
            let Some((_, next)) = text.split_once("next_offset=") else {
                break;
            };
            let next = next.split_once(',').unwrap().0.parse::<usize>().unwrap();
            assert!(next > offset);
            offset = next;
        }
        assert_eq!(seen, 2000);
    }
}
