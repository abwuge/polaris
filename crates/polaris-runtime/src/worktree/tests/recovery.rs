use super::*;

mod orphaned;

#[test]
fn only_the_rebase_for_the_requested_tips_can_be_aborted() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(root.join("MERGE_HEAD"), "one").unwrap();
    assert!(!owns_rebase(root, "one", "two"));
    let state = root.join("rebase-merge");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("orig-head"), "one\n").unwrap();
    assert!(!owns_rebase(root, "one", "two"));
    std::fs::write(state.join("onto"), "two\n").unwrap();
    assert!(!owns_rebase(root, "three", "two"));
    assert!(!owns_rebase(root, "one", "four"));
    assert!(owns_rebase(root, "one", "two"));
}

fn require_unavailable_signer(repo: &Path) {
    git(repo, &["config", "gpg.format", "openpgp"]);
    git(repo, &["config", "gpg.openpgp.program", "polaris-missing-gpg-for-test"]);
    git(repo, &["config", "user.signingkey", "fixture@example.invalid"]);
    git(repo, &["config", "commit.gpgsign", "true"]);
}

#[tokio::test]
async fn declined_signing_keeps_approved_changes_and_never_writes_an_unsigned_commit() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Running, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &repo).await.unwrap().unwrap();
    std::fs::write(wt.worktree_root.join("feature.txt"), "feature\n").unwrap();
    require_unavailable_signer(&repo);

    let outcome = integrate_task_worktree_deferred(&store, &wt, "feat: add feature").await;
    assert!(matches!(
        outcome,
        IntegrationOutcome::CheckoutBlocked {
            retry: IntegrationRetry::SigningRequired, ref detail, ..
        } if detail.contains("签名") && detail.contains("继续")
    ), "{outcome:?}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), wt.base_commit);
    assert_eq!(git(&wt.worktree_root, &["rev-parse", "HEAD"]), wt.base_commit);
    assert_eq!(git(&wt.worktree_root, &["show", ":feature.txt"]), "feature");
    assert_eq!(git(&repo, &["config", "commit.gpgsign"]), "true");
}

#[tokio::test]
async fn failed_rebase_signature_is_not_a_content_conflict() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Running, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &repo).await.unwrap().unwrap();
    std::fs::write(wt.worktree_root.join("feature.txt"), "feature\n").unwrap();
    git(&wt.worktree_root, &["add", "feature.txt"]);
    git(&wt.worktree_root, &["commit", "-m", "feature"]);
    let task_head = git(&wt.worktree_root, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("base.txt"), "peer\n").unwrap();
    git(&repo, &["commit", "-am", "peer"]);
    let main_head = git(&repo, &["rev-parse", "HEAD"]);
    require_unavailable_signer(&repo);

    let result = integrate_task_worktree_deferred(&store, &wt, "feat: add feature").await;
    assert!(matches!(
        result,
        IntegrationOutcome::CheckoutBlocked { retry: IntegrationRetry::SigningRequired, .. }
    ), "{result:?}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), main_head);
    assert_eq!(git(&wt.worktree_root, &["rev-parse", "HEAD"]), task_head);
    assert!(!git_in_progress(&wt.worktree_root).await.unwrap());
}

