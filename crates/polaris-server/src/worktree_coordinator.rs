//! Event-driven coordinator for automatic worktree linear integration and wakeup.
//!
//! When a task's worktree integration is temporarily blocked by a changed or
//! dirty main checkout, Polaris persists its pending
//! integration state and pauses cleanly without asking peer conversations or the
//! user to intervene. This coordinator listens for:
//! - `WorktreeEvent` (`IntegrationPending` / `Integrated`) — instant wakeup
//! - `TaskUpdate::Status` terminal transitions — instant wakeup when peers finish
//! - Lightweight per-repo Git state fingerprinting (active *only* while a queue
//!   item exists) — automatic wakeup when external commits/stashes/checkouts clear
//!   the dirty files outside Polaris.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use polaris_core::TaskStatus;
use polaris_protocol::ServerEvent;
use polaris_runtime::store::StoreError;
use polaris_runtime::worktree::{
    finalize_integrated_worktree, git_in_progress, integrate_reviewed_worktree,
    repo_conflict_fingerprint, IntegrationOutcome, IntegrationRetry, WorktreeEvent,
};
use tokio::sync::{broadcast, watch};
use tokio::time::Instant;
use tracing::{info, warn};

use crate::app::AppState;
use crate::maintenance::Phase;

const DEFAULT_WATCH_INTERVAL: Duration = Duration::from_millis(1500);
const BUSY_LOCK_RETRY_CAP: Duration = Duration::from_millis(100);
const RESUME_BACKOFF_MAX: Duration = Duration::from_secs(60);

fn resume_backoff_delay(base: Duration, attempts: u32) -> Duration {
    let shift = attempts.saturating_sub(1).min(6);
    let factor = 1u32 << shift;
    base.saturating_mul(factor).min(RESUME_BACKOFF_MAX.max(base))
}

fn sync_resume_backoff(
    backoff: &mut HashMap<PathBuf, (u32, Instant)>,
    failed: &HashSet<PathBuf>,
    attempted: Option<&Path>,
    base: Duration,
) {
    backoff.retain(|repo, _| failed.contains(repo));
    let now = Instant::now();
    for repo in failed {
        if let Some(target) = attempted {
            if repo.as_path() != target {
                continue;
            }
        }
        let entry = backoff.entry(repo.clone()).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = now + resume_backoff_delay(base, entry.0);
    }
}

#[derive(Default)]
struct ProcessReport {
    handled: usize,
    busy: HashSet<PathBuf>,
    blocked: HashMap<PathBuf, Checkout>,
    resume_failed: HashSet<PathBuf>,
    retry: bool,
}

impl ProcessReport {
    async fn refresh_repo(&mut self, state: &AppState, repo: &Path) {
        let checked = process_pending_integrations_detailed(state, Some(repo)).await;
        self.busy.remove(repo);
        self.blocked.remove(repo);
        self.resume_failed.remove(repo);
        self.busy.extend(checked.busy);
        self.blocked.extend(checked.blocked);
        self.resume_failed.extend(checked.resume_failed);
        self.retry |= checked.retry;
    }
}

struct Checkout {
    fingerprint: Option<String>,
    unavailable: HashSet<PathBuf>,
}

impl Checkout {
    async fn changed(&self, repo: &Path) -> bool {
        for path in &self.unavailable {
            if path.is_dir() && !git_in_progress(path).await.unwrap_or(false) {
                return true;
            }
        }
        self.fingerprint.is_none() || self.fingerprint != repo_conflict_fingerprint(repo).await
    }
}

pub struct WorktreeIntegrationCoordinator {
    state: AppState,
    watch_interval: Duration,
}

