//! Shared credential redaction; independent of memory and conversation policy.
use crate::{util::scrub, Store};

impl Store {
    pub async fn redact(&self, input: &str) -> String {
        redact_with_secrets(input, self.cached_secrets().await.as_deref())
    }

    pub(crate) async fn cached_secrets(&self) -> Option<Vec<String>> {
        const TTL: std::time::Duration = std::time::Duration::from_secs(5);
        if let Ok(cache) = self.secret_cache.lock() {
            if cache.loaded_at.is_some_and(|at| at.elapsed() < TTL) {
                return cache.values.clone();
            }
        }
        let dir = self.credentials_dir.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            polaris_plugin_sdk::credentials::redaction_values(&dir)
        }).await.ok().and_then(|result| result.ok());
        if let Ok(mut cache) = self.secret_cache.lock() {
            cache.loaded_at = Some(std::time::Instant::now());
            cache.values = loaded.clone();
        }
        loaded
    }
}

pub fn redact_with_secrets(input: &str, secrets: Option<&[String]>) -> String {
    let Some(secrets) = secrets else {
        return "[REDACTED: credential store unreadable]".into();
    };
    let mut out = scrub(input);
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret) {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
}
