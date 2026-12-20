//! Bind deferred Git integration to the files actually presented for review.

use super::{checkout_head, run_git, stderr_text, worktree_common_dir, IntegrationOutcome, IntegrationRetry, TaskWorktree};
use crate::workspace::Snapshot;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, io, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeApproval {
    pub(super) head: String,
    files: Option<[u8; 32]>,
    index: Option<[u8; 32]>,
}

#[derive(PartialEq, Eq)]
pub(super) enum Staging {
    Ready,
    NeedsAdd,
    Partial,
}

impl WorktreeApproval {
    pub async fn capture(wt: &TaskWorktree) -> io::Result<Self> {
        worktree_common_dir(wt).await?;
        Self::observe(wt).await
    }

    pub(super) fn clean(head: String) -> Self {
        Self { head, files: None, index: None }
    }

    pub(super) fn dirty(&self) -> bool {
        self.files.is_some()
    }

    pub(super) fn same_contents(&self, other: &Self) -> bool {
        self.head == other.head && self.files == other.files
    }

    pub(super) async fn observe(wt: &TaskWorktree) -> io::Result<Self> {
        Ok(Self::inspect(wt).await?.0)
    }

    pub(super) async fn inspect(wt: &TaskWorktree) -> io::Result<(Self, Staging)> {
        let root = &wt.worktree_root;
        let (head, branch) = checkout_head(root).await?;
        if branch.is_some() {
            return Err(io::Error::other("任务工作区已切换到本地分支，请先恢复任务原有的分离 HEAD。"));
        }
        let status = run_git(root, &[
            "--no-optional-locks", "status", "--porcelain=v1", "-z", "--no-renames", "-uall",
        ]).await?;
        if !status.status.success() {
            return Err(io::Error::other(stderr_text(&status)));
        }
        if status.stdout.is_empty() {
            return Ok((Self::clean(head), Staging::Ready));
        }

        // The head identifies the committed tree. Hash just changed paths,
        // including untracked files, even when size and timestamp are unchanged.
        let mut files = BTreeSet::new();
        let mut staged = false;
        let mut staging = Staging::Ready;
        for record in status.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            if record.len() < 4 || record[2] != b' ' {
                return Err(io::Error::other("无法解析任务工作区状态"));
            }
            let in_index = !matches!(record[0], b'?' | b' ');
            let unstaged = record[1] != b' ';
            staged |= in_index;
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                PathBuf::from(std::ffi::OsStr::from_bytes(&record[3..]))
            };
            #[cfg(not(unix))]
            let path = PathBuf::from(std::str::from_utf8(&record[3..]).map_err(io::Error::other)?);
            // Git reports a staged deletion followed by a replacement at
            // the same path as separate "D " and "??" records.
            if !files.insert(path) || (in_index && unstaged) {
                staging = Staging::Partial;
            } else if unstaged && staging == Staging::Ready {
                staging = Staging::NeedsAdd;
            }
        }
        let index = if staged {
            let diff = run_git(root, &[
                "diff", "--cached", "--raw", "--no-abbrev", "--no-renames", "-z", "HEAD", "--",
            ]).await?;
            if !diff.status.success() {
                return Err(io::Error::other(stderr_text(&diff)));
            }
            Some(Sha256::digest(&diff.stdout).into())
        } else {
            None
        };
        let root = root.clone();
        let files = tokio::task::spawn_blocking(move || Snapshot::changed_digest(&root, files))
            .await.map_err(io::Error::other)??;
        Ok((Self { head, files: Some(files), index }, staging))
    }
}

pub(super) fn changed(wt: &TaskWorktree) -> IntegrationOutcome {
    IntegrationOutcome::CheckoutBlocked {
        retry: IntegrationRetry::UserRequested,
        target_branch: wt.base_branch.clone(),
        files: Vec::new(),
        detail: "任务工作区在验收后发生变化，已暂停合入。恢复验收时的文件和提交后点「继续」，或发送消息要求重新验收。".into(),
    }
}
