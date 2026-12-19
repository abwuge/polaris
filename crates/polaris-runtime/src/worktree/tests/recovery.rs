use super::*;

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
        IntegrationOutcome::CheckoutBlocked { target_branch, files, detail }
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
    let moved = temp.path().join("moved");
    std::fs::rename(&wt.worktree_root, &moved).unwrap();
    assert!(matches!(
        integrate_task_worktree_deferred(&store, &wt, "feat: add feature")
            .await
            .unwrap(),
        IntegrationOutcome::CheckoutBlocked { .. }
    ));
    let error = integrate_pending_worktree(&store, &wt, "feat: add feature")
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
    let outcome = integrate_pending_worktree(&store, &wt, "feat: add feature")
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
    let outcome = integrate_pending_worktree(&store, &wt, "feat: add feature")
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
    std::fs::rename(&wt.worktree_root, temp.path().join("moved")).unwrap();
    init_repo(&wt.worktree_root);
    std::fs::write(wt.worktree_root.join("other.txt"), "unrelated\n").unwrap();
    assert!(prepare_task_workspace(&store, task, &repo).await.is_err());
    assert!(integrate_pending_worktree(&store, &wt, "feat: add feature")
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
