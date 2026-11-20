//! Git operations for checkpoints and rollback.
//!
//! Each task lives on a dedicated branch. Checkpoints are real `git commit`s
//! so rollback is `git reset --hard <sha>` — no extra snapshot machinery.

use std::path::{Path, PathBuf};

use git2::{IndexAddOption, ObjectType, Repository, ResetType, Signature};

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git operation failed: {0}")]
    Operation(String),
    #[error("git error: {0}")]
    Git(#[from] git2::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("workspace is not inside a git repository: {0}")]
    NotARepo(PathBuf),
}

pub type Result<T> = std::result::Result<T, GitError>;

pub struct GitOps {
    workspace: PathBuf,
}

impl GitOps {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
        }
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Initialise the workspace as a git repo if it isn't one already, then
    /// switch to a fresh branch for this task. Caller supplies the branch name.
    pub fn init_or_open_branch(&self, branch: &str) -> Result<()> {
        let repo = match Repository::open(&self.workspace) {
            Ok(r) => r,
            Err(_) => Repository::init(&self.workspace)?,
        };

        // Make sure there's a baseline commit. A fresh repo has no HEAD; we
        // need at least one commit before we can branch off.
        ensure_initial_commit(&repo)?;

        let head_commit = repo.head()?.peel_to_commit()?;
        // Create or reset the branch to current HEAD.
        match repo.find_branch(branch, git2::BranchType::Local) {
            Ok(_) => {
                // Already exists — leave it alone, just check it out.
            }
            Err(_) => {
                repo.branch(branch, &head_commit, false)?;
            }
        }

        let refname = format!("refs/heads/{branch}");
        repo.set_head(&refname)?;
        let mut co = git2::build::CheckoutBuilder::new();
        co.safe();
        repo.checkout_head(Some(&mut co))?;
        Ok(())
    }

    /// `git add -A && git commit -m <message>` on the current branch.
    /// Returns the SHA of the new commit. If there is nothing to commit,
    /// returns the SHA of HEAD (no-op commit).
    pub fn checkpoint(&self, message: &str) -> Result<String> {
        let repo = Repository::open(&self.workspace)?;

        // Stage everything (including untracked).
        let mut index = repo.index()?;
        index.add_all(["*"].iter(), IndexAddOption::DEFAULT, None)?;
        index.write()?;
        let tree_oid = index.write_tree()?;
        let tree = repo.find_tree(tree_oid)?;

        let parent = repo.head().ok().and_then(|h| h.peel_to_commit().ok());

        // If tree matches parent's tree, no-op.
        if let Some(p) = &parent {
            if p.tree()?.id() == tree.id() && repo.state() != git2::RepositoryState::Merge {
                return Ok(p.id().to_string());
            }
        }

        let sig = Signature::now("polaris", "polaris@local")?;
        let merge_parent = if repo.state() == git2::RepositoryState::Merge {
            Some(repo.revparse_single("MERGE_HEAD")?.peel_to_commit()?)
        } else {
            None
        };
        let mut parents: Vec<&git2::Commit> = parent.as_ref().map(|c| vec![c]).unwrap_or_default();
        if let Some(merged) = &merge_parent {
            parents.push(merged);
        }
        let oid = repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)?;
        if merge_parent.is_some() {
            repo.cleanup_state()?;
        }
        Ok(oid.to_string())
    }

    /// `git reset --hard <sha>`.
    pub fn rollback_to(&self, sha: &str) -> Result<()> {
        let repo = Repository::open(&self.workspace)?;
        let oid = git2::Oid::from_str(sha)?;
        let obj = repo.find_object(oid, Some(ObjectType::Commit))?;
        repo.reset(&obj, ResetType::Hard, None)?;
        Ok(())
    }

    /// Current HEAD SHA on the active branch.
    pub fn head_sha(&self) -> Result<String> {
        let repo = Repository::open(&self.workspace)?;
        let head = repo.head()?.peel_to_commit()?;
        Ok(head.id().to_string())
    }

    /// All file paths changed since `since_sha`. Empty when nothing changed.
    pub fn changed_files_since(&self, since_sha: &str) -> Result<Vec<String>> {
        let repo = Repository::open(&self.workspace)?;
        let from = repo
            .find_object(git2::Oid::from_str(since_sha)?, Some(ObjectType::Commit))?
            .peel_to_commit()?
            .tree()?;
        let to = repo.head()?.peel_to_commit()?.tree()?;
        let diff = repo.diff_tree_to_tree(Some(&from), Some(&to), None)?;
        let mut out = Vec::new();
        diff.foreach(
            &mut |delta, _| {
                if let Some(p) = delta.new_file().path() {
                    out.push(p.display().to_string());
                }
                true
            },
            None,
            None,
            None,
        )?;
        Ok(out)
    }

    /// Bounded code evidence, including edits not yet checkpointed.
    pub fn workspace_evidence(&self, baseline: &str) -> Result<Option<String>> {
        let repo = Repository::open(&self.workspace)?;
        let tree = repo
            .find_object(git2::Oid::from_str(baseline)?, Some(ObjectType::Commit))?
            .peel_to_commit()?
            .tree()?;
        let mut opts = git2::DiffOptions::new();
        opts.include_untracked(true)
            .recurse_untracked_dirs(true)
            .show_untracked_content(true);
        let diff = repo.diff_tree_to_workdir_with_index(Some(&tree), Some(&mut opts))?;
        let paths = diff
            .deltas()
            .filter_map(|delta| {
                delta
                    .new_file()
                    .path()
                    .or(delta.old_file().path())
                    .map(|p| p.display().to_string())
            })
            .collect::<Vec<_>>();
        if paths.is_empty() {
            return Ok(None);
        }
        let mut patch = Vec::new();
        let mut truncated = false;
        diff.print(git2::DiffFormat::Patch, |_, _, line| {
            if patch.len() + line.content().len() > 32_000 {
                truncated = true;
                return true;
            }
            if matches!(line.origin(), '+' | '-' | ' ') {
                patch.push(line.origin() as u8);
            }
            patch.extend_from_slice(line.content());
            true
        })?;
        Ok(Some(format!(
            "Changed files: {}\n{}\n{}",
            paths.join(", "),
            String::from_utf8_lossy(&patch),
            if truncated {
                "[Diff truncated at 32000 bytes; request more evidence if needed.]"
            } else {
                ""
            }
        )))
    }
}

