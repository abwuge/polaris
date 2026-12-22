//! Isolated child workspaces with Git detached worktrees and atomic 3-way merge.
//!
//! For Git repositories (including when the parent itself runs inside a task worktree),
//! Polaris snapshots the parent's exact working tree (including uncommitted tracked and
//! untracked non-ignored files) via a temporary `GIT_INDEX_FILE` into an anonymous
//! `base_commit`, attaches a detached Git worktree for the child, and merges the child's
//! changes back at the parent's step boundary under `WorkspaceLock` using
//! `git merge-tree --write-tree --name-only -z --merge-base`.
//!
//! Non-Git directories (and repositories with an unborn HEAD) transparently fall back to
//! `ChildWorkspace` snapshot copies under the same `WorkspaceLock` write barrier.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use polaris_core::{AgentId, TaskId};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use uuid::Uuid;

use super::{ChildWorkspace, ChildWorkspaceState, Snapshot};

/// Per-parent workspace concurrency barrier.
///
/// Parent file/shell tools run while holding a lock; creating a child snapshot/worktree
/// and merging a child's worktree back into the parent acquire the write lock at a
/// parent step boundary so merges never race with in-flight parent tools.
pub(crate) type WorkspaceLock = Arc<RwLock<()>>;

pub(crate) fn new_workspace_lock() -> WorkspaceLock {
    Arc::new(RwLock::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MergeReport {
    Merged {
        changed_files: Vec<String>,
    },
    CleanNoChanges,
    Conflicted {
        conflict_files: Vec<String>,
        child_worktree_path: PathBuf,
    },
    Discarded,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ChildWorktreeMeta {
    Git {
        parent_workspace: PathBuf,
        child_dir: PathBuf,
        base_commit: String,
        base_tree: String,
    },
    Snapshot {
        parent_workspace: PathBuf,
        state: ChildWorkspaceState,
    },
}

impl ChildWorktreeMeta {
    pub(crate) fn child_path(&self) -> &Path {
        match self {
            Self::Git { child_dir, .. } => child_dir,
            Self::Snapshot { state, .. } => state.path(),
        }
    }

    pub(crate) fn exists(&self) -> bool {
        self.child_path().is_dir()
    }
}

pub(crate) struct ChildWorktree {
    meta: ChildWorktreeMeta,
}

impl ChildWorktree {
    /// Create a new isolated child workspace from `parent_workspace`.
    ///
    /// Acquires the parent's `WorkspaceLock` write guard while capturing the parent's
    /// exact baseline state so no in-flight parent file mutation can tear the snapshot.
    pub(crate) async fn create(
        parent_workspace: PathBuf,
        worktree_root: PathBuf,
        task_id: TaskId,
        child_id: AgentId,
        workspace_lock: &WorkspaceLock,
    ) -> io::Result<Self> {
        let _guard = workspace_lock.write().await;
        let meta = tokio::task::spawn_blocking(move || {
            create_blocking(&parent_workspace, &worktree_root, task_id, child_id)
        })
        .await
        .map_err(io::Error::other)??;
        Ok(Self { meta })
    }

    /// Reopen an existing persisted child workspace (e.g. after `DrainForUpdate` or conflict).
    pub(crate) fn from_meta(meta: ChildWorktreeMeta) -> Option<Self> {
        if !meta.exists() {
            return None;
        }
        Some(Self { meta })
    }

    pub(crate) fn meta(&self) -> &ChildWorktreeMeta {
        &self.meta
    }

    pub(crate) fn path(&self) -> &Path {
        self.meta.child_path()
    }

    /// Atomically 3-way merge the child workspace back into the parent workspace under
    /// `workspace_lock.write()`.
    ///
    /// - Clean merge: applies changes to the parent working tree without modifying
    ///   parent's `HEAD` or `.git/index`, removes the child worktree, returns `Merged`
    ///   or `CleanNoChanges`.
    /// - Conflict: leaves the parent working tree completely untouched and retains the
    ///   child worktree on disk, returning `Conflicted`.
    pub(crate) async fn merge_into_parent(
        &self,
        workspace_lock: &WorkspaceLock,
    ) -> io::Result<MergeReport> {
        let _guard = workspace_lock.write().await;
        let meta = self.meta.clone();
        tokio::task::spawn_blocking(move || merge_blocking(&meta))
            .await
            .map_err(io::Error::other)?
    }

    /// Remove the child workspace without touching the parent workspace.
    pub(crate) async fn discard(&self, workspace_lock: &WorkspaceLock) -> io::Result<MergeReport> {
        let _guard = workspace_lock.write().await;
        let meta = self.meta.clone();
        tokio::task::spawn_blocking(move || discard_blocking(&meta))
            .await
            .map_err(io::Error::other)??;
        Ok(MergeReport::Discarded)
    }
}

struct TempIndex(PathBuf);

impl TempIndex {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("polaris-git-idx-{}", Uuid::new_v4())))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let lock = PathBuf::from(format!("{}.lock", self.0.display()));
        let _ = fs::remove_file(lock);
    }
}

fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .arg("-c")
        .arg("commit.gpgsign=false")
        .arg("-c")
        .arg("core.autocrlf=false")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn git_stdout(dir: &Path, args: &[&str]) -> io::Result<String> {
    let out = git_cmd(dir).args(args).output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn is_git_work_tree_with_head(dir: &Path) -> Option<String> {
    let inside = git_stdout(dir, &["rev-parse", "--is-inside-work-tree"]).ok()?;
    if inside != "true" {
        return None;
    }
    git_stdout(dir, &["rev-parse", "--verify", "HEAD"]).ok()
}

/// Snapshot the entire working tree (tracked + untracked non-ignored files) into a Git
/// tree object and anonymous commit using a temporary `GIT_INDEX_FILE`. Never touches
/// the repository's real `.git/index` or `HEAD`.
fn snapshot_git_working_tree(
    dir: &Path,
    parent_commit: &str,
    message: &str,
) -> io::Result<(String, String)> {
    let tmp_index = TempIndex::new();
    let add = git_cmd(dir)
        .env("GIT_INDEX_FILE", tmp_index.path())
        .args(["add", "-A"])
        .output()?;
    if !add.status.success() {
        return Err(io::Error::other(format!(
            "git add -A (temp index) failed: {}",
            String::from_utf8_lossy(&add.stderr).trim()
        )));
    }

    let write_tree = git_cmd(dir)
        .env("GIT_INDEX_FILE", tmp_index.path())
        .arg("write-tree")
        .output()?;
    if !write_tree.status.success() {
        return Err(io::Error::other(format!(
            "git write-tree failed: {}",
            String::from_utf8_lossy(&write_tree.stderr).trim()
        )));
    }
    let tree_oid = String::from_utf8_lossy(&write_tree.stdout)
        .trim()
        .to_owned();

    let commit_out = git_cmd(dir)
        .env("GIT_AUTHOR_NAME", "Polaris")
        .env("GIT_AUTHOR_EMAIL", "polaris@local")
        .env("GIT_COMMITTER_NAME", "Polaris")
        .env("GIT_COMMITTER_EMAIL", "polaris@local")
        .args(["commit-tree", &tree_oid, "-p", parent_commit, "-m", message])
        .output()?;
    if !commit_out.status.success() {
        return Err(io::Error::other(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&commit_out.stderr).trim()
        )));
    }
    let commit_oid = String::from_utf8_lossy(&commit_out.stdout)
        .trim()
        .to_owned();
    Ok((tree_oid, commit_oid))
}

fn create_blocking(
    parent_workspace: &Path,
    worktree_root: &Path,
    task_id: TaskId,
    child_id: AgentId,
) -> io::Result<ChildWorktreeMeta> {
    if let Some(parent_head) = is_git_work_tree_with_head(parent_workspace) {
        let (base_tree, base_commit) = snapshot_git_working_tree(
            parent_workspace,
            &parent_head,
            "polaris child worktree base",
        )?;
        let child_dir = worktree_root
            .join(task_id.to_string())
            .join(child_id.to_string());
        if let Some(parent_dir) = child_dir.parent() {
            fs::create_dir_all(parent_dir)?;
        }
        if child_dir.exists() {
            let _ = git_cmd(parent_workspace)
                .args(["worktree", "remove", "--force"])
                .arg(&child_dir)
                .output();
            let _ = fs::remove_dir_all(&child_dir);
        }
        let add_wt = git_cmd(parent_workspace)
            .args(["worktree", "add", "--detach"])
            .arg(&child_dir)
            .arg(&base_commit)
            .output()?;
        if !add_wt.status.success() {
            return Err(io::Error::other(format!(
                "git worktree add failed: {}",
                String::from_utf8_lossy(&add_wt.stderr).trim()
            )));
        }
        return Ok(ChildWorktreeMeta::Git {
            parent_workspace: parent_workspace.to_path_buf(),
            child_dir,
            base_commit,
            base_tree,
        });
    }

    // Non-Git directory (or Git repo with unborn HEAD): fall back to ChildWorkspace snapshot.
    let source = Snapshot::capture(parent_workspace)?;
    let mut copy = ChildWorkspace::create(parent_workspace, &source)?;
    copy.retain_if_interrupted();
    let state = copy.state();
    Ok(ChildWorktreeMeta::Snapshot {
        parent_workspace: parent_workspace.to_path_buf(),
        state,
    })
}

