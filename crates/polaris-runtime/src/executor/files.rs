//! Coordinate workspace reads and retain the versions required by structured writes.
use crate::text_page::{self, FileRevision};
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
    if let Some(lock) = locks.get(&key) {
        return lock.clone();
    }
    // Reclaim idle entries before growing the table. A checked-out lock
    // always has another owner and cannot be evicted.
    if locks.len() == locks.capacity() {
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

/// A match can overlap itself. Locate both ends, even for e.g. "aaa" / "aa".
/// Diagnostic hints only point at byte offsets. Never substitute a near match.
pub(super) fn replacement_start(text: &str, old: &str) -> Result<usize, String> {
    let Some(first) = text.find(old) else {
        let mut message = "No exact match. No write was made.".to_owned();
        if let Some(line) = old.lines().map(str::trim).max_by_key(|s| s.len()) {
            if let Some(offset) = text.find(line).filter(|_| !line.is_empty()) {
                if text.rfind(line) == Some(offset) {
                    message.push_str(&format!(" One line matches at offset={offset}. Re-read and revise the match."));
                    return Err(message);
                }
            }
        }
        message.push_str(" Inspect for a distinctive literal and re-read the surrounding range.");
        return Err(message);
    };
    let last = text.rfind(old).expect("forward match");
    if first != last {
        return Err(format!(
            "Multiple matches at UTF-8 byte offsets {first} and {last}. Include unique surrounding text. No write was made."
        ));
    }
    Ok(first)
}

pub(super) fn read_page(path: &Path, offset: usize, limit: usize) -> io::Result<ReadPage> {
    let text_page::TextPage { text, total, revision } = text_page::read(path, offset, limit)?;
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ObservedFileLock {
    pub path: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<usize>,
}

fn hex_digest(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExternalFileChange {
    Created,
    Modified,
    Deleted,
}

impl ExternalFileChange {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
        }
    }
}

fn display_relative_path(path: &Path, workspace: &Path, canonical_workspace: Option<&Path>) -> Option<String> {
    let rel = path
        .strip_prefix(workspace)
        .ok()
        .or_else(|| canonical_workspace.and_then(|cw| path.strip_prefix(cw).ok()))?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    let normalized = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    (!normalized.is_empty()).then_some(normalized)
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

    /// Return up to `limit` unique workspace-relative paths ordered by most
    /// recent observation first.
    pub(crate) fn observed_relative_paths(&self, workspace: &Path, limit: usize) -> Vec<String> {
        if limit == 0 || self.latest.is_empty() {
            return Vec::new();
        }
        let canonical = workspace.canonicalize().ok();
        let mut by_rel: HashMap<String, usize> = HashMap::new();
        for (path, (seq, _)) in &self.latest {
            let Some(rel) = display_relative_path(path, workspace, canonical.as_deref()) else {
                continue;
            };
            by_rel
                .entry(rel)
                .and_modify(|best| {
                    if *seq > *best {
                        *best = *seq;
                    }
                })
                .or_insert(*seq);
        }
        let mut items: Vec<(String, usize)> = by_rel.into_iter().collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items.truncate(limit);
        items.into_iter().map(|(rel, _)| rel).collect()
    }

    /// Return up to `limit` structured file version locks ordered by most recent
    /// observation first, for cross-agent `EvidenceManifest` handoffs.
    pub(crate) fn observed_file_locks(
        &self,
        workspace: &Path,
        limit: usize,
    ) -> Vec<ObservedFileLock> {
        if limit == 0 || self.latest.is_empty() {
            return Vec::new();
        }
        let canonical = workspace.canonicalize().ok();
        let mut by_rel: HashMap<String, (usize, &FileVersion)> = HashMap::new();
        for (path, (seq, version)) in &self.latest {
            let Some(rel) = display_relative_path(path, workspace, canonical.as_deref()) else {
                continue;
            };
            by_rel
                .entry(rel)
                .and_modify(|best| {
                    if *seq > best.0 {
                        *best = (*seq, version);
                    }
                })
                .or_insert((*seq, version));
        }
        let mut items: Vec<(String, usize, &FileVersion)> = by_rel
            .into_iter()
            .map(|(rel, (seq, version))| (rel, seq, version))
            .collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items.truncate(limit);
        items
            .into_iter()
            .map(|(path, _, version)| match version {
                FileVersion::Missing => ObservedFileLock {
                    path,
                    kind: "missing".into(),
                    sha256: None,
                    offset: None,
                    bytes: None,
                },
                FileVersion::Present(digest) => ObservedFileLock {
                    path,
                    kind: "full".into(),
                    sha256: Some(hex_digest(digest)),
                    offset: None,
                    bytes: None,
                },
                FileVersion::Page {
                    offset,
                    bytes,
                    digest,
                    ..
                } => ObservedFileLock {
                    path,
                    kind: "page".into(),
                    sha256: Some(hex_digest(digest)),
                    offset: Some(*offset),
                    bytes: Some(*bytes),
                },
            })
            .collect()
    }

    /// Check previously read/edited files inside `workspace` for external
    /// modifications, creations, or deletions.
    pub(crate) fn detect_external_changes(
        &self,
        workspace: &Path,
        max_hash_bytes: u64,
    ) -> Vec<(String, ExternalFileChange)> {
        if self.latest.is_empty() {
            return Vec::new();
        }
        let canonical = workspace.canonicalize().ok();
        let mut by_rel: HashMap<String, (usize, &FileVersion)> = HashMap::new();
        for (path, (seq, version)) in &self.latest {
            let Some(rel) = display_relative_path(path, workspace, canonical.as_deref()) else {
                continue;
            };
            by_rel
                .entry(rel)
                .and_modify(|entry| {
                    if *seq > entry.0 {
                        *entry = (*seq, version);
                    }
                })
                .or_insert((*seq, version));
        }

        let mut changes = Vec::new();
        for (rel, (_, version)) in by_rel {
            let disk_path = workspace.join(&rel);
            let meta = std::fs::metadata(&disk_path);
            let change = match (version, meta) {
                (FileVersion::Missing, Ok(_)) => Some(ExternalFileChange::Created),
                (FileVersion::Missing, Err(_)) => None,
                (FileVersion::Present(_) | FileVersion::Page { .. }, Err(err))
                    if err.kind() == io::ErrorKind::NotFound =>
                {
                    Some(ExternalFileChange::Deleted)
                }
                (FileVersion::Present(expected), Ok(meta)) => {
                    if !meta.is_file() || meta.len() > max_hash_bytes {
                        Some(ExternalFileChange::Modified)
                    } else {
                        match std::fs::read(&disk_path) {
                            Ok(bytes) if Sha256::digest(&bytes).as_slice() == expected => None,
                            Ok(_) => Some(ExternalFileChange::Modified),
                            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                                Some(ExternalFileChange::Deleted)
                            }
                            Err(_) => None,
                        }
                    }
                }
                (FileVersion::Page { revision, .. }, Ok(meta)) => {
                    if !meta.is_file() {
                        Some(ExternalFileChange::Modified)
                    } else if FileRevision::read(&meta).as_ref().ok() == Some(revision) {
                        None
                    } else {
                        Some(ExternalFileChange::Modified)
                    }
                }
                (_, Err(_)) => None,
            };
            if let Some(change) = change {
                changes.push((rel, change));
            }
        }
        changes.sort_by(|a, b| a.0.cmp(&b.0));
        changes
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

#[derive(Clone, Copy)]
enum DiffOp<'a> {
    Equal(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

/// Produce a bounded unified diff and changed-line count for display in tool steps.
pub(super) fn unified_diff(
    before: Option<&str>, after: &str, tuning: &polaris_core::RuntimeTuning,
) -> (String, u32) {
    let max_bytes = tuning.diff_preview_kib as usize * 1024;
    let context_lines = tuning.diff_context_lines as usize;
    let Some(before) = before.filter(|text| !text.is_empty()) else {
        // Counting without collecting keeps a new-file preview bounded even
        // for a generated file with millions of lines or one very long line.
        let total = after.lines().count();
        if total == 0 {
            return ("(空文件)".into(), 0);
        }
        let mut out = format!("@@ -0,0 +1,{total} @@\n");
        for (shown, line) in after.lines().enumerate() {
            if out.len() + line.len() + 2 > max_bytes {
                let remaining = total - shown;
                out.push_str(&format!("... (其余 {remaining} 行已省略)"));
                return (out, total as u32);
            }
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        out.pop();
        return (out, total as u32);
    };

    let new_lines: Vec<&str> = after.lines().collect();
    let old_lines: Vec<&str> = before.lines().collect();
    let mut prefix = 0usize;
    let common_limit = old_lines.len().min(new_lines.len());
    while prefix < common_limit && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < common_limit - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    if old_mid.is_empty() && new_mid.is_empty() {
        return ("(仅换行符变更)".into(), 1);
    }

    let mid_ops = if old_mid.len().saturating_mul(new_mid.len()) <= tuning.diff_cells as usize {
        lcs_diff(old_mid, new_mid)
    } else {
        let mut ops = Vec::with_capacity(old_mid.len() + new_mid.len());
        ops.extend(old_mid.iter().copied().map(DiffOp::Delete));
        ops.extend(new_mid.iter().copied().map(DiffOp::Insert));
        ops
    };

    let mut added = 0u32;
    let mut removed = 0u32;
    for op in &mid_ops {
        match op {
            DiffOp::Insert(_) => added += 1,
            DiffOp::Delete(_) => removed += 1,
            DiffOp::Equal(_) => {}
        }
    }
    let changed = added.max(removed).max(1);

    let lead_start = prefix.saturating_sub(context_lines);
    let tail_start = old_lines.len() - suffix;
    let tail_end = (tail_start + context_lines).min(old_lines.len());

    let mut ops = Vec::with_capacity((prefix - lead_start) + mid_ops.len() + (tail_end - tail_start));
    ops.extend(old_lines[lead_start..prefix].iter().copied().map(DiffOp::Equal));
    ops.extend(mid_ops);
    ops.extend(old_lines[tail_start..tail_end].iter().copied().map(DiffOp::Equal));

    // Split into hunks separated by more than 2 * context_lines unchanged lines.
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    let mut idx = 0usize;
    while idx < ops.len() {
        if matches!(ops[idx], DiffOp::Equal(_)) {
            idx += 1;
            continue;
        }
        let hunk_start = idx.saturating_sub(context_lines);
        let mut last_change = idx;
        idx += 1;
        while idx < ops.len() {
            if !matches!(ops[idx], DiffOp::Equal(_)) {
                last_change = idx;
            } else if idx - last_change > context_lines * 2 {
                break;
            }
            idx += 1;
        }
        let hunk_end = (last_change + context_lines + 1).min(ops.len());
        hunks.push((hunk_start, hunk_end));
    }

    let mut out = String::new();
    let mut old_line_at = vec![0usize; ops.len() + 1];
    let mut new_line_at = vec![0usize; ops.len() + 1];
    let mut cur_old = lead_start + 1;
    let mut cur_new = lead_start + 1;
    for (i, op) in ops.iter().enumerate() {
        old_line_at[i] = cur_old;
        new_line_at[i] = cur_new;
        match op {
            DiffOp::Equal(_) => {
                cur_old += 1;
                cur_new += 1;
            }
            DiffOp::Delete(_) => cur_old += 1,
            DiffOp::Insert(_) => cur_new += 1,
        }
    }
    old_line_at[ops.len()] = cur_old;
    new_line_at[ops.len()] = cur_new;

    let mut truncated = false;
    let mut omitted = 0usize;
    for (start, end) in hunks {
        if truncated {
            omitted += end - start;
            continue;
        }
        let old_start = old_line_at[start];
        let old_count = old_line_at[end] - old_start;
        let new_start = new_line_at[start];
        let new_count = new_line_at[end] - new_start;
        let header = format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n");
        if !out.is_empty() && out.len() + header.len() > max_bytes {
            truncated = true;
            omitted += end - start;
            continue;
        }
        out.push_str(&header);
        for (offset, op) in ops[start..end].iter().enumerate() {
            let (sigil, line) = match op {
                DiffOp::Equal(line) => (' ', *line),
                DiffOp::Delete(line) => ('-', *line),
                DiffOp::Insert(line) => ('+', *line),
            };
            if out.len() + line.len() + 2 > max_bytes {
                truncated = true;
                omitted += (end - start) - offset;
                break;
            }
            out.push(sigil);
            out.push_str(line);
            out.push('\n');
        }
    }
    if truncated {
        out.push_str(&format!("... (其余 {omitted} 行变更已省略)"));
    } else if out.ends_with('\n') {
        out.pop();
    }
    (out, changed)
}

fn lcs_diff<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<DiffOp<'a>> {
    let m = old.len();
    let n = new.len();
    let cols = n + 1;
    let mut dp = vec![0u32; (m + 1) * cols];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * cols + j] = if old[i] == new[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }
    let mut ops = Vec::with_capacity(m + n);
    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if old[i] == new[j] {
            ops.push(DiffOp::Equal(old[i]));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            ops.push(DiffOp::Delete(old[i]));
            i += 1;
        } else {
            ops.push(DiffOp::Insert(new[j]));
            j += 1;
        }
    }
    while i < m {
        ops.push(DiffOp::Delete(old[i]));
        i += 1;
    }
    while j < n {
        ops.push(DiffOp::Insert(new[j]));
        j += 1;
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_workspace_lock_survives_other_workspaces_and_aliases() {
        let root = tempfile::tempdir().unwrap();
        let active = workspace_file_lock(root.path());
        for i in 0..100 {
            let _ = workspace_file_lock(&root.path().join(i.to_string()));
        }
        assert!(Arc::ptr_eq(&active, &workspace_file_lock(&root.path().join("."))));
    }

    #[test]
    fn invalid_page_offset_distinguishes_past_eof_from_split_code_points() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("page");
        std::fs::write(&path, "a中🙂é").unwrap();
        for (offset, expected) in [(2, 1), (3, 1), (5, 4), (6, 4), (7, 4), (9, 8)] {
            let error = read_page(&path, offset, 1).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert!(error.to_string().contains(&format!("offset={expected} ")));
            assert!(read_page(&path, expected, 4).is_ok());
        }
        let eof = read_page(&path, 11, usize::MAX).err().unwrap();
        assert!(eof.to_string().contains("past EOF (10 bytes)"));
        std::fs::write(&path, [b'a', 0x80, b'b']).unwrap();
        let binary = read_page(&path, 1, 1).err().unwrap();
        assert!(!binary.to_string().contains("Retry"));
    }

    #[test]
    fn exact_match_hints_are_byte_offsets_and_never_approve_near_or_overlapping_text() {
        assert_eq!(replacement_start("🙂ab", "a"), Ok(4));
        let overlap = replacement_start("🙂界界界", "界界").unwrap_err();
        assert!(overlap.contains("4 and 7"));
        let hint = replacement_start("a🙂anchor\nno\n", "anchor\nyes\n").unwrap_err();
        assert!(hint.contains("offset=5"));
        assert!(!hint.contains("anchor"));
        for old in ["xxx", " \n", "anchor\nyes"] {
            let hint = replacement_start("anchor\nanchor\n", old).unwrap_err();
            assert!(hint.contains("Inspect"));
        }
    }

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

    #[test]
    fn unified_diff_covers_creation_targeted_replace_multiple_hunks_and_truncation() {
        let tuning = polaris_core::RuntimeTuning {
            diff_preview_kib: 1, ..Default::default()
        };
        let (created, count) = unified_diff(None, "alpha\nbeta\n", &tuning);
        assert_eq!(count, 2);
        assert!(created.contains("@@ -0,0 +1,2 @@"));
        assert!(created.contains("+alpha\n+beta"));

        let before = (1..=20).map(|i| format!("line-{i}")).collect::<Vec<_>>().join("\n");
        let after = before
            .replace("line-3", "line-3-updated")
            .replace("line-18", "line-18-updated");
        let (diff, changed) = unified_diff(Some(&before), &after, &tuning);
        assert_eq!(changed, 2);
        assert_eq!(diff.matches("@@ ").count(), 2);
        assert!(diff.contains("-line-3\n+line-3-updated"));
        assert!(diff.contains("-line-18\n+line-18-updated"));
        assert!(!diff.contains("line-10"));

        let huge = (1..=300).map(|i| format!("row-{i:04}-payload")).collect::<Vec<_>>().join("\n");
        let (bounded, total) = unified_diff(None, &huge, &tuning);
        assert_eq!(total, 300);
        assert!(bounded.contains("已省略"));
        let (long_line, lines) = unified_diff(None, &"x".repeat(65_536), &tuning);
        assert_eq!(lines, 1);
        assert!(long_line.contains("已省略") && long_line.len() <= 1024);
        let no_context = polaris_core::RuntimeTuning { diff_context_lines: 0, ..tuning };
        let (brief, _) = unified_diff(Some(&before), &after, &no_context);
        assert!(!brief.contains(" line-2\n"));
    }
}