fn ensure_initial_commit(repo: &Repository) -> Result<()> {
    if repo.head().is_ok() {
        return Ok(());
    }
    let sig = Signature::now("polaris", "polaris@local")?;
    let mut index = repo.index()?;
    let tree_oid = index.write_tree()?;
    let tree = repo.find_tree(tree_oid)?;
    repo.commit(Some("HEAD"), &sig, &sig, "polaris: initial", &tree, &[])?;
    Ok(())
}

/// A child has its own checkout and branch; its commits survive checkout cleanup.
pub struct ChildWorkspace {
    parent: PathBuf,
    directory: tempfile::TempDir,
    pub branch: String,
}
impl ChildWorkspace {
    pub fn create(parent: &Path, branch: String) -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("work");
        git_command(
            parent,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &branch,
                &path.to_string_lossy(),
                "HEAD",
            ],
        )?;
        Ok(Self {
            parent: parent.into(),
            directory,
            branch,
        })
    }
    pub fn path(&self) -> PathBuf {
        self.directory.path().join("work")
    }
    pub fn merge_into(&self, parent: &Path) -> Result<String> {
        let output = std::process::Command::new("git")
            .current_dir(parent)
            .args(["merge", "--no-ff", "--no-commit", &self.branch])
            .output()?;
        let repo = Repository::open(parent)?;
        if repo.index()?.has_conflicts() {
            return Ok(format!(
                "合并冲突，需要上层解决并 git add 后提交：\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        if !output.status.success() {
            return Err(GitError::Operation(
                String::from_utf8_lossy(&output.stderr).into(),
            ));
        }
        if repo.state() == git2::RepositoryState::Merge {
            let tree_id = repo.index()?.write_tree()?;
            let tree = repo.find_tree(tree_id)?;
            let head = repo.head()?.peel_to_commit()?;
            let child = repo.revparse_single("MERGE_HEAD")?.peel_to_commit()?;
            let sig = Signature::now("polaris", "polaris@local")?;
            repo.commit(
                Some("HEAD"),
                &sig,
                &sig,
                &format!("polaris: integrate {}", self.branch),
                &tree,
                &[&head, &child],
            )?;
            repo.cleanup_state()?;
        }
        Ok("子任务已合并".into())
    }
}
impl Drop for ChildWorkspace {
    fn drop(&mut self) {
        let _ = git_command(
            &self.parent,
            &[
                "worktree",
                "remove",
                "--force",
                &self.path().to_string_lossy(),
            ],
        );
    }
}
fn git_command(workspace: &Path, args: &[&str]) -> Result<()> {
    let output = std::process::Command::new("git")
        .current_dir(workspace)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(GitError::Operation(
            String::from_utf8_lossy(&output.stderr).into(),
        ));
    }
    Ok(())
}
impl GitOps {
    pub fn has_conflicts(&self) -> Result<bool> {
        Ok(Repository::open(&self.workspace)?.index()?.has_conflicts())
    }
    pub fn rollback_speculation(&self, sha: &str) -> Result<()> {
        self.rollback_to(sha)?;
        git_command(&self.workspace, &["clean", "-fd"])
    }
}
