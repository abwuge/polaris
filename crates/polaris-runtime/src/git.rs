//! Git operations for checkpoints and rollback.
//!
//! Each task lives on a dedicated branch. Checkpoints are real `git commit`s
//! so rollback is `git reset --hard <sha>` — no extra snapshot machinery.

use std::path::{Path, PathBuf};

use git2::{IndexAddOption, ObjectType, Repository, ResetType, Signature};

#[derive(Debug, thiserror::Error)]
pub enum GitError {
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
            if p.tree()?.id() == tree.id() {
                return Ok(p.id().to_string());
            }
        }

        let sig = Signature::now("polaris", "polaris@local")?;
        let parents: Vec<&git2::Commit> = parent.as_ref().map(|c| vec![c]).unwrap_or_default();
        let oid = repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)?;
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
    pub fn workspace_evidence(&self, baseline: &str) -> Result<String> {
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
        Ok(format!(
            "Changed files: {}\n{}\n{}",
            paths.join(", "),
            String::from_utf8_lossy(&patch),
            if truncated {
                "[Diff truncated at 32000 bytes; request more evidence if needed.]"
            } else {
                ""
            }
        ))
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