#[tokio::test]
async fn multiple_worktrees_park_independently_for_signing_and_queue_fifo_on_retry() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    require_unavailable_signer(&repo);

    let task_a = create_task(&store, &repo, TaskStatus::Halted, "Feature A").await;
    let task_b = create_task(&store, &repo, TaskStatus::Halted, "Feature B").await;
    let wt_a = prepare_task_workspace(&store, task_a, &repo).await.unwrap().unwrap();
    let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap().unwrap();
    assert_ne!(wt_a.worktree_root, wt_b.worktree_root);

    std::fs::write(wt_a.worktree_root.join("a.txt"), "alpha\n").unwrap();
    std::fs::write(wt_b.worktree_root.join("b.txt"), "beta\n").unwrap();

    let mut approval_a = WorktreeApproval::capture(&wt_a).await.unwrap();
    let mut approval_b = WorktreeApproval::capture(&wt_b).await.unwrap();
    let out_a = integrate_reviewed_worktree(&store, &wt_a, "feat: alpha", &mut approval_a).await;
    let out_b = integrate_reviewed_worktree(&store, &wt_b, "feat: beta", &mut approval_b).await;
    assert!(matches!(
        out_a,
        IntegrationOutcome::CheckoutBlocked { retry: IntegrationRetry::SigningRequired, .. }
    ));
    assert!(matches!(
        out_b,
        IntegrationOutcome::CheckoutBlocked { retry: IntegrationRetry::SigningRequired, .. }
    ));

    let now = Utc::now();
    for (task, approval, subject, offset) in [
        (task_b, approval_b, "feat: beta", 10),
        (task_a, approval_a, "feat: alpha", 0),
    ] {
        let pending = PendingWorktreeIntegration {
            approval,
            subject: subject.into(),
            requires_user: true,
            signing_required: true,
            files: Vec::new(),
            detail: "waiting for commit signature".into(),
            user_seq: 1,
            role_id: AgentId::new(),
            summary: format!("verified {subject}"),
            artifacts: Vec::new(),
            published_message: None,
            supersede_ids: Vec::new(),
            queued_at: now + chrono::Duration::seconds(offset),
        };
        store.mark_worktree_pending_integration(task, &pending).await.unwrap();
    }

    let listed = store.list_pending_signing_integrations().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].task_id, task_a);
    assert_eq!(listed[1].task_id, task_b);
    assert!(store.has_pending_signing_integration(task_a).await.unwrap());
    // Neither task is eligible for automatic background retries before user triggers batch sign.
    assert!(store.list_pending_worktree_integrations().await.unwrap().is_empty());

    let queued = store.queue_pending_signing_retries(&[]).await.unwrap();
    assert_eq!(queued.len(), 2);
    assert_eq!(queued[0].0, task_a);
    assert_eq!(queued[1].0, task_b);

    let ready = store.list_pending_worktree_integrations().await.unwrap();
    assert_eq!(ready.len(), 2);
    assert_eq!(ready[0].0.task_id, task_a);
    assert_eq!(ready[1].0.task_id, task_b);
    assert!(ready[0].1.signing_required);
    assert!(!ready[0].1.requires_user);

    remove_worktree_best_effort(&wt_a).await;
    remove_worktree_best_effort(&wt_b).await;
}

#[tokio::test]
async fn fast_forward_keeps_ignored_files_and_waits_for_explicit_resume() {
    for (path, directory, expected) in [
        ("配置 local.env", false, IntegrationRetry::UserRequested),
        ("secrets", true, IntegrationRetry::UserRequested),
        ("notes.txt", false, IntegrationRetry::CheckoutChanged),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        std::fs::write(repo.join(".gitignore"), "*.env\nsecrets/\n").unwrap();
        git(&repo, &["add", ".gitignore"]);
        git(&repo, &["commit", "-m", "ignore local files"]);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
        let task = create_task(&store, &repo, TaskStatus::Running, "Feature").await;
        let wt = prepare_task_workspace(&store, task, &repo).await.unwrap().unwrap();
        std::fs::write(repo.join("unrelated.env"), "unrelated").unwrap();
        let local = if directory {
            std::fs::create_dir(repo.join(path)).unwrap();
            repo.join(path).join("local")
        } else {
            repo.join(path)
        };
        std::fs::write(&local, "original").unwrap();
        std::fs::write(wt.worktree_root.join(path), "delivery").unwrap();
        git(&wt.worktree_root, &["add", "-f", "--", path]);
        let mut approval = WorktreeApproval::capture(&wt).await.unwrap();
        let result = integrate_reviewed_worktree(&store, &wt, "deliver", &mut approval).await;
        assert_eq!(std::fs::read_to_string(&local).unwrap(), "original");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), wt.base_commit);
        let IntegrationOutcome::CheckoutBlocked { retry, files, detail, .. } = result else {
            panic!("expected a blocked checkout for {path}: {result:?}");
        };
        assert_eq!(retry, expected, "{detail}");
        assert!(files.iter().any(|file| file == path), "{files:?}");
        if expected == IntegrationRetry::UserRequested {
            assert!(detail.contains("移开") && detail.contains("继续"), "{detail}");
        }
        let committed = git(&wt.worktree_root, &["rev-parse", "HEAD"]);
        std::fs::rename(repo.join(path), temp.path().join("saved")).unwrap();
        let result = integrate_reviewed_worktree(&store, &wt, "resume", &mut approval).await;
        assert!(matches!(result, IntegrationOutcome::Integrated { .. }), "{result:?}");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), committed);
        assert_eq!(std::fs::read_to_string(repo.join(path)).unwrap(), "delivery");
        assert_eq!(std::fs::read_to_string(repo.join("unrelated.env")).unwrap(), "unrelated");
    }
}

