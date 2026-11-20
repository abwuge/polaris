//! Read-only workspace comparisons and isolated copies for delegated work.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

#[derive(PartialEq, Eq)]
enum Entry {
    File { digest: [u8; 32], executable: bool },
    Link(PathBuf),
}

pub(crate) struct Snapshot(BTreeMap<PathBuf, Entry>);

pub(crate) struct Changes {
    pub(crate) paths: String,
    pub(crate) fingerprint: [u8; 32],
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

        let mut entries = BTreeMap::new();
        for path in files {
            let full = root.join(&path);
            let meta = match fs::symlink_metadata(&full) {
                Ok(meta) => meta,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if meta.is_file() {
                let mut digest = Sha256::new();
                io::copy(&mut fs::File::open(&full)?, &mut digest)?;
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                entries.insert(
                    path,
                    Entry::File {
                        digest: digest.finalize().into(),
                        executable,
                    },
                );
            } else if meta.is_symlink() {
                entries.insert(path, Entry::Link(fs::read_link(full)?));
            }
        }
        Ok(Self(entries))
    }

    fn changes<'a>(&'a self, after: &'a Self) -> Vec<&'a Path> {
        self.0
            .keys()
            .chain(after.0.keys())
            .filter(|path| self.0.get(*path) != after.0.get(*path))
            .map(PathBuf::as_path)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn evidence(&self, root: &Path) -> io::Result<Option<Changes>> {
        let after = Self::capture_including(root, self.0.keys())?;
        let changed = self.changes(&after);
        if changed.is_empty() {
            return Ok(None);
        }
        let mut fingerprint = Sha256::new();
        let mut paths = Vec::new();
        for (index, path) in changed.iter().enumerate() {
            fingerprint.update(path.as_os_str().as_encoded_bytes());
            fingerprint.update([0]);
            let action = match after.0.get(*path) {
                Some(entry) => {
                    match entry {
                        Entry::File { digest, executable } => {
                            fingerprint.update([1, u8::from(*executable)]);
                            fingerprint.update(digest);
                        }
                        Entry::Link(link) => {
                            fingerprint.update([2]);
                            fingerprint.update(link.as_os_str().as_encoded_bytes());
                            fingerprint.update([0]);
                        }
                    }
                    if self.0.contains_key(*path) {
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
            paths: paths.join("\n"),
            fingerprint: fingerprint.finalize().into(),
        }))
    }
}

pub(crate) struct ChildWorkspace {
    path: PathBuf,
    baseline: Snapshot,
}

impl ChildWorkspace {
    pub(crate) fn create(parent: &Path, source: &Snapshot) -> io::Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("polaris-worker-")
            .tempdir()?;
        for (path, entry) in &source.0 {
            let target = directory.path().join(path);
            fs::create_dir_all(target.parent().unwrap())?;
            copy_entry(&parent.join(path), &target, entry)?;
        }
        // Use the same selection rules for comparisons within this private copy.
        let baseline = Snapshot::capture_including(directory.path(), source.0.keys())?;
        Ok(Self {
            path: directory.keep(),
            baseline,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn integrate(&self, parent: &Path) -> io::Result<()> {
        let after = Snapshot::capture_including(&self.path, self.baseline.0.keys())?;
        let current = Snapshot::capture(parent)?;
        let changes = self.baseline.changes(&after);
        for path in &changes {
            let target = parent.join(path);
            let current_entry = current.0.get(*path);
            if (current_entry != self.baseline.0.get(*path) && current_entry != after.0.get(*path))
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
            let entry = after.0.get(path);
            if current.0.get(path) == entry {
                continue;
            }
            let target = parent.join(path);
            if let Some(entry) = entry {
                fs::create_dir_all(target.parent().unwrap())?;
                let staging = tempfile::tempdir_in(target.parent().unwrap())?;
                let staged = staging.path().join("entry");
                copy_entry(&self.path.join(path), &staged, entry)?;
                fs::rename(staged, target)?;
            } else {
                fs::remove_file(target)?;
            }
        }
        fs::remove_dir_all(&self.path)
    }

    pub(crate) fn recover(&self) -> String {
        if Snapshot::capture_including(&self.path, self.baseline.0.keys())
            .is_ok_and(|after| self.baseline.changes(&after).is_empty())
            && fs::remove_dir_all(&self.path).is_ok()
        {
            return String::new();
        }
        format!("工作副本：{}", self.path.display())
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
        let first = ChildWorkspace::create(parent.path(), &baseline).unwrap();
        let second = ChildWorkspace::create(parent.path(), &baseline).unwrap();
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
        fs::remove_dir_all(second.path()).unwrap();
    }
}
