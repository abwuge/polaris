//! Lightweight cached Git commit subject resolver for human-readable UI badges.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polaris_protocol::GitCommitSummary;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const MAX_BATCH_HASHES: usize = 64;
const MAX_POSITIVE_ENTRIES: usize = 2048;
const MAX_MISS_ENTRIES: usize = 2048;
const MAX_NON_GIT_ENTRIES: usize = 256;
const POSITIVE_TTL: Duration = Duration::from_secs(300);
const NEGATIVE_TTL: Duration = Duration::from_secs(30);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct PositiveEntry {
    summary: GitCommitSummary,
    inserted_at: Instant,
    last_used_tick: u64,
}

#[derive(Default)]
struct CacheState {
    lru_tick: u64,
    positive: HashMap<(String, String), PositiveEntry>,
    misses: HashMap<(String, String), Instant>,
    non_git_dirs: HashMap<String, Instant>,
}

impl CacheState {
    fn next_tick(&mut self) -> u64 {
        self.lru_tick = self.lru_tick.wrapping_add(1);
        self.lru_tick
    }

    fn insert_positive(
        &mut self,
        key: (String, String),
        summary: GitCommitSummary,
        now: Instant,
        max_entries: usize,
        ttl: Duration,
    ) {
        if !self.positive.contains_key(&key) && self.positive.len() >= max_entries {
            self.positive
                .retain(|_, entry| now.saturating_duration_since(entry.inserted_at) < ttl);
            if self.positive.len() >= max_entries {
                let evict_count = (max_entries / 8).max(1);
                let mut by_age: Vec<((String, String), u64)> = self
                    .positive
                    .iter()
                    .map(|(k, v)| (k.clone(), v.last_used_tick))
                    .collect();
                by_age.sort_unstable_by_key(|(_, tick)| *tick);
                for (old_key, _) in by_age.into_iter().take(evict_count) {
                    self.positive.remove(&old_key);
                }
            }
        }
        let tick = self.next_tick();
        self.positive.insert(
            key,
            PositiveEntry {
                summary,
                inserted_at: now,
                last_used_tick: tick,
            },
        );
    }

    fn insert_miss(&mut self, key: (String, String), now: Instant) {
        if !self.misses.contains_key(&key) && self.misses.len() >= MAX_MISS_ENTRIES {
            self.misses
                .retain(|_, seen| now.saturating_duration_since(*seen) < NEGATIVE_TTL);
            if self.misses.len() >= MAX_MISS_ENTRIES {
                let evict_count = (MAX_MISS_ENTRIES / 8).max(1);
                let mut by_age: Vec<((String, String), Instant)> = self
                    .misses
                    .iter()
                    .map(|(k, v)| (k.clone(), *v))
                    .collect();
                by_age.sort_unstable_by_key(|(_, seen)| *seen);
                for (old_key, _) in by_age.into_iter().take(evict_count) {
                    self.misses.remove(&old_key);
                }
            }
        }
        self.misses.insert(key, now);
    }

    fn insert_non_git_dir(&mut self, dir_key: String, now: Instant) {
        if !self.non_git_dirs.contains_key(&dir_key)
            && self.non_git_dirs.len() >= MAX_NON_GIT_ENTRIES
        {
            self.non_git_dirs
                .retain(|_, seen| now.saturating_duration_since(*seen) < NEGATIVE_TTL);
            if self.non_git_dirs.len() >= MAX_NON_GIT_ENTRIES {
                let evict_count = (MAX_NON_GIT_ENTRIES / 8).max(1);
                let mut by_age: Vec<(String, Instant)> = self
                    .non_git_dirs
                    .iter()
                    .map(|(k, v)| (k.clone(), *v))
                    .collect();
                by_age.sort_unstable_by_key(|(_, seen)| *seen);
                for (old_key, _) in by_age.into_iter().take(evict_count) {
                    self.non_git_dirs.remove(&old_key);
                }
            }
        }
        self.non_git_dirs.insert(dir_key, now);
    }
}

