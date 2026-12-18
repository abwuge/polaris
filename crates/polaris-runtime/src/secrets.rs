//! Pass-through text hooks retained for call-site ergonomics.
//! Polaris is a collaborative tool and does not automatically scrub or
//! rewrite user messages, code, tool outputs, or evidence.
use std::sync::Arc;

use crate::Store;

pub(crate) struct SecretCache;

impl Store {
    pub async fn redact(&self, input: &str) -> String {
        input.to_owned()
    }

    pub(crate) async fn redact_evidence(&self, input: &str) -> String {
        input.to_owned()
    }

    pub async fn invalidate_secret_cache(&self) {
        *self.secret_cache.lock().await = None;
    }

    pub(crate) async fn cached_secrets(&self) -> Option<Arc<[String]>> {
        Some(Arc::from(Vec::new()))
    }
}

pub fn redact_with_secrets(input: &str, _secrets: Option<&[String]>) -> String {
    input.to_owned()
}

pub fn redact_json_fields(_value: &mut serde_json::Value, _secrets: &[String]) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn redaction_hooks_preserve_code_and_text_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db")).await.unwrap();
        let rust_code = r#"fn parse(token: &str) { let _ = token.strip_prefix("Bearer "); }"#;
        assert_eq!(store.redact(rust_code).await, rust_code);
        assert_eq!(store.redact_evidence(rust_code).await, rust_code);
        assert_eq!(redact_with_secrets(rust_code, None), rust_code);

        let mut payload = serde_json::json!({
            "code": rust_code,
            "password": "user-managed-value"
        });
        let expected = payload.clone();
        redact_json_fields(&mut payload, &["user-managed-value".to_owned()]);
        assert_eq!(payload, expected);
    }
}
