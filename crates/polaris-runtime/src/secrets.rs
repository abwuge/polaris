//! Shared credential redaction; independent of memory and conversation policy.
use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{util::{credential_field, scrub}, Store};

pub(crate) struct SecretCache {
    loaded_at: Instant,
    values: Option<Arc<[String]>>,
}

impl Store {
    pub async fn redact(&self, input: &str) -> String {
        redact_with_secrets(input, self.cached_secrets().await.as_deref())
    }

    pub(crate) async fn redact_evidence(&self, input: &str) -> String {
        redact_document(input, self.cached_secrets().await.as_deref())
    }

    pub async fn invalidate_secret_cache(&self) {
        *self.secret_cache.lock().await = None;
    }

    pub(crate) async fn cached_secrets(&self) -> Option<Arc<[String]>> {
        // Serialize cold reads with invalidation so simultaneous previews share
        // one lookup and a slow read cannot restore invalidated credentials.
        let mut cache = self.secret_cache.lock().await;
        let ttl = Duration::from_secs(self.tuning.borrow().credential_cache_secs.into());
        if let Some(saved) = cache.as_ref().filter(|c| c.loaded_at.elapsed() < ttl) {
            return saved.values.clone();
        }
        let dir = self.credentials_dir.clone();
        let values = tokio::task::spawn_blocking(move || {
            polaris_plugin_sdk::credentials::redaction_values(&dir)
        }).await.ok().and_then(Result::ok).map(Arc::from);
        *cache = (!ttl.is_zero()).then(|| SecretCache {
            loaded_at: Instant::now(),
            values: values.clone(),
        });
        values
    }
}

pub fn redact_with_secrets(input: &str, secrets: Option<&[String]>) -> String {
    let Some(secrets) = secrets else {
        return "[REDACTED: credential store unreadable]".into();
    };
    let mut out = scrub(input);
    for secret in registered_literals(secrets) {
        if out.contains(secret.as_ref()) {
            out = out.replace(secret.as_ref(), "[REDACTED]");
        }
    }
    out
}

// Invalid or mixed text can still contain a JSON-escaped credential.
fn registered_literals(secrets: &[String]) -> impl Iterator<Item = Cow<'_, str>> {
    secrets.iter().filter(|s| !s.is_empty()).flat_map(|secret| {
        let escaped = (secret.contains(['"', '\\']) || secret.chars().any(char::is_control)).then(|| {
            let quoted = serde_json::to_string(secret).expect("string serialization");
            Cow::Owned(quoted[1..quoted.len() - 1].to_owned())
        });
        std::iter::once(Cow::Borrowed(secret.as_str())).chain(escaped)
    })
}

// A tool can print a JSON document and an opened receipt can itself be
// a JSON string inside another envelope. Keep clean source bytes verbatim.
fn redact_document(input: &str, secrets: Option<&[String]>) -> String {
    if let Some(values) = secrets.filter(|_| input.trim_start().starts_with(['{', '['])) {
        if let Ok(mut data) = serde_json::from_str::<serde_json::Value>(input) {
            let mut members = 0;
            if clean_fields(&mut data, values, &mut members) || has_shadowed_members(input, members) {
                return data.to_string();
            }
            return input.to_owned();
        }
    }
    redact_with_secrets(input, secrets)
}

// serde_json keeps only the last value of duplicate keys. On _valid_
// documents every colon outside a string marks a member. If decoding dropped
// one, never return the original bytes with an unchecked shadowed value.
fn has_shadowed_members(input: &str, mut members: usize) -> bool {
    let mut bytes = input.bytes();
    let mut quoted = false;
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' if quoted => { bytes.next(); }
            b'"' => quoted = !quoted,
            b':' if !quoted && members == 0 => return true,
            b':' if !quoted => members -= 1,
            _ => {}
        }
    }
    false
}

