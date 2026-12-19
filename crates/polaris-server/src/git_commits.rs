//! Lightweight cached Git commit subject resolver for human-readable UI badges.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polaris_protocol::GitCommitSummary;

const MAX_BATCH_HASHES: usize = 64;
const MAX_POSITIVE_ENTRIES: usize = 2048;
const MAX_MISS_ENTRIES: usize = 2048;
const MAX_NON_GIT_ENTRIES: usize = 256;
const NEGATIVE_TTL: Duration = Duration::from_secs(30);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct CacheState {
    positive: HashMap<(String, String), GitCommitSummary>,
    misses: HashMap<(String, String), Instant>,
    non_git_dirs: HashMap<String, Instant>,
}

/// Process-local in-memory cache for resolving Git commit hashes to commit subjects.
#[derive(Default)]
pub struct GitCommitCache {
    state: Mutex<CacheState>,
}

impl GitCommitCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Batch-resolves candidate 7..=40 hex commit hashes within `workspace`.
    /// Returns only hashes that uniquely match commit objects in that workspace's Git history.
    pub async fn resolve(
        self: &Arc<Self>,
        workspace: &str,
        hashes: Vec<String>,
    ) -> BTreeMap<String, GitCommitSummary> {
        let workspace = workspace.trim().to_owned();
        if workspace.is_empty() {
            return BTreeMap::new();
        }
        let normalized = normalize_hashes(hashes);
        if normalized.is_empty() {
            return BTreeMap::new();
        }
        let cache = Arc::clone(self);
        let fut = tokio::task::spawn_blocking(move || cache.resolve_blocking(&workspace, &normalized));
        match tokio::time::timeout(RESOLVE_TIMEOUT, fut).await {
            Ok(Ok(map)) => map,
            _ => BTreeMap::new(),
        }
    }

    fn resolve_blocking(
        &self,
        workspace: &str,
        hashes: &[String],
    ) -> BTreeMap<String, GitCommitSummary> {
        let dir = Path::new(workspace);
        if !dir.is_dir() {
            return BTreeMap::new();
        }
        let canonical_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let dir_key = canonical_dir.to_string_lossy().into_owned();
        let now = Instant::now();

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(seen) = guard.non_git_dirs.get(&dir_key).copied() {
                if now.saturating_duration_since(seen) < NEGATIVE_TTL {
                    return BTreeMap::new();
                }
                guard.non_git_dirs.remove(&dir_key);
            }
        }

        let Some(repo_key) = resolve_git_common_dir(&canonical_dir) else {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.non_git_dirs.len() >= MAX_NON_GIT_ENTRIES {
                guard.non_git_dirs.clear();
            }
            guard.non_git_dirs.insert(dir_key, now);
            return BTreeMap::new();
        };

        let mut resolved = BTreeMap::new();
        let mut uncached = Vec::new();
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for hash in hashes {
                let key = (repo_key.clone(), hash.clone());
                if let Some(summary) = guard.positive.get(&key) {
                    resolved.insert(hash.clone(), summary.clone());
                    continue;
                }
                if let Some(seen) = guard.misses.get(&key).copied() {
                    if now.saturating_duration_since(seen) < NEGATIVE_TTL {
                        continue;
                    }
                    guard.misses.remove(&key);
                }
                uncached.push(hash.clone());
            }
        }

        if uncached.is_empty() {
            return resolved;
        }

        let matched_full = batch_check_commits(&canonical_dir, &uncached);
        let unique_full: Vec<String> = {
            let mut seen = HashSet::new();
            let mut list = Vec::new();
            for full in matched_full.values() {
                if seen.insert(full.clone()) {
                    list.push(full.clone());
                }
            }
            list
        };
        let summaries_by_full = if unique_full.is_empty() {
            HashMap::new()
        } else {
            fetch_commit_summaries(&canonical_dir, &unique_full)
        };

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let fetched_at = Instant::now();
        for hash in uncached {
            let key = (repo_key.clone(), hash.clone());
            if let Some(summary) = matched_full
                .get(&hash)
                .and_then(|full| summaries_by_full.get(full))
            {
                if guard.positive.len() >= MAX_POSITIVE_ENTRIES {
                    guard.positive.clear();
                }
                guard.positive.insert(key, summary.clone());
                resolved.insert(hash, summary.clone());
            } else {
                if guard.misses.len() >= MAX_MISS_ENTRIES {
                    guard.misses.clear();
                }
                guard.misses.insert(key, fetched_at);
            }
        }

        resolved
    }
}

fn normalize_hashes(hashes: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in hashes {
        let trimmed = raw.trim().to_ascii_lowercase();
        if is_valid_candidate_hash(&trimmed) && seen.insert(trimmed.clone()) {
            out.push(trimmed);
            if out.len() >= MAX_BATCH_HASHES {
                break;
            }
        }
    }
    out
}

