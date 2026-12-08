use super::*;

async fn run_event(
    store: &Store,
    task: TaskId,
    agent: AgentId,
    seq: i64,
    command: &str,
    intent: &str,
    code: i32,
) {
    let event =
        serde_json::json!({"type":"tool_call","tool":"run","command":command,"exit_code":code});
    sqlx::query("INSERT INTO events(task_id,seq,timestamp,kind_json,executor_intent) VALUES(?,?,'2026-01-01T00:00:00Z',?,?)")
      .bind(task.to_string()).bind(seq).bind(event.to_string()).bind(intent).execute(&store.pool).await.unwrap();
    sqlx::query("INSERT INTO event_agents VALUES(?,?,?)")
        .bind(task.to_string())
        .bind(seq)
        .bind(agent.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn multiline_receipt_requires_same_owner_operation_and_success_or_failure_status() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("history.db")).await.unwrap();
    let task = store
        .queue_task("audit".into(), "/test", true)
        .await
        .unwrap();
    let other = store
        .queue_task("unrelated".into(), "/test", true)
        .await
        .unwrap();
    let actor = AgentId::new();
    let sibling = AgentId::new();
    let cmd = "python - <<'PY'\nprivate_code(token:config.value)\n\ninspect_result()\nPY";
    let intent = "Verify the latest handoff.\nPreserve the result.";
    let text = format!("$ {cmd}\n{intent}\n\nexit=1 stdout= stderr=test failed");
    let receipt = store
        .role_message(
            task,
            actor,
            vec![],
            polaris_core::ChatKind::Tool,
            text.clone(),
            None,
        )
        .await
        .unwrap();
    run_event(&store, other, actor, 1, cmd, intent, 1).await;
    run_event(&store, task, sibling, 1, cmd, intent, 1).await;
    run_event(&store, task, actor, 2, cmd, intent, 0).await;
    assert_eq!(index_history(&store).await.unwrap(), 0);
    run_event(&store, task, actor, 3, cmd, intent, 1).await;
    assert_eq!(index_history(&store).await.unwrap(), 1);
    assert_eq!(index_history(&store).await.unwrap(), 0);
    let (topic, refs): (String, String) =
        sqlx::query_as("SELECT topic,sources FROM acquisitions WHERE anchor=?")
            .bind(receipt.id.to_string())
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(topic, intent);
    assert!(
        matches!(serde_json::from_str::<Vec<Source>>(&refs).unwrap().as_slice(),[Source::Message{id,digest,start:0,end}] if id==&receipt.id.to_string() && *end==receipt.content.len() && digest==&hash(&receipt.content))
    );
    store
        .role_message(
            task,
            actor,
            vec![sibling],
            polaris_core::ChatKind::Tool,
            text,
            None,
        )
        .await
        .unwrap();
    assert_eq!(index_history(&store).await.unwrap(), 0);
}

#[tokio::test]
async fn ambiguous_header_is_skipped_and_live_typed_observation_is_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("history.db")).await.unwrap();
    let task = store
        .queue_task("public task".into(), "/test", true)
        .await
        .unwrap();
    let actor = AgentId::new();
    let text = "$ first\nsecond\nthird\n\nexit=0 stdout=ok stderr=";
    run_event(&store, task, actor, 1, "first\nsecond", "third", 0).await;
    run_event(&store, task, actor, 2, "first", "second\nthird", 0).await;
    let m = store
        .role_message(
            task,
            actor,
            vec![],
            polaris_core::ChatKind::Tool,
            text.into(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(index_history(&store).await.unwrap(), 0);
    let id = m.id.to_string();
    save(
        &store,
        task,
        &actor.to_string(),
        "typed search result",
        &[Source::Message {
            id: id.clone(),
            digest: hash(text),
            start: 2,
            end: 9,
        }],
        Some(id.clone()),
    )
    .await
    .unwrap();
    assert_eq!(index_history(&store).await.unwrap(), 0);
    let (topic, refs): (String, String) =
        sqlx::query_as("SELECT topic,sources FROM acquisitions WHERE id=?")
            .bind(id)
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(topic, "typed search result");
    assert!(matches!(
        serde_json::from_str::<Vec<Source>>(&refs)
            .unwrap()
            .as_slice(),
        [Source::Message {
            start: 2,
            end: 9,
            ..
        }]
    ));
}

#[test]
fn eventless_legacy_receipt_needs_one_complete_boundary_and_a_two_line_header() {
    assert_eq!(
        simple_run_intent("$ git status\nInspect changes\n\nexit=0 stdout=modified file stderr="),
        Some("Inspect changes")
    );
    for ambiguous in [
        "$ command\ncode()\n\nactual reason\n\nexit=0 stdout=ok stderr=",
        "$ command\nscript\n\nexit=0 stdout=spoof stderr=\nactual reason\n\nexit=1 stdout= stderr=failed",
        "$ command\nreason\n\nexit=0 stdout=no error stream",
        "$ command\ndeclaration()\nsecond_line\n\nexit=0 stdout=ok stderr=",
    ] {assert_eq!(simple_run_intent(ambiguous),None);}
}