impl WorktreeIntegrationCoordinator {
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            watch_interval: DEFAULT_WATCH_INTERVAL,
        }
    }

    pub fn with_watch_interval(mut self, interval: Duration) -> Self {
        self.watch_interval = interval;
        self
    }

    pub fn start_until(self, stop: watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.run(stop))
    }

    async fn run(self, mut stop: watch::Receiver<bool>) {
        let mut worktree_rx = self.state.store.subscribe_worktree_events();
        let mut settled = self.state.store.subscribe_task_settled();
        let mut changes = self.state.global_tx.subscribe();
        let mut resume_backoff: HashMap<PathBuf, (u32, Instant)> = HashMap::new();
        let mut report = process_pending_integrations_detailed(&self.state, None).await;
        sync_resume_backoff(&mut resume_backoff, &report.resume_failed, None, self.watch_interval);
        let mut next_check = Instant::now() + self.watch_interval;

        while !*stop.borrow() {
            let watching = report.retry
                || !report.busy.is_empty()
                || !report.blocked.is_empty()
                || !report.resume_failed.is_empty();
            let mut sleep_target = next_check;
            if !report.busy.is_empty() {
                sleep_target = sleep_target.min(Instant::now() + BUSY_LOCK_RETRY_CAP);
            }
            for &(_, due_at) in resume_backoff.values() {
                sleep_target = sleep_target.min(due_at);
            }
            if !watching {
                settled.borrow_and_update();
            }
            tokio::select! {
                res = stop.changed() => {
                    if res.is_err() || *stop.borrow() {
                        break;
                    }
                }
                ev = worktree_rx.recv() => {
                    match ev {
                        Ok(WorktreeEvent::IntegrationPending { repo_root, .. })
                        | Ok(WorktreeEvent::Integrated { repo_root, .. }) => {
                            report.refresh_repo(&self.state, &repo_root).await;
                            sync_resume_backoff(
                                &mut resume_backoff,
                                &report.resume_failed,
                                Some(&repo_root),
                                self.watch_interval,
                            );
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            report = process_pending_integrations_detailed(&self.state, None).await;
                            sync_resume_backoff(
                                &mut resume_backoff,
                                &report.resume_failed,
                                None,
                                self.watch_interval,
                            );
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                    if !watching {
                        next_check = Instant::now() + self.watch_interval;
                    }
                }
                ev = changes.recv(), if watching => {
                    match ev {
                        Ok(ServerEvent::ProvidersChanged | ServerEvent::SettingsChanged
                            | ServerEvent::TaskModelsChanged { .. })
                        | Err(broadcast::error::RecvError::Lagged(_)) => {
                            report = process_pending_integrations_detailed(&self.state, None).await;
                            sync_resume_backoff(
                                &mut resume_backoff,
                                &report.resume_failed,
                                None,
                                self.watch_interval,
                            );
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                        Ok(_) => {}
                    }
                }
                res = settled.changed(), if watching => {
                    if res.is_err() {
                        break;
                    }
                    report = process_pending_integrations_detailed(&self.state, None).await;
                    sync_resume_backoff(
                        &mut resume_backoff,
                        &report.resume_failed,
                        None,
                        self.watch_interval,
                    );
                }
                () = tokio::time::sleep_until(sleep_target), if watching => {
                    let now = Instant::now();
                    if report.retry {
                        report = process_pending_integrations_detailed(&self.state, None).await;
                        sync_resume_backoff(
                            &mut resume_backoff,
                            &report.resume_failed,
                            None,
                            self.watch_interval,
                        );
                        next_check = Instant::now() + self.watch_interval;
                    } else {
                        let mut due = std::mem::take(&mut report.busy);
                        for (repo, &(_, due_at)) in &resume_backoff {
                            if due_at <= now {
                                due.insert(repo.clone());
                            }
                        }
                        if now >= next_check {
                            for (repo, previous) in &report.blocked {
                                if !due.contains(repo) && previous.changed(repo).await {
                                    due.insert(repo.clone());
                                }
                            }
                            next_check = Instant::now() + self.watch_interval;
                        }
                        for repo in due {
                            report.refresh_repo(&self.state, &repo).await;
                            sync_resume_backoff(
                                &mut resume_backoff,
                                &report.resume_failed,
                                Some(&repo),
                                self.watch_interval,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Process all queued pending worktree integrations (FIFO by completion time)
/// optionally scoped to a single canonical `repo_root`. Returns the number of
/// tasks that either landed headlessly or were automatically woken for rebase
/// conflict resolution.
pub async fn process_pending_integrations(
    state: &AppState,
    filter_repo: Option<&Path>,
) -> usize {
    process_pending_integrations_detailed(state, filter_repo)
        .await
        .handled
}

async fn process_pending_integrations_detailed(
    state: &AppState,
    filter_repo: Option<&Path>,
) -> ProcessReport {
    let mut report = ProcessReport::default();
    let admission = state.pool.maintenance.admission().await;
    if *admission != Phase::Open {
        report.retry = true;
        return report;
    }
    let _activity = state.pool.maintenance.activity();
    drop(admission);

    let entries = match state.store.list_pending_worktree_integrations().await {
        Ok(entries) => entries,
        Err(error) => {
            report.retry = true;
            warn!(%error, "failed to list pending worktree integrations");
            return report;
        }
    };
    if entries.is_empty() {
        return report;
    }

    let mut signing_failed_detail: Option<String> = None;

    for (wt, _) in entries {
        if let Some(target_repo) = filter_repo {
            if wt.repo_root.as_path() != target_repo {
                continue;
            }
        }
        let task_id = wt.task_id;
        let repo_root = wt.repo_root.clone();
        // Serialize slow git operations per task with `worktree_git_lock` so
        // `chat_lock` is never held across git rebase/commit/checkout and
        // `handle_followup` / `submit_user_message` remain immediately responsive.
        let git_lock = state.pool.worktree_git_lock(task_id).await;
        let Ok(git_guard) = git_lock.clone().try_lock_owned() else {
            report.busy.insert(repo_root);
            continue;
        };

        let (wt, mut pending) = {
            let lock = state.pool.chat_lock(task_id).await;
            let Ok(chat_guard) = lock.clone().try_lock_owned() else {
                report.busy.insert(repo_root);
                drop(git_guard);
                drop(git_lock);
                state.pool.prune_worktree_git_lock(task_id).await;
                continue;
            };

            let task_status = match state.store.get_task(task_id).await {
                Ok((row, _)) => row.status,
                Err(error) => {
                    if !matches!(error, StoreError::NotFound(_)) {
                        warn!(%task_id, %error, "failed to read queued task");
                        report.retry = true;
                    }
                    drop(chat_guard);
                    drop(lock);
                    state.pool.prune_chat_lock(task_id).await;
                    drop(git_guard);
                    drop(git_lock);
                    state.pool.prune_worktree_git_lock(task_id).await;
                    continue;
                }
            };
            if task_status != TaskStatus::Halted {
                if task_status == TaskStatus::Running {
                    report.busy.insert(repo_root);
                } else if matches!(
                    task_status,
                    TaskStatus::Succeeded | TaskStatus::Aborted | TaskStatus::Failed
                ) {
                    let _ = state.store.clear_worktree_pending_integration(task_id).await;
                }
                drop(chat_guard);
                drop(lock);
                state.pool.prune_chat_lock(task_id).await;
                drop(git_guard);
                drop(git_lock);
                state.pool.prune_worktree_git_lock(task_id).await;
                continue;
            }

            let pending = state.store.pending_worktree_integration(task_id).await;
            let Ok(Some((wt, mut pending))) = pending else {
                if let Err(error) = pending {
                    warn!(%task_id, %error, "failed to reload pending integration");
                    report.retry = true;
                }
                drop(chat_guard);
                drop(lock);
                state.pool.prune_chat_lock(task_id).await;
                drop(git_guard);
                drop(git_lock);
                state.pool.prune_worktree_git_lock(task_id).await;
                continue;
            };

            // The list can predate a declined authorization on a concurrent pass.
            if pending.requires_user {
                drop(chat_guard);
                drop(lock);
                state.pool.prune_chat_lock(task_id).await;
                drop(git_guard);
                drop(git_lock);
                state.pool.prune_worktree_git_lock(task_id).await;
                continue;
            }

            // If an earlier item in this batch just hit a signing failure, re-park
            // remaining signing-required items without prompting the signer again.
            if pending.signing_required {
                if let Some(detail) = signing_failed_detail.as_ref() {
                    pending.requires_user = true;
                    pending.detail = detail.clone();
                    pending.files.clear();
                    if let Err(error) = state.store.update_integration_wait(task_id, &pending).await {
                        warn!(%task_id, %error, "failed to re-park queued signing worktree after batch signing failure");
                    }
                    state.broadcast_global(ServerEvent::TasksChanged);
                    state.broadcast_global(ServerEvent::AutonomousChanged);
                    drop(chat_guard);
                    drop(lock);
                    state.pool.prune_chat_lock(task_id).await;
                    drop(git_guard);
                    drop(git_lock);
                    state.pool.prune_worktree_git_lock(task_id).await;
                    continue;
                }
            }

            // Release chat_lock BEFORE slow git operations so user messages are never blocked.
            drop(chat_guard);
            drop(lock);
            state.pool.prune_chat_lock(task_id).await;
            (wt, pending)
        };

        // Observe BEFORE the attempt. If an external checkout clears the
        // blockage during integration, the next tick must see a change.
        let checkout = Checkout {
            fingerprint: repo_conflict_fingerprint(&repo_root).await,
            unavailable: HashSet::new(),
        };
        let mut approval = pending.approval.clone();
        let outcome =
            integrate_reviewed_worktree(&state.store, &wt, &pending.subject, &mut approval).await;

        // Briefly re-acquire chat_lock ONLY for the task state transition critical section.
        let lock = state.pool.chat_lock(task_id).await;
        let Ok(chat_guard) = lock.clone().try_lock_owned() else {
            report.busy.insert(repo_root);
            drop(lock);
            drop(git_guard);
            drop(git_lock);
            state.pool.prune_worktree_git_lock(task_id).await;
            continue;
        };

        match outcome {
            outcome @ (IntegrationOutcome::Integrated { .. }
            | IntegrationOutcome::AlreadyApplied
            | IntegrationOutcome::NoChanges) => {
                let completed = match state
                    .store
                    .complete_pending_worktree_integration(task_id, &pending, &approval)
                    .await
                {
                    Ok(completed) => completed,
                    Err(error) => {
                        warn!(%task_id, %error, "failed to complete task after headless worktree integration");
                        report.retry = true;
                        drop(chat_guard);
                        drop(lock);
                        state.pool.prune_chat_lock(task_id).await;
                        drop(git_guard);
                        drop(git_lock);
                        state.pool.prune_worktree_git_lock(task_id).await;
                        continue;
                    }
                };
                if completed {
                    finalize_integrated_worktree(&state.store, &wt, &outcome).await;
                    if let Err(error) = state.store.publish_integration_agent(task_id, pending.role_id).await {
                        warn!(%task_id, %error, "failed to publish integrated agent result");
                    }
                    if state
                        .store
                        .memory_task_enabled(task_id)
                        .await
                        .unwrap_or(false)
                    {
                        let _ = state.store.memory_enqueue(task_id).await;
                    }
                    state.store.publish_status(task_id, TaskStatus::Succeeded);
                    state.broadcast_global(ServerEvent::TasksChanged);
                    if pending.signing_required {
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                    }
                    crate::ws::emit_task_completion_notifications(
                        state,
                        task_id,
                        TaskStatus::Succeeded,
                    )
                    .await;
                    info!(
                        %task_id,
                        repo = %wt.repo_root.display(),
                        "event-driven wakeup landed pending worktree headlessly"
                    );
                    report.handled += 1;
                    drop(chat_guard);
                    drop(lock);
                    state.pool.prune_chat_lock(task_id).await;
                } else if state
                    .store
                    .get_task(task_id)
                    .await
                    .is_ok_and(|(row, _)| row.status == TaskStatus::Halted)
                {
                    // Commits already landed cleanly onto main, but a newer user or
                    // conversation message arrived while waiting; auto-resume the
                    // task so it digests the new message and closes cleanly.
                    drop(lock);
                    match crate::ws::spawn_auto_resume_worktree_task(state, task_id, chat_guard)
                        .await
                    {
                        Ok(()) => {
                            info!(
                                %task_id,
                                repo = %wt.repo_root.display(),
                                "worktree landed cleanly; auto-resumed task to process new messages"
                            );
                            report.handled += 1;
                        }
                        Err(error) => {
                            warn!(
                                %task_id,
                                %error,
                                "failed to auto-resume task for new messages after worktree landed"
                            );
                            // The runner owns clearing the pending record after
                            // successful admission. Retry with independent exponential
                            // backoff rather than waiting on a Git fingerprint change.
                            report.resume_failed.insert(repo_root);
                            state.pool.prune_chat_lock(task_id).await;
                        }
                    }
                } else {
                    drop(chat_guard);
                    drop(lock);
                    state.pool.prune_chat_lock(task_id).await;
                }
            }
            IntegrationOutcome::RebaseConflict {
                target_branch,
                main_head,
                conflicting_files,
                detail,
            } => {
                let branch_desc = target_branch.as_deref().unwrap_or("HEAD");
                let files_desc = conflicting_files.join(", ");
                let short_head = &main_head[..main_head.len().min(7)];
                let notice = format!(
                    "Polaris 事件唤醒自动合入时检测到 rebase 冲突：主分支 `{branch_desc}` 已推进至 {short_head}，冲突文件：{files_desc}。已自动中止 rebase，主工作区未被修改，你的临时工作区保持完整。请在当前 worktree 中基于最新主线（`git rebase {short_head}`）解决冲突、重新验证后再提交完成；不得依赖其他对话或用户手动介入。\n详情：{detail}"
                );
                let _ = state.store.clear_worktree_pending_integration(task_id).await;
                let _ = state
                    .store
                    .set_worktree_conflict_notice(task_id, Some(&notice))
                    .await;
                drop(lock);
                match crate::ws::spawn_auto_resume_worktree_task(state, task_id, chat_guard).await {
                    Ok(()) => {
                        info!(
                            %task_id,
                            repo = %wt.repo_root.display(),
                            "event-driven wakeup auto-resumed task to resolve rebase conflict"
                        );
                        report.handled += 1;
                    }
                    Err(error) => {
                        pending.approval = approval;
                        warn!(%task_id, %error, "failed to auto-resume task for rebase conflict; keeping queued quietly");
                        let _ = state.store.set_worktree_conflict_notice(task_id, None).await;
                        let _ = state
                            .store
                            .requeue_worktree_pending_integration_quiet(task_id, &pending)
                            .await;
                        report.resume_failed.insert(repo_root);
                        state.pool.prune_chat_lock(task_id).await;
                    }
                }
            }
            IntegrationOutcome::CheckoutBlocked { retry, files, detail, .. } => {
                let manual = retry.requires_user();
                let signing = retry == IntegrationRetry::SigningRequired;
                if signing {
                    signing_failed_detail = Some(detail.clone());
                }
                if pending.detail != detail
                    || pending.files != files
                    || pending.approval != approval
                    || pending.signing_required != signing
                    || manual
                {
                    pending.approval = approval;
                    pending.requires_user = manual;
                    pending.signing_required = signing;
                    pending.detail = detail;
                    pending.files = files;
                    if let Err(error) = state.store.update_integration_wait(task_id, &pending).await {
                        warn!(%task_id, %error, "failed to persist Git blocker");
                    }
                }
                if manual {
                    state.broadcast_global(ServerEvent::TasksChanged);
                    if signing {
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                    }
                    crate::ws::emit_task_completion_notifications(state, task_id, TaskStatus::Halted).await;
                } else {
                    let blocked = report.blocked.entry(repo_root).or_insert(checkout);
                    if retry == IntegrationRetry::WorktreeAvailable {
                        blocked.unavailable.insert(wt.worktree_root);
                    }
                }
                drop(chat_guard);
                drop(lock);
                state.pool.prune_chat_lock(task_id).await;
            }
        }
        drop(git_guard);
        drop(git_lock);
        state.pool.prune_worktree_git_lock(task_id).await;
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use polaris_core::{
        Budget, ContextSettings, FileSettings, Goal, GoalId, ProviderProfile, TaskId, TaskState,
        TaskStatus,
    };
    use polaris_runtime::llm::models::{ModelProvider, Models};
    use polaris_runtime::llm::{LlmClient, LlmError, LlmRequest, LlmResponse, TokenUsage};
    use polaris_runtime::orchestrator::RoleClient;
    use polaris_runtime::{Orchestrator, OrchestratorConfig, RoleClients, Store};
    use serde_json::{json, Value};
    use tokio::time::timeout;
    use uuid::Uuid;

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(dir).args(args);
        for (key, _) in std::env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
            {
                cmd.env_remove(key);
            }
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn init_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-b", "main"]);
        git(dir, &["config", "user.name", "Polaris Test"]);
        git(dir, &["config", "user.email", "test@example.invalid"]);
        git(dir, &["config", "commit.gpgSign", "false"]);
        git(dir, &["config", "core.autocrlf", "false"]);
        std::fs::write(dir.join("shared.txt"), "base\n").unwrap();
        git(dir, &["add", "shared.txt"]);
        git(dir, &["commit", "-m", "initial commit"]);
    }

    struct ScriptModel {
        repo: PathBuf,
        turns: Mutex<VecDeque<Value>>,
        saw_conflict_notice: Mutex<bool>,
    }

    #[async_trait]
    impl LlmClient for ScriptModel {
        async fn input_token_bound(&self, _: &LlmRequest) -> Option<u64> {
            Some(10)
        }

        fn output_token_ceiling(&self, _: &polaris_runtime::llm::ModelId) -> Option<u32> {
            Some(10)
        }

        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let text = request
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if text.contains("Polaris 事件唤醒自动合入时检测到 rebase 冲突") {
                *self.saw_conflict_notice.lock().unwrap() = true;
            }
            if request
                .system
                .as_deref()
                .unwrap_or_default()
                .contains("independent acceptance review")
            {
                return Ok(LlmResponse {
                    text: json!({"passed": true, "reason": "verified"}).to_string(),
                    tool_calls: vec![],
                    replay: None,
                    usage: TokenUsage::default(),
                });
            }
            let next = self
                .turns
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| {
                    json!({"step": "done", "summary": "resolved", "commit_message": "fix: resolve test change"})
                });
            let next = if next == json!("__RESET_TO_MAIN__") {
                let main_head = git(&self.repo, &["rev-parse", "HEAD"]);
                json!({
                    "step": "run",
                    "command": format!("git reset --hard {main_head}"),
                    "intent": "同步最新主线提交"
                })
            } else {
                next
            };
            Ok(LlmResponse {
                text: next.to_string(),
                tool_calls: vec![],
                replay: None,
                usage: TokenUsage::default(),
            })
        }
    }

    struct TestProvider {
        client: Arc<dyn LlmClient>,
    }

    #[async_trait]
    impl ModelProvider for TestProvider {
        fn protocols(&self) -> Vec<&str> {
            vec!["test-mock"]
        }

        async fn client(
            &self,
            _profile: &ProviderProfile,
        ) -> anyhow::Result<Arc<dyn LlmClient>> {
            Ok(self.client.clone())
        }
    }

    async fn build_state(
        dir: &Path,
        client: Option<Arc<dyn LlmClient>>,
    ) -> (AppState, Arc<Store>) {
        let store = Arc::new(Store::open(dir.join("polaris.db")).await.unwrap());
        let providers: Vec<Arc<dyn ModelProvider>> = match client {
            Some(c) => {
                let profile = ProviderProfile {
                    id: "mock".into(),
                    name: "Mock".into(),
                    protocol: "test-mock".into(),
                    model_catalog_url: None,
                    endpoint: String::new(),
                    default_model: "mock-model".into(),
                };
                store.put_provider(&profile).await.unwrap();
                vec![Arc::new(TestProvider { client: c })]
            }
            None => Vec::new(),
        };
        let (global_tx, _) = broadcast::channel(32);
        let state = AppState {
            plugins: None,
            models: Arc::new(Models::new(store.clone(), providers)),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), dir.to_path_buf()),
            tools: polaris_runtime::ToolRegistry::new(),
            store: store.clone(),
            login: Default::default(),
            pool: Default::default(),
            git_commits: Default::default(),
            global_tx,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };
        (state, store)
    }

    async fn run_task_into_main_dirty_conflict(
        store: &Arc<Store>,
        repo: &Path,
        new_content: &str,
        subject: &str,
    ) -> (TaskId, polaris_runtime::worktree::TaskWorktree) {
        // Seed a peer so the dirty repo allocates an isolated worktree for this task.
        let peer_goal = Goal {
            id: GoalId::new(),
            text: "Peer occupying dirty main".into(),
        };
        store.put_goal(&peer_goal).await.unwrap();
        store
            .put_task(
                &TaskState {
                    id: TaskId::new(),
                    goal_id: peer_goal.id,
                    status: TaskStatus::Running,
                },
                repo.to_str().unwrap(),
            )
            .await
            .unwrap();

        let script: Arc<dyn LlmClient> = Arc::new(ScriptModel {
            repo: repo.to_path_buf(),
            turns: Mutex::new(VecDeque::from([
                json!({
                    "step": "edit",
                    "file": "shared.txt",
                    "contents": new_content,
                    "intent": "修改 shared.txt",
                    "task_title": subject
                }),
                json!({
                    "step": "done",
                    "summary": format!("已完成：{subject}"),
                    "commit_message": subject
                }),
            ])),
            saw_conflict_notice: Mutex::new(false),
        });
        let rc = |c: Arc<dyn LlmClient>| RoleClient {
            client: c,
            model: "mock-model".into(),
        };
        let runner = Orchestrator::new(
            store.clone(),
            OrchestratorConfig {
                workspace: repo.to_path_buf(),
                budget: Budget {
                    max_steps: Some(30),
                    max_tokens: Some(20_000),
                    max_wall_clock_secs: Some(30),
                },
                context: ContextSettings::default(),
                files: FileSettings::default(),
                preview_formats: Vec::new(),
                roles: RoleClients::static_roles(
                    rc(script.clone()),
                    rc(script.clone()),
                    rc(script),
                ),
            },
        );
        let report = runner.run(subject.to_owned()).await.unwrap();
        assert_eq!(report.status, TaskStatus::Halted);
        assert!(store
            .has_pending_worktree_integration(report.task_id)
            .await
            .unwrap());
        let wt = store
            .active_task_worktree(report.task_id)
            .await
            .unwrap()
            .expect("worktree should stay active while awaiting event wakeup");
        (report.task_id, wt)
    }

    #[tokio::test]
    async fn event_driven_wakeup_lands_pending_worktree_headlessly_when_peer_completes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (state, store) = build_state(dir.path(), None).await;

        // Dirty main blocks integration initially.
        std::fs::write(repo.join("shared.txt"), "peer uncommitted edit\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store,
            &repo,
            "fast task landed\n",
            "feat: fast landing",
        )
        .await;

        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state.clone())
            .with_watch_interval(Duration::from_secs(60))
            .start_until(stop_rx);

        // Give coordinator a moment to enter wait state while still blocked.
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Halted);

        // Peer finishes and cleans main, publishing ONLY its own terminal status event
        // (zero conversation_send, zero user action!).
        git(&repo, &["checkout", "--", "shared.txt"]);
        store.publish_status(TaskId::new(), TaskStatus::Succeeded);

        timeout(Duration::from_secs(5), async {
            loop {
                if store.get_task(task_id).await.unwrap().0.status == TaskStatus::Succeeded {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("event-driven wakeup should land pending worktree when peer completes");

        stop_tx.send_replace(true);
        let _ = handle.await;

        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "fast task landed\n"
        );
        assert!(!wt.worktree_root.exists());
        assert!(!store.has_pending_worktree_integration(task_id).await.unwrap());
        assert!(git(&repo, &["rev-list", "--merges", "HEAD"]).is_empty());
    }

    #[tokio::test]
    async fn external_cleanup_wakes_pending_worktree_during_continuous_updates() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (state, store) = build_state(dir.path(), None).await;

        std::fs::write(repo.join("shared.txt"), "external dirty edit\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store,
            &repo,
            "external wakeup landed\n",
            "feat: external watcher landing",
        )
        .await;

        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state.clone())
            .with_watch_interval(Duration::from_millis(40))
            .start_until(stop_rx);

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Halted);

        // Other conversations keep streaming. None of these updates can
        // release a checkout or postpone its next observation.
        let peer = TaskId::new();
        let updates = store.clone();
        let stream = tokio::spawn(async move {
            loop {
                updates.publish_status(peer, TaskStatus::Running);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        git(&repo, &["checkout", "--", "shared.txt"]);

        timeout(Duration::from_secs(5), async {
            loop {
                if store.get_task(task_id).await.unwrap().0.status == TaskStatus::Succeeded {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the watcher must not wait for other conversations to go quiet");
        stream.abort();

        stop_tx.send_replace(true);
        let _ = handle.await;

        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "external wakeup landed\n"
        );
        assert!(!wt.worktree_root.exists());
    }

    fn reject_fixture_signature(repo: &Path) {
        git(repo, &["config", "gpg.format", "openpgp"]);
        git(repo, &["config", "gpg.openpgp.program", "polaris-missing-gpg-for-test"]);
        git(repo, &["config", "user.signingkey", "fixture@example.invalid"]);
        git(repo, &["config", "commit.gpgsign", "true"]);
    }

    #[tokio::test]
    async fn rejected_signature_waits_for_explicit_resume_then_delivers_without_a_model() {
        use polaris_protocol::{ClientKind, Command, PROTOCOL_VERSION};
        use crate::ws::{handle_text_connection, roundtrip};

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (state, store) = build_state(dir.path(), None).await;
        reject_fixture_signature(&repo);
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store, &repo, "approved\n", "feat: signed integration",
        ).await;
        let (_, pending) = store.pending_worktree_integration(task_id).await.unwrap().unwrap();
        assert!(pending.requires_user);
        assert!(!store.awaiting_automatic_integration(task_id).await.unwrap());
        assert!(store.agent(task_id, pending.role_id).await.unwrap().result.contains("继续"));
        assert_eq!(git(&wt.worktree_root, &["rev-parse", "HEAD"]), wt.base_commit);
        let initial = store.last_event_seq(task_id).await.unwrap();

        // Restoring the fixture's Git policy alone cannot trigger a second signature attempt.
        git(&repo, &["config", "commit.gpgsign", "false"]);
        assert_eq!(process_pending_integrations(&state, None).await, 0);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), wt.base_commit);
        let mut worktrees = store.subscribe_worktree_events();
        store.notify_worktree_pending_if_present(task_id).await;
        assert!(matches!(worktrees.try_recv(), Err(broadcast::error::TryRecvError::Empty)));

        let (tx, receiver) = tokio::sync::mpsc::channel(1);
        let (out, mut rx) = tokio::sync::mpsc::channel(8);
        let connection = tokio::spawn(handle_text_connection(receiver, out, state.clone(), "git-retry-test"));
        assert!(matches!(roundtrip(&tx, &mut rx, 1, Command::Hello {
            token: state.token.clone(),
            client_id: Uuid::new_v4(),
            client_kind: ClientKind::Web,
            protocol_version: PROTOCOL_VERSION.into(),
        }).await, ServerEvent::HelloAccepted { .. }));
        let command = Command::ResumeTask { request_id: Uuid::new_v4(), task_id };
        for seq in [2, 3] {
            assert!(matches!(roundtrip(&tx, &mut rx, seq, command.clone()).await,
                ServerEvent::TaskStarted { task_id: id } if id == task_id));
        }
        assert!(matches!(worktrees.try_recv(), Ok(WorktreeEvent::IntegrationPending { .. })));
        assert!(matches!(worktrees.try_recv(), Err(broadcast::error::TryRecvError::Empty)));
        assert_eq!(process_pending_integrations(&state, None).await, 1);
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Succeeded);
        assert_eq!(std::fs::read_to_string(repo.join("shared.txt")).unwrap(), "approved\n");
        assert_eq!(store.agent(task_id, pending.role_id).await.unwrap().result, pending.summary);
        assert!(!wt.worktree_root.exists());
        let events = store.events_after(task_id, initial).await.unwrap();
        assert!(matches!(events.as_slice(), [polaris_core::Event {
            kind: polaris_core::EventKind::AgentChanged { node }, ..
        }] if node.status == polaris_core::AgentStatus::Succeeded));
        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn signing_failure_after_waiting_does_not_spawn_conflict_resolution_or_retry() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (state, store) = build_state(dir.path(), None).await;
        std::fs::write(repo.join("shared.txt"), "peer dirty\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store, &repo, "approved\n", "feat: preserve approved work",
        ).await;
        git(&repo, &["checkout", "--", "shared.txt"]);
        std::fs::write(repo.join("other.txt"), "other\n").unwrap();
        git(&repo, &["add", "other.txt"]);
        git(&repo, &["commit", "-m", "unrelated"]);
        reject_fixture_signature(&repo);
        let report = process_pending_integrations_detailed(&state, None).await;
        assert_eq!(report.handled, 0);
        assert!(report.blocked.is_empty() && report.busy.is_empty() && !report.retry);
        let (_, pending) = store.pending_worktree_integration(task_id).await.unwrap().unwrap();
        assert!(pending.requires_user);
        assert!(store.agent(task_id, pending.role_id).await.unwrap().result.contains("签名"));
        assert!(store.list_pending_worktree_integrations().await.unwrap().is_empty());
        assert!(wt.worktree_root.is_dir());
        git(&repo, &["config", "commit.gpgsign", "false"]);
        assert_eq!(process_pending_integrations(&state, None).await, 0);
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Halted);
    }

    #[tokio::test]
    async fn clearing_only_the_index_lock_wakes_integration_in_either_checkout() {
        for linked in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("repo");
            init_repo(&repo);
            let (state, store) = build_state(dir.path(), None).await;
            std::fs::write(repo.join("shared.txt"), "peer dirty\n").unwrap();
            let (task_id, wt) = run_task_into_main_dirty_conflict(
                &store, &repo, "approved\n", "feat: resume after lock",
            ).await;
            git(&repo, &["checkout", "--", "shared.txt"]);
            let root = if linked { &wt.worktree_root } else { &repo };
            let lock = PathBuf::from(git(root, &["rev-parse", "--absolute-git-dir"])).join("index.lock");
            std::fs::write(&lock, "peer lock").unwrap();
            let mut report = process_pending_integrations_detailed(&state, None).await;
            let blocked = &report.blocked[&wt.repo_root];
            assert!(!blocked.changed(&wt.repo_root).await);
            assert_eq!(std::fs::read_to_string(&lock).unwrap(), "peer lock");
            std::fs::remove_file(lock).unwrap();
            assert!(blocked.changed(&wt.repo_root).await);
            report.refresh_repo(&state, &wt.repo_root).await;
            assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Succeeded);
            assert_eq!(std::fs::read_to_string(repo.join("shared.txt")).unwrap(), "approved\n");
        }
    }

    #[tokio::test]
    async fn restored_worktree_is_retried_without_a_main_checkout_change() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (state, store) = build_state(dir.path(), None).await;
        std::fs::write(repo.join("shared.txt"), "external dirty edit\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store, &repo, "restored work\n", "feat: recover work",
        ).await;

        let offline = dir.path().join("offline");
        std::fs::rename(&wt.worktree_root, &offline).unwrap();
        git(&repo, &["checkout", "--", "shared.txt"]);
        assert_eq!(process_pending_integrations(&state, None).await, 0);
        assert!(store.has_pending_worktree_integration(task_id).await.unwrap());
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Halted);
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state)
            .with_watch_interval(Duration::from_millis(40))
            .start_until(stop_rx);
        tokio::time::sleep(Duration::from_millis(250)).await;
        std::fs::rename(&offline, &wt.worktree_root).unwrap();
        timeout(Duration::from_secs(5), async {
            while store.get_task(task_id).await.unwrap().0.status != TaskStatus::Succeeded {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("restoring the worktree alone should wake the queue");
        stop_tx.send_replace(true);
        handle.await.unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("shared.txt")).unwrap(), "restored work\n");
        assert!(!wt.worktree_root.exists());
    }

    #[tokio::test]
    async fn returning_to_original_branch_at_same_commit_wakes_integration() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (state, store) = build_state(dir.path(), None).await;
        std::fs::write(repo.join("shared.txt"), "external dirty edit\n").unwrap();
        let (task_id, _) = run_task_into_main_dirty_conflict(
            &store, &repo, "main only\n", "feat: respect target",
        ).await;
        git(&repo, &["checkout", "--", "shared.txt"]);
        let base = git(&repo, &["rev-parse", "main"]);
        git(&repo, &["checkout", "-b", "topic"]);
        assert_eq!(process_pending_integrations(&state, None).await, 0);
        assert!(store.has_pending_worktree_integration(task_id).await.unwrap());

        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state)
            .with_watch_interval(Duration::from_millis(40))
            .start_until(stop_rx);
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(git(&repo, &["branch", "--show-current"]), "topic");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
        git(&repo, &["checkout", "main"]);
        timeout(Duration::from_secs(5), async {
            while store.get_task(task_id).await.unwrap().0.status != TaskStatus::Succeeded {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("switching back without changing HEAD should wake the queue");
        stop_tx.send_replace(true);
        handle.await.unwrap();
        assert_eq!(git(&repo, &["rev-parse", "topic"]), base);
        assert_eq!(std::fs::read_to_string(repo.join("shared.txt")).unwrap(), "main only\n");
    }

    #[tokio::test]
    async fn event_driven_wakeup_auto_resumes_task_on_rebase_conflict_without_user_or_peer() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);

        let model = Arc::new(ScriptModel {
            repo: repo.clone(),
            turns: Mutex::new(VecDeque::from([
                json!("__RESET_TO_MAIN__"),
                json!({
                    "step": "read",
                    "file": "shared.txt",
                    "intent": "重读同步后的 shared.txt"
                }),
                json!({
                    "step": "edit",
                    "file": "shared.txt",
                    "contents": "combined peer + auto-resumed task\n",
                    "intent": "合并冲突内容"
                }),
                json!({
                    "step": "done",
                    "summary": "已由事件唤醒自动解决冲突并完成合入",
                    "commit_message": "fix: resolve conflict change"
                }),
            ])),
            saw_conflict_notice: Mutex::new(false),
        });
        let (state, store) = build_state(dir.path(), Some(model.clone())).await;

        std::fs::write(repo.join("shared.txt"), "peer conflicting edit\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store,
            &repo,
            "task B conflicting edit\n",
            "feat: auto-resolved conflict",
        )
        .await;

        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state.clone())
            .with_watch_interval(Duration::from_millis(40))
            .start_until(stop_rx);

        // Peer commits its conflicting edit on main (clears dirty state, introduces real rebase conflict!).
        git(&repo, &["add", "shared.txt"]);
        git(&repo, &["commit", "-m", "feat: peer committed first"]);

        timeout(Duration::from_secs(10), async {
            loop {
                let status = store.get_task(task_id).await.unwrap().0.status;
                if status == TaskStatus::Succeeded {
                    break;
                }
                assert_ne!(
                    status,
                    TaskStatus::Failed,
                    "auto-resumed task failed unexpectedly; events={:?}",
                    store.events_after(task_id, polaris_core::EventSeq(0)).await
                );
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("coordinator should auto-resume task to resolve rebase conflict and finish");

        timeout(Duration::from_secs(5), state.pool.maintenance.idle())
            .await
            .expect("background auto-resume round should finish worktree cleanup");

        stop_tx.send_replace(true);
        let _ = handle.await;

        assert!(
            *model.saw_conflict_notice.lock().unwrap(),
            "auto-resumed task should receive the event-driven rebase conflict notice"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "combined peer + auto-resumed task\n"
        );
        assert!(!wt.worktree_root.exists());
        assert!(git(&repo, &["rev-list", "--merges", "HEAD"]).is_empty());
    }

    #[tokio::test]
    async fn chat_lock_release_window_never_loses_wakeup_when_main_cleans_before_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (state, store) = build_state(dir.path(), None).await;

        std::fs::write(repo.join("shared.txt"), "peer uncommitted edit\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store,
            &repo,
            "landed after lock release\n",
            "feat: lock window wakeup",
        )
        .await;

        // Hold chat_lock BEFORE coordinator starts (simulating run_task_round still
        // unwinding while IntegrationPending / Halted status events fire).
        let lock = state.pool.chat_lock(task_id).await;
        let held_guard = lock.clone().lock_owned().await;

        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state.clone())
            .with_watch_interval(Duration::from_secs(60))
            .start_until(stop_rx);

        // Trigger both events while chat_lock is still held so coordinator sees try_lock_owned() busy.
        store.notify_worktree_pending_if_present(task_id).await;
        store.publish_status(task_id, TaskStatus::Halted);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Halted);

        // Main dirty file is cleaned BEFORE chat_lock is released (the exact race window!).
        git(&repo, &["checkout", "--", "shared.txt"]);

        // Release chat_lock WITHOUT sending any extra external event; coordinator's
        // busy_repos handling must NOT have prematurely cached the clean fingerprint
        // and must automatically wake and land the worktree!
        drop(held_guard);
        drop(lock);

        timeout(Duration::from_secs(5), async {
            loop {
                if store.get_task(task_id).await.unwrap().0.status == TaskStatus::Succeeded {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("coordinator must not lose wakeup when main cleans before chat_lock release");

        stop_tx.send_replace(true);
        let _ = handle.await;

        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "landed after lock release\n"
        );
        assert!(!wt.worktree_root.exists());
    }

    #[tokio::test]
    async fn failed_auto_resume_requeues_quietly_without_busy_loop_and_clears_conflict_notice() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        // No provider configured -> spawn_auto_resume_worktree_task will deterministically return Err.
        let (state, store) = build_state(dir.path(), None).await;

        std::fs::write(repo.join("shared.txt"), "peer conflicting edit\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store,
            &repo,
            "task B conflicting edit\n",
            "feat: quiet requeue on resume error",
        )
        .await;

        // Peer commits conflicting edit on main -> next integration hits RebaseConflict.
        git(&repo, &["add", "shared.txt"]);
        git(&repo, &["commit", "-m", "feat: peer committed conflicting line"]);

        let mut worktree_rx = store.subscribe_worktree_events();
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state.clone())
            .with_watch_interval(Duration::from_secs(60))
            .start_until(stop_rx);

        // Give the coordinator time to run its initial scan and hit the Err branch.
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Drain any WorktreeEvent emitted during the window — MUST be zero!
        let mut emitted = 0usize;
        while worktree_rx.try_recv().is_ok() {
            emitted += 1;
        }
        assert_eq!(
            emitted, 0,
            "failed auto-resume must requeue quietly without re-broadcasting IntegrationPending"
        );
        // Pending integration stays persisted for later recovery, and residual conflict notice is cleared.
        assert!(store.has_pending_worktree_integration(task_id).await.unwrap());
        assert!(
            store
                .take_worktree_conflict_notice(task_id)
                .await
                .unwrap()
                .is_none(),
            "residual pending_conflict_notice must be cleared when auto-resume fails"
        );
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Halted);

        stop_tx.send_replace(true);
        let _ = handle.await;
        let _ = std::fs::remove_dir_all(&wt.worktree_root);
    }

    #[tokio::test]
    async fn unavailable_provider_keeps_followup_queued_until_provider_change() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (offline, store) = build_state(dir.path(), None).await;
        std::fs::write(repo.join("shared.txt"), "peer edit\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store, &repo, "original work\n", "feat: original work",
        ).await;
        store.send_user_message(
            task_id, Uuid::new_v4(), "请核实合入结果".into(), vec![], false, None,
        ).await.unwrap();
        git(&repo, &["checkout", "--", "shared.txt"]);
        // The original commit must be rebased while the follow-up is offline.
        let (_, before) = store.pending_worktree_integration(task_id).await.unwrap().unwrap();
        std::fs::write(repo.join("other.txt"), "peer commit\n").unwrap();
        git(&repo, &["add", "other.txt"]);
        git(&repo, &["commit", "-m", "unrelated"]);
        assert_eq!(process_pending_integrations(&offline, None).await, 0);
        let (_, after) = store.pending_worktree_integration(task_id).await.unwrap().unwrap();
        assert_ne!(after.approval, before.approval);
        assert_eq!(after.approval, polaris_runtime::worktree::WorktreeApproval::capture(&wt).await.unwrap());
        assert!(!after.requires_user);
        assert!(wt.worktree_root.is_dir());
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Halted);
        let landed = git(&repo, &["rev-parse", "main"]);

        // Keep the provider registered but its profile absent until after the
        // startup scan. Only the settings event can wake this unchanged repo.
        let model = Arc::new(ScriptModel {
            repo: repo.clone(),
            turns: Mutex::new(VecDeque::from([json!({
                "step":"done","summary":"已核实合入结果"
            })])),
            saw_conflict_notice: Mutex::new(false),
        });
        let (state, store) = build_state(dir.path(), Some(model)).await;
        let profile = store.list_providers().await.unwrap().remove(0);
        store.delete_provider(&profile.id).await.unwrap();
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state.clone())
            .with_watch_interval(Duration::from_secs(60))
            .start_until(stop_rx);
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(store.has_pending_worktree_integration(task_id).await.unwrap());
        store.put_provider(&profile).await.unwrap();
        state.broadcast_global(ServerEvent::ProvidersChanged);
        timeout(Duration::from_secs(10), async {
            while store.get_task(task_id).await.unwrap().0.status != TaskStatus::Succeeded {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("a provider change should recover the outstanding follow-up");
        stop_tx.send_replace(true);
        handle.await.unwrap();
        timeout(Duration::from_secs(5), state.pool.maintenance.idle()).await.unwrap();
        assert_eq!(git(&repo, &["rev-parse", "main"]), landed);
        assert!(!store.has_pending_worktree_integration(task_id).await.unwrap());
        assert!(!wt.worktree_root.exists());
    }

    #[tokio::test]
    async fn new_message_during_pending_integration_auto_resumes_task_after_landing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);

        let model = Arc::new(ScriptModel {
            repo: repo.clone(),
            turns: Mutex::new(VecDeque::from([json!({
                "step": "done",
                "summary": "已消化合入期间收到的新消息并完成收尾"
            })])),
            saw_conflict_notice: Mutex::new(false),
        });
        let (state, store) = build_state(dir.path(), Some(model)).await;

        std::fs::write(repo.join("shared.txt"), "peer dirty edit\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store,
            &repo,
            "worktree change before new message\n",
            "feat: land then handle new msg",
        )
        .await;

        // A new message arrives while the task is Halted awaiting integration
        // (causing complete_pending_worktree_integration to return Ok(false)).
        store
            .send_user_message(
                task_id,
                Uuid::new_v4(),
                "顺便确认一下主线已合入".into(),
                vec![],
                false,
                None,
            )
            .await
            .unwrap();

        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state.clone())
            .with_watch_interval(Duration::from_millis(40))
            .start_until(stop_rx);

        // Clean dirty main so headless worktree integration succeeds, then coordinator
        // sees Ok(false) + Halted and auto-resumes the task to digest the new message.
        git(&repo, &["checkout", "--", "shared.txt"]);

        timeout(Duration::from_secs(10), async {
            loop {
                let status = store.get_task(task_id).await.unwrap().0.status;
                if status == TaskStatus::Succeeded {
                    break;
                }
                assert_ne!(
                    status,
                    TaskStatus::Failed,
                    "auto-resumed task for new message failed unexpectedly"
                );
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("task must auto-resume to digest new message instead of stalling Halted");

        timeout(Duration::from_secs(5), state.pool.maintenance.idle())
            .await
            .expect("background auto-resume round should finish cleanly");

        stop_tx.send_replace(true);
        let _ = handle.await;

        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "worktree change before new message\n"
        );
        assert!(!wt.worktree_root.exists());
        assert!(!store.has_pending_worktree_integration(task_id).await.unwrap());
    }

    async fn run_file_task_to_pending(
        store: &Arc<Store>,
        repo: &Path,
        filename: &str,
        content: &str,
        subject: &str,
    ) -> (TaskId, polaris_runtime::worktree::TaskWorktree) {
        let script: Arc<dyn LlmClient> = Arc::new(ScriptModel {
            repo: repo.to_path_buf(),
            turns: Mutex::new(VecDeque::from([
                json!({
                    "step": "edit",
                    "file": filename,
                    "contents": content,
                    "intent": "更新测试文件",
                    "task_title": subject
                }),
                json!({
                    "step": "done",
                    "summary": format!("已完成：{subject}"),
                    "commit_message": subject
                }),
            ])),
            saw_conflict_notice: Mutex::new(false),
        });
        let rc = |c: Arc<dyn LlmClient>| RoleClient {
            client: c,
            model: "mock-model".into(),
        };
        let runner = Orchestrator::new(
            store.clone(),
            OrchestratorConfig {
                workspace: repo.to_path_buf(),
                budget: Budget {
                    max_steps: Some(30),
                    max_tokens: Some(20_000),
                    max_wall_clock_secs: Some(30),
                },
                context: ContextSettings::default(),
                files: FileSettings::default(),
                preview_formats: Vec::new(),
                roles: RoleClients::static_roles(
                    rc(script.clone()),
                    rc(script.clone()),
                    rc(script),
                ),
            },
        );
        let report = runner.run(subject.to_owned()).await.unwrap();
        assert_eq!(report.status, TaskStatus::Halted);
        let wt = store.active_task_worktree(report.task_id).await.unwrap().unwrap();
        (report.task_id, wt)
    }

    #[tokio::test]
    async fn batch_signing_retry_lands_multiple_parked_worktrees_linearly_via_ws() {
        use polaris_protocol::{ClientKind, Command, PROTOCOL_VERSION};
        use crate::ws::{handle_text_connection, roundtrip};

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (state, store) = build_state(dir.path(), None).await;
        reject_fixture_signature(&repo);

        let (task_a, wt_a) = run_file_task_to_pending(
            &store, &repo, "alpha.txt", "alpha\n", "feat: alpha",
        ).await;
        let (task_b, wt_b) = run_file_task_to_pending(
            &store, &repo, "beta.txt", "beta\n", "feat: beta",
        ).await;
        assert_ne!(wt_a.worktree_root, wt_b.worktree_root);

        let (tx, receiver) = tokio::sync::mpsc::channel(4);
        let (out, mut rx) = tokio::sync::mpsc::channel(16);
        let connection = tokio::spawn(handle_text_connection(receiver, out, state.clone(), "batch-sign-test"));
        assert!(matches!(roundtrip(&tx, &mut rx, 1, Command::Hello {
            token: state.token.clone(),
            client_id: Uuid::new_v4(),
            client_kind: ClientKind::Web,
            protocol_version: PROTOCOL_VERSION.into(),
        }).await, ServerEvent::HelloAccepted { .. }));

        let ServerEvent::AutonomousSnapshot { snapshot } =
            roundtrip(&tx, &mut rx, 2, Command::GetAutonomousSnapshot).await
        else {
            panic!("expected AutonomousSnapshot");
        };
        assert_eq!(snapshot.pending_signing.len(), 2);
        assert_eq!(snapshot.pending_signing[0].task_id, task_a);
        assert_eq!(snapshot.pending_signing[1].task_id, task_b);

        // Unlock signing in the fixture and trigger one-click batch sign & land.
        git(&repo, &["config", "commit.gpgsign", "false"]);
        let ServerEvent::PendingIntegrationsQueued { task_ids } =
            roundtrip(&tx, &mut rx, 3, Command::RetryPendingIntegrations { task_ids: Vec::new() }).await
        else {
            panic!("expected PendingIntegrationsQueued");
        };
        assert_eq!(task_ids, vec![task_a, task_b]);

        assert_eq!(process_pending_integrations(&state, None).await, 2);
        assert_eq!(store.get_task(task_a).await.unwrap().0.status, TaskStatus::Succeeded);
        assert_eq!(store.get_task(task_b).await.unwrap().0.status, TaskStatus::Succeeded);
        assert_eq!(std::fs::read_to_string(repo.join("alpha.txt")).unwrap(), "alpha\n");
        assert_eq!(std::fs::read_to_string(repo.join("beta.txt")).unwrap(), "beta\n");
        assert!(git(&repo, &["rev-list", "--merges", "HEAD"]).is_empty());
        assert!(!wt_a.worktree_root.exists());
        assert!(!wt_b.worktree_root.exists());
        assert!(store.list_pending_signing_integrations().await.unwrap().is_empty());

        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn batch_signing_retry_short_circuits_remaining_worktrees_when_signer_still_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let (state, store) = build_state(dir.path(), None).await;
        reject_fixture_signature(&repo);

        let (task_a, wt_a) = run_file_task_to_pending(
            &store, &repo, "alpha.txt", "alpha\n", "feat: alpha",
        ).await;
        let (task_b, wt_b) = run_file_task_to_pending(
            &store, &repo, "beta.txt", "beta\n", "feat: beta",
        ).await;

        let queued = store.queue_pending_signing_retries(&[]).await.unwrap();
        assert_eq!(queued.len(), 2);

        // Signer is still unavailable; first failure must short-circuit and re-park both.
        let report = process_pending_integrations_detailed(&state, None).await;
        assert_eq!(report.handled, 0);
        assert!(store.list_pending_worktree_integrations().await.unwrap().is_empty());

        let (_, pending_a) = store.pending_worktree_integration(task_a).await.unwrap().unwrap();
        let (_, pending_b) = store.pending_worktree_integration(task_b).await.unwrap().unwrap();
        assert!(pending_a.requires_user && pending_a.signing_required);
        assert!(pending_b.requires_user && pending_b.signing_required);
        assert_eq!(pending_a.detail, pending_b.detail);
        assert!(wt_a.worktree_root.is_dir());
        assert!(wt_b.worktree_root.is_dir());
    }

    #[test]
    fn resume_backoff_delay_grows_exponentially_and_caps() {
        let base = Duration::from_secs(2);
        assert_eq!(resume_backoff_delay(base, 1), Duration::from_secs(2));
        assert_eq!(resume_backoff_delay(base, 2), Duration::from_secs(4));
        assert_eq!(resume_backoff_delay(base, 3), Duration::from_secs(8));
        assert_eq!(resume_backoff_delay(base, 4), Duration::from_secs(16));
        assert_eq!(resume_backoff_delay(base, 5), Duration::from_secs(32));
        assert_eq!(resume_backoff_delay(base, 6), RESUME_BACKOFF_MAX);
        assert_eq!(resume_backoff_delay(base, 20), RESUME_BACKOFF_MAX);
    }

    #[tokio::test]
    async fn failed_auto_resume_retries_via_exponential_backoff_without_git_or_provider_events() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let model = Arc::new(ScriptModel {
            repo: repo.clone(),
            turns: Mutex::new(VecDeque::from([json!({
                "step": "done",
                "summary": "指数退避重试自动恢复完成"
            })])),
            saw_conflict_notice: Mutex::new(false),
        });
        let (state, store) = build_state(dir.path(), Some(model)).await;

        // Remove provider so the initial auto-resume attempt fails deterministically.
        let profile = store.list_providers().await.unwrap().remove(0);
        store.delete_provider(&profile.id).await.unwrap();

        std::fs::write(repo.join("shared.txt"), "peer edit\n").unwrap();
        let (task_id, wt) = run_task_into_main_dirty_conflict(
            &store,
            &repo,
            "worktree edit\n",
            "feat: backoff retry test",
        )
        .await;
        // Send a follow-up message so landing requires auto-resume.
        store
            .send_user_message(
                task_id,
                Uuid::new_v4(),
                "请继续处理".into(),
                vec![],
                false,
                None,
            )
            .await
            .unwrap();
        // Clean dirty file so integration lands cleanly, then auto-resume fails due to missing provider.
        git(&repo, &["checkout", "--", "shared.txt"]);

        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = WorktreeIntegrationCoordinator::new(state.clone())
            .with_watch_interval(Duration::from_millis(40))
            .start_until(stop_rx);

        // Wait for the initial attempt to fail and enter exponential backoff.
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(store.has_pending_worktree_integration(task_id).await.unwrap());
        assert_eq!(
            store.get_task(task_id).await.unwrap().0.status,
            TaskStatus::Halted
        );

        // Restore provider WITHOUT broadcasting ProvidersChanged and WITHOUT touching Git.
        // Only the independent exponential backoff timer can wake and recover the task.
        store.put_provider(&profile).await.unwrap();

        timeout(Duration::from_secs(5), async {
            while store.get_task(task_id).await.unwrap().0.status != TaskStatus::Succeeded {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("task must recover via independent exponential backoff even with unchanged Git");

        timeout(Duration::from_secs(5), state.pool.maintenance.idle())
            .await
            .expect("background auto-resume round should finish cleanly");

        stop_tx.send_replace(true);
        let _ = handle.await;
        assert!(!store.has_pending_worktree_integration(task_id).await.unwrap());
        assert!(!wt.worktree_root.exists());
    }

    #[tokio::test]
    async fn worktree_git_integration_does_not_block_handle_followup() {
        use polaris_core::{AgentId, AgentNode, AgentRole, AgentStatus};
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let model = Arc::new(ScriptModel {
            repo: repo.clone(),
            turns: Mutex::new(VecDeque::from([json!({
                "step": "reply",
                "summary": "在 git 集成期间依然即时响应了用户新消息"
            })])),
            saw_conflict_notice: Mutex::new(false),
        });
        let (state, store) = build_state(dir.path(), Some(model)).await;

        let goal = Goal {
            id: GoalId::new(),
            text: "初始任务".into(),
        };
        store.put_goal(&goal).await.unwrap();
        let task_id = TaskId::new();
        store
            .put_task(
                &TaskState {
                    id: task_id,
                    goal_id: goal.id,
                    status: TaskStatus::Succeeded,
                },
                repo.to_str().unwrap(),
            )
            .await
            .unwrap();
        let root_id = AgentId::new();
        store
            .put_agent(&AgentNode {
                id: root_id,
                task_id,
                parent_id: None,
                role: AgentRole::Assistant,
                model_binding: None,
                title: "Assistant".into(),
                instruction: "初始任务".into(),
                verification: None,
                status: AgentStatus::Succeeded,
                result: "已完成".into(),
            })
            .await
            .unwrap();

        // Hold the dedicated worktree git lock to simulate an in-flight slow git rebase/commit/checkout.
        let git_lock = state.pool.worktree_git_lock(task_id).await;
        let _git_guard = git_lock.lock().await;
        // Verify chat_lock is strictly independent of worktree_git_lock.
        assert!(
            state.pool.chat_lock(task_id).await.try_lock().is_ok(),
            "holding worktree_git_lock must not contend with chat_lock"
        );

        let user_msg = store
            .send_user_message(
                task_id,
                Uuid::new_v4(),
                "git 合入期间还能立刻回复我吗？".into(),
                vec![],
                false,
                None,
            )
            .await
            .unwrap();

        // handle_followup must complete promptly even while worktree_git_lock is held.
        timeout(
            Duration::from_secs(3),
            crate::ws::handle_followup(&state, task_id),
        )
        .await
        .expect("handle_followup must not block while worktree_git_lock is held");

        let messages = store.chat_messages(task_id).await.unwrap();
        assert!(
            messages.iter().any(|m| {
                m.reply_to == Some(user_msg.id)
                    && m.content.contains("在 git 集成期间依然即时响应了用户新消息")
            }),
            "followup reply should be persisted while worktree_git_lock is held: {messages:?}"
        );
    }
}