/// Process-local in-memory cache for resolving Git commit hashes to commit subjects.
pub struct GitCommitCache {
    state: Mutex<CacheState>,
    max_positive_entries: usize,
    positive_ttl: Duration,
}

impl Default for GitCommitCache {
    fn default() -> Self {
        Self::new()
    }
}

impl GitCommitCache {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(CacheState::default()),
            max_positive_entries: MAX_POSITIVE_ENTRIES,
            positive_ttl: POSITIVE_TTL,
        }
    }

    #[cfg(test)]
    fn with_limits(max_positive_entries: usize, positive_ttl: Duration) -> Self {
        Self {
            state: Mutex::new(CacheState::default()),
            max_positive_entries,
            positive_ttl,
        }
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
        match tokio::time::timeout(RESOLVE_TIMEOUT, self.resolve_inner(&workspace, &normalized)).await
        {
            Ok(map) => map,
            Err(_) => BTreeMap::new(),
        }
    }

    async fn resolve_inner(
        &self,
        workspace: &str,
        hashes: &[String],
    ) -> BTreeMap<String, GitCommitSummary> {
        let dir = Path::new(workspace);
        let Ok(meta) = tokio::fs::metadata(dir).await else {
            return BTreeMap::new();
        };
        if !meta.is_dir() {
            return BTreeMap::new();
        }
        let canonical_dir = tokio::fs::canonicalize(dir)
            .await
            .unwrap_or_else(|_| dir.to_path_buf());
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

        let Some(repo_key) = resolve_git_common_dir(&canonical_dir).await else {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert_non_git_dir(dir_key, now);
            return BTreeMap::new();
        };

        let mut resolved = BTreeMap::new();
        let mut uncached = Vec::new();
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for hash in hashes {
                let key = (repo_key.clone(), hash.clone());
                let cached_valid = guard.positive.get(&key).map(|entry| {
                    now.saturating_duration_since(entry.inserted_at) < self.positive_ttl
                });
                match cached_valid {
                    Some(true) => {
                        let tick = guard.next_tick();
                        if let Some(entry) = guard.positive.get_mut(&key) {
                            entry.last_used_tick = tick;
                            resolved.insert(hash.clone(), entry.summary.clone());
                            continue;
                        }
                    }
                    Some(false) => {
                        guard.positive.remove(&key);
                    }
                    None => {}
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

        let matched_full = batch_check_commits(&canonical_dir, &uncached).await;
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
            fetch_commit_summaries(&canonical_dir, &unique_full).await
        };

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let fetched_at = Instant::now();
        for hash in uncached {
            let key = (repo_key.clone(), hash.clone());
            if let Some(summary) = matched_full
                .get(&hash)
                .and_then(|full| summaries_by_full.get(full))
            {
                guard.insert_positive(
                    key,
                    summary.clone(),
                    fetched_at,
                    self.max_positive_entries,
                    self.positive_ttl,
                );
                resolved.insert(hash, summary.clone());
            } else {
                guard.insert_miss(key, fetched_at);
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
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd.arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn resolve_git_common_dir(dir: &Path) -> Option<String> {
    let output = git_command(dir)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .await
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
    let canonical = tokio::fs::canonicalize(&resolved).await.unwrap_or(resolved);
    Some(canonical.to_string_lossy().into_owned())
}

async fn batch_check_commits(dir: &Path, hashes: &[String]) -> HashMap<String, String> {
    let Ok(mut child) = git_command(dir)
        .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"])
        .stdin(Stdio::piped())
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
        if stdin.write_all(payload.as_bytes()).await.is_err() {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return HashMap::new();
        }
        let _ = stdin.shutdown().await;
    }

    let Ok(output) = child.wait_with_output().await else {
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

async fn fetch_commit_summaries(
    dir: &Path,
    full_hashes: &[String],
) -> HashMap<String, GitCommitSummary> {
    let mut cmd = git_command(dir);
    cmd.args(["log", "--no-walk=unsorted", "--format=%H%x1f%h%x1f%s"]);
    for full in full_hashes {
        cmd.arg(full);
    }
    cmd.arg("--");

    let Ok(output) = cmd.output().await else {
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
        let output = std::process::Command::new("git")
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

    #[tokio::test]
    async fn positive_cache_uses_lru_eviction_and_short_ttl_instead_of_clearing_all() {
        let dir = tempfile::tempdir().unwrap();
        let (c1, _, _) = init_repo(dir.path());
        std::fs::write(dir.path().join("hello.txt"), "two\n").unwrap();
        git(dir.path(), &["add", "hello.txt"]);
        git(dir.path(), &["commit", "-m", "second"]);
        let c2 = git(dir.path(), &["rev-parse", "HEAD"]);
        std::fs::write(dir.path().join("hello.txt"), "three\n").unwrap();
        git(dir.path(), &["add", "hello.txt"]);
        git(dir.path(), &["commit", "-m", "third"]);
        let c3 = git(dir.path(), &["rev-parse", "HEAD"]);

        // 1. LRU eviction with generous TTL so slow CI/parallel git calls never expire mid-test.
        let cache = Arc::new(GitCommitCache::with_limits(2, Duration::from_secs(60)));
        let ws = dir.path().to_str().unwrap();

        // Populate c1 then c2.
        assert_eq!(cache.resolve(ws, vec![c1.clone()]).await.len(), 1);
        assert_eq!(cache.resolve(ws, vec![c2.clone()]).await.len(), 1);
        // Touch c1 so c2 becomes least recently used.
        assert_eq!(cache.resolve(ws, vec![c1.clone()]).await.len(), 1);
        // Insert c3 -> must evict c2 only, keeping c1 + c3 (no full clear).
        assert_eq!(cache.resolve(ws, vec![c3.clone()]).await.len(), 1);
        {
            let guard = cache.state.lock().unwrap();
            assert_eq!(guard.positive.len(), 2);
            assert!(guard.positive.keys().any(|(_, h)| h == &c1));
            assert!(guard.positive.keys().any(|(_, h)| h == &c3));
            assert!(!guard.positive.keys().any(|(_, h)| h == &c2));
        }

        // 2. Short TTL expires entries and transparently re-resolves them.
        let short_ttl = Arc::new(GitCommitCache::with_limits(8, Duration::from_millis(50)));
        assert_eq!(short_ttl.resolve(ws, vec![c1.clone()]).await.len(), 1);
        let first_inserted_at = {
            let guard = short_ttl.state.lock().unwrap();
            guard.positive.values().next().unwrap().inserted_at
        };
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(short_ttl.resolve(ws, vec![c1.clone()]).await.len(), 1);
        let refreshed_at = {
            let guard = short_ttl.state.lock().unwrap();
            guard.positive.values().next().unwrap().inserted_at
        };
        assert!(
            refreshed_at > first_inserted_at,
            "expired positive cache entry must be re-fetched after TTL"
        );
    }

    #[test]
    fn git_command_strips_inherited_git_env_and_disables_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = git_command(dir.path());
        let std_cmd = cmd.as_std();
        let envs: HashMap<_, _> = std_cmd.get_envs().collect();
        assert_eq!(
            envs.get(std::ffi::OsStr::new("GIT_TERMINAL_PROMPT")),
            Some(&Some(std::ffi::OsStr::new("0")))
        );
        // Any inherited GIT_* env variable present in the current process must be explicitly removed.
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") && key != "GIT_TERMINAL_PROMPT" {
                assert_eq!(
                    envs.get(key.as_os_str()),
                    Some(&None),
                    "inherited {key:?} must be removed"
                );
            }
        }
    }
}
