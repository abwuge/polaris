use super::*;
use crate::store::{InitialImages, TaskSummary};
use polaris_core::{AgentStatus, TaskOwner, TaskStatus};
use tokio::time::timeout;
use uuid::Uuid;

async fn start(store: &Store, temporary: bool) -> TaskId {
    store
        .create_submitted_task_with_digest(
            TaskId::new(),
            "signature",
            "inspect workspace".into(),
            "/work",
            true,
            temporary,
            TaskStatus::Running,
            InitialImages::Pasted(&[]),
            None,
        )
        .await
        .unwrap()
}

async fn row(store: &Store, id: TaskId) -> TaskSummary {
    store
        .list_task_summaries()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.id == id)
        .unwrap()
}

async fn acknowledge(store: &Store, id: TaskId) -> Uuid {
    let outcome = row(store, id).await.unread.unwrap();
    store.mark_task_read(id, outcome.revision).await.unwrap();
    assert!(row(store, id).await.unread.is_none());
    outcome.revision
}

async fn age(store: &Store, id: TaskId) {
    sqlx::query("UPDATE task_outcomes SET read_at=? WHERE task_id=? AND read_at IS NOT NULL")
        .bind((Utc::now() - chrono::Duration::minutes(5)).to_rfc3339())
        .bind(id.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn archive_is_idempotent_metadata_and_a_replay_does_not_restore() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db")).await.unwrap();
    let id = start(&store, false).await;
    assert!(store.set_task_archived(id, true).await.is_err());
    let msg = Uuid::new_v4();
    store
        .send_user_message(id, msg, "keep me".into(), vec![], false, None)
        .await
        .unwrap();
    store
        .finish_task_and_pending_chat(id, TaskStatus::Halted)
        .await
        .unwrap();
    let before = row(&store, id).await;
    let chat = store.chat_messages(id).await.unwrap();
    let mut changes = store.subscribe_task_metadata();
    store.set_task_archived(id, true).await.unwrap();
    changes.try_recv().unwrap();
    let archived = row(&store, id).await;
    assert_eq!(archived.status, TaskStatus::Halted);
    assert_eq!(archived.updated_at, before.updated_at);
    assert!(archived.archived_at.is_some());
    store.set_task_archived(id, true).await.unwrap();
    store
        .send_user_message(id, msg, "keep me".into(), vec![], false, None)
        .await
        .unwrap();
    assert_eq!(row(&store, id).await.archived_at, archived.archived_at);
    assert_eq!(row(&store, id).await.unread, before.unread);
    assert!(changes.try_recv().is_err());
    assert_eq!(
        serde_json::to_value(store.chat_messages(id).await.unwrap()).unwrap(),
        serde_json::to_value(chat).unwrap()
    );
    store.set_task_archived(id, false).await.unwrap();
    changes.try_recv().unwrap();
    assert!(row(&store, id).await.archived_at.is_none());
    assert!(store.set_task_archived(TaskId::new(), true).await.is_err());
}

#[tokio::test]
async fn temporary_archive_observes_the_whole_tree_and_message_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db")).await.unwrap();
    let root = start(&store, true).await;
    let mut agent = store.agents(root).await.unwrap().remove(0);
    agent.status = AgentStatus::Running;
    store.put_agent(&agent).await.unwrap();
    let owner = TaskOwner {
        task_id: root,
        agent_id: agent.id,
    };
    let child = store
        .queue_owned_task(TaskId::new(), owner, "child".into(), "/tmp", false)
        .await
        .unwrap();
    store
        .set_task_status(root, TaskStatus::Succeeded)
        .await
        .unwrap();
    acknowledge(&store, root).await;
    assert!(store.set_task_archived(root, true).await.is_err());
    assert!(store.set_task_archived(child, true).await.is_err());
    assert!(store.archive_pass(1).await.unwrap().is_none());
    store
        .set_task_status(child, TaskStatus::Halted)
        .await
        .unwrap();
    assert!(store.archive_pass(1).await.unwrap().is_none());
    store
        .set_task_status(child, TaskStatus::Aborted)
        .await
        .unwrap();
    assert!(store.archive_pass(900).await.unwrap().unwrap() > Duration::from_secs(800));
    assert!(row(&store, child).await.unread.is_none());
    age(&store, root).await;
    assert_eq!(store.archive_pass(1).await.unwrap(), Some(Duration::ZERO));
    assert!(row(&store, root).await.archived_at.is_some());
    let msg = Uuid::new_v4();
    store
        .send_user_message(child, msg, "follow up".into(), vec![], false, None)
        .await
        .unwrap();
    let reopened = row(&store, root).await;
    assert!(reopened.temporary && reopened.archived_at.is_none());
    assert!(store.archive_pass(1).await.unwrap().is_none());
    let role = store.agents(child).await.unwrap()[0].id;
    store.finish_delivery(msg, role, None).await.unwrap();
    store
        .set_task_status(child, TaskStatus::Succeeded)
        .await
        .unwrap();
    assert!(store.archive_pass(1).await.unwrap().is_none());
    acknowledge(&store, child).await;
    age(&store, child).await;
    store.archive_pass(1).await.unwrap();
    assert!(row(&store, root).await.archived_at.is_some());
    store.set_task_archived(root, false).await.unwrap();
    assert!(!row(&store, root).await.temporary);
    assert!(store.archive_pass(1).await.unwrap().is_none());
}

