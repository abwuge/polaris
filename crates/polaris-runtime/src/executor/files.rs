//! Coordinate workspace reads and retain the versions required by structured writes.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, RwLock};

// Share reads while serializing writers across aliases in the same workspace.
type WorkspaceLocks = HashMap<PathBuf, Arc<RwLock<()>>>;
static STRUCTURED_FILE_IO: LazyLock<Mutex<WorkspaceLocks>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn workspace_file_lock(workspace: &Path) -> Arc<RwLock<()>> {
    let key = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let mut locks = STRUCTURED_FILE_IO.lock().unwrap_or_else(|e| e.into_inner());
    if locks.len() > 64 {
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    locks.entry(key).or_default().clone()
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum FileVersion {
    Missing,
    Present([u8; 32]),
    Page {
        offset: usize,
        bytes: usize,
        digest: [u8; 32],
        revision: FileRevision,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FileRevision {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl FileRevision {
    fn read(meta: &std::fs::Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

impl FileVersion {
    pub(super) fn matches(&self, path: &Path, current: &io::Result<Vec<u8>>) -> bool {
        match (self, current) {
            (Self::Missing, Err(error)) => error.kind() == io::ErrorKind::NotFound,
            (Self::Present(expected), Ok(contents)) => {
                Sha256::digest(contents).as_slice() == expected
            }
            (
                Self::Page {
                    offset,
                    bytes,
                    digest,
                    revision,
                },
                Ok(contents),
            ) => {
                std::fs::metadata(path)
                    .and_then(|m| FileRevision::read(&m))
                    .as_ref()
                    .ok()
                    == Some(revision)
                    && contents
                        .get(*offset..offset.saturating_add(*bytes))
                        .is_some_and(|page| Sha256::digest(page).as_slice() == digest)
            }
            _ => false,
        }
    }
}

pub(super) struct ReadPage {
    pub text: String,
    pub total: usize,
    pub version: FileVersion,
    pub digest: String,
}

pub(super) fn read_page(path: &Path, offset: usize, limit: usize) -> io::Result<ReadPage> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    let total = usize::try_from(meta.len()).map_err(io::Error::other)?;
    let invalid_offset =
        || io::Error::new(io::ErrorKind::InvalidInput, "Invalid UTF-8 byte offset");
    let remaining = total.checked_sub(offset).ok_or_else(invalid_offset)?;
    let count = limit.min(remaining);
    file.seek(SeekFrom::Start(offset as u64))?;
    let mut data = Vec::new();
    (&mut file).take(count as u64).read_to_end(&mut data)?;
    let revision = FileRevision::read(&meta)?;
    if data.len() != count || FileRevision::read(&file.metadata()?)? != revision {
        return Err(io::Error::other(
            "File changed during read, retry the requested range.",
        ));
    }
    if offset > 0 && data.first().is_some_and(|byte| byte & 0xc0 == 0x80) {
        return Err(invalid_offset());
    }
    let text = match String::from_utf8(data) {
        Ok(text) => text,
        Err(error) if count < remaining && error.utf8_error().error_len().is_none() => {
            let end = error.utf8_error().valid_up_to();
            let mut data = error.into_bytes();
            data.truncate(end);
            String::from_utf8(data).expect("validated UTF-8 prefix")
        }
        Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
    };
    if remaining != 0 && text.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Insufficient room for the next UTF-8 character; narrow the requested scope or free context."));
    }
    let hash = Sha256::digest(text.as_bytes());
    let digest = hash.into();
    let version = if text.len() == total {
        FileVersion::Present(digest)
    } else {
        FileVersion::Page {
            offset,
            bytes: text.len(),
            digest,
            revision,
        }
    };
    Ok(ReadPage {
        text,
        total,
        version,
        digest: format!("{hash:x}"),
    })
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct FileObservation {
    pub path: PathBuf,
    pub target: PathBuf,
    pub version: FileVersion,
}

// Logical paths and resolved targets both identify a previous observation.
// Keep the newer one when two aliases have been used for the same file.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct FileVersions {
    latest: HashMap<PathBuf, (usize, FileVersion)>,
    sequence: usize,
}

impl FileVersions {
    pub(super) fn record(&mut self, observation: &FileObservation) {
        self.sequence += 1;
        let current = (self.sequence, observation.version.clone());
        if observation.path != observation.target {
            self.latest
                .insert(observation.target.clone(), current.clone());
        }
        self.latest.insert(observation.path.clone(), current);
    }

    pub(super) fn get(&self, path: &Path, target: &Path) -> Option<&FileVersion> {
        [path, target]
            .into_iter()
            .filter_map(|key| self.latest.get(key))
            .max_by_key(|(seq, _)| *seq)
            .map(|(_, version)| version)
    }
}

pub(super) async fn structured_file_io<T: Send + 'static>(
    workspace: PathBuf,
    write: bool,
    f: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    // The blocking operation owns the guard, even if the async caller is cancelled.
    tokio::task::spawn_blocking(move || {
        let lock = workspace_file_lock(&workspace);
        if write {
            let _guard = lock
                .write()
                .map_err(|_| io::Error::other("file write lock poisoned"))?;
            Ok(f())
        } else {
            let _guard = lock
                .read()
                .map_err(|_| io::Error::other("file read lock poisoned"))?;
            Ok(f())
        }
    })
    .await
    .map_err(io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_reads_validate_only_the_requested_utf8_range() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("page");
        std::fs::write(&path, [0xff, b'a', b'b', b'c', 0xff]).unwrap();
        let page = read_page(&path, 1, 3).unwrap();
        assert_eq!(page.text, "abc");
        assert_eq!(page.total, 5);
        assert!(read_page(&path, 0, 5).is_err());
        assert!(read_page(&path, 5, 1).unwrap().text.is_empty());
        assert!(read_page(&path, 6, 1).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_file_outside_the_observed_page_invalidates_the_receipt() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("page");
        std::fs::write(&path, "prefix-AAA").unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        let page = read_page(&path, 0, 6).unwrap();
        assert!(page.version.matches(&path, &std::fs::read(&path)));
        let replacement = root.path().join("replacement");
        std::fs::write(&replacement, "prefix-BBB").unwrap();
        std::fs::File::open(&replacement)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(!page.version.matches(&path, &std::fs::read(&path)));
    }
}
