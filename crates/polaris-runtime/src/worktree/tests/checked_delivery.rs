use super::*;

async fn setup() -> (tempfile::TempDir, Store, TaskWorktree) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let store = Store::open(temp.path().join("approvals.db")).await.unwrap();
    let task = create_task(&store, &repo, TaskStatus::Running, "Review").await;
    let wt = prepare_task_workspace(&store, task, &repo).await.unwrap().unwrap();
    std::fs::write(wt.worktree_root.join("new file.txt"), "accepted\n").unwrap();
    (temp, store, wt)
}

fn require_manual(outcome: IntegrationOutcome) -> String {
    let IntegrationOutcome::CheckoutBlocked {
        retry: IntegrationRetry::UserRequested, detail, ..
    } = outcome else {
        panic!("expected preserved work, got {outcome:?}");
    };
    detail
}

#[tokio::test]
async fn same_size_edit_after_approval_is_never_staged_and_restoring_it_allows_integration() {
    let (_dir, store, wt) = setup().await;
    let revision = WorktreeApproval::capture(&wt).await.unwrap();
    let mut approved = serde_json::from_value(serde_json::to_value(&revision).unwrap()).unwrap();
    let path = wt.worktree_root.join("new file.txt");
    let old_time = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, "rejected\n").unwrap();
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(old_time).unwrap();
    let detail = require_manual(integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await);
    assert!(detail.contains("重新验收"));
    assert_eq!(approved, revision);
    assert_eq!(git(&wt.worktree_root, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(git(&wt.repo_root, &["rev-parse", "HEAD"]), wt.base_commit);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "rejected\n");
    std::fs::write(&path, "accepted\n").unwrap();
    let outcome = integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await;
    assert!(matches!(outcome, IntegrationOutcome::Integrated { .. }), "{outcome:?}");
    assert_eq!(std::fs::read_to_string(wt.repo_root.join("new file.txt")).unwrap(), "accepted\n");
}

#[tokio::test]
async fn hidden_index_edits_new_commits_and_attached_branches_invalidate_approval() {
    let (_dir, store, wt) = setup().await;
    let mut approved = WorktreeApproval::capture(&wt).await.unwrap();
    let root = &wt.worktree_root;
    let path = root.join("new file.txt");
    std::fs::write(&path, "other\n").unwrap();
    git(root, &["add", "new file.txt"]);
    std::fs::write(&path, "accepted\n").unwrap();
    require_manual(integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await);
    assert_eq!(git(root, &["show", ":new file.txt"]), "other");
    git(root, &["restore", "--staged", "--", "new file.txt"]);
    git(root, &["checkout", "-b", "user-work"]);
    require_manual(integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await);
    assert_eq!(git(root, &["rev-parse", "user-work"]), wt.base_commit);
    git(root, &["checkout", "--detach"]);
    git(root, &["commit", "--allow-empty", "-m", "different head"]);
    require_manual(integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await);
    assert_eq!(git(&wt.repo_root, &["rev-parse", "HEAD"]), wt.base_commit);
    assert!(!wt.repo_root.join("new file.txt").exists());
}

#[tokio::test]
async fn partial_staging_before_review_preserves_both_versions_and_the_rest_of_the_index() {
    for (name, working) in [("new file.txt", "working\n"), ("base.txt", "line1\nline2\n")] {
        let (_dir, store, wt) = setup().await;
        let root = &wt.worktree_root;
        let path = root.join(name);
        std::fs::write(&path, "staged only\n").unwrap();
        git(root, &["add", "--", name]);
        let index = git(root, &["write-tree"]);
        std::fs::write(&path, working).unwrap();
        std::fs::write(root.join("also.txt"), "unstaged\n").unwrap();
        let mut approved = WorktreeApproval::capture(&wt).await.unwrap();
        let detail = require_manual(integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await);
        assert!(detail.contains("暂存"));
        assert_eq!(git(root, &["write-tree"]), index);
        assert_eq!(git(root, &["show", &format!(":{name}")]), "staged only");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), working);
        assert_eq!(git(root, &["rev-parse", "HEAD"]), wt.base_commit);
        assert_eq!(git(&wt.repo_root, &["rev-parse", "HEAD"]), wt.base_commit);
    }
}

#[tokio::test]
async fn staged_deletion_and_untracked_replacement_do_not_cancel_each_other() {
    let (_dir, store, wt) = setup().await;
    let root = &wt.worktree_root;
    git(root, &["rm", "--cached", "base.txt"]);
    std::fs::write(root.join("base.txt"), "replacement\n").unwrap();
    let index = git(root, &["write-tree"]);
    let mut approved = WorktreeApproval::capture(&wt).await.unwrap();
    let detail = require_manual(integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await);
    assert!(detail.contains("暂存"));
    assert_eq!(git(root, &["write-tree"]), index);
    assert_eq!(std::fs::read_to_string(root.join("base.txt")).unwrap(), "replacement\n");
    assert_eq!(git(&wt.repo_root, &["rev-parse", "HEAD"]), wt.base_commit);
}