fn cleanup_git_worktree(parent_workspace: &Path, child_dir: &Path) {
    let _ = git_cmd(parent_workspace)
        .args(["worktree", "remove", "--force"])
        .arg(child_dir)
        .output();
    if child_dir.exists() {
        let _ = fs::remove_dir_all(child_dir);
    }
    let _ = git_cmd(parent_workspace)
        .args(["worktree", "prune"])
        .output();
}

fn discard_blocking(meta: &ChildWorktreeMeta) -> io::Result<()> {
    match meta {
        ChildWorktreeMeta::Git {
            parent_workspace,
            child_dir,
            ..
        } => {
            cleanup_git_worktree(parent_workspace, child_dir);
            Ok(())
        }
        ChildWorktreeMeta::Snapshot { state, .. } => {
            if state.path().exists() {
                fs::remove_dir_all(state.path())?;
            }
            Ok(())
        }
    }
}

fn merge_blocking(meta: &ChildWorktreeMeta) -> io::Result<MergeReport> {
    match meta {
        ChildWorktreeMeta::Git {
            parent_workspace,
            child_dir,
            base_commit,
            base_tree,
        } => merge_git_blocking(parent_workspace, child_dir, base_commit, base_tree),
        ChildWorktreeMeta::Snapshot {
            parent_workspace,
            state,
        } => merge_snapshot_blocking(parent_workspace, state),
    }
}

fn merge_git_blocking(
    parent_workspace: &Path,
    child_dir: &Path,
    base_commit: &str,
    base_tree: &str,
) -> io::Result<MergeReport> {
    if !child_dir.is_dir() {
        return Ok(MergeReport::CleanNoChanges);
    }

    let (child_tree, child_commit) =
        snapshot_git_working_tree(child_dir, base_commit, "polaris child final")?;
    if child_tree == base_tree {
        cleanup_git_worktree(parent_workspace, child_dir);
        return Ok(MergeReport::CleanNoChanges);
    }

    let (parent_tree, parent_commit) =
        snapshot_git_working_tree(parent_workspace, base_commit, "polaris parent current")?;

    let merge_out = git_cmd(parent_workspace)
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "-z",
            "--merge-base",
            base_commit,
            &parent_commit,
            &child_commit,
        ])
        .output()?;

    let exit_code = merge_out.status.code().unwrap_or(-1);
    if exit_code == 0 {
        let merged_tree = parse_first_nul_token(&merge_out.stdout).ok_or_else(|| {
            io::Error::other("git merge-tree succeeded without returning a merged tree OID")
        })?;
        let changed_files =
            apply_tree_diff_to_worktree(parent_workspace, &parent_tree, &merged_tree)?;
        cleanup_git_worktree(parent_workspace, child_dir);
        if changed_files.is_empty() {
            return Ok(MergeReport::CleanNoChanges);
        }
        return Ok(MergeReport::Merged { changed_files });
    }

    if exit_code == 1 {
        let conflict_files = parse_merge_tree_conflicts(&merge_out.stdout);
        return Ok(MergeReport::Conflicted {
            conflict_files,
            child_worktree_path: child_dir.to_path_buf(),
        });
    }

    Err(io::Error::other(format!(
        "git merge-tree failed (exit {exit_code}): {}",
        String::from_utf8_lossy(&merge_out.stderr).trim()
    )))
}

