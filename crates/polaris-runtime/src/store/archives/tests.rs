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

async fn age(store: &Store, id: TaskId) {
    sqlx::query("UPDATE tasks SET updated_at=? WHERE id=?")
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
    age(&store, root).await;
    assert!(store.set_task_archived(root, true).await.is_err());
    assert!(store.set_task_archived(child, true).await.is_err());
    assert!(store.archive_pass(1).await.unwrap().is_none());
    store
        .set_task_status(child, TaskStatus::Halted)
        .await
        .unwrap();
    age(&store, child).await;
    assert!(store.archive_pass(1).await.unwrap().is_none());
    store
        .set_task_status(child, TaskStatus::Aborted)
        .await
        .unwrap();
    assert!(store.archive_pass(900).await.unwrap().unwrap() > Duration::from_secs(800));
    age(&store, child).await;
    assert_eq!(store.archive_pass(1).await.unwrap(), Some(Duration::ZERO));
    assert!(row(&store, root).await.archived_at.is_some());
    let msg = Uuid::new_v4();
    store
        .send_user_message(child, msg, "follow up".into(), vec![], false, None)
        .await
        .unwrap();
    let reopened = row(&store, root).await;
    assert!(reopened.temporary && reopened.archived_at.is_none());
    age(&store, child).await;
    assert!(store.archive_pass(1).await.unwrap().is_none());
    let role = store.agents(child).await.unwrap()[0].id;
    store.finish_delivery(msg, role, None).await.unwrap();
    store.archive_pass(1).await.unwrap();
    assert!(row(&store, root).await.archived_at.is_some());
    store.set_task_archived(root, false).await.unwrap();
    assert!(!row(&store, root).await.temporary);
    assert!(store.archive_pass(1).await.unwrap().is_none());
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
    assert!(
        store
            .resume_submitted_task(request, "retry", failed)
            .await
            .unwrap()
    );
    changes.try_recv().unwrap();
    let active = row(&store, failed).await;
    assert!(active.temporary && active.archived_at.is_none());
    assert_eq!(active.status, TaskStatus::Running);
    store
        .finish_task_and_pending_chat(failed, TaskStatus::Aborted)
        .await
        .unwrap();
    timeout(Duration::from_secs(5), changes.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !store
            .resume_submitted_task(request, "retry", failed)
            .await
            .unwrap()
    );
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
