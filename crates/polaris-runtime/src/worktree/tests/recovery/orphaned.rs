use super::*;
use polaris_core::{AgentRole, AgentStatus, AgentWaitReason};

async fn before_halt(
    root: &Path,
    requires_user: bool,
) -> (Store, TaskWorktree, PendingWorktreeIntegration) {
    let repo = root.join("repo");
    init_repo(&repo);
    let store = Store::open(root.join("state.db")).await.unwrap();
    let task = store
        .queue_task("deliver".into(), repo.to_str().unwrap(), false)
        .await
        .unwrap();
    store.begin_task_round(task, None).await.unwrap();
    let mut assistant = store.agents(task).await.unwrap().remove(0);
    assistant.set_waiting(AgentWaitReason::Merge, Some("main".into()));
    store.put_agent(&assistant).await.unwrap();
    let request = store
        .send_user_message(
            task,
            Uuid::new_v4(),
            "current request".into(),
            vec![assistant.id],
            false,
            None,
        )
        .await
        .unwrap();
    let wt = prepare_task_workspace(&store, task, &repo)
        .await
        .unwrap()
        .unwrap();
    std::fs::write(wt.worktree_root.join("delivery"), "verified bytes").unwrap();
    let pending = PendingWorktreeIntegration {
        approval: WorktreeApproval::capture(&wt).await.unwrap(),
        role_id: assistant.id,
        user_seq: request.seq,
        requires_user,
        signing_required: false,
        subject: "approved".into(),
        summary: "verified".into(),
        files: vec![],
        detail: if requires_user {
            "signature declined"
        } else {
            "busy checkout"
        }
        .into(),
        artifacts: vec![],
        published_message: None,
        supersede_ids: vec![],
        queued_at: Utc::now(),
    };
    store
        .mark_worktree_pending_integration(task, &pending)
        .await
        .unwrap();
    (store, wt, pending)
}

#[tokio::test]
async fn a_retry_cannot_admit_incomplete_review_evidence() {
    let root = tempfile::tempdir().unwrap();
    let (store, wt, pending) = before_halt(root.path(), true).await;
    let task = wt.task_id;
    store.reconcile_orphaned_tasks().await.unwrap();
    sqlx::query(
        "UPDATE task_worktrees SET pending_integration_json =
         json_remove(pending_integration_json, '$.approval.head') WHERE task_id=?",
    ).bind(task.to_string()).execute(&store.pool).await.unwrap();
    let request = TaskId::new();
    let error = store.retry_submitted_integration(request, "continue", task).await.unwrap_err();
    assert!(error.to_string().contains("重新验收"));
    assert!(!store.awaiting_automatic_integration(task).await.unwrap());
    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Halted);
    assert_eq!(std::fs::read_to_string(wt.worktree_root.join("delivery")).unwrap(), "verified bytes");
    // The rejected request was not acknowledged or consumed.
    store.mark_worktree_pending_integration(task, &pending).await.unwrap();
    assert!(store.retry_submitted_integration(request, "continue", task).await.unwrap());
}

#[tokio::test]
async fn crash_before_halt_preserves_the_delivery_and_retry_permission() {
    for manual in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (store, wt, pending) = before_halt(root.path(), manual).await;
        let task = wt.task_id;
        store.pool.close().await;
        let store = Store::open(root.path().join("state.db")).await.unwrap();
        assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 1);
        assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 0);
        assert_eq!(
            store.get_task(task).await.unwrap().0.status,
            TaskStatus::Halted
        );
        let assistant = store.agent(task, pending.role_id).await.unwrap();
        assert_eq!(assistant.status, AgentStatus::Failed);
        assert_eq!(assistant.result, pending.wait_reason());
        assert!(assistant.wait_reason.is_none() && assistant.wait_target.is_none());
        assert_eq!(
            store.pending_worktree_integration(task).await.unwrap(),
            Some((wt.clone(), pending))
        );
        assert_eq!(
            store
                .list_pending_worktree_integrations()
                .await
                .unwrap()
                .len(),
            usize::from(!manual)
        );
        assert_eq!(
            git(&wt.worktree_root, &["rev-parse", "HEAD"]),
            wt.base_commit
        );
        if manual {
            let request = TaskId::new();
            assert!(store
                .retry_submitted_integration(request, "continue", task)
                .await
                .unwrap());
            assert!(!store
                .retry_submitted_integration(request, "continue", task)
                .await
                .unwrap());
            assert!(store.awaiting_automatic_integration(task).await.unwrap());
        }
        let (wt, queued) = store
            .list_pending_worktree_integrations()
            .await
            .unwrap()
            .remove(0);
        let mut approval = queued.approval.clone();
        let outcome =
            integrate_reviewed_worktree(&store, &wt, &queued.subject, &mut approval).await;
        assert!(
            matches!(outcome, IntegrationOutcome::Integrated { .. }),
            "{outcome:?}"
        );
        assert!(store
            .complete_pending_worktree_integration(task, &queued, &approval)
            .await
            .unwrap());
        finalize_integrated_worktree(&store, &wt, &outcome).await;
        assert_eq!(
            store.get_task(task).await.unwrap().0.status,
            TaskStatus::Succeeded
        );
        assert_eq!(
            store.agent(task, queued.role_id).await.unwrap().result,
            queued.summary
        );
        assert!(store
            .list_pending_worktree_integrations()
            .await
            .unwrap()
            .is_empty());
        assert_eq!(git(&wt.repo_root, &["rev-list", "--count", "HEAD"]), "2");
    }
}

