use super::*;
use chrono::TimeDelta;

async fn correction(m: &MemoryService, task: TaskId, text: &str, private: bool) -> MemoryRecord {
    let root = m.store.agents(task).await.unwrap().remove(0);
    let id = Uuid::new_v4();
    let label = if private {
        "请私下记住本项目规则："
    } else {
        "项目纠正："
    };
    m.store
        .submit_user_message(crate::chat::UserMessage {
            task,
            id,
            content: format!("{label}{text}"),
            recipients: vec![root.id],
            broadcast: false,
            confirmation: None,
            private,
            quote: None,
            images: vec![],
        })
        .await
        .unwrap();
    m.store
        .memory_record(&format!("chat-correction:{id}"))
        .await
        .unwrap()
}

async fn profile(m: &MemoryService, id: &str) -> MemoryStability {
    m.store
        .memory_history(id, Some(1))
        .await
        .unwrap()
        .0
        .remove(0)
        .stability
        .unwrap()
}

async fn idle(m: &MemoryService) {
    sqlx::query("UPDATE tasks SET status='succeeded'")
        .execute(&m.store.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_jobs SET status='completed'")
        .execute(&m.store.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn expiry_ignores_legacy_flags_and_handles_sourceless_and_chat_records() {
    let (tmp, m, _) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let origin = m
        .store
        .queue_task("chat".into(), project, true)
        .await
        .unwrap();
    let mut ids = Vec::new();
    for mode in [Some(true), Some(false), None] {
        let mut manual = record(project, String::new());
        manual.source_ids.clear();
        for mut item in [manual, correction(&m, origin, "阶段性安排", false).await] {
            let version = item.version;
            item.valid_until = Some("2000-01-01T00:00:00Z".into());
            let item = m
                .store
                .memory_commit(item, version, "user", "schedule")
                .await
                .unwrap()
                .after;
            if let Some(flag) = mode {
                sqlx::query(
                    "UPDATE memory_records SET body=json_set(body,'$.locked',json(?)) WHERE id=?",
                )
                .bind(flag.to_string())
                .bind(&item.id)
                .execute(&m.store.pool)
                .await
                .unwrap();
            }
            ids.push((item.id, item.version));
        }
    }
    m.expire().await.unwrap();
    m.expire().await.unwrap();
    for (id, version) in ids {
        let item = m.store.memory_record(&id).await.unwrap();
        assert_eq!(item.status, "archived");
        assert_eq!(item.version, version + 1);
        assert!(serde_json::to_value(&item).unwrap().get("locked").is_none());
    }
}

#[tokio::test]
async fn fading_is_graded_idle_reversible_and_does_not_touch_live_claims() {
    let (tmp, m, t) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let source = m
        .store
        .memory_evidence(t, "tool_observation", "once")
        .await
        .unwrap();
    let mut weak = record(project, source.id);
    weak.purpose = Some(MemoryPurpose::SourceNavigation);
    weak.status = "tentative".into();
    weak.inference = true;
    weak.confidence = 0.4;
    let weak = m
        .store
        .memory_commit(weak, 0, "agent", "inference")
        .await
        .unwrap()
        .after;
    let mut strong = record(project, String::new());
    strong.source_ids.clear();
    strong.purpose = Some(MemoryPurpose::UserPreference);
    let strong = m
        .store
        .memory_commit(strong, 0, "user", "explicit")
        .await
        .unwrap()
        .after;
    let now = Utc::now();
    let later = now + TimeDelta::days(180);
    assert!(!m.fade_at(later).await.unwrap());
    idle(&m).await;
    let mut settings = m.store.load_app_settings().await.unwrap();
    settings.memory.maintenance_paused = true;
    m.store.save_app_settings(&settings).await.unwrap();
    assert!(!m.fade_at(later).await.unwrap());
    settings.memory.maintenance_paused = false;
    m.store.save_app_settings(&settings).await.unwrap();
    assert!(m.fade_at(now + TimeDelta::days(31)).await.unwrap());
    assert_eq!(m.store.memory_record(&weak.id).await.unwrap().version, 1);
    assert!(m.fade_at(later).await.unwrap());
    assert_eq!(m.store.memory_record(&strong.id).await.unwrap().version, 1);
    let history = m.store.memory_history(&weak.id, None).await.unwrap().0;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].actor, "lifecycle");
    assert_eq!(history[0].record.status, "archived");
    assert!(history.iter().all(|h| h.stability.is_none()));
    let restored = m.store.memory_restore(&weak.id, 1, 2).await.unwrap().after;
    assert_eq!(restored.content, weak.content);
    assert_eq!(restored.status, weak.status);
    assert!(profile(&m, &weak.id).await.resistance > 0.08);
    assert!(m.fade_at(now + TimeDelta::days(5000)).await.unwrap());
    assert_eq!(
        m.store.memory_record(&strong.id).await.unwrap().status,
        "archived"
    );
}

#[tokio::test]
async fn endorsement_is_revision_and_task_scoped_but_recalls_and_links_do_not_renew() {
    let (tmp, m, t) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let source = m
        .store
        .memory_evidence(t, "tool_observation", "once")
        .await
        .unwrap();
    let item = m
        .store
        .memory_commit(record(project, source.id.clone()), 0, "agent", "first")
        .await
        .unwrap()
        .after;
    let initial = profile(&m, &item.id).await;
    let other = task(&m, project).await;
    let receipt = m
        .compose(other, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    let another = m
        .compose(other, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    assert_eq!(
        profile(&m, &item.id).await.last_supported_at,
        initial.last_supported_at
    );
    for id in [&receipt.id, &another.id] {
        m.store
            .memory_usage_feedback(id, &item.id, "correct", "")
            .await
            .unwrap();
    }
    let supported = profile(&m, &item.id).await;
    assert_eq!(supported.independent_tasks, 2);
    assert!(supported.half_life_days > initial.half_life_days);
    assert!(supported.resistance > initial.resistance);
    let mut update = item.clone();
    update.paths[0].disclosure = "new alias".into();
    let mut changed = m
        .store
        .memory_commit(update, 1, "user", "alias")
        .await
        .unwrap()
        .after;
    let linked = profile(&m, &item.id).await;
    assert_eq!(supported.last_supported_at, linked.last_supported_at);
    assert_eq!(supported.independent_tasks, linked.independent_tasks);
    for id in [&receipt.id, &another.id] {
        m.store
            .memory_usage_feedback(id, &item.id, "inapplicable", "")
            .await
            .unwrap();
    }
    assert_eq!(
        profile(&m, &item.id).await.last_supported_at,
        initial.last_supported_at
    );
    changed.content = "reversed decision".into();
    m.store
        .memory_commit(changed, 2, "user", "change")
        .await
        .unwrap();
    m.store
        .memory_usage_feedback(&receipt.id, &item.id, "correct", "")
        .await
        .unwrap();
    assert_eq!(profile(&m, &item.id).await.independent_tasks, 0);
    let history = m.store.memory_history(&item.id, None).await.unwrap().0;
    assert!(history[0].stability.is_some());
    assert!(history[1..].iter().all(|h| h.stability.is_none()));
}
