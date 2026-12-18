//! Shared non-domain utilities.
use sha2::{Digest, Sha256};
use std::path::PathBuf;

pub fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
pub fn scope(path: &str) -> String {
    let path = std::path::Path::new(path);
    if let Ok(p) = std::fs::canonicalize(path) {
        return p.to_string_lossy().into_owned();
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut clean = PathBuf::new();
    for c in abs.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                clean.pop();
            }
            _ => clean.push(c.as_os_str()),
        }
    }
    clean.to_string_lossy().into_owned()
}

// Use the same policy for plain assignments and decoded object fields.
// Keep the exception narrow: arbitrary provider tokens must still be hidden.
const CREDENTIAL_FIELD: &str = concat!(
    r"(?:[a-z0-9_-]*(?:api[_-]?key|password|token)|",
    r"(?:[a-z0-9]+[_-])*secret|clientsecret|(?-i:[a-zA-Z][a-zA-Z0-9]*Secret))"
);

fn is_cursor(key: &str) -> bool {
    let mut normalized = key.to_ascii_lowercase();
    normalized.retain(|c| !matches!(c, '-' | '_'));
    matches!(normalized.as_str(),
        "pagetoken" | "nextpagetoken" | "prevpagetoken" | "previouspagetoken"
        | "paginationtoken" | "cursortoken" | "lookuptoken")
}

pub(crate) fn credential_field(key: &str) -> bool {
    static KEY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let key = key.trim();
    KEY.get_or_init(|| regex::Regex::new(&format!("(?i)^{CREDENTIAL_FIELD}$")).unwrap())
        .is_match(key) && !is_cursor(key)
}

pub fn scrub(text: &str) -> String {
    use std::sync::OnceLock;
    static SECRET: OnceLock<regex::Regex> = OnceLock::new();
    static ASSIGNMENT: OnceLock<regex::Regex> = OnceLock::new();
    let secret = SECRET.get_or_init(|| {
        regex::Regex::new(concat!(
            r"(?i)\b(?:sk-|ghp[_-]|github_pat[_-]|xox[bp]-)[a-z0-9_-]{12,}",
            r"|\bBearer\s+[^\s\x22\x27]+"
        )).unwrap()
    });
    let assignment = ASSIGNMENT.get_or_init(|| {
        regex::Regex::new(&[
            r"(?i)\b(", CREDENTIAL_FIELD, r")[\x22\x27]?\s*[:=]\s*",
            r#"(?:"(?:\\.|[^"\\\r\n])*"|'(?:\\.|[^'\\\r\n])*'|[\x22\x27]?[^\s,\x22\x27]+)"#,
        ].concat()).unwrap()
    });
    let scrubbed = assignment.replace_all(text, |m: &regex::Captures<'_>| {
        if is_cursor(&m[1]) { m[0].to_owned() } else { "[REDACTED]".to_owned() }
    });
    // Literal credentials remain sensitive even in a cursor field.
    secret.replace_all(&scrubbed, "[REDACTED]").into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LanguageDetection {
    Known(&'static str),
    OtherClearProse,
    Ambiguous,
}

fn strip_code_spans(text: &str) -> String {
    // Strip matched fenced code blocks (```...```) and inline code spans (`...`)
    // so quoted code literals or comments do not skew language detection.
    let mut without_fences = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        without_fences.push_str(&rest[..start]);
        let after_start = &rest[start + 3..];
        if let Some(end) = after_start.find("```") {
            without_fences.push(' ');
            rest = &after_start[end + 3..];
        } else {
            // Unclosed fence: keep the rest as-is rather than dropping user text.
            without_fences.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    without_fences.push_str(rest);

    let mut out = String::with_capacity(without_fences.len());
    for line in without_fences.split_inclusive('\n') {
        let mut cursor = line;
        while let Some(start) = cursor.find('`') {
            out.push_str(&cursor[..start]);
            let after = &cursor[start + 1..];
            if let Some(end) = after.find('`') {
                out.push(' ');
                cursor = &after[end + 1..];
            } else {
                out.push_str(&cursor[start..]);
                cursor = "";
                break;
            }
        }
        out.push_str(cursor);
    }
    out
}

fn is_kana(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}' | '\u{FF66}'..='\u{FF9F}')
}

fn is_hangul(c: char) -> bool {
    matches!(c, '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}')
}

fn is_han(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}')
}

fn is_thai(c: char) -> bool {
    matches!(c, '\u{0E00}'..='\u{0E7F}')
}

fn is_latin_letter(c: char) -> bool {
    c.is_alphabetic()
        && matches!(c, 'A'..='Z' | 'a'..='z' | '\u{00C0}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}')
}

