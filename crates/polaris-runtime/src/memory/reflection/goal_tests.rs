use super::*;
use crate::autonomous::{AutonomousTaskOptions, AUTONOMOUS_KIND_ONBOARDING};
use crate::store::InitialImages;
use crate::Store;

async fn setup() -> (tempfile::TempDir, Arc<MemoryService>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("memory.db")).await.unwrap());
    let memory = MemoryService::new(store, dir.path().into());
    (dir, memory)
}

async fn autonomous(
    service: &MemoryService,
    goal: String,
    options: AutonomousTaskOptions<'_>,
) -> TaskId {
    service
        .store
        .create_submitted_autonomous_task_with_options(
            TaskId::new(),
            "submission",
            goal,
            "/work",
            true,
            false,
            TaskStatus::Running,
            InitialImages::Pasted(&[]),
            None,
            options,
        )
        .await
        .unwrap()
}

async fn prompt(service: &MemoryService, task: TaskId) -> String {
    let batch = service
        .reflection_batch(task, "fixture".into(), false)
        .await
        .unwrap()
        .unwrap();
    let request = batch.request(ModelId::new("local"), false, false).unwrap();
    request
        .messages
        .into_iter()
        .map(|message| message.content)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn patrol_and_delegation_keep_operations_without_asserting_user_preferences() {
    let (_dir, service) = setup().await;
    let store = &service.store;
    let patrol = autonomous(
        &service,
        format!("[AUTONOMOUS_CYCLE]\n{}", "dossier".repeat(3000)),
        AutonomousTaskOptions::global_patrol(None),
    )
    .await;
    let mut root = store.agents(patrol).await.unwrap().remove(0);
    root.status = AgentStatus::Running;
    store.put_agent(&root).await.unwrap();
    let owner = TaskOwner {
        task_id: patrol,
        agent_id: root.id,
    };
    let child = store
        .queue_owned_task(
            TaskId::new(),
            owner,
            "delegated investigation".into(),
            "/work",
            true,
        )
        .await
        .unwrap();
    let ordinary = store
        .queue_task("ordinary request".into(), "/work", true)
        .await
        .unwrap();
    store
        .set_task_status(ordinary, TaskStatus::Running)
        .await
        .unwrap();
    let mut direct = store.agents(ordinary).await.unwrap().remove(0);
    direct.status = AgentStatus::Running;
    store.put_agent(&direct).await.unwrap();
    let delegated = store
        .queue_owned_task(
            TaskId::new(),
            TaskOwner {
                task_id: ordinary,
                agent_id: direct.id,
            },
            "delegated investigation".into(),
            "/work",
            true,
        )
        .await
        .unwrap();
    for task in [patrol, child, delegated] {
        store.record_initial_statement(task).await.unwrap();
        assert!(service
            .reflection_batch(task, "fixture".into(), true)
            .await
            .unwrap()
            .is_none());
        store
            .memory_evidence(task, "tool_observation", "observed failure of a real check")
            .await
            .unwrap();
        let request = prompt(&service, task).await;
        assert!(!request.contains("dossier"));
        assert!(!request.contains("user_statement"));
        assert!(request.contains("observed failure"));
        assert_eq!(request.contains("delegated investigation"), task != patrol);
    }
    let goal = store.get_task(patrol).await.unwrap().0.goal_id;
    assert!(store.get_goal(goal).await.unwrap().text.contains("dossier"));
}

#[tokio::test]
async fn public_user_note_is_the_only_statement_and_is_sent_once() {
    let (_dir, service) = setup().await;
    let store = &service.store;
    for kind in [None, Some(AUTONOMOUS_KIND_ONBOARDING)] {
        let text = "保留我写下的原话，不能把引用当作偏好";
        let task = autonomous(
            &service,
            format!("hidden-instructions\n{text}\nquoted-card"),
            AutonomousTaskOptions {
                kind,
                display_goal: Some(text),
                ..Default::default()
            },
        )
        .await;
        store.record_initial_statement(task).await.unwrap();
        let request = prompt(&service, task).await;
        assert_eq!(request.matches(text).count(), 1);
        assert!(request.contains("user_statement"));
        assert!(!request.contains("hidden-instructions") && !request.contains("quoted-card"));
        let sources = store.memory_reflection_evidence(task, 2).await.unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].1.content, text);
    }
}

#[tokio::test]
async fn a_user_typed_marker_is_still_a_user_statement_and_uses_one_page() {
    let (_dir, service) = setup().await;
    let text = format!("[AUTONOMOUS_CYCLE]\n{}", "字".repeat(7000));
    let task = service
        .store
        .queue_task(text.clone(), "/work", true)
        .await
        .unwrap();
    service.store.record_initial_statement(task).await.unwrap();
    service
        .store
        .memory_evidence(task, "tool_observation", "verified subsequent result")
        .await
        .unwrap();
    for agent in [true, false] {
        let batch = service
            .reflection_batch(task, "fixture".into(), agent)
            .await
            .unwrap()
            .unwrap();
        assert!(
            batch.next.is_none(),
            "a repeated goal should not displace the next observation"
        );
        assert_eq!(batch.evidence.len(), 2);
        assert_eq!(batch.evidence[0].content, text);
        let request = batch.request(ModelId::new("local"), false, agent).unwrap();
        let payload = request
            .messages
            .iter()
            .map(|x| x.content.as_str())
            .collect::<String>();
        assert_eq!(payload.matches("AUTONOMOUS_CYCLE").count(), 1);
        assert!(payload.contains("verified subsequent result"));
    }
}
