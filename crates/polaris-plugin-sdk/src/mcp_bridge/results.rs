//! In-session UTF-8 pagination and literal search for large MCP tool outputs.
//! External agents may truncate or redirect oversized MCP replies to local paths
//! outside the scoped sandbox. Keeping redacted outputs inside the disposable
//! endpoint lets the model read additional pages without repeating the operation.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use anyhow::{ensure, Result};
use polaris_core::ImageAttachment;
use serde::Deserialize;
use serde_json::{json, Value};

/// Name of the built-in result pagination tool exposed on every non-empty MCP bridge.
pub const READ_TOOL_RESULT_NAME: &str = "read_tool_result";

/// Byte budgets governing inline MCP tool outputs and search excerpts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageLimits {
    pub inline: usize,
    pub before: usize,
    pub after: usize,
}

impl Default for PageLimits {
    fn default() -> Self {
        Self {
            inline: 10 * 1024,
            before: 256,
            after: 256,
        }
    }
}

pub(crate) fn tool() -> Value {
    json!({
        "name": READ_TOOL_RESULT_NAME,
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

pub(crate) fn response(content: String, images: Vec<ImageAttachment>, is_error: bool) -> Value {
    let mut parts = Vec::with_capacity(1 + images.len());
    parts.push(json!({"type":"text","text":content}));
    for image in images {
        parts.push(json!({
            "type": "image",
            "data": image.data,
            "mimeType": image.mime.as_str(),
        }));
    }
    json!({"content": parts, "isError": is_error})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    result_id: String,
    #[serde(default)]
    offset: usize,
    pattern: Option<String>,
}

pub(crate) struct Pages {
    data: Mutex<HashMap<String, Arc<String>>>,
    limits: PageLimits,
}

impl Pages {
    pub(crate) fn new(limits: PageLimits) -> Self {
        Self {
            data: Mutex::default(),
            limits,
        }
    }

    pub(crate) fn first(&self, id: &str, text: String) -> Result<String> {
        if text.len() <= self.limits.inline {
            return Ok(text);
        }
        let first = self.page(id, &text, 0, None)?;
        self.data
            .lock()
            .unwrap()
            .insert(id.to_owned(), Arc::new(text));
        Ok(first)
    }

    pub(crate) fn forget(&self, id: &str) {
        self.data.lock().unwrap().remove(id);
    }

    pub(crate) fn read(&self, arguments: &Value) -> Value {
        let Ok(Read {
            result_id,
            offset,
            pattern,
        }) = serde_json::from_value(arguments.clone())
        else {
            return response(
                "Expected result_id, optional offset and literal pattern.".into(),
                Vec::new(),
                true,
            );
        };
        let Some(text) = self.data.lock().unwrap().get(&result_id).cloned() else {
            return response("Result unavailable in this session.".into(), Vec::new(), true);
        };
        if !text.is_char_boundary(offset) || pattern.as_deref() == Some("") {
            return response(
                "Use a valid UTF-8 byte offset and a nonempty pattern.".into(),
                Vec::new(),
                true,
            );
        }
        match self.page(&result_id, &text, offset, pattern.as_deref()) {
            Ok(body) => response(body, Vec::new(), false),
            Err(error) => response(error.to_string(), Vec::new(), true),
        }
    }

    fn page(&self, id: &str, text: &str, offset: usize, pattern: Option<&str>) -> Result<String> {
        let label = if pattern.is_some() {
            "matching excerpts"
        } else {
            "bytes"
        };
        let total = text.len();
        let header =
            format!("[Polaris result_id={id}, {label} from offset={offset}, total_bytes={total}, ");
        let continuation = |at| format!("next_offset={at}, continue with {READ_TOOL_RESULT_NAME}]\n");
        // Every cursor fits in the decimal width of total. Reserve precisely
        // that much room before slicing, even for a non-ASCII result.
        let budget = self
            .limits
            .inline
            .saturating_sub(header.len() + continuation(total).len());
        ensure!(
            budget >= char::MAX.len_utf8(),
            "Result header exceeds the page limit."
        );
        let mut body = String::new();
        let mut cursor = total;
        if let Some(needle) = pattern {
            // Keep each hit intact before adding context. A truncated hit can
            // otherwise consume a whole page without advancing the cursor.
            let room = budget.saturating_sub(format!("[byte {total}] \n").len());
            ensure!(
                needle.len() <= room,
                "Use a shorter literal pattern (at most {room} bytes)."
            );
            let mut shown = 0;
            for (relative, _) in text[offset..].match_indices(needle) {
                let at = relative + offset;
                let end = at + needle.len();
                if end <= shown {
                    continue;
                }
                let mut left = at.saturating_sub(self.limits.before.min(room - needle.len()));
                while !text.is_char_boundary(left) {
                    left += 1;
                }
                let start = text[left..at].rfind('\n').map_or(left, |i| left + i + 1);
                let after = self.limits.after.min(room - (end - start));
                let right = prefix(&text[end..], after)
                    .split('\n')
                    .next()
                    .unwrap_or_default();
                let excerpt = &text[start..end + right.len()];
                let hit = format!("[byte {start}] {excerpt}\n");
                if body.len() + hit.len() > budget {
                    cursor = at;
                    break;
                }
                shown = start + excerpt.len();
                body.push_str(&hit);
            }
            if body.is_empty() {
                body.push_str("No matching lines.");
            }
        } else {
            body.push_str(prefix(&text[offset..], budget));
            cursor = offset + body.len();
        }
        let next = if cursor < total {
            continuation(cursor)
        } else {
            "end]\n".to_owned()
        };
        Ok(format!("{header}{next}{body}"))
    }
}

fn prefix(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn default_pages() -> Pages {
        Pages::new(PageLimits::default())
    }

    #[test]
    fn large_results_are_lossless_across_unicode_boundaries_and_scoped_to_one_session() {
        let pages = default_pages();
        let id = Uuid::new_v4().to_string();
        let short = "a".repeat(pages.limits.inline);
        assert_eq!(pages.first(&id, short.clone()).unwrap(), short);
        let text = "⚡项目ab".repeat(4000);
        let mut page = pages.first(&id, text.clone()).unwrap();
        let unrelated = default_pages().read(&json!({"result_id":id}));
        assert_eq!(unrelated["isError"], true);
        assert_eq!(
            pages.read(&json!({"result_id":id,"offset":1}))["isError"],
            true
        );
        let mut joined = String::new();
        loop {
            assert!(page.len() <= pages.limits.inline);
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
        let pages = default_pages();
        let id = "stored";
        pages
            .first(
                id,
                format!(
                    "{}needle A {}needle B\n",
                    "文".repeat(8000),
                    "x".repeat(8000)
                ),
            )
            .unwrap();
        let result = pages.read(&json!({"result_id":id, "pattern":"needle"}));
        let page = result["content"][0]["text"].as_str().unwrap();
        assert!(
            page.len() <= pages.limits.inline
                && page.contains("needle A")
                && page.contains("needle B")
        );
        pages.first(id, "needle\n".repeat(2000)).unwrap();
        let mut offset = 0;
        let mut seen = 0;
        loop {
            let result = pages.read(&json!({"result_id":id, "pattern":"needle", "offset":offset}));
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.len() <= pages.limits.inline);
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

    #[test]
    fn minimum_page_preserves_complete_hits_and_rejects_impossible_patterns() {
        let limits = PageLimits {
            inline: 512,
            before: 10240,
            after: 10240,
        };
        let pages = Pages::new(limits);
        let id = Uuid::new_v4().to_string();
        let needle = "结果".repeat(32);
        let text = format!(
            "{}{}{}{}",
            "文".repeat(2000),
            needle,
            "⚡".repeat(2000),
            needle
        );
        let first = pages.first(&id, text.clone()).unwrap();
        assert!(first.len() <= limits.inline);
        let reply = pages.read(&json!({"result_id":id, "pattern":needle}));
        assert_eq!(reply["isError"], false);
        let page = reply["content"][0]["text"].as_str().unwrap();
        assert!(page.len() <= limits.inline && page.contains(&needle));
        let next: usize = page
            .split_once("next_offset=")
            .unwrap()
            .1
            .split_once(',')
            .unwrap()
            .0
            .parse()
            .unwrap();
        assert_eq!(next, text.rfind(&needle).unwrap());
        let reply = pages.read(&json!({"result_id":id, "pattern":needle, "offset":next}));
        let page = reply["content"][0]["text"].as_str().unwrap();
        assert!(page.len() <= limits.inline && page.contains(&needle) && page.contains("end]"));
        let error = pages.read(&json!({"result_id":id, "pattern":"文".repeat(1000)}));
        assert_eq!(error["isError"], true);
        assert!(error["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("shorter"));
    }

    #[test]
    fn zero_context_never_splits_a_unicode_character() {
        let pages = Pages::new(PageLimits {
            inline: 512,
            before: 0,
            after: 0,
        });
        pages
            .first("id", format!("{}甲乙丙", "🙂".repeat(250)))
            .unwrap();
        let reply = pages.read(&json!({"result_id":"id","pattern":"乙"}));
        assert!(reply["content"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with("[byte 1003] 乙\n"));
    }
}
