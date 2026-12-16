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