#[tokio::test]
async fn only_the_first_read_of_the_latest_result_starts_the_clock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).await.unwrap();
    let id = start(&store, true).await;
    store
        .finish_task_and_pending_chat(id, TaskStatus::Failed)
        .await
        .unwrap();
    let first = row(&store, id).await.unread.unwrap();
    assert!(first.message_id.is_none());
    assert!(store.archive_pass(1).await.unwrap().is_none());
    drop(store);

    let store = Store::open(&path).await.unwrap();
    assert_eq!(row(&store, id).await.unread, Some(first));
    assert!(store
        .resume_submitted_task(TaskId::new(), "retry", id)
        .await
        .unwrap());
    assert!(row(&store, id).await.unread.is_none());
    let agent = store.agents(id).await.unwrap()[0].id;
    assert!(store
        .complete_task_after_chat(id, 0, agent, "reviewed result")
        .await
        .unwrap());
    let latest = row(&store, id).await.unread.unwrap();
    assert_ne!(first.revision, latest.revision);
    assert_eq!(
        latest.message_id.unwrap(),
        store.chat_messages(id).await.unwrap().last().unwrap().id
    );
    store.mark_task_read(id, first.revision).await.unwrap();
    assert_eq!(row(&store, id).await.unread, Some(latest));
    assert!(store.archive_pass(1).await.unwrap().is_none());

    acknowledge(&store, id).await;
    age(&store, id).await;
    store.mark_task_read(id, latest.revision).await.unwrap();
    assert_eq!(store.archive_pass(1).await.unwrap(), Some(Duration::ZERO));
    assert!(row(&store, id).await.archived_at.is_some());
}

#[tokio::test]
async fn terminal_tasks_catch_up_on_restart_and_respond_to_a_shorter_delay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).await.unwrap();
    let failed = start(&store, true).await;
    let regular = start(&store, false).await;
    let kept = start(&store, true).await;
    store.set_task_archived(kept, false).await.unwrap();
    for task in [failed, regular, kept] {
        store
            .finish_task_and_pending_chat(task, TaskStatus::Failed)
            .await
            .unwrap();
        acknowledge(&store, task).await;
        age(&store, task).await;
    }
    drop(store);
    let store = Arc::new(Store::open(&path).await.unwrap());
    assert!(store.archive_pass(900).await.unwrap().is_some());
    let mut changes = store.subscribe_task_metadata();
    let worker = tokio::spawn(store.clone().maintain_archives());
    let mut settings = store.load_app_settings().await.unwrap();
    settings.tuning.temporary_archive_secs = 1;
    store.save_app_settings(&settings).await.unwrap();
    timeout(Duration::from_secs(5), changes.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(row(&store, failed).await.archived_at.is_some());
    assert!(row(&store, regular).await.archived_at.is_none());
    assert!(row(&store, kept).await.archived_at.is_none());
    let request = TaskId::new();
    assert!(store
        .resume_submitted_task(request, "retry", failed)
        .await
        .unwrap());
    changes.try_recv().unwrap();
    let active = row(&store, failed).await;
    assert!(active.temporary && active.archived_at.is_none());
    assert_eq!(active.status, TaskStatus::Running);
    store
        .finish_task_and_pending_chat(failed, TaskStatus::Aborted)
        .await
        .unwrap();
    acknowledge(&store, failed).await;
    changes.try_recv().unwrap();
    timeout(Duration::from_secs(5), changes.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!store
        .resume_submitted_task(request, "retry", failed)
        .await
        .unwrap());
    assert!(row(&store, failed).await.archived_at.is_some());
    store.delete_task(failed).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_archives")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    worker.abort();
    let _ = worker.await;
}