#[tokio::test]
async fn fast_forward_never_auto_stashes_the_users_changes() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    git(&repo, &["config", "merge.autoStash", "true"]);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Running, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &repo).await.unwrap().unwrap();
    std::fs::write(repo.join("base.txt"), "user edit").unwrap();
    std::fs::write(wt.worktree_root.join("base.txt"), "task edit").unwrap();
    let result = integrate_task_worktree_deferred(&store, &wt, "deliver").await;
    assert!(matches!(result, IntegrationOutcome::CheckoutBlocked {
        retry: IntegrationRetry::CheckoutChanged, ..
    }), "{result:?}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), wt.base_commit);
    assert_eq!(std::fs::read_to_string(repo.join("base.txt")).unwrap(), "user edit");
    assert!(git(&repo, &["stash", "list"]).is_empty());
}

#[tokio::test]
async fn existing_git_operation_is_left_untouched_in_both_checkouts() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Running, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &repo).await.unwrap().unwrap();
    std::fs::write(wt.worktree_root.join("feature.txt"), "feature\n").unwrap();

    for (root, expected) in [
        (&repo, IntegrationRetry::CheckoutChanged),
        (&wt.worktree_root, IntegrationRetry::WorktreeAvailable),
    ] {
        let dir = PathBuf::from(git(root, &["rev-parse", "--absolute-git-dir"]));
        for name in ["index.lock", "CHERRY_PICK_HEAD", "MERGE_HEAD"] {
            let marker = dir.join(name);
            std::fs::write(&marker, &wt.base_commit).unwrap();
            assert!(matches!(
                integrate_task_worktree_deferred(&store, &wt, "feat: add feature").await,
                IntegrationOutcome::CheckoutBlocked { retry, .. } if retry == expected
            ));
            assert_eq!(std::fs::read_to_string(&marker).unwrap(), wt.base_commit);
            assert_eq!(git(&wt.worktree_root, &["rev-parse", "HEAD"]), wt.base_commit);
            std::fs::remove_file(marker).unwrap();
        }
    }
    assert!(matches!(integrate_task_worktree_deferred(&store, &wt, "feat: add feature").await,
        IntegrationOutcome::Integrated { .. }));
}

#[tokio::test]
async fn branch_switch_at_same_commit_waits_for_the_original_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Running, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &repo)
        .await
        .unwrap()
        .unwrap();
    std::fs::write(wt.worktree_root.join("feature.txt"), "feature\n").unwrap();
    let before = repo_conflict_fingerprint(&repo).await.unwrap();
    let reader = create_task(&store, &repo, TaskStatus::Running, "Read only").await;
    let readonly = prepare_task_workspace(&store, reader, &repo)
        .await
        .unwrap()
        .unwrap();
    git(&repo, &["checkout", "-b", "topic"]);
    assert_eq!(
        integrate_task_worktree(&store, &readonly, "read only")
            .await
            .unwrap(),
        IntegrationOutcome::NoChanges
    );

    let outcome = integrate_task_worktree(&store, &wt, "feat: add feature")
        .await
        .unwrap();
    assert_eq!(git(&repo, &["rev-parse", "topic"]), wt.base_commit);
    assert_eq!(git(&repo, &["rev-parse", "main"]), wt.base_commit);
    assert_eq!(git(&repo, &["symbolic-ref", "--short", "HEAD"]), "topic");
    assert_ne!(repo_conflict_fingerprint(&repo).await.unwrap(), before);
    assert!(matches!(
        outcome,
        IntegrationOutcome::CheckoutBlocked { target_branch, files, detail, .. }
            if target_branch.as_deref() == Some("main") && files.is_empty()
                && detail.contains("main") && detail.contains("topic")
    ));
    assert_eq!(
        store.active_task_worktree(task).await.unwrap(),
        Some(wt.clone())
    );
    assert!(!repo.join("feature.txt").exists());

    git(&repo, &["checkout", "main"]);
    assert_eq!(repo_conflict_fingerprint(&repo).await.unwrap(), before);
    let outcome = integrate_task_worktree(&store, &wt, "feat: add feature")
        .await
        .unwrap();
    assert!(matches!(outcome, IntegrationOutcome::Integrated { .. }));
    assert_eq!(git(&repo, &["rev-parse", "topic"]), wt.base_commit);
    assert_eq!(git(&repo, &["show", "main:feature.txt"]), "feature");
}