#[tokio::test]
async fn a_matching_staged_file_can_land_with_other_approved_edits() {
    let (_dir, store, wt) = setup().await;
    git(&wt.worktree_root, &["add", "--", "new file.txt"]);
    std::fs::write(wt.worktree_root.join("base.txt"), "edited\n").unwrap();
    let mut approved = WorktreeApproval::capture(&wt).await.unwrap();
    let outcome = integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await;
    assert!(matches!(outcome, IntegrationOutcome::Integrated { .. }), "{outcome:?}");
    assert_eq!(std::fs::read_to_string(wt.repo_root.join("new file.txt")).unwrap(), "accepted\n");
    assert_eq!(std::fs::read_to_string(wt.repo_root.join("base.txt")).unwrap(), "edited\n");
}

fn install_hook(hooks: &Path, wt: &TaskWorktree, name: &str, body: &str) {
    git(&wt.repo_root, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let hooks = wt.worktree_root.join(hooks);
    std::fs::create_dir_all(&hooks).unwrap();
    let script = hooks.join(name);
    std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[tokio::test]
async fn hook_that_changes_staged_or_working_bytes_cannot_land_them_under_an_earlier_review() {
    for (name, body) in [
        ("pre-commit", "echo changed > hook.txt\ngit add hook.txt"),
        ("post-commit", "echo changed > hook.txt"),
    ] {
        let (dir, store, wt) = setup().await;
        install_hook(&dir.path().join("test hooks"), &wt, name, body);
        let mut approved = WorktreeApproval::capture(&wt).await.unwrap();
        let detail = require_manual(integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await);
        assert!(detail.contains("重新验收"));
        assert!(wt.worktree_root.join("hook.txt").is_file());
        assert_eq!(git(&wt.repo_root, &["rev-parse", "HEAD"]), wt.base_commit);
        assert!(!wt.repo_root.join("hook.txt").exists());
        assert!(!wt.repo_root.join("new file.txt").exists());
        // Retrying without a fresh review must not bless the hook's commit.
        require_manual(integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await);
    }
}

fn diverge_with_shared_change(wt: &TaskWorktree, extra: bool) {
    let root = &wt.worktree_root;
    git(root, &["add", "new file.txt"]);
    git(root, &["commit", "-m", "already upstream"]);
    if extra {
        std::fs::write(root.join("extra.txt"), "also approved\n").unwrap();
        git(root, &["add", "extra.txt"]);
        git(root, &["commit", "-m", "additional change"]);
    }
    std::fs::write(wt.repo_root.join("new file.txt"), "accepted\n").unwrap();
    git(&wt.repo_root, &["add", "new file.txt"]);
    git(&wt.repo_root, &["commit", "-m", "independent upstream commit"]);
}

#[tokio::test]
async fn post_rewrite_cannot_replace_a_skipped_commit_with_an_unreviewed_one() {
    let (_dir, store, wt) = setup().await;
    diverge_with_shared_change(&wt, true);
    install_hook(Path::new("../test hooks"), &wt, "post-rewrite", r#"
        cat >/dev/null
        test "$1" = rebase || exit 0
        echo changed > hook.txt
        git add hook.txt && git commit -m injected
    "#);
    let main = git(&wt.repo_root, &["rev-parse", "HEAD"]);
    let original = WorktreeApproval::capture(&wt).await.unwrap();
    let mut approved = original.clone();
    let outcome = integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await;
    assert_eq!(git(&wt.worktree_root, &["log", "-1", "--format=%s"]), "injected");
    require_manual(outcome);
    assert_eq!(approved, original);
    assert_eq!(git(&wt.repo_root, &["rev-parse", "HEAD"]), main);
    assert!(!wt.repo_root.join("hook.txt").exists());
    assert!(wt.worktree_root.join("hook.txt").is_file());
    require_manual(integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await);
}

#[tokio::test]
async fn post_rewrite_allows_all_or_some_reviewed_commits_already_upstream() {
    for extra in [false, true] {
        let (_dir, store, wt) = setup().await;
        diverge_with_shared_change(&wt, extra);
        install_hook(&wt.repo_root.join(".git/hooks"), &wt, "post-rewrite", "cat >/dev/null");
        let mut approved = WorktreeApproval::capture(&wt).await.unwrap();
        let outcome = integrate_reviewed_worktree(&store, &wt, "test", &mut approved).await;
        if extra {
            assert!(matches!(&outcome, IntegrationOutcome::Integrated { commits, .. }
                if commits.len() == 1), "{outcome:?}");
        } else {
            assert_eq!(outcome, IntegrationOutcome::AlreadyApplied);
        }
        assert_eq!(wt.repo_root.join("extra.txt").exists(), extra);
        assert_eq!(git(&wt.repo_root, &["rev-parse", "HEAD"]), approved.head);
    }
}
