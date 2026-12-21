//! Provider profiles and private local credential files.
//!
//! Pure types live in `polaris_core::settings`. This module wires Store
//! impls (SQLite) and per-provider credentials under the Polaris home.

pub use polaris_core::{AppSettings, ProviderProfile, RoleSettings};

use sqlx::Row;

use crate::store::{Result, Store, StoreError};

use polaris_plugin_sdk::credentials::write_credential;

pub(crate) fn validate_remote_embedding_endpoint(
    raw: &str,
) -> std::result::Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| "远程向量 Endpoint URL 无效")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("远程向量 Endpoint 不允许在 URL 中内嵌凭据");
    }
    let Some(host) = parsed.host_str() else {
        return Err("远程向量 Endpoint 缺少主机名");
    };
    let host_unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let is_loopback = host_unbracketed.eq_ignore_ascii_case("localhost")
        || host_unbracketed
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match parsed.scheme() {
        "https" => Ok(trimmed.to_owned()),
        "http" if is_loopback => Ok(trimmed.to_owned()),
        _ => Err("远程向量 Endpoint 仅允许 https:// 或本机回环 http:// 地址"),
    }
}

impl Store {
    pub(crate) async fn initialize_settings_schema(
        pool: &sqlx::SqlitePool,
    ) -> Result<polaris_core::ExecutionPolicySnapshot> {
        let stmts = [
            "CREATE TABLE IF NOT EXISTS providers (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                protocol TEXT NOT NULL,
                endpoint TEXT NOT NULL,
                default_model TEXT NOT NULL,
                created_at TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS provider_catalogs (
                provider_id TEXT PRIMARY KEY REFERENCES providers(id) ON DELETE CASCADE,
                url TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            )",
        ];
        for s in stmts {
            sqlx::query(s).execute(pool).await?;
        }
        match Self::read_app_settings(pool).await {
            Ok(settings) => Ok(polaris_core::ExecutionPolicySnapshot::from_settings(&settings)),
            // A damaged row must still be visible to GetSettings and repairable
            // via RestoreDefaultSettings. Never overwrite it at startup.
            Err(StoreError::Json(_) | StoreError::Invalid(_)) => Ok(Default::default()),
            Err(error) => Err(error),
        }
    }

    /// Snapshot once per operation, without querying SQLite on hot paths.
    pub fn tuning(&self) -> polaris_core::RuntimeTuning {
        *self.tuning.borrow()
    }

    pub fn subscribe_tuning(&self) -> tokio::sync::watch::Receiver<polaris_core::RuntimeTuning> {
        self.tuning.subscribe()
    }

    pub async fn list_providers(&self) -> Result<Vec<ProviderProfile>> {
        let rows = sqlx::query(
            "SELECT id, name, protocol, endpoint, default_model, url
             FROM providers LEFT JOIN provider_catalogs ON provider_id = id ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let proto_str: String = r.get("protocol");
            out.push(ProviderProfile {
                id: r.get("id"),
                name: r.get("name"),
                protocol: proto_str,
                model_catalog_url: r.get("url"), endpoint: r.get("endpoint"),
                default_model: r.get("default_model"),
            });
        }
        Ok(out)
    }

