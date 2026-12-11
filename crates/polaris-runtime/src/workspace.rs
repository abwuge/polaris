//! Read-only workspace comparisons and isolated copies for delegated work.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

mod hex32 {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = [0u8; 64];
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for (i, byte) in bytes.iter().enumerate() {
            out[i * 2] = HEX[(byte >> 4) as usize];
            out[i * 2 + 1] = HEX[(byte & 0x0f) as usize];
        }
        serializer.serialize_str(std::str::from_utf8(&out).expect("valid hex"))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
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

fn system_time_nanos(time: SystemTime) -> Option<i128> {
    time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_nanos() as i128)
}

fn now_nanos() -> Option<i128> {
    system_time_nanos(SystemTime::now())
}

fn meta_mtime_nanos(meta: &fs::Metadata) -> Option<i128> {
    meta.modified().ok().and_then(system_time_nanos)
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

#[derive(Clone, Eq, serde::Serialize, serde::Deserialize)]
enum Entry {
    File {
        #[serde(with = "hex32")]
        digest: [u8; 32],
        executable: bool,
        #[serde(default)]
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtime_nanos: Option<i128>,
    },
    Link(PathBuf),
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::File { digest: a, executable: ae, .. },
                Self::File { digest: b, executable: be, .. },
            ) => a == b && ae == be,
            (Self::Link(a), Self::Link(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Snapshot {
    entries: BTreeMap<PathBuf, Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    captured_nanos: Option<i128>,
}

pub(crate) struct Changes {
    /// Exact changed paths and final bytes, not a bounded display excerpt.
    /// None denotes deletion, symlink or executable-bit change.
    pub(crate) files: BTreeMap<PathBuf, Option<[u8; 32]>>,
    pub(crate) paths: String,
    pub(crate) fingerprint: [u8; 32],
}

impl Snapshot {
    pub(crate) async fn capture_async(root: PathBuf) -> io::Result<Self> {
        tokio::task::spawn_blocking(move || Self::capture(&root))
            .await
            .map_err(io::Error::other)?
    }

    pub(crate) async fn evidence_async(self, root: PathBuf) -> io::Result<Option<Changes>> {
        tokio::task::spawn_blocking(move || self.evidence(&root))
            .await
            .map_err(io::Error::other)?
    }

    pub(crate) fn capture(root: &Path) -> io::Result<Self> {
        Self::capture_including(root, std::iter::empty(), None)
    }

    fn capture_including<'a>(
        root: &Path,
        included: impl IntoIterator<Item = &'a PathBuf>,
        previous: Option<&Self>,
    ) -> io::Result<Self> {
        let mut files: BTreeSet<_> = included.into_iter().cloned().collect();
        if root.ancestors().any(|dir| dir.join(".git").exists()) {
            let output = Command::new("git")
                .current_dir(root)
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

        let captured_nanos = now_nanos();
        let mut entries = BTreeMap::new();
        for path in files {
            let full = root.join(&path);
            let meta = match fs::symlink_metadata(&full) {
                Ok(meta) => meta,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if meta.is_file() {
                let size = meta.len();
                let mtime_nanos = meta_mtime_nanos(&meta);
                let executable = meta_executable(&meta);
                // Reuse the prior digest only when (size, mtime) match and the
                // file's mtime was already at least 1s older than the prior
                // snapshot capture (avoiding racy same-tick edits).
                let cached_digest = previous.and_then(|prev| {
                    let prev_cap = prev.captured_nanos?;
                    let cur_mtime = mtime_nanos?;
                    if prev_cap.saturating_sub(cur_mtime) < 1_000_000_000 {
                        return None;
                    }
                    match prev.entries.get(&path) {
                        Some(Entry::File {
                            digest,
                            size: prev_size,
                            mtime_nanos: Some(prev_mtime),
                            ..
                        }) if *prev_size == size && *prev_mtime == cur_mtime => Some(*digest),
                        _ => None,
                    }
                });
                let digest = match cached_digest {
                    Some(digest) => digest,
                    None => {
                        let mut hasher = Sha256::new();
                        io::copy(&mut fs::File::open(&full)?, &mut hasher)?;
                        hasher.finalize().into()
                    }
                };
                entries.insert(
                    path,
                    Entry::File {
                        digest,
                        executable,
                        size,
                        mtime_nanos,
                    },
                );
            } else if meta.is_symlink() {
                entries.insert(path, Entry::Link(fs::read_link(full)?));
            }
        }
        Ok(Self {
            entries,
            captured_nanos,
        })
    }

    fn changes<'a>(&'a self, after: &'a Self) -> Vec<&'a Path> {
        self.entries
            .keys()
            .chain(after.entries.keys())
            .filter(|path| self.entries.get(*path) != after.entries.get(*path))
            .map(PathBuf::as_path)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn evidence(&self, root: &Path) -> io::Result<Option<Changes>> {
        let after = Self::capture_including(root, self.entries.keys(), Some(self))?;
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
                    Some(Entry::File { executable: before, .. }),
                    Some(Entry::File { digest, executable, .. }),
                ) if before == executable => Some(*digest),
                (None, Some(Entry::File { digest, executable: false, .. })) => Some(*digest),
                _ => None,
            };
            files.insert((*path).to_owned(), digest);
            fingerprint.update(path.as_os_str().as_encoded_bytes());
            fingerprint.update([0]);
            let action = match after.entries.get(*path) {
                Some(entry) => {
                    match entry {
                        Entry::File { digest, executable, .. } => {
                            fingerprint.update([1, u8::from(*executable)]);
                            fingerprint.update(digest);
                        }
                        Entry::Link(link) => {
                            fingerprint.update([2]);
                            fingerprint.update(link.as_os_str().as_encoded_bytes());
                            fingerprint.update([0]);
                        }
                    }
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
            if index < 100 {
                paths.push(format!("{action}: {}", path.display()));
            }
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

impl Drop for ChildWorkspace {
    fn drop(&mut self) {
        if !self.retained {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

impl ChildWorkspace {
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
        for (path, entry) in &source.entries {
            let target = directory.path().join(path);
            fs::create_dir_all(target.parent().unwrap())?;
            let copied = copy_and_hash_entry(&parent.join(path), &target, entry)?;
            entries.insert(path.clone(), copied);
        }
        let baseline = Snapshot {
            entries,
            captured_nanos: now_nanos(),
        };
        Ok(Self {
            path: directory.keep(),
            baseline,
            retained: false,
        })
    }

    pub(crate) fn state(&self) -> ChildWorkspaceState {
        ChildWorkspaceState { path: self.path.clone(), baseline: self.baseline.clone() }
    }

    /// A retained, unmerged checkout is part of the role's work, not a new
    /// delegation. Its original baseline is necessary for conflict detection.
    pub(crate) fn reopen(state: ChildWorkspaceState) -> Option<Self> {
        if !state.path.is_dir()
            || !state.path.file_name().and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("polaris-worker-"))
        {
            return None;
        }
        Some(Self { path: state.path, baseline: state.baseline, retained: true })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Once the worker's recovery path has been durably published, dropping
    /// its future must not delete unmerged work. Normal merge/recovery still
    /// removes the copy explicitly when it is no longer needed.
    pub(crate) fn retain_if_interrupted(&mut self) {
        self.retained = true;
    }

    pub(crate) async fn integrate_async(&mut self, parent: PathBuf) -> io::Result<()> {
        let path = self.path.clone();
        let baseline = self.baseline.clone();
        tokio::task::spawn_blocking(move || integrate_paths(&path, &baseline, &parent))
            .await
            .map_err(io::Error::other)??;
        self.retained = true;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn integrate(&mut self, parent: &Path) -> io::Result<()> {
        integrate_paths(&self.path, &self.baseline, parent)?;
        self.retained = true;
        Ok(())
    }

    pub(crate) async fn recover_async(&mut self) -> String {
        let path = self.path.clone();
        let baseline = self.baseline.clone();
        let kept = tokio::task::spawn_blocking(move || {
            if Snapshot::capture_including(&path, baseline.entries.keys(), Some(&baseline))
                .is_ok_and(|after| baseline.changes(&after).is_empty())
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
        if Snapshot::capture_including(&self.path, self.baseline.entries.keys(), Some(&self.baseline))
            .is_ok_and(|after| self.baseline.changes(&after).is_empty())
            && fs::remove_dir_all(&self.path).is_ok()
        {
            self.retained = true;
            return String::new();
        }
        self.retained = true;
        format!("工作副本：{}", self.path.display())
    }
}

fn integrate_paths(child_path: &Path, baseline: &Snapshot, parent: &Path) -> io::Result<()> {
    let after = Snapshot::capture_including(child_path, baseline.entries.keys(), Some(baseline))?;
    let current = Snapshot::capture_including(parent, std::iter::empty(), Some(baseline))?;
    let changes = baseline.changes(&after);
    for path in &changes {
        let target = parent.join(path);
        let current_entry = current.entries.get(*path);
        if (current_entry != baseline.entries.get(*path) && current_entry != after.entries.get(*path))
            || target
                .ancestors()
                .skip(1)
                .take_while(|dir| *dir != parent)
                .any(|dir| fs::symlink_metadata(dir).is_ok_and(|meta| !meta.is_dir()))
            || (current_entry.is_none() && target.symlink_metadata().is_ok())
        {
            return Err(io::Error::other(format!(
                "工作区路径冲突：{}",
                path.display()
            )));
        }
    }
    for path in changes {
        let entry = after.entries.get(path);
        if current.entries.get(path) == entry {
            continue;
        }
        let target = parent.join(path);
        if let Some(entry) = entry {
            fs::create_dir_all(target.parent().unwrap())?;
            let staging = tempfile::tempdir_in(target.parent().unwrap())?;
            let staged = staging.path().join("entry");
            copy_entry(&child_path.join(path), &staged, entry)?;
            fs::rename(staged, target)?;
        } else {
            fs::remove_file(target)?;
        }
    }
    fs::remove_dir_all(child_path)
}

fn copy_and_hash_entry(source: &Path, target: &Path, entry: &Entry) -> io::Result<Entry> {
    match entry {
        Entry::File { .. } => {
            let mut reader = fs::File::open(source)?;
            let src_meta = reader.metadata()?;
            let mut writer = fs::File::create(target)?;
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            let mut size = 0u64;
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&buf[..n])?;
                hasher.update(&buf[..n]);
                size += n as u64;
            }
            drop(writer);
            fs::set_permissions(target, src_meta.permissions())?;
            let dst_meta = fs::symlink_metadata(target)?;
            Ok(Entry::File {
                digest: hasher.finalize().into(),
                executable: meta_executable(&dst_meta),
                size,
                mtime_nanos: meta_mtime_nanos(&dst_meta),
            })
        }
        Entry::Link(link) => {
            copy_entry(source, target, entry)?;
            Ok(Entry::Link(link.clone()))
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
}
