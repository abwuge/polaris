//! Verbatim plugin-managed storage for agy's native `--gemini-dir` profile.
//!
//! Each persisted session keeps agy's own files untouched under
//! `POLARIS_PLUGIN_DATA/sessions/<session_key>/profile/` together with a
//! SHA-256 manifest in `meta.json`. Resuming a cleanly closed session verifies
//! exact file-set and byte-for-byte hash equality before calling ACP
//! `session/resume`.
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use anyhow::{bail, ensure, Context, Result};
use polaris_plugin_sdk::llm::ModelId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

/// A discovery role alone owns this disposable directory. Branches receive
/// a verified copy of its native files, never another role's writable tree.
pub struct SharedProfile {
    dir: tempfile::TempDir,
    model: ModelId,
    sealed: OnceLock<SessionMeta>,
}

impl SharedProfile {
    pub fn new(model: ModelId) -> Result<Self> {
        Ok(Self { dir: tempfile::tempdir()?, model, sealed: OnceLock::new() })
    }

    pub fn create(&self, profile: &str, email: &str) -> Result<SessionDir> {
        SessionDir::open_new(self.dir.path(), "shared", profile, email)
    }

    pub fn publish(&self, meta: SessionMeta) -> Result<()> {
        ensure!(meta.clean && !meta.session_id.is_empty(), "公共会话尚未封存");
        self.sealed.set(meta).map_err(|_| anyhow::anyhow!("公共会话已经封存"))
    }

    pub fn fork(
        &self,
        data_dir: &Path,
        key: &str,
        profile_id: &str,
        email: &str,
        model: &ModelId,
    ) -> Result<(SessionDir, String)> {
        let meta = self.sealed.get().context("公共会话尚未封存")?;
        ensure!(&self.model == model, "分叉模型或思考强度已变更");
        ensure!(meta.profile_id == profile_id && meta.email == email, "分叉会话账号或连接不匹配");
        ensure!(!session_root(data_dir, key)?.try_exists()?, "分叉需要新的会话标识");
        let source = session_root(self.dir.path(), "shared")?.join(PROFILE_DIR).canonicalize()?;
        let target = SessionDir::open_new(data_dir, key, profile_id, email)?;
        if let Err(error) = Self::copy(&source, &target, meta) {
            let _ = forget(data_dir, key);
            return Err(error);
        }
        Ok((target, meta.session_id.clone()))
    }

    fn copy(source: &Path, target: &SessionDir, meta: &SessionMeta) -> Result<()> {
        // The immutable in-process manifest was produced once at the split.
        // Copy only native state (no logs or MCP endpoints), then verify the
        // copy instead of rereading the entire source for every new branch.
        for path in meta.files.keys() {
            let src = source.join(path);
            ensure!(src.canonicalize()? == src && src.is_file(), "公共会话文件路径已变更");
            let dest = target.profile.join(path);
            fs::create_dir_all(dest.parent().context("缺少目录")?)?;
            fs::copy(src, &dest)?;
        }
        ensure!(hash_profile(target.profile_path())?.1 == meta.tree_sha256, "分叉副本校验失败");
        Ok(())
    }
}

const SESSIONS_DIR: &str = "sessions";
const META_FILE: &str = "meta.json";
const PROFILE_DIR: &str = "profile";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileDigest {
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    pub session_id: String,
    pub profile_id: String,
    pub email: String,
    pub clean: bool,
    pub files: BTreeMap<String, FileDigest>,
    pub tree_sha256: String,
}

pub struct SessionDir {
    root: PathBuf,
    profile: PathBuf,
    profile_id: String,
    email: String,
}

impl SessionDir {
    pub fn open_new(
        data_dir: &Path,
        session_key: &str,
        profile_id: &str,
        email: &str,
    ) -> Result<Self> {
        let root = session_root(data_dir, session_key)?;
        if root.exists() {
            fs::remove_dir_all(&root).context("无法清理旧的 Antigravity 会话目录")?;
        }
        create_private_dir(&root)?;
        let profile = root.join(PROFILE_DIR);
        let app = profile.join("antigravity-cli");
        fs::create_dir_all(&app)?;
        write_strict_settings(&profile)?;
        Ok(Self {
            root,
            profile,
            profile_id: profile_id.to_owned(),
            email: email.to_owned(),
        })
    }

    pub fn open_resume(
        data_dir: &Path,
        session_key: &str,
        profile_id: &str,
        email: &str,
    ) -> Result<(Self, String)> {
        let root = session_root(data_dir, session_key)?;
        let profile = root.join(PROFILE_DIR);
        let meta_path = root.join(META_FILE);
        ensure!(
            meta_path.is_file() && profile.is_dir(),
            "未找到可恢复的 Antigravity 原生会话上下文"
        );
        let raw = fs::read(&meta_path).context("读取 Antigravity 会话元数据失败")?;
        let meta: SessionMeta =
            serde_json::from_slice(&raw).context("Antigravity 会话元数据格式无效")?;
        ensure!(
            !meta.session_id.is_empty(),
            "Antigravity 会话标识缺失，无法恢复"
        );
        ensure!(
            meta.profile_id == profile_id && meta.email == email,
            "Antigravity 账号或连接已变更，无法恢复旧会话上下文"
        );
        if meta.clean {
            let (actual_files, actual_tree) = hash_profile(&profile)?;
            ensure!(
                actual_files == meta.files && actual_tree == meta.tree_sha256,
                "Antigravity 会话上下文完整性校验失败（哈希不一致），已拒绝恢复"
            );
        }
        ensure_private_permissions(&root)?;
        write_strict_settings(&profile)?;
        let session_id = meta.session_id;
        Ok((
            Self {
                root,
                profile,
                profile_id: profile_id.to_owned(),
                email: email.to_owned(),
            },
            session_id,
        ))
    }