fn parse_first_nul_token(stdout: &[u8]) -> Option<String> {
    let first = stdout.split(|&b| b == 0).next()?;
    let trimmed = String::from_utf8_lossy(first).trim().to_owned();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn parse_merge_tree_conflicts(stdout: &[u8]) -> Vec<String> {
    let mut parts = stdout.split(|&b| b == 0);
    // First token is the merged tree OID.
    let _tree = parts.next();
    let mut files = BTreeSet::new();
    for part in parts {
        if part.is_empty() {
            // Double NUL separates the conflicted filename list from human messages.
            break;
        }
        let path = String::from_utf8_lossy(part).trim().to_owned();
        if !path.is_empty() {
            files.insert(path);
        }
    }
    files.into_iter().collect()
}

/// Apply the diff from `parent_tree` to `merged_tree` onto `parent_workspace` using a
/// temporary `GIT_INDEX_FILE`, leaving the repository's `.git/index` and `HEAD` untouched.
fn apply_tree_diff_to_worktree(
    parent_workspace: &Path,
    parent_tree: &str,
    merged_tree: &str,
) -> io::Result<Vec<String>> {
    if parent_tree == merged_tree {
        return Ok(Vec::new());
    }

    let diff_out = git_cmd(parent_workspace)
        .args([
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-status",
            "-z",
            parent_tree,
            merged_tree,
        ])
        .output()?;
    if !diff_out.status.success() {
        return Err(io::Error::other(format!(
            "git diff-tree failed: {}",
            String::from_utf8_lossy(&diff_out.stderr).trim()
        )));
    }

    let mut checkout_paths: Vec<String> = Vec::new();
    let mut delete_paths: Vec<String> = Vec::new();
    let mut changed_files: Vec<String> = Vec::new();

    let mut tokens = diff_out.stdout.split(|&b| b == 0).peekable();
    while let Some(status_bytes) = tokens.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let Some(path_bytes) = tokens.next() else {
            break;
        };
        let status = String::from_utf8_lossy(status_bytes);
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        if path.is_empty() {
            continue;
        }
        changed_files.push(path.clone());
        if status.starts_with('D') {
            delete_paths.push(path);
        } else {
            checkout_paths.push(path);
        }
    }

    if !delete_paths.is_empty() {
        for rel in &delete_paths {
            let full = parent_workspace.join(rel);
            if full.symlink_metadata().is_ok() {
                if full.is_dir() && !full.is_symlink() {
                    let _ = fs::remove_dir_all(&full);
                } else {
                    let _ = fs::remove_file(&full);
                }
                super::prune_empty_ancestors(full.parent(), parent_workspace);
            }
        }
    }

    if !checkout_paths.is_empty() {
        let tmp_index = TempIndex::new();
        let read_tree = git_cmd(parent_workspace)
            .env("GIT_INDEX_FILE", tmp_index.path())
            .args(["read-tree", merged_tree])
            .output()?;
        if !read_tree.status.success() {
            return Err(io::Error::other(format!(
                "git read-tree failed: {}",
                String::from_utf8_lossy(&read_tree.stderr).trim()
            )));
        }

        let mut child = git_cmd(parent_workspace)
            .env("GIT_INDEX_FILE", tmp_index.path())
            .args(["checkout-index", "-f", "--stdin", "-z"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            for path in &checkout_paths {
                stdin.write_all(path.as_bytes())?;
                stdin.write_all(&[0])?;
            }
        }
        let checkout_out = child.wait_with_output()?;
        if !checkout_out.status.success() {
            return Err(io::Error::other(format!(
                "git checkout-index failed: {}",
                String::from_utf8_lossy(&checkout_out.stderr).trim()
            )));
        }
    }

    changed_files.sort();
    changed_files.dedup();
    Ok(changed_files)
}

fn merge_snapshot_blocking(
    parent_workspace: &Path,
    state: &ChildWorkspaceState,
) -> io::Result<MergeReport> {
    if !state.path().is_dir() {
        return Ok(MergeReport::CleanNoChanges);
    }
    let after = Snapshot::capture_including(state.path(), state.baseline().entries.keys())?;
    let changed_paths: Vec<String> = state
        .baseline()
        .changes(&after)
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    if changed_paths.is_empty() {
        let _ = fs::remove_dir_all(state.path());
        return Ok(MergeReport::CleanNoChanges);
    }
    match super::integrate_paths(state.path(), state.baseline(), parent_workspace) {
        Ok(true) => Ok(MergeReport::Merged {
            changed_files: changed_paths,
        }),
        Ok(false) => Ok(MergeReport::CleanNoChanges),
        Err(err) => {
            let msg = err.to_string();
            if let Some(conflict_path) = msg.strip_prefix("工作区路径冲突：") {
                Ok(MergeReport::Conflicted {
                    conflict_files: vec![conflict_path.trim().to_owned()],
                    child_worktree_path: state.path().to_path_buf(),
                })
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir)
                .arg("-c")
                .arg("commit.gpgsign=false")
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@local")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@local")
                .args(args)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        fs::write(
            dir.join("shared.txt"),
            "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n",
        )
        .unwrap();
        fs::write(dir.join("a.txt"), "initial a\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-m", "init"]);
    }

    #[tokio::test]
    async fn git_worktree_auto_merges_different_files_and_non_overlapping_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_git_repo(&repo);

        // Parent has uncommitted modification before spawning child.
        fs::write(repo.join("uncommitted.txt"), "parent draft\n").unwrap();

        let lock = new_workspace_lock();
        let wt_root = tmp.path().join("child-wt");
        let child = ChildWorktree::create(
            repo.clone(),
            wt_root,
            TaskId::new(),
            AgentId::new(),
            &lock,
        )
        .await
        .unwrap();

        // Child sees parent's uncommitted file and has a working `git status`.
        assert_eq!(
            fs::read_to_string(child.path().join("uncommitted.txt")).unwrap(),
            "parent draft\n"
        );
        let status_out = git_stdout(child.path(), &["status", "--short"]).unwrap();
        assert!(status_out.is_empty(), "child git status should start clean");

        // Parent concurrently edits line 1 of shared.txt and creates parent_only.txt.
        fs::write(
            repo.join("shared.txt"),
            "LINE 1 PARENT\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n",
        )
        .unwrap();
        fs::write(repo.join("parent_only.txt"), "from parent\n").unwrap();

        // Child concurrently edits line 8 of shared.txt and creates child_only.txt.
        fs::write(
            child.path().join("shared.txt"),
            "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nLINE 8 CHILD\n",
        )
        .unwrap();
        fs::write(child.path().join("child_only.txt"), "from child\n").unwrap();

        let report = child.merge_into_parent(&lock).await.unwrap();
        match report {
            MergeReport::Merged { changed_files } => {
                assert!(changed_files.contains(&"child_only.txt".to_owned()));
                assert!(changed_files.contains(&"shared.txt".to_owned()));
            }
            other => panic!("expected Merged, got {other:?}"),
        }

        // Verify lossless 3-way merge of both non-overlapping edits and separate files.
        let merged = fs::read_to_string(repo.join("shared.txt")).unwrap();
        assert!(merged.contains("LINE 1 PARENT"));
        assert!(merged.contains("LINE 8 CHILD"));
        assert_eq!(
            fs::read_to_string(repo.join("parent_only.txt")).unwrap(),
            "from parent\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("child_only.txt")).unwrap(),
            "from child\n"
        );
        // Parent's git index must not have been accidentally staged.
        let cached = git_stdout(&repo, &["diff", "--cached", "--name-only"]).unwrap();
        assert!(cached.is_empty(), "parent index should stay untouched");
        // Child worktree cleaned up after merge.
        assert!(!child.path().exists());
    }

    #[tokio::test]
    async fn git_worktree_conflict_leaves_parent_untouched_and_retains_child_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_git_repo(&repo);

        let lock = new_workspace_lock();
        let wt_root = tmp.path().join("child-wt");
        let child = ChildWorktree::create(
            repo.clone(),
            wt_root,
            TaskId::new(),
            AgentId::new(),
            &lock,
        )
        .await
        .unwrap();

        // Both parent and child edit the exact same line in a.txt.
        fs::write(repo.join("a.txt"), "parent edit\n").unwrap();
        fs::write(child.path().join("a.txt"), "child edit\n").unwrap();

        let report = child.merge_into_parent(&lock).await.unwrap();
        match report {
            MergeReport::Conflicted {
                conflict_files,
                child_worktree_path,
            } => {
                assert_eq!(conflict_files, vec!["a.txt".to_owned()]);
                assert_eq!(child_worktree_path, child.path());
                assert!(child_worktree_path.is_dir());
            }
            other => panic!("expected Conflicted, got {other:?}"),
        }

        // Parent workspace has zero pollution (no conflict markers!).
        assert_eq!(
            fs::read_to_string(repo.join("a.txt")).unwrap(),
            "parent edit\n"
        );

        // Discard cleanly removes the retained worktree.
        let discarded = child.discard(&lock).await.unwrap();
        assert_eq!(discarded, MergeReport::Discarded);
        assert!(!child.path().exists());
    }

    #[tokio::test]
    async fn non_git_directory_falls_back_to_snapshot_copy_and_merges() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plain");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("base.txt"), "hello\n").unwrap();

        let lock = new_workspace_lock();
        let wt_root = tmp.path().join("child-wt");
        let child = ChildWorktree::create(
            dir.clone(),
            wt_root,
            TaskId::new(),
            AgentId::new(),
            &lock,
        )
        .await
        .unwrap();

        fs::write(child.path().join("added.txt"), "from child\n").unwrap();
        let report = child.merge_into_parent(&lock).await.unwrap();
        match report {
            MergeReport::Merged { changed_files } => {
                assert!(changed_files.contains(&"added.txt".to_owned()));
            }
            other => panic!("expected Merged, got {other:?}"),
        }
        assert_eq!(
            fs::read_to_string(dir.join("added.txt")).unwrap(),
            "from child\n"
        );
    }
}