#[tokio::test]
async fn delayed_commit_preserves_the_new_request_and_rejects_stale_completion() {
    let root = tempfile::tempdir().unwrap();
    let (store, wt, pending) = before_halt(root.path(), false).await;
    let task = wt.task_id;
    store.reconcile_orphaned_tasks().await.unwrap();
    let mut landed = pending.approval.clone();
    let outcome = integrate_reviewed_worktree(&store, &wt, &pending.subject, &mut landed).await;
    assert!(matches!(outcome, IntegrationOutcome::Integrated { .. }));
    assert_ne!(landed, pending.approval);
    let incoming = store
        .send_user_message(task, Uuid::new_v4(), "verify".into(), vec![], false, None)
        .await
        .unwrap();
    assert!(!store
        .complete_pending_worktree_integration(task, &pending, &landed)
        .await
        .unwrap());
    let mut expected = pending.clone();
    expected.approval = landed.clone();
    let (_, current) = store.pending_worktree_integration(task).await.unwrap().unwrap();
    assert_eq!(current, expected);
    assert_eq!(store.latest_root_request(task, pending.role_id).await.unwrap(), incoming.seq);
    assert!(store
        .complete_pending_worktree_integration(task, &pending, &landed)
        .await
        .is_err());
    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Halted);
    assert_eq!(store.pending_worktree_integration(task).await.unwrap().unwrap().1, expected);
}

#[tokio::test]
async fn completion_requires_current_authorization_and_a_durable_record() {
    let root = tempfile::tempdir().unwrap();
    let (store, wt, pending) = before_halt(root.path(), false).await;
    let task = wt.task_id;
    store.reconcile_orphaned_tasks().await.unwrap();
    let mut landed = pending.approval.clone();
    let outcome = integrate_reviewed_worktree(&store, &wt, &pending.subject, &mut landed).await;
    assert!(matches!(outcome, IntegrationOutcome::Integrated { .. }));
    let mut manual = pending.clone();
    manual.requires_user = true;
    store.mark_worktree_pending_integration(task, &manual).await.unwrap();
    for record in [&pending, &manual] {
        assert!(store.complete_pending_worktree_integration(task, record, &landed).await.is_err());
    }
    assert_eq!(store.pending_worktree_integration(task).await.unwrap().unwrap().1, manual);
    store.mark_worktree_pending_integration(task, &pending).await.unwrap();
    // Reject the second write of the completion transaction. The advance
    // of the reviewed revision and publication must roll back together.
    sqlx::query(
        "CREATE TRIGGER reject_completion BEFORE UPDATE OF status ON tasks
         WHEN NEW.status='succeeded' BEGIN SELECT RAISE(ABORT,'injected failure'); END",
    ).execute(&store.pool).await.unwrap();
    assert!(store.complete_pending_worktree_integration(task, &pending, &landed).await.is_err());
    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Halted);
    assert_eq!(store.pending_worktree_integration(task).await.unwrap().unwrap().1, pending);
}

#[tokio::test]
async fn crash_does_not_authorize_a_stale_or_conflicted_delivery() {
    for reason in ["new request", "other role", "earlier round", "conflict"] {
        let root = tempfile::tempdir().unwrap();
        let (store, wt, mut pending) = before_halt(root.path(), false).await;
        let task = wt.task_id;
        match reason {
            "new request" => {
                store
                    .send_user_message(task, Uuid::new_v4(), "revise".into(), vec![], false, None)
                    .await
                    .unwrap();
            }
            "other role" => {
                let mut child = store.agent(task, pending.role_id).await.unwrap();
                child.parent_id = Some(child.id);
                child.role = AgentRole::Executor;
                child.id = AgentId::new();
                store.put_agent(&child).await.unwrap();
                pending.role_id = child.id;
                store
                    .mark_worktree_pending_integration(task, &pending)
                    .await
                    .unwrap();
            }
            "earlier round" => {
                pending.queued_at = store
                    .task_round(task)
                    .await
                    .unwrap()
                    .unwrap()
                    .started_at
                    .unwrap()
                    - chrono::Duration::seconds(1);
                store
                    .mark_worktree_pending_integration(task, &pending)
                    .await
                    .unwrap();
            }
            "conflict" => store
                .set_worktree_conflict_notice(task, Some("resolve"))
                .await
                .unwrap(),
            _ => unreachable!(),
        }
        assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 1);
        assert_eq!(
            store.get_task(task).await.unwrap().0.status,
            TaskStatus::Aborted,
            "{reason}"
        );
        assert!(!store.has_pending_worktree_integration(task).await.unwrap());
        assert_eq!(
            store
                .take_worktree_conflict_notice(task)
                .await
                .unwrap()
                .as_deref(),
            (reason == "conflict").then_some("resolve")
        );
        assert_eq!(
            std::fs::read_to_string(wt.worktree_root.join("delivery")).unwrap(),
            "verified bytes"
        );
    }
}