fn is_latin_prose_word(token: &str) -> bool {
    if token.contains('/')
        || token.contains('\\')
        || token.contains('_')
        || token.contains("::")
        || token.contains('@')
        || token.contains('=')
    {
        return false;
    }
    let trimmed = token.trim_matches(|c: char| c.is_ascii_punctuation() || matches!(c, '“' | '”' | '‘' | '’'));
    if trimmed.is_empty() {
        return false;
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !is_latin_letter(first) {
        return false;
    }
    let mut len = 1usize;
    let mut has_lower = first.is_lowercase();
    let mut has_internal_upper = false;
    for c in chars {
        if !is_latin_letter(c) && c != '\'' && c != '’' {
            return false;
        }
        len += 1;
        if c.is_lowercase() {
            has_lower = true;
        } else if c.is_uppercase() {
            has_internal_upper = true;
        }
    }
    // Reject CamelCase identifiers and ALL-CAPS acronyms (e.g., QualityGate, JSON).
    if has_internal_upper {
        return false;
    }
    if len >= 2 && !has_lower {
        return false;
    }
    len >= 2 || matches!(trimmed, "I" | "a" | "A")
}

pub(crate) fn classify_user_language(text: &str) -> LanguageDetection {
    let cleaned = strip_code_spans(text);
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut han = 0usize;
    let mut thai = 0usize;
    for c in cleaned.chars() {
        if is_kana(c) {
            kana += 1;
        } else if is_hangul(c) {
            hangul += 1;
        } else if is_han(c) {
            han += 1;
        } else if is_thai(c) {
            thai += 1;
        }
    }
    let latin_prose_words = cleaned
        .split_whitespace()
        .filter(|token| is_latin_prose_word(token))
        .count();

    if kana >= 2 || (kana >= 1 && han >= 1) {
        LanguageDetection::Known("日本語 (Japanese)")
    } else if hangul >= 2 {
        LanguageDetection::Known("한국어 (Korean)")
    } else if han >= 2 || (han >= 1 && latin_prose_words <= 2) {
        LanguageDetection::Known("中文 (Chinese)")
    } else if thai >= 3 {
        LanguageDetection::Known("ไทย (Thai)")
    } else if latin_prose_words >= 4 {
        LanguageDetection::OtherClearProse
    } else {
        LanguageDetection::Ambiguous
    }
}

/// Detect the user's preferred non-Latin interaction language from user-authored
/// texts ordered from highest priority (latest user message) to lowest (task goal).
/// Returns `None` when the latest clear user prose is Latin/English or undetermined.
pub(crate) fn detect_user_language<'a>(
    texts: impl IntoIterator<Item = &'a str>,
) -> Option<&'static str> {
    for text in texts {
        match classify_user_language(text) {
            LanguageDetection::Known(lang) => return Some(lang),
            LanguageDetection::OtherClearProse => return None,
            LanguageDetection::Ambiguous => continue,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_chinese_even_with_heavy_code_paths_and_identifiers() {
        assert_eq!(
            detect_user_language(["把 crates/polaris-runtime/src/qa.rs 里的 QualityGate 改一下"]),
            Some("中文 (Chinese)")
        );
        assert_eq!(
            detect_user_language(["修一下 `cargo test`"]),
            Some("中文 (Chinese)")
        );
        assert_eq!(detect_user_language(["继续"]), Some("中文 (Chinese)"));
        assert_eq!(detect_user_language(["好"]), Some("中文 (Chinese)"));
    }

    #[test]
    fn ignores_non_latin_code_spans_inside_english_requests() {
        assert_eq!(
            detect_user_language(["Fix the bug where `format!(\"工作副本：{}\", path)` panics."]),
            None
        );
        assert_eq!(
            detect_user_language(["Check this snippet:\n```rust\nlet s = \"子任务未交付\";\n```\nPlease keep it clean."]),
            None
        );
    }

    #[test]
    fn falls_back_across_ambiguous_followups_and_respects_language_switch() {
        // Short follow-up like "ok" or "cargo test" inherits the task's Chinese goal.
        assert_eq!(
            detect_user_language(["ok", "优化：模型间交互语言"]),
            Some("中文 (Chinese)")
        );
        assert_eq!(
            detect_user_language(["cargo test", "优化：模型间交互语言"]),
            Some("中文 (Chinese)")
        );
        // An explicit multi-word English follow-up does not force Chinese.
        assert_eq!(
            detect_user_language([
                "Please answer this follow-up in English and summarize the diff.",
                "优化：模型间交互语言",
            ]),
            None
        );
        // Switching from English goal to Chinese follow-up selects Chinese.
        assert_eq!(
            detect_user_language(["后续都用中文回复，看一下 qa.rs", "Fix the bug in qa.rs"]),
            Some("中文 (Chinese)")
        );
    }

    #[test]
    fn distinguishes_japanese_and_korean_from_chinese() {
        assert_eq!(
            detect_user_language(["テストを修正してください"]),
            Some("日本語 (Japanese)")
        );
        assert_eq!(
            detect_user_language(["테스트를 수정해 주세요"]),
            Some("한국어 (Korean)")
        );
    }
}