#[tokio::test]
async fn missing_worktree_does_not_report_delivery_or_discard_saved_state() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Halted, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &repo)
        .await
        .unwrap()
        .unwrap();
    std::fs::write(wt.worktree_root.join("feature.txt"), "feature\n").unwrap();
    let mut approval = WorktreeApproval::capture(&wt).await.unwrap();
    let moved = temp.path().join("moved");
    std::fs::rename(&wt.worktree_root, &moved).unwrap();
    assert!(matches!(
        integrate_task_worktree_deferred(&store, &wt, "feat: add feature").await,
        IntegrationOutcome::CheckoutBlocked { .. }
    ));
    let error = integrate_pending_worktree(&store, &wt, "feat: add feature", &mut approval)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        store.active_task_worktree(task).await.unwrap(),
        Some(wt.clone())
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), wt.base_commit);

    // Cleaning a different task must not prune the missing worktree's Git metadata.
    let peer = create_task(&store, &repo, TaskStatus::Running, "Peer").await;
    let other = prepare_task_workspace(&store, peer, &repo)
        .await
        .unwrap()
        .unwrap();
    cleanup_if_unchanged(&store, &other).await;
    assert!(!other.worktree_root.exists());
    std::fs::rename(&moved, &wt.worktree_root).unwrap();
    let outcome = integrate_pending_worktree(&store, &wt, "feat: add feature", &mut approval)
        .await
        .unwrap();
    assert!(matches!(outcome, IntegrationOutcome::Integrated { .. }));
    assert_eq!(git(&repo, &["show", "main:feature.txt"]), "feature");
    finalize_integrated_worktree(&store, &wt, &outcome).await;
}

#[tokio::test]
async fn recovering_a_renamed_subdirectory_preserves_uncommitted_work() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let subdir = repo.join("app");
    std::fs::create_dir(&subdir).unwrap();
    std::fs::write(subdir.join("file.txt"), "original\n").unwrap();
    git(&repo, &["add", "app"]);
    git(&repo, &["commit", "-m", "add app"]);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &subdir, TaskStatus::Running, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &subdir)
        .await
        .unwrap()
        .unwrap();
    let moved = wt.worktree_root.join("moved");
    std::fs::rename(&wt.execution_workspace, &moved).unwrap();
    std::fs::write(moved.join("file.txt"), "unfinished\n").unwrap();

    let error = prepare_task_workspace(&store, task, &subdir)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        std::fs::read_to_string(moved.join("file.txt")).unwrap(),
        "unfinished\n"
    );
    assert_eq!(
        store.active_task_worktree(task).await.unwrap(),
        Some(wt.clone())
    );
    std::fs::rename(&moved, &wt.execution_workspace).unwrap();
    assert_eq!(
        prepare_task_workspace(&store, task, &subdir)
            .await
            .unwrap()
            .unwrap(),
        wt
    );
    assert_eq!(
        std::fs::read_to_string(subdir.join("file.txt")).unwrap(),
        "original\n"
    );
    // Renaming the selected directory can itself be the approved change.
    std::fs::rename(&wt.execution_workspace, &moved).unwrap();
    let outcome = integrate_task_worktree(&store, &wt, "refactor: move app")
        .await
        .unwrap();
    assert!(matches!(outcome, IntegrationOutcome::Integrated { .. }));
    assert!(!subdir.exists());
    assert_eq!(git(&repo, &["show", "main:moved/file.txt"]), "unfinished");
}

