//! Per-session isolated `CLAUDE_CONFIG_DIR` and scratch working directory.
//! Keeps Claude Code strictly separated from `~/.claude` memory/projects and
//! from the real project workspace while supporting native `--resume` and
//! `--fork-session` snapshots.
use std::{
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use anyhow::{bail, ensure, Context, Result};
use polaris_plugin_sdk::llm::ModelId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const SESSION_META: &str = "session.json";
const CLAUDE_CONFIG_SUBDIR: &str = "claude-config";
const SCRATCH_SUBDIR: &str = "scratch";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedMeta {
    session_id: String,
    profile_id: String,
    model_id: String,
}

/// Write a hardened `settings.json` inside the isolated `CLAUDE_CONFIG_DIR` so
/// Claude Code never auto-writes local memory or auto-enables project MCP servers.
fn write_isolated_settings(config_dir: &Path) -> Result<()> {
    fs::create_dir_all(config_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(config_dir, fs::Permissions::from_mode(0o700));
    }
    let settings = json!({
        "autoMemoryEnabled": false,
        "enableAllProjectMcpServers": false,
        "disabledMcpjsonServers": ["*"]
    });
    let settings_path = config_dir.join("settings.json");
    let mut tmp = tempfile::NamedTempFile::new_in(config_dir)?;
    serde_json::to_writer_pretty(&mut tmp, &settings)?;
    tmp.flush()?;
    tmp.persist(settings_path).map_err(|e| e.error)?;
    Ok(())
}

/// Copy a regular (non-symlink) credentials file atomically into `config_dir/.credentials.json`
/// with `0o600` permissions from creation on Unix (avoiding any transient wider-mode window).
fn copy_credentials_file(source: &Path, config_dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(source)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Ok(());
    }
    let mut src = fs::File::open(source)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".credentials-").suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o600));
    }
    let mut tmp = builder.tempfile_in(config_dir)?;
    io::copy(&mut src, tmp.as_file_mut())?;
    tmp.flush()?;
    let dest = config_dir.join(".credentials.json");
    tmp.persist(dest).map_err(|e| e.error)?;
    Ok(())
}

/// When the user did not store an explicit API key in Polaris for this profile,
/// copy only `~/.claude/.credentials.json` (never `projects/`, `CLAUDE.md`, or
/// local memory files) so existing local Claude CLI OAuth login remains usable.
fn copy_local_credentials_only(config_dir: &Path) {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let source = home.join(".claude").join(".credentials.json");
    let _ = copy_credentials_file(&source, config_dir);
}

fn is_ephemeral_mcp_config(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|s| s.starts_with("polaris-mcp-") && s.ends_with(".json"))
}

