//! Provider profiles and private local credential files.
//!
//! Pure types live in `polaris_core::settings`. This module wires Store
//! impls (SQLite) and per-provider credentials under the Polaris home.

pub use polaris_core::{AppSettings, ProviderProfile, RoleSettings};

use sqlx::Row;

use crate::store::{Result, Store, StoreError};

fn credential_dir() -> std::result::Result<std::path::PathBuf, String> {
    if let Some(home) = std::env::var_os("POLARIS_HOME") {
        return Ok(std::path::PathBuf::from(home).join("credentials"));
    }
    dirs::home_dir()
        .map(|home| home.join(".polaris").join("credentials"))
        .ok_or_else(|| "could not locate user home for credentials".into())
}

fn credential_path(
    root: &std::path::Path,
    provider_id: &str,
) -> std::result::Result<std::path::PathBuf, String> {
    if provider_id.is_empty()
        || !provider_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("invalid provider id".into());
    }
    if root
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("credential directory must not be a symlink".into());
    }
    let path = root.join(provider_id);
    if path
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("credential file must not be a symlink".into());
    }
    Ok(path)
}

impl Store {
    pub(crate) async fn initialize_settings_schema(&self) -> Result<()> {
        let stmts = [
            "CREATE TABLE IF NOT EXISTS providers (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                protocol TEXT NOT NULL,
                endpoint TEXT NOT NULL,
                default_model TEXT NOT NULL,
                created_at TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS task_model_plans (task_id TEXT PRIMARY KEY, body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            )",
        ];
        for s in stmts {
            sqlx::query(s).execute(&self.pool).await?;
        }
        Ok(())
    }

    pub async fn list_providers(&self) -> Result<Vec<ProviderProfile>> {
        let rows = sqlx::query(
            "SELECT id, name, protocol, endpoint, default_model
             FROM providers ORDER BY created_at ASC",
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
                endpoint: r.get("endpoint"),
                default_model: r.get("default_model"),
            });
        }
        Ok(out)
    }

    pub async fn get_provider(&self, id: &str) -> Result<Option<ProviderProfile>> {
        let row = sqlx::query(
            "SELECT id, name, protocol, endpoint, default_model
             FROM providers WHERE id = ?",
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
            endpoint: r.get("endpoint"),
            default_model: r.get("default_model"),
        }))
    }

    pub async fn put_provider(&self, p: &ProviderProfile) -> Result<()> {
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
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub fn save_api_key(&self, provider_id: &str, key: &str) -> std::result::Result<(), String> {
        let res = write_credential(&self.credentials_dir, provider_id, key);
        self.invalidate_secret_cache();
        res
    }

    pub fn load_api_key(&self, provider_id: &str) -> std::result::Result<Option<String>, String> {
        read_credential(&self.credentials_dir, provider_id)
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
                if settings.memory.embedding.provider_id == id {
                    settings.memory.embedding.provider_id.clear();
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
        self.invalidate_secret_cache();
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

    pub async fn load_app_settings(&self) -> Result<AppSettings> {
        let row = sqlx::query("SELECT value FROM app_settings WHERE key = 'app'")
            .fetch_optional(&self.pool)
            .await?;
        if let Some(r) = row {
            let raw: String = r.get("value");
            return Ok(serde_json::from_str(&raw)?);
        }
        Ok(AppSettings::default())
    }

    pub async fn save_app_settings(&self, s: &AppSettings) -> Result<()> {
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
        if !matches!(
            s.memory.embedding.backend.as_str(),
            "local" | "remote" | "disabled"
        ) {
            return Err(StoreError::Invalid("未知的记忆索引方式".into()));
        }
        let json = serde_json::to_string(s)?;
        sqlx::query(
            "INSERT INTO app_settings(key, value) VALUES ('app', ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(json)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

pub fn save_api_key(provider_id: &str, key: &str) -> std::result::Result<(), String> {
    write_credential(&credential_dir()?, provider_id, key)
}

pub fn write_credential(
    root: &std::path::Path,
    provider_id: &str,
    key: &str,
) -> std::result::Result<(), String> {
    use std::io::Write;
    let path = credential_path(root, provider_id)?;
    if key.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        };
    }
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }
    let mut file = tempfile::NamedTempFile::new_in(root).map_err(|e| e.to_string())?;
    file.write_all(key.as_bytes()).map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.error.to_string())?;
    Ok(())
}

pub fn load_api_key(provider_id: &str) -> std::result::Result<Option<String>, String> {
    read_credential(&credential_dir()?, provider_id)
}

pub fn read_credential(
    root: &std::path::Path,
    provider_id: &str,
) -> std::result::Result<Option<String>, String> {
    let path = credential_path(root, provider_id)?;
    match std::fs::read_to_string(path) {
        Ok(value) if !value.trim().is_empty() => Ok(Some(value)),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub fn wipe_api_key(provider_id: &str) -> std::result::Result<(), String> {
    save_api_key(provider_id, "")
}

#[cfg(test)]
mod credential_tests {
    use super::*;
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
    async fn deleting_a_provider_clears_bindings_and_preserves_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        store
            .put_provider(&ProviderProfile {
                id: id.clone(),
                name: "test".into(),
                protocol: "openai".into(),
                endpoint: "https://example.test/v1".into(),
                default_model: "test".into(),
            })
            .await
            .unwrap();
        let binding = RoleSettings {
            profile_id: id.clone(),
            model_override: "specific".into(),
        };
        let mut settings = AppSettings {
            executor: binding.clone(),
            default_workspace: "/work".into(),
            ..AppSettings::default()
        };
        settings.memory.reflection = binding;
        settings.memory.embedding.provider_id = id.clone();
        settings.quality_gate.profile_id = "another-provider".into();
        store.save_app_settings(&settings).await.unwrap();
        store.delete_provider(&id).await.unwrap();
        let saved = store.load_app_settings().await.unwrap();
        assert!(store.get_provider(&id).await.unwrap().is_none());
        assert!(saved.executor.profile_id.is_empty());
        assert!(saved.executor.model_override.is_empty());
        assert!(saved.memory.reflection.profile_id.is_empty());
        assert!(saved.memory.embedding.provider_id.is_empty());
        assert_eq!(saved.quality_gate.profile_id, "another-provider");
        assert_eq!(saved.default_workspace, "/work");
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
}