fn is_valid_candidate_hash(hash: &str) -> bool {
    (7..=40).contains(&hash.len()) && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn git_command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}

fn resolve_git_common_dir(dir: &Path) -> Option<String> {
    let output = git_command(dir)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(&raw);
    let resolved = if path.is_absolute() {
        path
    } else {
        dir.join(path)
    };
    let canonical = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    Some(canonical.to_string_lossy().into_owned())
}

fn batch_check_commits(dir: &Path, hashes: &[String]) -> HashMap<String, String> {
    let Ok(mut child) = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return HashMap::new();
    };

    if let Some(mut stdin) = child.stdin.take() {
        let mut payload = String::new();
        for hash in hashes {
            payload.push_str(hash);
            payload.push('\n');
        }
        if stdin.write_all(payload.as_bytes()).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return HashMap::new();
        }
    }

    let Ok(output) = child.wait_with_output() else {
        return HashMap::new();
    };
    if !output.status.success() {
        return HashMap::new();
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut matched = HashMap::new();
    for (req_hash, line) in hashes.iter().zip(stdout.lines()) {
        let mut parts = line.split_whitespace();
        let Some(object_name) = parts.next() else {
            continue;
        };
        let Some(object_type) = parts.next() else {
            continue;
        };
        if object_type == "commit"
            && object_name.len() == 40
            && object_name
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            matched.insert(req_hash.clone(), object_name.to_owned());
        }
    }
    matched
}

fn fetch_commit_summaries(dir: &Path, full_hashes: &[String]) -> HashMap<String, GitCommitSummary> {
    let mut cmd = git_command(dir);
    cmd.args(["log", "--no-walk=unsorted", "--format=%H%x1f%h%x1f%s"]);
    for full in full_hashes {
        cmd.arg(full);
    }
    cmd.arg("--");

    let Ok(output) = cmd.output() else {
        return HashMap::new();
    };
    if !output.status.success() {
        return HashMap::new();
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut summaries = HashMap::new();
    for line in stdout.lines() {
        let mut fields = line.splitn(3, '\x1f');
        let Some(hash) = fields.next() else {
            continue;
        };
        let Some(short_hash) = fields.next() else {
            continue;
        };
        let Some(subject) = fields.next() else {
            continue;
        };
        let subject = subject.trim();
        if hash.len() == 40 && !short_hash.is_empty() && !subject.is_empty() {
            summaries.insert(
                hash.to_owned(),
                GitCommitSummary {
                    hash: hash.to_owned(),
                    short_hash: short_hash.to_owned(),
                    subject: subject.to_owned(),
                },
            );
        }
    }
    summaries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git should execute");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn init_repo(dir: &Path) -> (String, String, String) {
        git(dir, &["init"]);
        git(dir, &["config", "user.name", "Polaris Test"]);
        git(dir, &["config", "user.email", "test@polaris.invalid"]);
        git(dir, &["config", "commit.gpgsign", "false"]);

        std::fs::write(dir.join("hello.txt"), "one\n").unwrap();
        git(dir, &["add", "hello.txt"]);
        git(dir, &["commit", "-m", "feat: add human-readable commit badges"]);
        let full = git(dir, &["rev-parse", "HEAD"]);
        let short = git(dir, &["rev-parse", "--short", "HEAD"]);
        let blob = git(dir, &["rev-parse", "HEAD:hello.txt"]);
        (full, short, blob)
    }

    #[tokio::test]
    async fn resolves_short_and_full_commit_hashes_and_ignores_missing_or_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let (full, short, blob) = init_repo(dir.path());
        let cache = Arc::new(GitCommitCache::new());

        let result = cache
            .resolve(
                dir.path().to_str().unwrap(),
                vec![
                    short.to_uppercase(),
                    full.clone(),
                    blob[..10].to_owned(),
                    "deadbeef".into(),
                    "--flag".into(),
                    "12345".into(),
                ],
            )
            .await;

        assert_eq!(result.len(), 2);
        let from_short = result.get(&short).expect("short hash should resolve");
        assert_eq!(from_short.hash, full);
        assert_eq!(from_short.short_hash, short);
        assert_eq!(from_short.subject, "feat: add human-readable commit badges");

        let from_full = result.get(&full).expect("full hash should resolve");
        assert_eq!(from_full, from_short);
        assert!(!result.contains_key(&blob[..10]));
        assert!(!result.contains_key("deadbeef"));

        // Second lookup is served from cache even if requested again.
        let cached = cache
            .resolve(dir.path().to_str().unwrap(), vec![short.clone()])
            .await;
        assert_eq!(cached.get(&short), Some(from_short));
    }

    #[tokio::test]
    async fn non_git_directory_returns_empty_map_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(GitCommitCache::new());

        let result = cache
            .resolve(dir.path().to_str().unwrap(), vec!["eea64a7".into()])
            .await;
        assert!(result.is_empty());
    }
}