fn key_hash(key: &str) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(key.as_bytes()) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn session_root(data_dir: &Path, key: &str) -> PathBuf {
    data_dir.join("sessions").join(key_hash(key))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        if is_ephemeral_mcp_config(&entry.file_name()) {
            continue;
        }
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

pub enum SessionDir {
    Persistent(PathBuf),
    Ephemeral(TempDir),
}

impl SessionDir {
    pub fn open_new(data_dir: &Path, key: &str, use_local_auth: bool) -> Result<Self> {
        let root = session_root(data_dir, key);
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        let dir = Self::Persistent(root);
        dir.prepare(use_local_auth)?;
        Ok(dir)
    }

    pub fn open_resume(
        data_dir: &Path,
        key: &str,
        profile_id: &str,
        use_local_auth: bool,
    ) -> Result<(Self, String)> {
        let root = session_root(data_dir, key);
        let meta_path = root.join(SESSION_META);
        let bytes = fs::read(&meta_path).context("找不到可恢复的 Claude Code 原生会话")?;
        let meta: PersistedMeta =
            serde_json::from_slice(&bytes).context("Claude Code 会话元数据损坏")?;
        ensure!(
            meta.profile_id == profile_id && !meta.session_id.trim().is_empty(),
            "Claude Code 原生会话与当前配置不匹配"
        );
        let dir = Self::Persistent(root);
        dir.prepare(use_local_auth)?;
        Ok((dir, meta.session_id))
    }

    pub fn open_ephemeral(use_local_auth: bool) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let dir = Self::Ephemeral(temp);
        dir.prepare(use_local_auth)?;
        Ok(dir)
    }

    pub fn root(&self) -> &Path {
        match self {
            Self::Persistent(path) => path,
            Self::Ephemeral(temp) => temp.path(),
        }
    }

    pub fn claude_config_dir(&self) -> PathBuf {
        self.root().join(CLAUDE_CONFIG_SUBDIR)
    }

    pub fn scratch_cwd(&self) -> PathBuf {
        self.root().join(SCRATCH_SUBDIR)
    }

    fn prepare(&self, use_local_auth: bool) -> Result<()> {
        fs::create_dir_all(self.scratch_cwd())?;
        let cfg = self.claude_config_dir();
        write_isolated_settings(&cfg)?;
        if use_local_auth {
            copy_local_credentials_only(&cfg);
        } else {
            let stale_creds = cfg.join(".credentials.json");
            match fs::remove_file(&stale_creds) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    pub fn save_session(&self, session_id: &str, profile_id: &str, model_id: &str) -> Result<()> {
        if session_id.trim().is_empty() {
            return Ok(());
        }
        let meta = PersistedMeta {
            session_id: session_id.to_owned(),
            profile_id: profile_id.to_owned(),
            model_id: model_id.to_owned(),
        };
        let path = self.root().join(SESSION_META);
        let mut tmp = tempfile::NamedTempFile::new_in(self.root())?;
        serde_json::to_writer(&mut tmp, &meta)?;
        tmp.flush()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }
}

struct SealedShared {
    session_id: String,
    profile_id: String,
    model: ModelId,
    config_dir: PathBuf,
}

/// Pins a sealed read-only Claude Code discovery session so parallel siblings
/// can clone its isolated `CLAUDE_CONFIG_DIR` and invoke `--resume <id> --fork-session`.
pub struct SharedProfile {
    root: TempDir,
    sealed: OnceLock<SealedShared>,
}

impl SharedProfile {
    pub fn new() -> Result<Self> {
        Ok(Self {
            root: tempfile::tempdir()?,
            sealed: OnceLock::new(),
        })
    }

    pub fn create(&self, use_local_auth: bool) -> Result<SessionDir> {
        let dir = SessionDir::Persistent(self.root.path().to_path_buf());
        dir.prepare(use_local_auth)?;
        Ok(dir)
    }

    pub fn publish(&self, session_id: String, profile_id: String, model: &ModelId) -> Result<()> {
        ensure!(
            !session_id.trim().is_empty(),
            "Claude Code 共同调查未返回原生会话标识"
        );
        let config_dir = self.root.path().join(CLAUDE_CONFIG_SUBDIR);
        self.sealed
            .set(SealedShared {
                session_id,
                profile_id,
                model: model.clone(),
                config_dir,
            })
            .map_err(|_| anyhow::anyhow!("共同调查快照已封存"))?;
        Ok(())
    }

    pub fn fork(
        &self,
        data_dir: &Path,
        key: &str,
        profile_id: &str,
        model: &ModelId,
        use_local_auth: bool,
    ) -> Result<(SessionDir, String)> {
        let Some(sealed) = self.sealed.get() else {
            bail!("共同调查尚未完成，无法分叉原生会话");
        };
        ensure!(
            sealed.profile_id == profile_id && sealed.model == *model,
            "共同调查快照与目标模型或思考强度不匹配"
        );
        let root = session_root(data_dir, key);
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        let target_cfg = root.join(CLAUDE_CONFIG_SUBDIR);
        let dir = SessionDir::Persistent(root.clone());
        let prepare_result = (|| -> Result<()> {
            copy_dir_recursive(&sealed.config_dir, &target_cfg)?;
            dir.prepare(use_local_auth)?;
            Ok(())
        })();
        if let Err(error) = prepare_result {
            let _ = fs::remove_dir_all(&root);
            return Err(error);
        }
        Ok((dir, sealed.session_id.clone()))
    }
}

pub fn forget(data_dir: &Path, key: &str) -> Result<()> {
    let root = session_root(data_dir, key);
    if root.exists() {
        fs::remove_dir_all(root)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_config_disables_auto_memory_and_supports_resume_and_fork() {
        let data = tempfile::tempdir().unwrap();
        let dir = SessionDir::open_new(data.path(), "key-1", false).unwrap();
        let settings: serde_json::Value = serde_json::from_slice(
            &fs::read(dir.claude_config_dir().join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(settings["autoMemoryEnabled"], false);
        assert_eq!(settings["enableAllProjectMcpServers"], false);
        assert!(dir.scratch_cwd().is_dir());

        dir.save_session("claude-sid-1", "prof-1", "claude-sonnet-4-6")
            .unwrap();
        let (_, resumed) = SessionDir::open_resume(data.path(), "key-1", "prof-1", false).unwrap();
        assert_eq!(resumed, "claude-sid-1");

        // Shared profile sealing and independent branch cloning.
        let shared = SharedProfile::new().unwrap();
        let scout_dir = shared.create(false).unwrap();
        fs::write(
            scout_dir.claude_config_dir().join("session-state.jsonl"),
            "{\"turn\":1}\n",
        )
        .unwrap();
        shared
            .publish(
                "shared-sid-99".into(),
                "prof-1".into(),
                &ModelId::new("claude-sonnet-4-6"),
            )
            .unwrap();
        let (branch, parent_sid) = shared
            .fork(
                data.path(),
                "branch-1",
                "prof-1",
                &ModelId::new("claude-sonnet-4-6"),
                false,
            )
            .unwrap();
        assert_eq!(parent_sid, "shared-sid-99");
        assert!(branch
            .claude_config_dir()
            .join("session-state.jsonl")
            .is_file());

        forget(data.path(), "key-1").unwrap();
        assert!(SessionDir::open_resume(data.path(), "key-1", "prof-1", false).is_err());
    }

    #[test]
    fn fork_skips_ephemeral_mcp_config_validates_effort_and_cleans_up_on_failure() {
        let data = tempfile::tempdir().unwrap();
        let shared = SharedProfile::new().unwrap();
        let scout_dir = shared.create(false).unwrap();
        fs::write(
            scout_dir.claude_config_dir().join("session-state.jsonl"),
            "{\"turn\":1}\n",
        )
        .unwrap();
        // Defensively plant an ephemeral MCP config inside config dir; fork must skip it.
        fs::write(
            scout_dir
                .claude_config_dir()
                .join("polaris-mcp-secret123.json"),
            "{\"bearer\":\"secret\"}",
        )
        .unwrap();

        let high_model = ModelId {
            id: "claude-sonnet-4-6".into(),
            effort: polaris_core::ReasoningEffort::new("high").unwrap(),
        };
        let low_model = ModelId {
            id: "claude-sonnet-4-6".into(),
            effort: polaris_core::ReasoningEffort::new("low").unwrap(),
        };
        shared
            .publish("shared-sid-effort".into(), "prof-1".into(), &high_model)
            .unwrap();

        // Different effort must be rejected.
        let err = shared
            .fork(data.path(), "branch-mismatch", "prof-1", &low_model, false)
            .err()
            .expect("effort mismatch must fail");
        assert!(err.to_string().contains("思考强度"));
        assert!(!session_root(data.path(), "branch-mismatch").exists());

        // Matching full ModelId succeeds and skips polaris-mcp-*.json.
        let (branch, parent_sid) = shared
            .fork(data.path(), "branch-ok", "prof-1", &high_model, false)
            .unwrap();
        assert_eq!(parent_sid, "shared-sid-effort");
        assert!(branch
            .claude_config_dir()
            .join("session-state.jsonl")
            .is_file());
        assert!(!branch
            .claude_config_dir()
            .join("polaris-mcp-secret123.json")
            .exists());

        // Simulate copy failure by removing the sealed config dir after creating a partial file.
        fs::remove_dir_all(scout_dir.claude_config_dir()).unwrap();
        assert!(shared
            .fork(data.path(), "branch-fail", "prof-1", &high_model, false)
            .is_err());
        assert!(
            !session_root(data.path(), "branch-fail").exists(),
            "failed fork must not leave a partial session directory behind"
        );
    }

    #[test]
    fn prepare_removes_stale_credentials_when_explicit_api_key_is_used() {
        let data = tempfile::tempdir().unwrap();
        let dir = SessionDir::open_new(data.path(), "key-creds", false).unwrap();
        dir.save_session("sid-creds", "prof-1", "claude-sonnet-4-6")
            .unwrap();
        let creds_path = dir.claude_config_dir().join(".credentials.json");
        fs::write(&creds_path, "{\"token\":\"stale-oauth\"}").unwrap();
        assert!(creds_path.is_file());

        // Resuming with explicit API key (use_local_auth = false) must remove stale .credentials.json.
        let (resumed, _) =
            SessionDir::open_resume(data.path(), "key-creds", "prof-1", false).unwrap();
        assert!(!resumed
            .claude_config_dir()
            .join(".credentials.json")
            .exists());
    }

    #[test]
    fn copy_credentials_file_writes_0600_atomically_and_ignores_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src-creds.json");
        fs::write(&src, "{\"claudeAiOauth\":{\"accessToken\":\"tok\"}}").unwrap();
        let cfg = tmp.path().join("cfg");
        fs::create_dir_all(&cfg).unwrap();

        copy_credentials_file(&src, &cfg).unwrap();
        let dest = cfg.join(".credentials.json");
        assert_eq!(
            fs::read_to_string(&dest).unwrap(),
            "{\"claudeAiOauth\":{\"accessToken\":\"tok\"}}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);

            let link = tmp.path().join("link-creds.json");
            std::os::unix::fs::symlink(&src, &link).unwrap();
            let cfg2 = tmp.path().join("cfg2");
            fs::create_dir_all(&cfg2).unwrap();
            copy_credentials_file(&link, &cfg2).unwrap();
            assert!(!cfg2.join(".credentials.json").exists());
        }
    }
}
