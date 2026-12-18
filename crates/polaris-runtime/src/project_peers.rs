//! Public coordination metadata for an executing role.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use polaris_core::{AgentId, TaskId};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use uuid::Uuid;

use crate::Store;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PeerStatus {
    Running,
    Pending,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ProjectPeer {
    pub task_id: TaskId,
    pub status: PeerStatus,
    pub same_workspace: bool,
    pub goal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Default)]
pub(crate) struct ProjectPeers {
    // Cache successful and failed lookups only for this execution round.
    git_common_dirs: HashMap<PathBuf, Option<PathBuf>>,
    team: Option<Vec<(String, String)>>,
    team_title_limit: usize,
}

impl ProjectPeers {
    /// Members can start at different times. Only expose the same public IDs
    /// and titles available through the current transcript, never instructions.
    pub(crate) async fn team_update(
        &mut self,
        store: &Store,
        task: TaskId,
        role: AgentId,
        parent: AgentId,
    ) -> Result<Option<String>, sqlx::Error> {
        let team = sqlx::query_as::<_, (String, String)>(
            "SELECT id, json_extract(body, '$.title') FROM agent_nodes
             WHERE task_id=? AND id!=? AND status IN ('pending','running','waiting')
             AND role!='quality_gate' ORDER BY id",
        )
        .bind(task.to_string())
        .bind(role.to_string())
        .fetch_all(&store.pool)
        .await?;
        let title_limit = store.tuning().peer_title_chars as usize;
        if self.team_title_limit == title_limit && self.team.as_ref() == Some(&team) {
            return Ok(None);
        }
        let mut active = Vec::new();
        for (id, title) in &team {
            let title = abbreviate(&store.redact(title).await, title_limit);
            active.push(serde_json::json!({"id":id,"title":title}));
        }
        self.team = Some(team);
        self.team_title_limit = title_limit;
        let snapshot = serde_json::json!({"task_id":task,"you":role,"parent":parent,"other_active_members":active});
        Ok(Some(format!(
            "Current task (coordination data, replaces prior team snapshot). You work in a separate copy. The parent integrates changes.\n{snapshot}"
        )))
    }

    pub(crate) async fn snapshot(
        &mut self,
        store: &Store,
        current: TaskId,
    ) -> Result<Vec<ProjectPeer>, sqlx::Error> {
        let rows = sqlx::query_as::<_, (String, String, String, String, Option<String>)>(
            "SELECT t.id, t.workspace, t.status, g.text, t.title
             FROM tasks t JOIN goals g ON g.id = t.goal_id
             WHERE t.id != ? AND t.status IN ('running', 'pending') ORDER BY t.id",
        )
        .bind(current.to_string())
        .fetch_all(&store.pool)
        .await?;

        if rows.is_empty() {
            return Ok(Vec::new());
        }
        // Execution may use an isolated checkout. Scope peers by the original project workspace.
        let workspace: String = sqlx::query_scalar("SELECT workspace FROM tasks WHERE id = ?")
            .bind(current.to_string())
            .fetch_one(&store.pool)
            .await?;
        let Ok(workspace) = tokio::fs::canonicalize(workspace).await else {
            return Ok(Vec::new());
        };
        let tuning = store.tuning();
        let mut peers = Vec::new();
        for (id, peer_workspace, status, goal, title) in rows {
            let Ok(id) = Uuid::parse_str(&id) else {
                continue;
            };
            let status = match status.as_str() {
                "running" => PeerStatus::Running,
                "pending" => PeerStatus::Pending,
                _ => continue,
            };
            let Ok(peer_workspace) = tokio::fs::canonicalize(peer_workspace).await else {
                continue;
            };
            let same_workspace = workspace == peer_workspace;
            if !same_workspace {
                let Some(common) = self.common_dir(&workspace).await else {
                    continue;
                };
                if self.common_dir(&peer_workspace).await.as_ref() != Some(&common) {
                    continue;
                }
            }
            let title = if let Some(title) = title {
                let title = abbreviate(&store.redact(&title).await, tuning.peer_title_chars as usize);
                (!title.is_empty()).then_some(title)
            } else {
                None
            };
            peers.push(ProjectPeer {
                task_id: TaskId(id),
                status,
                same_workspace,
                goal: abbreviate(&store.redact(&goal).await, tuning.peer_goal_chars as usize),
                title,
            });
        }
        Ok(peers)
    }

    async fn common_dir(&mut self, workspace: &Path) -> Option<PathBuf> {
        if let Some(cached) = self.git_common_dirs.get(workspace) {
            return cached.clone();
        }
        let common = git_common_dir(workspace).await;
        self.git_common_dirs
            .insert(workspace.to_owned(), common.clone());
        common
    }
}

async fn git_common_dir(workspace: &Path) -> Option<PathBuf> {
    let mut git = Command::new("git");
    git.current_dir(workspace)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .kill_on_drop(true);
    // Discover from the workspace, not from inherited Git repository overrides.
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            git.env_remove(key);
        }
    }
    let output = git.output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    let path = std::str::from_utf8(output.stdout.strip_suffix(b"\n")?).ok()?;
    let path = Path::new(path);
    if !path.is_absolute() {
        return None;
    }
    let path = tokio::fs::canonicalize(path).await.ok()?;
    path.is_dir().then_some(path)
}