#[tokio::test]
async fn a_followup_wins_a_race_with_manual_archive_on_the_entire_tree() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db")).await.unwrap();
    let root = start(&store, true).await;
    let mut agent = store.agents(root).await.unwrap().remove(0);
    agent.status = AgentStatus::Running;
    store.put_agent(&agent).await.unwrap();
    let owner = TaskOwner { task_id: root, agent_id: agent.id };
    let child = store
        .queue_owned_task(TaskId::new(), owner, "child".into(), "/tmp", false)
        .await
        .unwrap();
    for id in [root, child] {
        store.set_task_status(id, TaskStatus::Succeeded).await.unwrap();
    }

    for id in [root, child] {
        let role = store.agents(id).await.unwrap()[0].id;
        let message = Uuid::new_v4();
        // Whichever writer wins, a new message must remain in recent work.
        let (archive, sent) = tokio::join!(
            store.set_task_archived(root, true),
            store.send_user_message(id, message, "follow up".into(), vec![role], false, None),
        );
        sent.unwrap();
        assert!(matches!(archive, Ok(()) | Err(StoreError::Invalid(_))));
        assert!(row(&store, root).await.archived_at.is_none());
        assert!(store.set_task_archived(root, true).await.is_err());
        assert!(store.mark_chat_processing(message, role).await.unwrap());
        assert!(store.set_task_archived(root, true).await.is_err());
        store.finish_delivery(message, role, Some("unavailable")).await.unwrap();
        assert!(row(&store, root).await.archived_at.is_none());
        assert_eq!(row(&store, id).await.unread.unwrap().message_id, Some(message));
        store.set_task_archived(root, true).await.unwrap();
    }
}

#[tokio::test]
async fn a_failed_followup_delivery_is_the_result_only_when_the_task_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db")).await.unwrap();
    let id = start(&store, true).await;
    let role = store.agents(id).await.unwrap()[0].id;
    for closed in [false, true] {
        if closed {
            store
                .set_task_status(id, TaskStatus::Succeeded)
                .await
                .unwrap();
            acknowledge(&store, id).await;
            age(&store, id).await;
        }
        let message = Uuid::new_v4();
        store
            .send_user_message(id, message, "follow up".into(), vec![], false, None)
            .await
            .unwrap();
        assert!(store.archive_pass(1).await.unwrap().is_none());
        store
            .finish_delivery(message, role, Some("workspace missing"))
            .await
            .unwrap();
        if !closed {
            assert!(row(&store, id).await.unread.is_none());
            continue;
        }
        let latest = row(&store, id).await;
        assert_eq!(latest.status, TaskStatus::Succeeded);
        assert_eq!(latest.unread.unwrap().message_id, Some(message));
        assert!(store.archive_pass(1).await.unwrap().is_none());
        acknowledge(&store, id).await;
        store
            .finish_delivery(message, role, Some("duplicate"))
            .await
            .unwrap();
        assert!(row(&store, id).await.unread.is_none());
        age(&store, id).await;
        assert_eq!(store.archive_pass(1).await.unwrap(), Some(Duration::ZERO));
    }
}

#[tokio::test]
async fn rename_and_pin_root_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db.sqlite")).await.unwrap();
    let id = store.queue_task("original goal".into(), "/ws", true).await.unwrap();
    let before = row(&store, id).await;
    assert!(before.pinned_at.is_none());

    // Rename normalizes whitespace and preserves updated_at.
    let saved = store.rename_task(id, "  Custom   Title \n Here ").await.unwrap();
    assert_eq!(saved, "Custom Title Here");
    let renamed = row(&store, id).await;
    assert_eq!(renamed.title.as_deref(), Some("Custom Title Here"));
    assert_eq!(renamed.updated_at, before.updated_at);

    // Reject empty or overlong titles.
    assert!(store.rename_task(id, "   \n\t  ").await.is_err());
    assert!(store.rename_task(id, &"a".repeat(121)).await.is_err());

    // Pin & idempotency & unpin.
    store.set_task_pinned(id, true).await.unwrap();
    let pinned = row(&store, id).await;
    assert!(pinned.pinned_at.is_some());
    store.set_task_pinned(id, true).await.unwrap();
    assert_eq!(row(&store, id).await.pinned_at, pinned.pinned_at);

    // Archiving a completed pinned conversation clears pinned_at and blocks re-pinning while archived.
    store.set_task_status(id, TaskStatus::Succeeded).await.unwrap();
    store.set_task_archived(id, true).await.unwrap();
    let archived = row(&store, id).await;
    assert!(archived.archived_at.is_some());
    assert!(archived.pinned_at.is_none());
    assert!(store.set_task_pinned(id, true).await.is_err());

    // Restoring allows pinning and unpinning again.
    store.set_task_archived(id, false).await.unwrap();
    store.set_task_pinned(id, true).await.unwrap();
    assert!(row(&store, id).await.pinned_at.is_some());
    store.set_task_pinned(id, false).await.unwrap();
    assert!(row(&store, id).await.pinned_at.is_none());
}

#[tokio::test]
async fn maintain_archives_until_exits_promptly_on_shutdown_signal() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("db")).await.unwrap());
    let (tx, rx) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(store.clone().maintain_archives_until(rx));
    tokio::time::sleep(Duration::from_millis(20)).await;
    tx.send_replace(true);
    timeout(Duration::from_secs(2), worker)
        .await
        .expect("maintain_archives_until should exit promptly on shutdown")
        .unwrap();
}