    pub fn root_path(&self) -> &Path {
        &self.root
    }

    pub fn profile_path(&self) -> &Path {
        &self.profile
    }

    /// Mark an already-opened resumed session unclean once the agy child
    /// process has actually spawned and may mutate the native profile tree.
    pub fn mark_unclean(&self, session_id: &str) -> Result<()> {
        let meta_path = self.root.join(META_FILE);
        let raw = fs::read(&meta_path).context("读取 Antigravity 会话元数据失败")?;
        let mut meta: SessionMeta =
            serde_json::from_slice(&raw).context("Antigravity 会话元数据格式无效")?;
        if !meta.clean && meta.session_id == session_id {
            return Ok(());
        }
        meta.session_id = session_id.to_owned();
        meta.clean = false;
        write_meta_atomic(&meta_path, &meta)
    }

    /// Persist the ACP session ID immediately after `session/new` succeeds so
    /// even an abrupt crash before clean shutdown still knows the session ID.
    pub fn record_opened(&self, session_id: &str) -> Result<()> {
        let meta = SessionMeta {
            session_id: session_id.to_owned(),
            profile_id: self.profile_id.clone(),
            email: self.email.clone(),
            clean: false,
            files: BTreeMap::new(),
            tree_sha256: String::new(),
        };
        write_meta_atomic(&self.root.join(META_FILE), &meta)
    }

    /// Seal the persisted agy profile after the child process has exited by
    /// recording per-file SHA-256 digests and an overall canonical tree hash.
    pub fn seal(&self, session_id: &str) -> Result<SessionMeta> {
        write_strict_settings(&self.profile)?;
        let (files, tree_sha256) = hash_profile(&self.profile)?;
        let meta = SessionMeta {
            session_id: session_id.to_owned(),
            profile_id: self.profile_id.clone(),
            email: self.email.clone(),
            clean: true,
            files,
            tree_sha256,
        };
        write_meta_atomic(&self.root.join(META_FILE), &meta)?;
        Ok(meta)
    }
}

pub fn forget(data_dir: &Path, session_key: &str) -> Result<()> {
    let root = session_root(data_dir, session_key)?;
    if root.exists() {
        fs::remove_dir_all(&root).context("删除 Antigravity 会话上下文失败")?;
    }
    Ok(())
}

pub fn write_strict_settings(profile: &Path) -> Result<()> {
    let app = profile.join("antigravity-cli");
    fs::create_dir_all(&app)?;
    let bytes = serde_json::to_vec(&json!({
        "agentMode":"", "toolPermission":"strict", "enableTerminalSandbox":true, "useG1Credits":false
    }))?;
    fs::write(app.join("settings.json"), bytes)?;
    Ok(())
}

fn session_root(data_dir: &Path, session_key: &str) -> Result<PathBuf> {
    ensure!(
        !session_key.is_empty()
            && session_key.len() <= 128
            && session_key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "Antigravity 会话标识非法"
    );
    Ok(data_dir.join(SESSIONS_DIR).join(session_key))
}

fn create_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    ensure_private_permissions(path)
}

fn ensure_private_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn write_meta_atomic(path: &Path, meta: &SessionMeta) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(meta)?;
    let parent = path.parent().context("缺少会话元数据目录")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".meta-").suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o600));
    }
    let mut tmp = builder.tempfile_in(parent)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

fn is_volatile(rel: &str) -> bool {
    matches!(
        rel,
        "antigravity-cli/builtin"
            | "antigravity-cli/log"
            | "antigravity-cli/crashes"
            | "antigravity-cli/mcp"
    ) || rel.starts_with("antigravity-cli/builtin/")
        || rel.starts_with("antigravity-cli/log/")
        || rel.starts_with("antigravity-cli/crashes/")
        || rel.starts_with("antigravity-cli/mcp/")
}

fn hash_profile(profile: &Path) -> Result<(BTreeMap<String, FileDigest>, String)> {
    let mut files = BTreeMap::new();
    collect_files(profile, profile, &mut files)?;
    let mut tree = Sha256::new();
    for (path, digest) in &files {
        tree.update(path.as_bytes());
        tree.update(b"\0");
        tree.update(digest.sha256.as_bytes());
        tree.update(b"\0");
        tree.update(digest.bytes.to_le_bytes());
        tree.update(b"\n");
    }
    let tree_sha256 = hex(tree.finalize());
    Ok((files, tree_sha256))
}

fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, FileDigest>,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .context("relative path")?
            .to_string_lossy()
            .replace('\\', "/");
        if is_volatile(&rel) {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            bail!("Antigravity 会话目录包含不支持的符号链接: {rel}");
        }
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            let (sha256, bytes) = sha256_file(&path)?;
            out.insert(rel, FileDigest { sha256, bytes });
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex(hasher.finalize()), total))
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    let mut out = String::with_capacity(bytes.as_ref().len() * 2);
    for b in bytes.as_ref() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_and_resume_verify_exact_sha256_and_reject_tampering() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = SessionDir::open_new(tmp.path(), "sess-1", "prof-a", "user@example.com").unwrap();
        let conv = dir.profile_path().join("antigravity-cli/conversations");
        fs::create_dir_all(&conv).unwrap();
        fs::write(conv.join("sid-1.db"), b"sqlite-native-bytes-v1").unwrap();
        // Volatile directories are ignored by integrity manifest.
        let logs = dir.profile_path().join("antigravity-cli/log");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("acp.log"), b"transient log").unwrap();

        dir.record_opened("sid-1").unwrap();
        let hash1 = dir.seal("sid-1").unwrap().tree_sha256;
        assert!(!hash1.is_empty());

        // Modifying transient log does not break exact context verification.
        fs::write(logs.join("acp.log"), b"rotated log").unwrap();
        let (resumed, sid) =
            SessionDir::open_resume(tmp.path(), "sess-1", "prof-a", "user@example.com").unwrap();
        assert_eq!(sid, "sid-1");
        let hash2 = resumed.seal("sid-1").unwrap().tree_sha256;
        assert_eq!(hash1, hash2);

        // Tampering with a single byte of agy's conversation DB fails verification.
        fs::write(conv.join("sid-1.db"), b"sqlite-native-bytes-v2").unwrap();
        let err = SessionDir::open_resume(tmp.path(), "sess-1", "prof-a", "user@example.com")
            .err()
            .expect("must reject hash mismatch");
        assert!(err.to_string().contains("哈希不一致"));

        // Account mismatch is also rejected.
        fs::write(conv.join("sid-1.db"), b"sqlite-native-bytes-v1").unwrap();
        assert!(
            SessionDir::open_resume(tmp.path(), "sess-1", "prof-a", "other@example.com").is_err()
        );

        forget(tmp.path(), "sess-1").unwrap();
        assert!(!tmp.path().join("sessions/sess-1").exists());
    }

    #[test]
    fn only_a_sealed_matching_profile_can_seed_a_new_verified_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let model = ModelId::new("native");
        let shared = SharedProfile::new(model.clone()).unwrap();
        let dir = shared.create("conn", "alice").unwrap();
        let file = dir.profile_path().join("state.db");
        fs::write(&file, b"original").unwrap();
        let branch = |key: &str| shared.fork(tmp.path(), key, "conn", "alice", &model);
        assert!(branch("early").is_err());
        shared.publish(dir.seal("base").unwrap()).unwrap();
        assert!(shared.fork(tmp.path(), "bad", "other", "alice", &model).is_err());
        assert!(shared.fork(tmp.path(), "bad", "conn", "bob", &model).is_err());
        assert!(shared.fork(tmp.path(), "bad", "conn", "alice", &ModelId::new("other")).is_err());
        let (fork, sid) = branch("first").unwrap();
        assert_eq!(sid, "base");
        assert_eq!(fs::read(fork.profile_path().join("state.db")).unwrap(), b"original");
        assert!(branch("first").is_err());
        fs::write(&file, b"tampered").unwrap();
        assert!(branch("second").is_err());
        assert!(!tmp.path().join("sessions/second").exists());
        assert_eq!(fs::read(fork.profile_path().join("state.db")).unwrap(), b"original");
    }

    #[test]
    fn rejects_invalid_session_key_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(SessionDir::open_new(tmp.path(), "../escape", "p", "e@x").is_err());
        assert!(SessionDir::open_new(tmp.path(), "", "p", "e@x").is_err());
    }

    #[test]
    fn open_resume_keeps_clean_true_until_mark_unclean_and_writes_0600_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = SessionDir::open_new(tmp.path(), "sess-delay", "prof-a", "user@example.com").unwrap();
        dir.record_opened("sid-delay").unwrap();
        dir.seal("sid-delay").unwrap();

        let meta_path = dir.root_path().join(META_FILE);
        let read_meta = || -> SessionMeta {
            serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap()
        };

        assert!(read_meta().clean);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&meta_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Opening for resume must not flip clean=false before child spawn.
        let (resumed, sid) =
            SessionDir::open_resume(tmp.path(), "sess-delay", "prof-a", "user@example.com")
                .unwrap();
        assert_eq!(sid, "sid-delay");
        assert!(read_meta().clean);

        // Once child process spawns, mark_unclean atomically flips clean=false.
        resumed.mark_unclean("sid-delay").unwrap();
        assert!(!read_meta().clean);
        assert!(!dir.root_path().join("meta.json.tmp").exists());
        let leftover_tmp: Vec<_> = fs::read_dir(dir.root_path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_tmp.is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&meta_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