#[tokio::test]
async fn checkout_rewind_does_not_restore_commits_the_user_removed() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let initial = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("prior.txt"), "removed by user\n").unwrap();
    git(&repo, &["add", "prior.txt"]);
    git(&repo, &["commit", "-m", "add prior"]);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Running, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &repo)
        .await
        .unwrap()
        .unwrap();
    std::fs::write(wt.worktree_root.join("feature.txt"), "feature\n").unwrap();
    git(&repo, &["reset", "--hard", &initial]);
    let outcome = integrate_task_worktree(&store, &wt, "feat: add feature")
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        IntegrationOutcome::CheckoutBlocked { .. }
    ));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), initial);
    assert!(!repo.join("prior.txt").exists());
    assert_eq!(
        git(&wt.worktree_root, &["show", "HEAD:feature.txt"]),
        "feature"
    );
}

#[tokio::test]
async fn automatic_cleanup_preserves_edits_made_after_the_commit_lands() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Running, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &repo)
        .await
        .unwrap()
        .unwrap();
    std::fs::write(wt.worktree_root.join("feature.txt"), "verified\n").unwrap();
    let mut approval = WorktreeApproval::capture(&wt).await.unwrap();
    let outcome = integrate_pending_worktree(&store, &wt, "feat: add feature", &mut approval)
        .await
        .unwrap();
    std::fs::write(wt.worktree_root.join("feature.txt"), "new edits\n").unwrap();
    finalize_integrated_worktree(&store, &wt, &outcome).await;
    let recovered = prepare_task_workspace(&store, task, &repo)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered.worktree_root, wt.worktree_root);
    assert_eq!(
        std::fs::read_to_string(wt.worktree_root.join("feature.txt")).unwrap(),
        "new edits\n"
    );
    assert_eq!(git(&repo, &["show", "main:feature.txt"]), "verified");

    git(&wt.worktree_root, &["add", "feature.txt"]);
    git(&wt.worktree_root, &["commit", "-m", "save late edits"]);
    cleanup_if_unchanged(&store, &recovered).await;
    assert_eq!(
        git(&wt.worktree_root, &["show", "HEAD:feature.txt"]),
        "new edits"
    );
    assert!(store.active_task_worktree(task).await.unwrap().is_some());
}

#[tokio::test]
async fn replacement_repository_is_never_used_as_the_task_worktree() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Running, "Feature").await;
    let wt = prepare_task_workspace(&store, task, &repo)
        .await
        .unwrap()
        .unwrap();
    let mut approval = WorktreeApproval::capture(&wt).await.unwrap();
    std::fs::rename(&wt.worktree_root, temp.path().join("moved")).unwrap();
    init_repo(&wt.worktree_root);
    std::fs::write(wt.worktree_root.join("other.txt"), "unrelated\n").unwrap();
    assert!(prepare_task_workspace(&store, task, &repo).await.is_err());
    assert!(integrate_pending_worktree(&store, &wt, "feat: add feature", &mut approval)
        .await
        .is_err());
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), wt.base_commit);
    assert_eq!(
        git(&wt.worktree_root, &["status", "--porcelain"]),
        "?? other.txt"
    );
}

#[tokio::test]
async fn polling_and_cleanliness_checks_do_not_refresh_the_users_index() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    init_repo(repo);
    let index = repo.join(".git/index");
    let before = std::fs::read(&index).unwrap();
    let file = std::fs::File::options()
        .write(true)
        .open(repo.join("base.txt"))
        .unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
        .unwrap();
    drop(file);
    assert!(repo_conflict_fingerprint(repo).await.is_some());
    assert!(is_repo_working_tree_clean(repo).await);
    assert_eq!(std::fs::read(index).unwrap(), before);
}