    pub async fn get_provider(&self, id: &str) -> Result<Option<ProviderProfile>> {
        let row = sqlx::query(
            "SELECT id, name, protocol, endpoint, default_model, url
             FROM providers LEFT JOIN provider_catalogs ON provider_id = id WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = row else { return Ok(None) };
        let proto_str: String = r.get("protocol");
        Ok(Some(ProviderProfile {
            id: r.get("id"),
            name: r.get("name"),
            protocol: proto_str,
            model_catalog_url: r.get("url"), endpoint: r.get("endpoint"),
            default_model: r.get("default_model"),
        }))
    }

    pub async fn put_provider(&self, p: &ProviderProfile) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO providers(id, name, protocol, endpoint, default_model, created_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               protocol = excluded.protocol,
               endpoint = excluded.endpoint,
               default_model = excluded.default_model",
        )
        .bind(&p.id)
        .bind(&p.name)
        .bind(p.protocol.as_str())
        .bind(&p.endpoint)
        .bind(&p.default_model)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&mut *tx)
        .await?;
        if let Some(url) = &p.model_catalog_url {
            sqlx::query("INSERT INTO provider_catalogs(provider_id, url) VALUES (?, ?)
                         ON CONFLICT(provider_id) DO UPDATE SET url = excluded.url")
                .bind(&p.id).bind(url).execute(&mut *tx).await?;
        } else {
            sqlx::query("DELETE FROM provider_catalogs WHERE provider_id = ?")
                .bind(&p.id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_provider(&self, id: &str) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let saved: Option<String> =
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key='app'")
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(saved) = saved {
            if let Ok(mut settings) = serde_json::from_str::<AppSettings>(&saved) {
                for role in [
                    &mut settings.executor,
                    &mut settings.quality_gate,
                    &mut settings.tech_director,
                    &mut settings.memory.reflection,
                ] {
                    if role.profile_id == id {
                        *role = RoleSettings::default();
                    }
                }
                if settings.primary_provider == id {
                    settings.primary_provider.clear();
                }
                if settings.memory.embedding.remote.credential_id == id {
                    settings.memory.embedding.remote.credential_id.clear();
                }
                sqlx::query("UPDATE app_settings SET value=? WHERE key='app'")
                    .bind(serde_json::to_string(&settings)?)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        sqlx::query("DELETE FROM providers WHERE id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        write_credential(&self.credentials_dir, id, "").map_err(StoreError::Invalid)?;
        self.invalidate_secret_cache().await;
        Ok(())
    }

    pub async fn set_primary_model(&self, provider_id: &str, model: &str) -> Result<()> {
        if model.trim().is_empty() {
            return Err(StoreError::Invalid("请选择主模型".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let saved: Option<String> =
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key='app'")
                .fetch_optional(&mut *tx)
                .await?;
        let mut settings: AppSettings = saved
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let result = sqlx::query("UPDATE providers SET default_model=? WHERE id=?")
            .bind(model.trim())
            .bind(provider_id)
            .execute(&mut *tx)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StoreError::Invalid("模型连接已移除".into()));
        }
        settings.primary_provider = provider_id.to_owned();
        sqlx::query("INSERT INTO app_settings(key,value) VALUES('app',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value")
            .bind(serde_json::to_string(&settings)?).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn set_ignore_cross_service_switch_warning(&self, ignore: bool) -> Result<()> {
        let _writer = self.settings_writer.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let saved: Option<String> =
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key='app'")
                .fetch_optional(&mut *tx)
                .await?;
        let mut settings: AppSettings = saved
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        settings.ignore_cross_service_switch_warning = ignore;
        sqlx::query("INSERT INTO app_settings(key,value) VALUES('app',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value")
            .bind(serde_json::to_string(&settings)?)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn load_app_settings(&self) -> Result<AppSettings> {
        Self::read_app_settings(&self.pool).await
    }

    async fn read_app_settings(pool: &sqlx::SqlitePool) -> Result<AppSettings> {
        let row = sqlx::query("SELECT value FROM app_settings WHERE key = 'app'")
            .fetch_optional(pool)
            .await?;
        if let Some(r) = row {
            let raw: String = r.get("value");
            let settings: AppSettings = serde_json::from_str(&raw)?;
            settings.validate_tuning().map_err(StoreError::Invalid)?;
            return Ok(settings);
        }
        Ok(AppSettings::default())
    }

    pub async fn save_app_settings(&self, s: &AppSettings) -> Result<()> {
        s.validate_tuning().map_err(StoreError::Invalid)?;
        if s.context.keep_recent_steps == 0 || s.context.trigger_bytes == Some(0) {
            return Err(StoreError::Invalid(
                "压缩触发长度和保留步数必须大于 0".into(),
            ));
        }
        if [
            s.task_budget.max_tokens,
            s.task_budget.max_wall_clock_secs,
            s.task_budget.max_steps,
        ]
        .contains(&Some(0))
        {
            return Err(StoreError::Invalid(
                "任务限额必须大于 0；留空表示不设限".into(),
            ));
        }
        if s.autonomous.daily_token_budget == Some(0) {
            return Err(StoreError::Invalid(
                "每日自主 token 上限必须大于 0；留空表示不设限".into(),
            ));
        }
        let mut normalized = s.clone();
        if let Some(raw_url) = s.autonomous.notification_webhook_url.as_deref() {
            normalized.autonomous.notification_webhook_url =
                polaris_core::validate_notification_webhook_url(raw_url)
                    .map_err(|msg| StoreError::Invalid(msg.into()))?;
        }
        if s.memory.reflection_max_tokens == Some(0) || s.memory.reflection_timeout_secs == 0 {
            return Err(StoreError::Invalid("反思输出上限和超时必须大于 0".into()));
        }
        if s.memory.reflection_daily_tokens.is_some_and(|max| max > 0)
            && s.memory.reflection_max_tokens.is_none()
        {
            return Err(StoreError::Invalid(
                "设置每日反思限额时，请同时填写单次输出上限，用于请求失败时预留用量".into(),
            ));
        }
        if s.memory.embedding.provider.as_ref().is_some_and(|id| id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')) {
            return Err(StoreError::Invalid("未知的记忆向量 Provider ID".into()));
        }
        normalized.memory.embedding.remote.endpoint =
            validate_remote_embedding_endpoint(&s.memory.embedding.remote.endpoint)
                .map_err(|msg| StoreError::Invalid(msg.into()))?;
        if s.files.max_file_mib == 0 || s.files.max_file_mib > polaris_core::FileSettings::MAX_FILE_MIB_LIMIT {
            return Err(StoreError::Invalid(format!(
                "Single file size limit must be between 1 and {} MiB",
                polaris_core::FileSettings::MAX_FILE_MIB_LIMIT
            )));
        }
        if s.files.max_files == 0 || s.files.max_files > polaris_core::FileSettings::MAX_FILES_LIMIT {
            return Err(StoreError::Invalid(format!(
                "Max files per delivery must be between 1 and {}",
                polaris_core::FileSettings::MAX_FILES_LIMIT
            )));
        }
        if s.files.max_total_mib < s.files.max_file_mib
            || s.files.max_total_mib > polaris_core::FileSettings::MAX_TOTAL_MIB_LIMIT
        {
            return Err(StoreError::Invalid(format!(
                "Total delivery size limit must be between {} and {} MiB",
                s.files.max_file_mib,
                polaris_core::FileSettings::MAX_TOTAL_MIB_LIMIT
            )));
        }
        let json = serde_json::to_string(&normalized)?;
        // Publish in SQLite commit order even if two clients save together.
        let _writer = self.settings_writer.lock().await;
        sqlx::query(
            "INSERT INTO app_settings(key, value) VALUES ('app', ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(json)
        .execute(&self.pool)
        .await?;
        self.publish_policy_snapshot(&normalized);
        self.notify_memory_work();
        Ok(())
    }
}

#[cfg(test)]
mod credential_tests {
    use polaris_plugin_sdk::credentials::{read_credential, write_credential};
    #[test]
    fn private_credentials_round_trip_replace_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("credentials");
        assert!(read_credential(&root, "test").unwrap().is_none());
        write_credential(&root, "test", "test-secret").unwrap();
        assert_eq!(
            read_credential(&root, "test").unwrap().unwrap(),
            "test-secret"
        );
        write_credential(&root, "test", "replacement").unwrap();
        assert_eq!(
            read_credential(&root, "test").unwrap().unwrap(),
            "replacement"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(root.join("test"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        write_credential(&root, "test", "").unwrap();
        assert!(read_credential(&root, "test").unwrap().is_none());
        assert!(write_credential(&root, "../escape", "x").is_err());
    }
    #[cfg(unix)]
    #[test]
    fn credential_symlinks_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("target"), "original").unwrap();
        std::os::unix::fs::symlink(dir.path().join("target"), dir.path().join("test")).unwrap();
        assert!(write_credential(dir.path(), "test", "replacement").is_err());
        assert!(read_credential(dir.path(), "test").is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("target")).unwrap(),
            "original"
        );
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[tokio::test]
    async fn catalog_url_tracks_provider_updates_and_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let mut profile = ProviderProfile {
            id: "api".into(), name: "Gateway".into(), protocol: "openai".into(),
            endpoint: "https://example.test/v1".into(), default_model: "test".into(),
            model_catalog_url: None,
        };
        for url in [None, Some("https://example.test/catalog?v=1"), None, Some("https://example.test/models")] {
            profile.model_catalog_url = url.map(str::to_owned);
            store.put_provider(&profile).await.unwrap();
            assert_eq!(store.list_providers().await.unwrap()[0].model_catalog_url, profile.model_catalog_url);
            assert_eq!(store.get_provider("api").await.unwrap().unwrap().model_catalog_url, profile.model_catalog_url);
        }
        store.delete_provider("api").await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM provider_catalogs").fetch_one(&store.pool).await.unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn deleting_a_provider_clears_bindings_and_preserves_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        store
            .put_provider(&ProviderProfile {
                id: id.clone(),
                name: "test".into(),
                protocol: "openai".into(),
                model_catalog_url: None, endpoint: "https://example.test/v1".into(),
                default_model: "test".into(),
            })
            .await
            .unwrap();
        let binding = RoleSettings {
            reasoning_effort: None,
            profile_id: id.clone(),
            model_override: "specific".into(),
        };
        let mut settings = AppSettings {
            executor: binding.clone(),
            default_workspace: "/work".into(),
            ..AppSettings::default()
        };
        settings.memory.reflection = binding;
        settings.memory.embedding.remote.credential_id = id.clone();
        settings.quality_gate.profile_id = "another-provider".into();
        store.save_app_settings(&settings).await.unwrap();
        store.delete_provider(&id).await.unwrap();
        let saved = store.load_app_settings().await.unwrap();
        assert!(store.get_provider(&id).await.unwrap().is_none());
        assert!(saved.executor.profile_id.is_empty());
        assert!(saved.executor.model_override.is_empty());
        assert!(saved.memory.reflection.profile_id.is_empty());
        assert!(saved.memory.embedding.remote.credential_id.is_empty());
        assert_eq!(saved.quality_gate.profile_id, "another-provider");
        assert_eq!(saved.default_workspace, "/work");
    }

    #[tokio::test]
    async fn runtime_tuning_is_live_persistent_and_validated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("polaris.db");
        let store = Store::open(&path).await.unwrap();
        let observer = store.clone();
        let mut settings = AppSettings::default();
        assert_eq!(observer.tuning(), settings.tuning);
        settings.tuning.command_timeout_secs = 37;
        settings.tuning.db_connections = 3;
        settings.tuning.db_lock_timeout_ms = 1_234;
        settings.tuning.prompt_profile = polaris_core::PromptProfile::Gemini;
        store.save_app_settings(&settings).await.unwrap();
        assert_eq!(observer.tuning(), settings.tuning);
        let mut invalid = settings.clone();
        invalid.tuning.command_timeout_secs = 0;
        assert!(store.save_app_settings(&invalid).await.is_err());
        assert_eq!(observer.tuning(), settings.tuning);
        let reopened = Store::open(&path).await.unwrap();
        assert_eq!(reopened.tuning(), settings.tuning);
        assert_eq!(reopened.pool.options().get_max_connections(), 3);
        let lock_wait: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_one(&reopened.pool).await.unwrap();
        assert_eq!(lock_wait, 1_234);
        assert_eq!(reopened.load_app_settings().await.unwrap().tuning, settings.tuning);
        reopened.save_app_settings(&AppSettings::default()).await.unwrap();
        assert_eq!(reopened.tuning(), polaris_core::RuntimeTuning::default());
    }

    #[tokio::test]
    async fn invalid_execution_settings_do_not_replace_saved_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let defaults = AppSettings::default();
        store.save_app_settings(&defaults).await.unwrap();
        let mut invalid = defaults.clone();
        invalid.task_budget.max_steps = Some(0);
        assert!(store.save_app_settings(&invalid).await.is_err());
        invalid = defaults.clone();
        invalid.memory.reflection_daily_tokens = Some(1000);
        assert!(store.save_app_settings(&invalid).await.is_err());
        invalid = defaults.clone();
        invalid.context.keep_recent_steps = 0;
        assert!(store.save_app_settings(&invalid).await.is_err());
        assert_eq!(
            serde_json::to_value(store.load_app_settings().await.unwrap()).unwrap(),
            serde_json::to_value(defaults).unwrap()
        );
    }

    #[tokio::test]
    async fn saved_settings_errors_are_not_replaced_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let defaults = serde_json::to_value(AppSettings::default()).unwrap();
        assert_eq!(
            serde_json::to_value(store.load_app_settings().await.unwrap()).unwrap(),
            defaults
        );
        store
            .save_app_settings(&AppSettings::default())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(store.load_app_settings().await.unwrap()).unwrap(),
            defaults
        );
        for invalid in ["{", "{}"] {
            sqlx::query("UPDATE app_settings SET value=? WHERE key='app'")
                .bind(invalid)
                .execute(&store.pool)
                .await
                .unwrap();
            assert!(matches!(
                store.load_app_settings().await,
                Err(StoreError::Json(_))
            ));
        }
    }

    #[tokio::test]
    async fn save_app_settings_validates_remote_embedding_endpoint_scheme() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();

        for allowed in [
            "",
            "https://api.example.com/v1",
            "http://127.0.0.1:8080/v1",
            "http://localhost:11434/v1",
            "http://[::1]:8080/v1",
        ] {
            let mut settings = AppSettings::default();
            settings.memory.embedding.remote.endpoint = allowed.into();
            store
                .save_app_settings(&settings)
                .await
                .unwrap_or_else(|e| panic!("expected {allowed:?} to be allowed: {e}"));
        }

        for rejected in [
            "http://api.example.com/v1",
            "http://169.254.169.254/latest",
            "file:///etc/passwd",
            "ftp://example.com/v1",
            "https://user:pass@example.com/v1",
            "not a url",
        ] {
            let mut settings = AppSettings::default();
            settings.memory.embedding.remote.endpoint = rejected.into();
            assert!(
                store.save_app_settings(&settings).await.is_err(),
                "expected {rejected:?} to be rejected"
            );
        }
    }
}
