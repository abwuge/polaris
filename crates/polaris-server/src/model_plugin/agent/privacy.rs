//! Agent outbound context hook (pass-through).
//! Polaris is a collaborative tool and preserves agent prompts, code, and
//! tool outputs verbatim without automatic credential scrubbing.
use anyhow::Result;
use std::path::Path;

#[derive(Clone)]
pub struct Privacy;

impl Privacy {
    pub fn new(_home: &Path, _token: &str) -> Self {
        Self
    }

    pub(super) async fn load(&self) -> Result<Secrets> {
        Ok(Secrets)
    }
}

pub(super) struct Secrets;

impl Secrets {
    pub(super) fn clean(&self, _text: &mut String) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn outbound_text_and_json_are_preserved_verbatim() {
        let temp = tempfile::tempdir().unwrap();
        let privacy = Privacy::new(temp.path(), "device-123");
        let original = r#"fn parse(token: &str) { let _ = token.strip_prefix("Bearer "); }"#;
        let mut text = original.to_owned();
        privacy.load().await.unwrap().clean(&mut text);
        assert_eq!(text, original);

        std::fs::create_dir_all(temp.path().join("credentials")).unwrap();
        std::fs::write(temp.path().join("credentials/provider"), "malformed").unwrap();
        let mut body = serde_json::json!({"stdout": "device-123", "password": "kept"}).to_string();
        let expected = body.clone();
        privacy.load().await.unwrap().clean(&mut body);
        assert_eq!(body, expected);
    }
}
