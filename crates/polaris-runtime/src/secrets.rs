//! Shared credential redaction; independent of memory and conversation policy.
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{util::scrub, Store};

pub(crate) struct SecretCache {
    loaded_at: Instant,
    values: Option<Arc<[String]>>,
}

impl Store {
    pub async fn redact(&self, input: &str) -> String {
        redact_with_secrets(input, self.cached_secrets().await.as_deref())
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
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret) {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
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
}
