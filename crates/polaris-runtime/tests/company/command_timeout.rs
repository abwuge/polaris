use super::*;

// The first call has observable effects before it stalls. Only an explicit
// repair by the executor makes a later verification safe and successful.
const CHECK: &str = if cfg!(windows) {
    "if exist ready.txt (exit /b 0) else (echo once>>effect.txt & echo check-started & ping -n 5 127.0.0.1 >nul)"
} else {
    "if test -f ready.txt; then exit 0; fi; echo once >>effect.txt; echo check-started; sleep 4"
};

async fn set_timeout(store: &Store) {
    let mut settings = store.load_app_settings().await.unwrap();
    settings.tuning.command_timeout_secs = 1;
    store.save_app_settings(&settings).await.unwrap();
}

#[tokio::test]
async fn timed_out_check_reaches_the_executor_and_can_be_repaired_without_automatic_replay() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        verify(CHECK),
        edit("ready.txt", "ready"),
        verify(CHECK),
        done(),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        Script::new(vec![]),
        Script::new(vec![]),
        Arc::new(Quality),
    )
    .await;
    set_timeout(&store).await;
    let task = runner
        .prepare("Verify that the output is ready".into())
        .await
        .unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    {
        let calls = root.calls.lock().unwrap();
        let observations = calls[1]
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(observations.contains("command timed out after 1s"));
        assert!(observations.contains("check-started"));
        assert!(observations.contains("exit=-2"));
    }
    assert_eq!(
        std::fs::read_to_string(work.path().join("effect.txt"))
            .unwrap()
            .trim(),
        "once"
    );
    let receipts: Vec<_> = store
        .chat_messages(task)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|m| m.tool)
        .filter(|t| t.command.as_deref() == Some(CHECK))
        .map(|t| {
            assert!(!t.stderr.as_deref().unwrap_or_default().contains("[Polaris] command timed out"));
            (t.exit_code, t.required, t.timeout.map(|info| info.seconds))
        })
        .collect();
    assert_eq!(receipts, [(Some(-2), true, Some(1)), (Some(0), true, None)]);
    let events = store.events_after(task, EventSeq::ZERO).await.unwrap();
    assert!(events.iter().any(|event| matches!(&event.kind,
        EventKind::ToolCall(call) if call.timeout.is_some_and(|info| info.seconds == 1)
            && call.command.as_deref() == Some(CHECK)
    )));
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(db.path().join("test.db"))
            .read_only(true),
    )
    .await
    .unwrap();
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM context_state WHERE task_id=? AND json_array_length(body,'$.pending_effects')>0"
    ).bind(task.to_string()).fetch_one(&pool).await.unwrap();
    assert_eq!(pending, 0);
}

#[tokio::test]
async fn timed_out_required_check_cannot_be_waived_by_reply_or_attachment() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("result.txt"), "draft").unwrap();
    let root = Script::new(vec![
        verify(CHECK),
        json!({"step":"reply","summary":"Claim success without rerunning the check"}),
        json!({"step":"deliver","summary":"Attach the draft","files":["result.txt"]}),
    ]);
    let quality = Script::new(vec![
        json!({"passed":false,"reason":"The required check timed out"}),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Script::new(vec![]),
        Script::new(vec![]),
        quality.clone(),
    )
    .await;
    set_timeout(&store).await;
    let task = runner
        .prepare("Verify the final result".into())
        .await
        .unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Failed);
    let outcome = report.verification.unwrap();
    assert!(outcome.independent_reviewed && !outcome.passed);
    assert_eq!(outcome.failed_checks[0].exit_code, -2);
    let check = &outcome.check_results[0];
    assert_eq!(check.exit_code, -2);
    assert_eq!(check.stdout.trim(), "check-started");
    assert!(check.stderr.contains("command timed out after 1s"));
    assert!(check.truncated);
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
    assert!(!store
        .chat_messages(task)
        .await
        .unwrap()
        .iter()
        .any(|m| m.kind == ChatKind::Delivery));
}