pub(crate) fn abbreviate(text: &str, limit: usize) -> String {
    let mut chars = text.split_whitespace().enumerate()
        .flat_map(|(i, word)| (i > 0).then_some(' ').into_iter().chain(word.chars()))
        .filter(|c| !c.is_control());
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::{Goal, TaskState, TaskStatus};

    async fn task(store: &Store, path: &Path, status: TaskStatus, goal: &str) -> TaskId {
        let goal = Goal {
            id: Default::default(),
            text: goal.into(),
        };
        store.put_goal(&goal).await.unwrap();
        let id = TaskId::new();
        store
            .put_task(
                &TaskState {
                    id,
                    goal_id: goal.id,
                    status,
                },
                path.to_str().unwrap(),
            )
            .await
            .unwrap();
        id
    }

    fn git(path: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn project_peers_use_original_workspace_and_git_common_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let worktree = temp.path().join("linked");
        let other = temp.path().join("elsewhere").join("repo");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        for path in [&root, &other] {
            git(path, &["init"]);
            git(
                path,
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://example.invalid/same.git",
                ],
            );
        }
        git(
            &root,
            &[
                "-c",
                "user.name=Polaris",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "fixture",
            ],
        );
        git(
            &root,
            &["worktree", "add", "--detach", worktree.to_str().unwrap()],
        );
        let store = Store::open(temp.path().join("test.sqlite")).await.unwrap();
        let current = task(&store, &root, TaskStatus::Running, "self").await;
        let goal = format!("Review\npassword=example-secret {}", "界".repeat(220));
        let same = task(&store, &root, TaskStatus::Running, &goal).await;
        sqlx::query("UPDATE tasks SET title = ? WHERE id = ?")
            .bind("Fix\nBearer example-title-secret")
            .bind(same.to_string())
            .execute(&store.pool)
            .await
            .unwrap();
        let linked = task(&store, &worktree, TaskStatus::Running, "linked").await;
        let pending = task(&store, &worktree, TaskStatus::Pending, "pending peer").await;
        for status in [TaskStatus::Running, TaskStatus::Pending] {
            task(&store, &other, status, "other project").await;
        }
        for status in [
            TaskStatus::Halted,
            TaskStatus::Succeeded,
            TaskStatus::Failed,
            TaskStatus::Aborted,
        ] {
            task(&store, &root, status, "terminal").await;
        }

        let mut discovery = ProjectPeers::default();
        let peers = discovery.snapshot(&store, current).await.unwrap();
        assert_eq!(peers.len(), 3);
        let same = peers.iter().find(|peer| peer.task_id == same).unwrap();
        assert_eq!(same.status, PeerStatus::Running);
        assert!(same.same_workspace);
        assert!(same.goal.starts_with("Review password=example-secret "));
        assert_eq!(same.goal.chars().count(), 160);
        assert!(same.goal.ends_with('…'));
        assert_eq!(
            same.title.as_deref(),
            Some("Fix Bearer example-title-secret")
        );
        let linked = peers.iter().find(|peer| peer.task_id == linked).unwrap();
        assert_eq!(linked.status, PeerStatus::Running);
        assert!(!linked.same_workspace);
        assert!(linked.title.is_none());
        let peer = peers.iter().find(|peer| peer.task_id == pending).unwrap();
        assert_eq!(peer.status, PeerStatus::Pending);
        assert!(!peer.same_workspace);

        store
            .set_task_status(pending, TaskStatus::Running)
            .await
            .unwrap();
        let updated = discovery.snapshot(&store, current).await.unwrap();
        assert_eq!(
            updated
                .iter()
                .find(|peer| peer.task_id == pending)
                .unwrap()
                .status,
            PeerStatus::Running
        );
        assert_eq!(discovery.git_common_dirs.len(), 3);
    }

    #[tokio::test]
    async fn project_peers_fall_back_to_exact_canonical_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("plain");
        let other = root.join("nested");
        std::fs::create_dir_all(&other).unwrap();
        let store = Store::open(temp.path().join("test.sqlite")).await.unwrap();
        let current = task(&store, &root, TaskStatus::Running, "self").await;
        let same = task(
            &store,
            &other.join(".."),
            TaskStatus::Pending,
            "same workspace",
        )
        .await;
        task(&store, &other, TaskStatus::Running, "different workspace").await;
        let mut discovery = ProjectPeers::default();
        let peers = discovery.snapshot(&store, current).await.unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].task_id, same);
        assert_eq!(peers[0].status, PeerStatus::Pending);
        assert!(peers[0].same_workspace);
        let mut settings = store.load_app_settings().await.unwrap();
        settings.tuning.peer_title_chars = 3;
        settings.tuning.peer_goal_chars = 5;
        store.save_app_settings(&settings).await.unwrap();
        sqlx::query("UPDATE tasks SET title = '任务摘要' WHERE id = ?")
            .bind(same.to_string()).execute(&store.pool).await.unwrap();
        let peers = discovery.snapshot(&store, current).await.unwrap();
        assert_eq!(peers[0].title.as_deref(), Some("任务…"));
        assert_eq!(peers[0].goal, "same…");
        assert_eq!(
            discovery
                .git_common_dirs
                .get(&std::fs::canonicalize(root).unwrap()),
            Some(&None)
        );
    }
}