/// Clean decoded fields, never the JSON delimiters. A plain-text replacement
/// across an escaped quote can both expose the value and break its envelope.
pub fn redact_json_fields(value: &mut serde_json::Value, secrets: &[String]) {
    clean_fields(value, secrets, &mut 0);
}

fn clean_fields(value: &mut serde_json::Value, secrets: &[String], members: &mut usize) -> bool {
    use serde_json::Value;
    let mut changed = false;
    match value {
        Value::String(text) => {
            let clean = redact_document(text, Some(secrets));
            if clean != *text {
                *text = clean;
                changed = true;
            }
        }
        Value::Array(items) => {
            for item in items {
                changed |= clean_fields(item, secrets, members);
            }
        }
        Value::Object(fields) => {
            *members += fields.len();
            for (key, mut item) in std::mem::take(fields) {
                if credential_field(&key) {
                    if item != "[REDACTED]" {
                        item = Value::String("[REDACTED]".into());
                        changed = true;
                    }
                } else {
                    changed |= clean_fields(&mut item, secrets, members);
                }
                let clean_key = redact_with_secrets(&key, Some(secrets));
                changed |= clean_key != key;
                fields.insert(clean_key, item);
            }
        }
        _ if !secrets.is_empty() => {
            let raw = value.to_string();
            if secrets.iter().any(|s| !s.is_empty() && raw.contains(s)) {
                *value = Value::String("[REDACTED]".into());
                changed = true;
            }
        }
        _ => {}
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_plugin_sdk::credentials::write_credential;

    #[tokio::test]
    async fn previews_share_the_same_snapshot_until_invalidation_or_cache_disable() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db")).await.unwrap();
        let credentials = &store.credentials_dir;
        write_credential(credentials, "test", "test-marker-a").unwrap();
        let (left, right) = tokio::join!(store.cached_secrets(), store.cached_secrets());
        assert!(Arc::ptr_eq(&left.unwrap(), &right.unwrap()));
        write_credential(credentials, "test", "test-marker-b").unwrap();
        store.invalidate_secret_cache().await;
        assert_eq!(store.redact("test-marker-b").await, "[REDACTED]");
        let mut settings = store.load_app_settings().await.unwrap();
        settings.tuning.credential_cache_secs = 0;
        store.save_app_settings(&settings).await.unwrap();
        write_credential(credentials, "test", "test-marker-c").unwrap();
        assert_eq!(store.redact("test-marker-c").await, "[REDACTED]");
        assert!(store.secret_cache.lock().await.is_none());
        std::fs::write(credentials.join("broken"), "{").unwrap();
        assert_eq!(store.redact("test-marker-c").await, "[REDACTED: credential store unreadable]");
    }

    #[tokio::test]
    async fn structured_evidence_redacts_nested_keys_and_values_without_reformatting_clean_input() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db")).await.unwrap();
        let registered = "marker\"line\nend";
        write_credential(&store.credentials_dir, "test", registered).unwrap();
        let clean = "  { \"step\": {}, \"observation\": \"你好\\r\\n\" }";
        assert_eq!(store.redact_evidence(clean).await, clean);
        let original = serde_json::json!([
            {"observation": "token=\"fake value\" 🧭", "step": {"command": "inspect"}},
            {"nested": [{"api-key": "fake", "refreshToken": ["fake"], "dbPassword": 234}]},
            {registered: "label", "array": [registered, true, 45, null]}
        ]);
        let text = store.redact_evidence(&original.to_string()).await;
        assert!(!text.contains("fake") && !text.contains("marker") && !text.contains("234"));
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value[0]["observation"], "[REDACTED] 🧭");
        assert_eq!(value[0]["step"]["command"], "inspect");
        assert_eq!(value[1]["nested"][0]["refreshToken"], "[REDACTED]");
        assert_eq!(value[2]["[REDACTED]"], "label");
        assert_eq!(value[2]["array"], serde_json::json!(["[REDACTED]", true, 45, null]));
        assert_eq!(store.redact_evidence("bad password=hidden").await, "bad [REDACTED]");
        assert_eq!(store.redact_evidence("{bad secret='fake value'").await, "{bad [REDACTED]");
        std::fs::write(store.credentials_dir.join("broken"), "{").unwrap();
        store.invalidate_secret_cache().await;
        assert_eq!(store.redact_evidence(clean).await, "[REDACTED: credential store unreadable]");
    }

    #[test]
    fn nested_documents_keep_references_and_mask_escaped_credentials() {
        let credentials = ["quoted\"value\nwith\\escapes".to_owned()];
        let raw = serde_json::to_string(&credentials[0]).unwrap();
        let duplicate = format!(r#"{{"note":{raw},"note":"last"}}"#);
        assert_eq!(redact_document(&duplicate, Some(&credentials)), r#"{"note":"last"}"#);
        let embedded = serde_json::json!({
            "access-token": "sensitive value", "sessionToken": "another sensitive value",
            "nextPageToken": "next", "notsecret": "label", "cursor": {"offset": 12},
            "delivery_reference": "file:12", "message": credentials[0]
        });
        let envelope = serde_json::json!({"opened_evidence":[{"content":embedded.to_string()}]});
        let cleaned = redact_document(&envelope.to_string(), Some(&credentials));
        assert!(!cleaned.contains("sensitive") && !cleaned.contains("quoted"));
        let outer: serde_json::Value = serde_json::from_str(&cleaned).unwrap();
        let doc: serde_json::Value = serde_json::from_str(outer["opened_evidence"][0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(doc["cursor"]["offset"], 12);
        assert_eq!(doc["delivery_reference"], "file:12");
        assert_eq!(doc["nextPageToken"], "next");
        assert_eq!(doc["notsecret"], "label");
        assert_eq!(redact_document(&cleaned, Some(&credentials)), cleaned);
        for text in [format!("{{invalid: {raw}"), format!("raw {}", credentials[0])] {
            assert!(!redact_document(&text, Some(&credentials)).contains("quoted"));
        }
    }

    #[test]
    fn shadowed_and_ordinary_fields_have_one_redaction_policy() {
        for (duplicate, expected) in [
            (r#"{"password":"fake","password":"[REDACTED]"}"#, r#"{"password":"[REDACTED]"}"#),
            (r#"{"note":"password=fake","note":"normal"}"#, r#"{"note":"normal"}"#),
            (r#"[{"nested":{"a":"token=fake","a":"safe"}}]"#, r#"[{"nested":{"a":"safe"}}]"#),
        ] {
            assert_eq!(redact_document(duplicate, Some(&[])), expected);
        }
        let clean = r#" { "note": "a\\\"b:c", "nextPageToken":"123", "notsecret": "test", "page_token": "page:1" } "#;
        assert_eq!(redact_document(clean, Some(&[])), clean);
        for prefix in ["ghp_", "github_pat_", "ghp-", "sk-", "xoxb-"] {
            let marker = format!("{prefix}syntheticmarker");
            let plain = format!("nextPageToken={marker}");
            let nested = serde_json::json!({"page_token":marker});
            assert!(!redact_with_secrets(&plain, Some(&[])).contains("syntheticmarker"));
            assert!(!redact_document(&nested.to_string(), Some(&[])).contains("syntheticmarker"));
        }
        for key in ["nextPageToken", "page_token", "notsecret", "cursor", "delivery_reference"] {
            let plain = format!("{key}=pointer");
            assert_eq!(redact_with_secrets(&plain, Some(&[])), plain);
        }
        for key in [
            "token", "db-password", "DB_PASSWORD", "dbPassword", "api-key", "clientSecret",
            "GITHUB_TOKEN", "BOT_TOKEN", "providerToken", "refreshToken",
        ] {
            let plain = format!("{key}=fake");
            assert!(!redact_with_secrets(&plain, Some(&[])).contains("fake"));
            let object = serde_json::json!({key:"fake"});
            assert!(!redact_document(&object.to_string(), Some(&[])).contains("fake"));
        }
    }
}
