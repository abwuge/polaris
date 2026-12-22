//! Read-only workspace comparisons and isolated copies for delegated work.

pub(crate) mod child_worktree;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use sha2::{Digest, Sha256};

mod hex32 {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        bytes: &[u8; 32],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut out = [0u8; 64];
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for (i, byte) in bytes.iter().enumerate() {
            out[i * 2] = HEX[(byte >> 4) as usize];
            out[i * 2 + 1] = HEX[(byte & 0x0f) as usize];
        }
        serializer.serialize_str(std::str::from_utf8(&out).expect("valid hex"))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        let raw = text.as_bytes();
        if raw.len() != 64 {
            return Err(D::Error::custom("expected 64-character hex digest"));
        }
        let nibble = |b: u8| -> Result<u8, D::Error> {
            match b {
                b'0'..=b'9' => Ok(b - b'0'),
                b'a'..=b'f' => Ok(b - b'a' + 10),
                b'A'..=b'F' => Ok(b - b'A' + 10),
                _ => Err(D::Error::custom("invalid hex digit")),
            }
        };
        let mut out = [0u8; 32];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = (nibble(raw[i * 2])? << 4) | nibble(raw[i * 2 + 1])?;
        }
        Ok(out)
    }
}

fn meta_executable(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

#[derive(Clone, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
enum Entry {
    File {
        #[serde(with = "hex32")]
        digest: [u8; 32],
        executable: bool,
    },
    Link(PathBuf),
}

impl Entry {
    fn add_to(&self, fingerprint: &mut Sha256) {
        match self {
            Self::File { digest, executable } => {
                fingerprint.update([1, u8::from(*executable)]);
                fingerprint.update(digest);
            }
            Self::Link(link) => {
                fingerprint.update([2]);
                fingerprint.update(link.as_os_str().as_encoded_bytes());
                fingerprint.update([0]);
            }
        }
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Snapshot {
    // Checkpoints and blocking evidence readers share an immutable baseline.
    entries: Arc<BTreeMap<PathBuf, Entry>>,
}

pub(crate) struct Changes {
    /// Exact changed paths and final bytes, not a bounded display excerpt.
    /// None denotes deletion, symlink or executable-bit change.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) files: BTreeMap<PathBuf, Option<[u8; 32]>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) paths: String,
    pub(crate) fingerprint: [u8; 32],
}

impl Snapshot {
    pub(crate) async fn capture_async(root: PathBuf) -> io::Result<Self> {
        tokio::task::spawn_blocking(move || Self::capture(&root))
            .await
            .map_err(io::Error::other)?
    }

    pub(crate) async fn evidence_async(self, root: PathBuf, path_limit: usize) -> io::Result<Option<Changes>> {
        tokio::task::spawn_blocking(move || self.evidence(&root, path_limit))
            .await
            .map_err(io::Error::other)?
    }
}

fn git_command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root);
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|name| name.starts_with("GIT_"))
        {
            cmd.env_remove(key);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

/// Filter out newly created paths (absent from `baseline`) that would be ignored
/// by `parent`'s effective ignore rules (including `.git/info/exclude`, ancestor
/// `.gitignore`, and global `core.excludesfile`), eliminating ignore drift caused
/// by `.git` not being copied into isolated child workspaces.
fn filter_parent_ignored_entries(
    parent: &Path,
    baseline: &Snapshot,
    after: &mut Snapshot,
) -> io::Result<()> {
    let new_paths: Vec<PathBuf> = after
        .entries
        .keys()
        .filter(|path| !baseline.entries.contains_key(*path))
        .cloned()
        .collect();
    if new_paths.is_empty() {
        return Ok(());
    }

    let mut ignored = BTreeSet::new();
    if parent.ancestors().any(|dir| dir.join(".git").exists()) {
        let mut child = git_command(parent)
            .args(["check-ignore", "-z", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            for path in &new_paths {
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStrExt;
                    stdin.write_all(path.as_os_str().as_bytes())?;
                }
                #[cfg(not(unix))]
                {
                    stdin.write_all(path.to_string_lossy().as_bytes())?;
                }
                stdin.write_all(&[0])?;
            }
        }
        let output = child.wait_with_output()?;
        // git check-ignore exits 0 when >=1 paths are ignored, 1 when none are ignored.
        if output.status.success() {
            for name in output
                .stdout
                .split(|byte| *byte == 0)
                .filter(|name| !name.is_empty())
            {
                #[cfg(unix)]
                let name = {
                    use std::os::unix::ffi::OsStrExt;
                    std::ffi::OsStr::from_bytes(name)
                };
                #[cfg(not(unix))]
                let name = std::str::from_utf8(name).map_err(io::Error::other)?;
                ignored.insert(PathBuf::from(name));
            }
        }
    } else {
        // Non-Git parent: still respect ancestor `.gitignore` files above `parent`.
        let mut builder = ignore::gitignore::GitignoreBuilder::new(parent);
        for dir in parent.ancestors() {
            let gi = dir.join(".gitignore");
            if gi.is_file() {
                let _ = builder.add(gi);
            }
        }
        if let Ok(matcher) = builder.build() {
            for path in &new_paths {
                if matcher.matched_path_or_any_parents(parent.join(path), false).is_ignore() {
                    ignored.insert(path.clone());
                }
            }
        }
    }

    if !ignored.is_empty() {
        let entries = Arc::make_mut(&mut after.entries);
        for path in ignored {
            entries.remove(&path);
        }
    }
    Ok(())
}

impl Snapshot {
    pub(crate) fn capture(root: &Path) -> io::Result<Self> {
        Self::capture_including(root, std::iter::empty())
    }

    fn capture_including<'a>(
        root: &Path,
        included: impl IntoIterator<Item = &'a PathBuf>,
    ) -> io::Result<Self> {
        let mut files: BTreeSet<_> = included.into_iter().cloned().collect();
        if root.ancestors().any(|dir| dir.join(".git").exists()) {
            let output = git_command(root)
                .stdin(Stdio::null())
                .args([
                    "ls-files",
                    "-z",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                ])
                .output()?;
            if !output.status.success() {
                return Err(io::Error::other(
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                ));
            }
            for name in output
                .stdout
                .split(|byte| *byte == 0)
                .filter(|name| !name.is_empty())
            {
                #[cfg(unix)]
                let name = {
                    use std::os::unix::ffi::OsStrExt;
                    std::ffi::OsStr::from_bytes(name)
                };
                #[cfg(not(unix))]
                let name = std::str::from_utf8(name).map_err(io::Error::other)?;
                files.insert(PathBuf::from(name));
            }
        } else {
            let walker = ignore::WalkBuilder::new(root)
                .hidden(false)
                .require_git(false)
                .filter_entry(|entry| entry.file_name() != ".git")
                .build();
            for entry in walker {
                let entry = entry.map_err(io::Error::other)?;
                if entry.file_type().is_some_and(|kind| !kind.is_dir()) {
                    files.insert(entry.path().strip_prefix(root).unwrap().to_owned());
                }
            }
        }

        Self::capture_paths(root, files)
    }

    fn capture_paths(root: &Path, files: impl IntoIterator<Item = PathBuf>) -> io::Result<Self> {
        let mut entries = BTreeMap::new();
        // A retained path can outlive its parent directory. If a directory
        // became a link, record the link and treat the former children as
        // deleted. symlink_metadata alone follows intermediate links.
        let mut directories = BTreeMap::new();
        'paths: for path in files {
            let mut parents = path.components();
            if !matches!(parents.next_back(), Some(std::path::Component::Normal(_))) {
                return Err(io::Error::new(ErrorKind::InvalidInput, "invalid snapshot path"));
            }
            let mut dir = PathBuf::new();
            for part in parents {
                let std::path::Component::Normal(name) = part else {
                    return Err(io::Error::new(ErrorKind::InvalidInput, "invalid snapshot path"));
                };
                dir.push(name);
                let visible = if let Some(visible) = directories.get(&dir) {
                    *visible
                } else {
                    let visible = match fs::symlink_metadata(root.join(&dir)) {
                        Ok(meta) => meta.is_dir(),
                        Err(error) if error.kind() == ErrorKind::NotFound => false,
                        Err(error) => return Err(error),
                    };
                    directories.insert(dir.clone(), visible);
                    visible
                };
                if !visible {
                    continue 'paths;
                }
            }
            let full = root.join(&path);
            let meta = match fs::symlink_metadata(&full) {
                Ok(meta) => meta,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            // A checkout or restore can preserve both mtime and size. Only
            // the actual bytes are authoritative for verification and merges.
            let entry = if meta.is_file() {
                let mut hasher = Sha256::new();
                io::copy(&mut fs::File::open(&full)?, &mut hasher)?;
                Entry::File {
                    digest: hasher.finalize().into(),
                    executable: meta_executable(&meta),
                }
            } else if meta.is_symlink() {
                Entry::Link(fs::read_link(full)?)
            } else {
                continue;
            };
            entries.insert(path, entry);
        }
        Ok(Self { entries: Arc::new(entries) })
    }

    /// Include deleted paths and the bytes of additions regardless of whether
    /// they have since moved from untracked to staged.
    pub(crate) fn changed_digest(root: &Path, files: BTreeSet<PathBuf>) -> io::Result<[u8; 32]> {
        let snapshot = Self::capture_paths(root, files.iter().cloned())?;
        let mut digest = Sha256::new();
        for path in files {
            digest.update(path.as_os_str().as_encoded_bytes());
            digest.update([0]);
            match snapshot.entries.get(&path) {
                Some(entry) => entry.add_to(&mut digest),
                None => digest.update([3]),
            }
        }
        Ok(digest.finalize().into())
    }

    // Both snapshots are sorted. Advance once through each so unchanged paths
    // need neither a second lookup nor a separate set for deduplication.
    fn changes<'a>(&'a self, after: &'a Self) -> Vec<&'a Path> {
        let mut changes = Vec::new();
        let mut remaining = after.entries.iter().peekable();
        for (path, before) in self.entries.iter() {
            while let Some((added, _)) = remaining.next_if(|(next, _)| *next < path) {
                changes.push(added.as_path());
            }
            if remaining
                .next_if(|(next, _)| *next == path)
                .is_none_or(|(_, entry)| entry != before)
            {
                changes.push(path.as_path());
            }
        }
        changes.extend(remaining.map(|(added, _)| added.as_path()));
        changes
    }

    pub(crate) fn evidence(&self, root: &Path, path_limit: usize) -> io::Result<Option<Changes>> {
        let after = Self::capture_including(root, self.entries.keys())?;
        let changed = self.changes(&after);
        if changed.is_empty() {
            return Ok(None);
        }
        let mut fingerprint = Sha256::new();
        let mut paths = Vec::new();
        let mut files = BTreeMap::new();
        for (index, path) in changed.iter().enumerate() {
            let digest = match (self.entries.get(*path), after.entries.get(*path)) {
                (
                    Some(Entry::File {
                        executable: before, ..
                    }),
                    Some(Entry::File {
                        digest, executable, ..
                    }),
                ) if before == executable => Some(*digest),
                (
                    None,
                    Some(Entry::File {
                        digest,
                        executable: false,
                        ..
                    }),
                ) => Some(*digest),
                _ => None,
            };
            files.insert((*path).to_owned(), digest);
            fingerprint.update(path.as_os_str().as_encoded_bytes());
            fingerprint.update([0]);
            let action = match after.entries.get(*path) {
                Some(entry) => {
                    entry.add_to(&mut fingerprint);
                    if self.entries.contains_key(*path) {
                        "modified"
                    } else {
                        "added"
                    }
                }
                None => {
                    fingerprint.update([3]);
                    "deleted"
                }
            };
            if index < path_limit {
                paths.push(format!("{action}: {}", path.display()));
            }
        }
        if changed.len() > path_limit {
            paths.push(format!("… {} additional changed paths", changed.len() - path_limit));
        }
        Ok(Some(Changes {
            files,
            paths: paths.join("\n"),
            fingerprint: fingerprint.finalize().into(),
        }))
    }
}

pub(crate) struct ChildWorkspace {
    path: PathBuf,
    baseline: Snapshot,
    retained: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct ChildWorkspaceState {
    path: PathBuf,
    baseline: Snapshot,
}

impl ChildWorkspaceState {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn baseline(&self) -> &Snapshot {
        &self.baseline
    }
}

impl Drop for ChildWorkspace {
    fn drop(&mut self) {
        if !self.retained {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

impl ChildWorkspace {
    #[allow(dead_code)]
    pub(crate) async fn create_async(parent: PathBuf, source: Snapshot) -> io::Result<Self> {
        tokio::task::spawn_blocking(move || Self::create(&parent, &source))
            .await
            .map_err(io::Error::other)?
    }

    pub(crate) fn create(parent: &Path, source: &Snapshot) -> io::Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("polaris-worker-")
            .tempdir()?;
        let mut entries = BTreeMap::new();
        for (path, entry) in source.entries.iter() {
            let target = directory.path().join(path);
            fs::create_dir_all(target.parent().unwrap())?;
            let copied = copy_and_hash_entry(&parent.join(path), &target, entry)?;
            entries.insert(path.clone(), copied);
        }
        let baseline = Snapshot { entries: Arc::new(entries) };
        Ok(Self {
            path: directory.keep(),
            baseline,
            retained: false,
        })
    }

    /// Copies may have diverged if the source changed during fan-out.
    #[cfg(test)]
    pub(crate) fn matches_source(&self, source: &Snapshot) -> bool {
        self.baseline.entries == source.entries
    }

    pub(crate) fn state(&self) -> ChildWorkspaceState {
        ChildWorkspaceState {
            path: self.path.clone(),
            baseline: self.baseline.clone(),
        }
    }

    /// A retained, unmerged checkout is part of the role's work, not a new
    /// delegation. Its original baseline is necessary for conflict detection.
    #[allow(dead_code)]
    pub(crate) fn reopen(state: ChildWorkspaceState) -> Option<Self> {
        if !state.path.is_dir()
            || !state
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("polaris-worker-"))
        {
            return None;
        }
        Some(Self {
            path: state.path,
            baseline: state.baseline,
            retained: true,
        })
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Once the worker's recovery path has been durably published, dropping
    /// its future must not delete unmerged work. Normal merge/recovery still
    /// removes the copy explicitly when it is no longer needed.
    pub(crate) fn retain_if_interrupted(&mut self) {
        self.retained = true;
    }

    /// A successful integration can be read-only or already present in the parent.
    /// Report whether this checkout actually changed a parent path.
    #[allow(dead_code)]
    pub(crate) async fn integrate_async(&mut self, parent: PathBuf) -> io::Result<bool> {
        let path = self.path.clone();
        let baseline = self.baseline.clone();
        let changed = tokio::task::spawn_blocking(move || integrate_paths(&path, &baseline, &parent))
            .await
            .map_err(io::Error::other)??;
        self.retained = true;
        Ok(changed)
    }

    #[cfg(test)]
    pub(crate) fn integrate(&mut self, parent: &Path) -> io::Result<()> {
        integrate_paths(&self.path, &self.baseline, parent)?;
        self.retained = true;
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) async fn recover_async(&mut self) -> String {
        let path = self.path.clone();
        let baseline = self.baseline.clone();
        let kept = tokio::task::spawn_blocking(move || {
            if Snapshot::capture_including(&path, baseline.entries.keys())
                .is_ok_and(|after| baseline.entries == after.entries)
                && fs::remove_dir_all(&path).is_ok()
            {
                None
            } else {
                Some(format!("工作副本：{}", path.display()))
            }
        })
        .await
        .ok()
        .flatten();
        match kept {
            Some(msg) => {
                self.retained = true;
                msg
            }
            None => {
                self.retained = true;
                String::new()
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn recover(&mut self) -> String {
        if Snapshot::capture_including(&self.path, self.baseline.entries.keys())
            .is_ok_and(|after| self.baseline.entries == after.entries)
            && fs::remove_dir_all(&self.path).is_ok()
        {
            self.retained = true;
            return String::new();
        }
        self.retained = true;
        format!("工作副本：{}", self.path.display())
    }
}

fn collect_dir_entries(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            collect_dir_entries(root, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

fn prune_empty_ancestors(mut dir: Option<&Path>, stop_at: &Path) {
    while let Some(current) = dir {
        if current == stop_at || !current.starts_with(stop_at) {
            break;
        }
        if fs::remove_dir(current).is_err() {
            break;
        }
        dir = current.parent();
    }
}

enum RollbackOp {
    Restore { target: PathBuf, backup: PathBuf },
    RemoveNew { target: PathBuf },
}

fn rollback_integration(ops: Vec<RollbackOp>, parent: &Path) {
    for op in ops.into_iter().rev() {
        match op {
            RollbackOp::RemoveNew { target } => {
                if let Ok(meta) = fs::symlink_metadata(&target) {
                    if meta.is_dir() {
                        let _ = fs::remove_dir_all(&target);
                    } else {
                        let _ = fs::remove_file(&target);
                    }
                }
                prune_empty_ancestors(target.parent(), parent);
            }
            RollbackOp::Restore { target, backup } => {
                if let Ok(meta) = fs::symlink_metadata(&target) {
                    if meta.is_dir() {
                        let _ = fs::remove_dir_all(&target);
                    } else {
                        let _ = fs::remove_file(&target);
                    }
                }
                if let Some(dir) = target.parent() {
                    let _ = fs::create_dir_all(dir);
                }
                let _ = fs::rename(&backup, &target);
            }
        }
    }
}

fn integrate_paths(child_path: &Path, baseline: &Snapshot, parent: &Path) -> io::Result<bool> {
    let mut after = Snapshot::capture_including(child_path, baseline.entries.keys())?;
    filter_parent_ignored_entries(parent, baseline, &mut after)?;
    let changes = baseline.changes(&after);
    let current = Snapshot::capture_paths(parent, changes.iter().map(|path| path.to_path_buf()))?;

    let mut replaced_dirs = BTreeSet::new();
    for path in &changes {
        let target = parent.join(path);
        let current_entry = current.entries.get(*path);
        let baseline_entry = baseline.entries.get(*path);
        let after_entry = after.entries.get(*path);

        if current_entry != baseline_entry && current_entry != after_entry {
            return Err(io::Error::other(format!(
                "工作区路径冲突：{}",
                path.display()
            )));
        }

        // Check ancestor components: non-directory ancestor is a conflict UNLESS
        // that exact ancestor file/symlink is being cleanly deleted in this change set.
        let bad_ancestor = target
            .ancestors()
            .skip(1)
            .take_while(|dir| *dir != parent)
            .any(|dir| {
                if !fs::symlink_metadata(dir).is_ok_and(|meta| !meta.is_dir()) {
                    return false;
                }
                let Ok(rel) = dir.strip_prefix(parent) else {
                    return true;
                };
                let cleanly_removed = baseline.entries.contains_key(rel)
                    && current.entries.get(rel) == baseline.entries.get(rel)
                    && !after.entries.contains_key(rel);
                !cleanly_removed
            });
        if bad_ancestor {
            return Err(io::Error::other(format!(
                "工作区路径冲突：{}",
                path.display()
            )));
        }

        if current_entry.is_none() && target.symlink_metadata().is_ok() {
            // Directory -> file/symlink replacement: allowed when every entry currently
            // inside `target` matches `baseline` and is removed in `after`.
            let target_is_dir = target.symlink_metadata().is_ok_and(|m| m.is_dir());
            if target_is_dir && after_entry.is_some() {
                let mut existing_children = Vec::new();
                collect_dir_entries(parent, &target, &mut existing_children)?;
                let dir_snapshot =
                    Snapshot::capture_paths(parent, existing_children.iter().cloned())?;
                let dir_clean = existing_children.iter().all(|child_rel| {
                    baseline.entries.get(child_rel).is_some()
                        && dir_snapshot.entries.get(child_rel) == baseline.entries.get(child_rel)
                        && !after.entries.contains_key(child_rel)
                });
                if dir_clean {
                    replaced_dirs.insert((*path).to_path_buf());
                    continue;
                }
            }
            return Err(io::Error::other(format!(
                "工作区路径冲突：{}",
                path.display()
            )));
        }
    }

    let backup_root = tempfile::Builder::new()
        .prefix(".polaris-integrate-backup-")
        .tempdir_in(parent)?;
    let mut rollback = Vec::new();
    let mut backup_seq = 0usize;

    let apply_result: io::Result<bool> = (|| {
        let mut changed = false;
        let mut deletions = Vec::new();
        let mut upserts = Vec::new();
        for path in changes {
            let entry = after.entries.get(path);
            if current.entries.get(path) == entry && !replaced_dirs.contains(path) {
                continue;
            }
            if let Some(entry) = entry {
                upserts.push((path, entry));
            } else {
                deletions.push(path);
            }
        }

        // 1. Apply deletions first (skip paths inside a directory that will be atomically moved as a whole).
        for path in deletions {
            if path
                .ancestors()
                .skip(1)
                .any(|anc| replaced_dirs.contains(anc))
            {
                continue;
            }
            let target = parent.join(path);
            if fs::symlink_metadata(&target).is_ok() {
                backup_seq += 1;
                let backup = backup_root.path().join(format!("del-{backup_seq}"));
                fs::rename(&target, &backup)?;
                rollback.push(RollbackOp::Restore {
                    target: target.clone(),
                    backup,
                });
                prune_empty_ancestors(target.parent(), parent);
                changed = true;
            }
        }

        // 2. Apply additions, modifications, and directory-to-file/symlink replacements.
        for (path, entry) in upserts {
            let target = parent.join(path);
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }
            backup_seq += 1;
            let staged = backup_root.path().join(format!("stage-{backup_seq}"));
            copy_entry(&child_path.join(path), &staged, entry)?;

            if fs::symlink_metadata(&target).is_ok() {
                backup_seq += 1;
                let backup = backup_root.path().join(format!("bak-{backup_seq}"));
                fs::rename(&target, &backup)?;
                rollback.push(RollbackOp::Restore {
                    target: target.clone(),
                    backup,
                });
            } else {
                rollback.push(RollbackOp::RemoveNew {
                    target: target.clone(),
                });
            }
            fs::rename(&staged, &target)?;
            changed = true;
        }
        Ok(changed)
    })();

    match apply_result {
        Ok(changed) => {
            drop(backup_root);
            fs::remove_dir_all(child_path)?;
            Ok(changed)
        }
        Err(error) => {
            rollback_integration(rollback, parent);
            drop(backup_root);
            Err(error)
        }
    }
}

fn copy_and_hash_entry(source: &Path, target: &Path, entry: &Entry) -> io::Result<Entry> {
    match entry {
        Entry::File { .. } => {
            let mut reader = fs::File::open(source)?;
            let src_meta = reader.metadata()?;
            let mut writer = fs::File::create(target)?;
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&buf[..n])?;
                hasher.update(&buf[..n]);
            }
            drop(writer);
            fs::set_permissions(target, src_meta.permissions())?;
            Ok(Entry::File {
                digest: hasher.finalize().into(),
                executable: meta_executable(&src_meta),
            })
        }
        Entry::Link(_) => {
            let current_link = fs::read_link(source)?;
            let actual = Entry::Link(current_link);
            copy_entry(source, target, &actual)?;
            Ok(actual)
        }
    }
}

fn copy_entry(source: &Path, target: &Path, entry: &Entry) -> io::Result<()> {
    match entry {
        Entry::File { .. } => fs::copy(source, target).map(|_| ()),
        Entry::Link(link) => {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(link, target)
            }
            #[cfg(windows)]
            {
                if source.is_dir() {
                    std::os::windows::fs::symlink_dir(link, target)
                } else {
                    std::os::windows::fs::symlink_file(link, target)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn removed_files_stay_deleted_when_a_directory_becomes_a_link() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let file = PathBuf::from("folder/text");
        fs::create_dir(root.path().join("folder")).unwrap();
        fs::write(root.path().join(&file), "old").unwrap();
        let before = Snapshot::capture(root.path()).unwrap();
        fs::remove_dir_all(root.path().join("folder")).unwrap();
        fs::write(external.path().join("text"), "old").unwrap();
        std::os::unix::fs::symlink(external.path(), root.path().join("folder")).unwrap();
        let after = Snapshot::capture_including(root.path(), before.entries.keys()).unwrap();
        assert!(matches!(after.entries.get(Path::new("folder")), Some(Entry::Link(_))));
        assert!(!after.entries.contains_key(&file));
        let paths = BTreeSet::from([PathBuf::from("folder"), file]);
        let approved = Snapshot::changed_digest(root.path(), paths.clone()).unwrap();
        fs::write(external.path().join("text"), "changed elsewhere").unwrap();
        assert_eq!(Snapshot::changed_digest(root.path(), paths).unwrap(), approved);
    }

    #[test]
    fn discovery_rejects_a_checkout_copied_after_a_source_change() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("shared-config");
        fs::write(&path, "initial").unwrap();
        let snapshot = Snapshot::capture(root.path()).unwrap();
        let sibling = ChildWorkspace::create(root.path(), &snapshot).unwrap();
        assert!(sibling.matches_source(&snapshot));
        fs::write(&path, "changed").unwrap();
        let changed = ChildWorkspace::create(root.path(), &snapshot).unwrap();
        assert!(!changed.matches_source(&snapshot));
    }

    #[test]
    fn summary_limit_preserves_all_changes_and_their_fingerprint() {
        let root = tempfile::tempdir().unwrap();
        let write = |name: &str, body: &str| fs::write(root.path().join(name), body).unwrap();
        write("b", "before");
        write("d", "removed");
        write("e", "unchanged");
        let before = Snapshot::capture(root.path()).unwrap();
        assert!(Arc::ptr_eq(&before.entries, &before.clone().entries));
        let encoded = serde_json::to_vec(&before).unwrap();
        let restored: Snapshot = serde_json::from_slice(&encoded).unwrap();
        assert!(restored.changes(&before).is_empty());
        write("a", "added");
        write("b", "after");
        write("c", "added");
        fs::remove_file(root.path().join("d")).unwrap();
        write("f", "added");
        let limited = before.evidence(root.path(), 1).unwrap().unwrap();
        let full = restored.evidence(root.path(), 5).unwrap().unwrap();
        assert_eq!(limited.paths, "added: a\n… 4 additional changed paths");
        assert_eq!(full.paths, "added: a\nmodified: b\nadded: c\ndeleted: d\nadded: f");
        assert_eq!(limited.files.len(), 5);
        assert_eq!(limited.files, full.files);
        assert_eq!(limited.fingerprint, full.fingerprint);
        write("f", "changed outside the visible summary");
        let updated = before.evidence(root.path(), 1).unwrap().unwrap();
        assert_eq!(limited.paths, updated.paths);
        assert_ne!(limited.fingerprint, updated.fingerprint);
    }

    #[test]
    fn preserved_timestamp_does_not_hide_a_same_size_edit() {
        let parent = tempfile::tempdir().unwrap();
        let target = parent.path().join("input.txt");
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let write = |data: &str| {
            fs::write(&target, data).unwrap();
            fs::File::options()
                .write(true)
                .open(&target)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };
        write("AAAA");
        let baseline = Snapshot::capture(parent.path()).unwrap();
        let mut worker = ChildWorkspace::create(parent.path(), &baseline).unwrap();
        fs::write(worker.path().join("input.txt"), "CCCC").unwrap();
        write("BBBB");

        let delta = baseline.evidence(parent.path(), 1).unwrap().unwrap();
        assert_eq!(delta.paths, "modified: input.txt");
        assert!(worker.integrate(parent.path()).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "BBBB");
    }

    #[test]
    fn conflicting_changes_leave_the_parent_and_worker_versions_available() {
        let parent = tempfile::tempdir().unwrap();
        let target = parent.path().join("shared.txt");
        fs::write(&target, "original").unwrap();
        fs::write(parent.path().join(".gitignore"), "*.tmp\n").unwrap();
        let baseline = Snapshot::capture(parent.path()).unwrap();
        let mut first = ChildWorkspace::create(parent.path(), &baseline).unwrap();
        let mut second = ChildWorkspace::create(parent.path(), &baseline).unwrap();
        fs::write(first.path().join("shared.txt"), "accepted").unwrap();
        fs::write(first.path().join("build.tmp"), "ignored").unwrap();
        fs::write(second.path().join("shared.txt"), "conflicting").unwrap();
        first.integrate(parent.path()).unwrap();
        assert!(!parent.path().join("build.tmp").exists());
        assert!(!first.path().exists());
        assert!(second.integrate(parent.path()).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "accepted");
        assert_eq!(
            fs::read_to_string(second.path().join("shared.txt")).unwrap(),
            "conflicting"
        );
        assert!(second.recover().contains("polaris-worker-"));
        let retained_path = second.path().to_owned();
        drop(second);
        assert!(retained_path.exists());
        fs::remove_dir_all(retained_path).unwrap();

        let dropped = ChildWorkspace::create(parent.path(), &baseline).unwrap();
        let dropped_path = dropped.path().to_owned();
        assert!(dropped_path.exists());
        drop(dropped);
        assert!(!dropped_path.exists());
    }

    #[test]
    fn child_integration_honors_parent_git_info_exclude_without_drift() {
        let parent = tempfile::tempdir().unwrap();
        let init = git_command(parent.path())
            .stdin(Stdio::null())
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(init.success());
        fs::write(parent.path().join(".git/info/exclude"), "*.scratch\n").unwrap();
        fs::write(parent.path().join("tracked.txt"), "v1").unwrap();

        let baseline = Snapshot::capture(parent.path()).unwrap();
        let mut worker = ChildWorkspace::create(parent.path(), &baseline).unwrap();
        fs::write(worker.path().join("tracked.txt"), "v2").unwrap();
        // Created in isolated copy without `.git`; must still be ignored by parent's `.git/info/exclude`.
        fs::write(worker.path().join("temp.scratch"), "noise").unwrap();

        worker.integrate(parent.path()).unwrap();
        assert_eq!(fs::read_to_string(parent.path().join("tracked.txt")).unwrap(), "v2");
        assert!(!parent.path().join("temp.scratch").exists());
    }

    #[cfg(unix)]
    #[test]
    fn integrate_supports_directory_to_file_and_symlink_and_detects_real_conflict() {
        let parent = tempfile::tempdir().unwrap();
        fs::create_dir_all(parent.path().join("dir_to_file")).unwrap();
        fs::write(parent.path().join("dir_to_file/a.txt"), "old").unwrap();
        fs::create_dir_all(parent.path().join("dir_to_link")).unwrap();
        fs::write(parent.path().join("dir_to_link/b.txt"), "old").unwrap();
        fs::write(parent.path().join("target.txt"), "hello").unwrap();

        let baseline = Snapshot::capture(parent.path()).unwrap();
        let mut worker = ChildWorkspace::create(parent.path(), &baseline).unwrap();
        fs::remove_dir_all(worker.path().join("dir_to_file")).unwrap();
        fs::write(worker.path().join("dir_to_file"), "now-a-file").unwrap();
        fs::remove_dir_all(worker.path().join("dir_to_link")).unwrap();
        std::os::unix::fs::symlink("target.txt", worker.path().join("dir_to_link")).unwrap();

        worker.integrate(parent.path()).unwrap();
        assert!(parent.path().join("dir_to_file").is_file());
        assert_eq!(
            fs::read_to_string(parent.path().join("dir_to_file")).unwrap(),
            "now-a-file"
        );
        assert!(fs::symlink_metadata(parent.path().join("dir_to_link"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read_link(parent.path().join("dir_to_link")).unwrap(),
            PathBuf::from("target.txt")
        );

        // If parent has a new concurrent file inside a directory being replaced, conflict MUST be reported.
        let parent2 = tempfile::tempdir().unwrap();
        fs::create_dir_all(parent2.path().join("box")).unwrap();
        fs::write(parent2.path().join("box/a.txt"), "old").unwrap();
        let base2 = Snapshot::capture(parent2.path()).unwrap();
        let mut w2 = ChildWorkspace::create(parent2.path(), &base2).unwrap();
        fs::remove_dir_all(w2.path().join("box")).unwrap();
        fs::write(w2.path().join("box"), "file").unwrap();
        fs::write(parent2.path().join("box/extra.txt"), "concurrent").unwrap();
        assert!(w2.integrate(parent2.path()).is_err());
        assert!(parent2.path().join("box/extra.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn integrate_rolls_back_earlier_writes_on_midway_failure() {
        use std::os::unix::fs::PermissionsExt;

        let parent = tempfile::tempdir().unwrap();
        fs::write(parent.path().join("a_first.txt"), "before").unwrap();
        fs::create_dir_all(parent.path().join("z_locked")).unwrap();
        fs::write(parent.path().join("z_locked/b_second.txt"), "before-b").unwrap();

        let baseline = Snapshot::capture(parent.path()).unwrap();
        let mut worker = ChildWorkspace::create(parent.path(), &baseline).unwrap();
        fs::write(worker.path().join("a_first.txt"), "after").unwrap();
        fs::write(worker.path().join("z_locked/b_second.txt"), "after-b").unwrap();

        // Make z_locked read-only so renaming into z_locked fails midway after a_first.txt succeeded.
        fs::set_permissions(parent.path().join("z_locked"), fs::Permissions::from_mode(0o555))
            .unwrap();
        let res = worker.integrate(parent.path());
        fs::set_permissions(parent.path().join("z_locked"), fs::Permissions::from_mode(0o755))
            .unwrap();

        assert!(res.is_err());
        assert_eq!(
            fs::read_to_string(parent.path().join("a_first.txt")).unwrap(),
            "before",
            "earlier write must be rolled back when a later path fails"
        );
        assert_eq!(
            fs::read_to_string(parent.path().join("z_locked/b_second.txt")).unwrap(),
            "before-b"
        );
    }

    #[cfg(unix)]
    #[test]
    fn copy_and_hash_entry_reads_live_symlink_target() {
        let parent = tempfile::tempdir().unwrap();
        fs::write(parent.path().join("v1.txt"), "1").unwrap();
        fs::write(parent.path().join("v2.txt"), "2").unwrap();
        std::os::unix::fs::symlink("v1.txt", parent.path().join("cur")).unwrap();

        let baseline = Snapshot::capture(parent.path()).unwrap();
        // Mutate the symlink in parent between Snapshot::capture and ChildWorkspace::create.
        fs::remove_file(parent.path().join("cur")).unwrap();
        std::os::unix::fs::symlink("v2.txt", parent.path().join("cur")).unwrap();

        let worker = ChildWorkspace::create(parent.path(), &baseline).unwrap();
        assert_eq!(
            fs::read_link(worker.path().join("cur")).unwrap(),
            PathBuf::from("v2.txt")
        );
        assert!(
            !worker.matches_source(&baseline),
            "live symlink change must be reflected in worker baseline"
        );
    }
}
