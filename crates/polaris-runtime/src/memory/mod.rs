//! Versioned memory storage and evidence.
mod store;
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
pub fn scrub(text: &str) -> String {
    use std::sync::OnceLock;
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    let re=PATTERN.get_or_init(||regex::Regex::new(r"(?i)(?:\b(?:sk|ghp|github_pat|xoxb|xoxp)-[A-Za-z0-9_\-]{12,}|\bBearer\s+[^\s\x22\x27]+|(?:api[_-]?key|password|secret|access[_-]?token|token)[\x22\x27]?\s*[:=]\s*[\x22\x27]?[^\s,\x22\x27]+)").unwrap());
    re.replace_all(text, "[REDACTED]").into_owned()
}
