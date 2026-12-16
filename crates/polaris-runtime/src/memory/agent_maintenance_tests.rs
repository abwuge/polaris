use super::*;
use crate::llm::{
    agent_evidence::fixture::{finish, open, Script},
    ReasoningEffort,
};
use polaris_plugin_sdk::agent::{
    AgentAssignment, AgentClient, AgentEvent::Text, AgentInput, AgentSession,
};

fn binding() -> ModelId {
    ModelId::new("reviewer").with_effort(ReasoningEffort::new("provider-extra").unwrap())
}

async fn enqueue(service: &MemoryService, task: TaskId) -> MemoryEvidence {
    let text = format!(
        "{}\nfn unique_branch() {{}}\n{}",
        "前文\n".repeat(2000),
        "后文\n".repeat(2000)
    );
    let body = json!({"step":{"step":"read","file":"src/lookup.rs"},"observation":text});
    let source = service
        .store
        .memory_evidence(task, "tool_observation", &body.to_string())
        .await
        .unwrap();
    service.store.memory_enqueue(task).await.unwrap();
    source
}

#[tokio::test]
async fn reflection_agent_opens_and_grounds_an_original_in_one_assignment() {
    let (_dir, service, task) = setup().await;
    let source = enqueue(&service, task).await;
    let changes = json!({"changes":[{
        "action":"create", "purpose":"source_navigation", "source_ids":[source.id],
        "title":"Find the branch", "content":"Inspect unique_branch for this lookup.",
        "confidence":0.9, "reason":"Avoid another search", "source_locator":"unique_branch",
        "evidence_quote":"fn unique_branch()"
    }]});
    let script = Script::new(vec![vec![
        Text("Opening an excerpt.".into()),
        open("read", &[&source.id]),
        Text(format!("```JSON\n{changes}\n```")),
        finish(),
    ]]);
    let role = || Some((script.clone() as Arc<dyn LlmClient>, binding()));
    assert!(service.process_next_job(role()).await.unwrap());
    assert!(!service.process_next_job(role()).await.unwrap());
    let snapshot = service.snapshot(None, None).await.unwrap();
    let job = &snapshot.jobs[0];
    assert_eq!(job.status, "completed", "{}", job.message);
    assert_eq!(job.tokens_used, 43);
    assert_eq!(job.cached_input_tokens, Some(12));
    assert_eq!(job.unconfirmed_tokens, 0);
    assert_eq!(snapshot.records.len(), 1);
    assert_eq!(snapshot.records[0].source_ids, [source.id.as_str()]);
    let assignments = script.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 1);
    let assignment = &assignments[0];
    assert_eq!(assignment.model, binding());
    assert_eq!(assignment.tools.len(), 1);
    assert_eq!(assignment.tools[0]["name"], "open_evidence");
    assert!(assignment.instructions.contains("call the open_evidence tool"));
    assert!(assignment.instructions.contains(r#""excerpted":true"#));
    assert!(assignment.instructions.contains(r#""truncated":true fragment without that flag cannot be opened"#));
    assert!(!assignment.instructions.contains(&source.id));
    assert!(!assignment.instructions.contains(r#"{"open_evidence":"#));
    assert!(!assignment.goal.contains("unique_branch"));
    let replies = script.replies.lock().unwrap();
    let [AgentInput::ToolResult {
        call_id,
        content,
        is_error: false,
    }] = replies.as_slice()
    else {
        panic!("expected a single authorized response");
    };
    assert_eq!(call_id, "read");
    let body: Value = serde_json::from_str(content).unwrap();
    assert_eq!(body["opened_evidence"][0]["content"], source.content);
}

#[tokio::test]
async fn complete_sources_need_no_evidence_tool_or_open_request() {
    let (_dir, service, task) = setup().await;
    service
        .store
        .memory_evidence(task, "user_statement", "One complete observation")
        .await
        .unwrap();
    service.store.memory_enqueue(task).await.unwrap();
    let script = Script::new(vec![vec![Text(r#"{"changes":[]}"#.into()), finish()]]);
    assert!(service
        .process_next_job(Some((script.clone(), binding())))
        .await
        .unwrap());
    let assignments = script.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 1);
    assert!(assignments[0].tools.is_empty());
    assert!(!assignments[0].instructions.contains("open_evidence"));
}

#[tokio::test]
async fn reflection_agent_denies_another_tasks_id_and_never_runs_tools_from_text() {
    let (_dir, service, current) = setup().await;
    let other = task(&service, "another-project").await;
    let hidden = service
        .store
        .memory_evidence(other, "user_statement", "unrelated private context")
        .await
        .unwrap();
    let source = enqueue(&service, current).await;
    let script = Script::new(vec![
        vec![open("guess", &[&source.id, &hidden.id])],
        vec![
            Text(json!({"open_evidence":[source.id]}).to_string()),
            finish(),
        ],
    ]);
    for index in 1..=2 {
        assert!(service
            .process_next_job(Some((script.clone(), binding())))
            .await
            .unwrap());
        let snapshot = service.snapshot(None, None).await.unwrap();
        assert_eq!(snapshot.jobs[0].status, "pending");
        assert!(snapshot.records.is_empty());
        assert!(script.replies.lock().unwrap().is_empty());
        assert_eq!(script.assignments.lock().unwrap().len(), index);
        sqlx::query("UPDATE memory_jobs SET next_run=0 WHERE task_id=?")
            .bind(current.to_string())
            .execute(&service.store.pool)
            .await
            .unwrap();
    }
    assert!(!service
        .store
        .memory_reflection_evidence(current, 1)
        .await
        .unwrap()
        .is_empty());
    for assignment in script.assignments.lock().unwrap().iter() {
        assert!(!assignment.goal.contains("unrelated private context"));
    }
}

#[tokio::test]
async fn timed_out_reflection_backs_off_then_resumes_smaller_pages_without_losing_budget() {
    struct StalledAgent;

    #[async_trait::async_trait]
    impl LlmClient for StalledAgent {
        fn agent(&self) -> Option<&dyn AgentClient> {
            Some(self)
        }
        async fn complete(&self, _: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            panic!("expected a native maintenance assignment")
        }
    }

    #[async_trait::async_trait]
    impl AgentClient for StalledAgent {
        async fn start(&self, _: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
            std::future::pending().await
        }
    }

    let (dir, service, task) = setup().await;
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.reflection_timeout_secs = 1;
    settings.tuning.reflection_page_kib = 32;
    service.store.save_app_settings(&settings).await.unwrap();
    let original: String = (0..6500).map(|n| format!("{n} 观察记录 🧭\n")).collect();
    let source = service.store.memory_evidence(task, "user_statement", &original).await.unwrap();
    service.store.memory_enqueue(task).await.unwrap();
    assert!(service.process_next_job(Some((Arc::new(StalledAgent), binding()))).await.unwrap());
    let failed = service.snapshot(None, None).await.unwrap().jobs.remove(0);
    assert_eq!(failed.status, "pending");
    assert!(failed.message.contains("reflection timed out"), "{}", failed.message);
    assert_eq!(failed.input_tokens, None);
    assert!(failed.unconfirmed_tokens > 0);
    assert_eq!(failed.tokens_used, failed.unconfirmed_tokens);
    drop(service);

    let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
    let service = MemoryService::new(store.clone(), dir.path().into());
    let (id, offset, bytes): (String, i64, i64) = sqlx::query_as(
        "SELECT source_id,next_char,page_bytes FROM memory_reflection_pages WHERE task_id=?",
    )
    .bind(task.to_string())
    .fetch_one(&store.pool)
    .await
    .unwrap();
    assert_eq!(id, source.id);
    assert_eq!(offset, 0);
    assert!(bytes > 0 && bytes < i64::from(settings.tuning.reflection_page_kib) * 1024);
    assert!(!service.process_next_job(Some((Script::new(vec![]), binding()))).await.unwrap());

    // Let only this temp database's retry become due. Preserve the retry marker.
    sqlx::query("UPDATE memory_jobs SET next_run=unixepoch()-1 WHERE id=?")
        .bind(&failed.id)
        .execute(&store.pool)
        .await
        .unwrap();
    let mut joined = String::new();
    let mut pages = 0;
    while joined.len() < original.len() {
        let script = Script::new(vec![vec![Text(r#"{"changes":[]}"#.into()), finish()]]);
        assert!(service.process_next_job(Some((script.clone(), binding()))).await.unwrap());
        let assignments = script.assignments.lock().unwrap();
        let assignment = &assignments[0];
        let body = assignment.goal.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|v| v["evidence"].is_array()).unwrap();
        assert_eq!(body["first_source_offset_chars"], joined.chars().count());
        assert_eq!(body["evidence"][0]["id"], source.id);
        let chunk = body["evidence"][0]["content"].as_str().unwrap();
        assert!(!chunk.is_empty() && chunk.len() < original.len());
        joined.push_str(chunk);
        assert!(original.starts_with(&joined));
        pages += 1;
    }
    assert_eq!(joined, original);
    assert!(store.memory_reflection_evidence(task, 1).await.unwrap().is_empty());
    let done = service.snapshot(None, None).await.unwrap().jobs.remove(0);
    assert_eq!(done.status, "completed");
    assert_eq!(done.unconfirmed_tokens, failed.unconfirmed_tokens);
    assert_eq!(done.input_tokens, Some(40 * pages));
    assert_eq!(done.output_tokens, Some(3 * pages));
    assert_eq!(done.cached_input_tokens, Some(12 * pages));
    assert_eq!(done.tokens_used, failed.unconfirmed_tokens + 43 * pages);
    let budget: i64 = sqlx::query_scalar("SELECT SUM(tokens) FROM memory_budget")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(budget, i64::from(done.tokens_used));
}

#[tokio::test]
async fn finite_reflection_limits_prevent_agent_dispatch_and_reservation() {
    for (per_call, daily) in [(Some(300), None), (Some(6000), Some(100_000))] {
        let (_dir, service, task) = setup().await;
        enqueue(&service, task).await;
        let mut settings = service.store.load_app_settings().await.unwrap();
        settings.memory.reflection_max_tokens = per_call;
        settings.memory.reflection_daily_tokens = daily;
        service.store.save_app_settings(&settings).await.unwrap();
        let script = Script::new(vec![]);
        assert!(service
            .process_next_job(Some((script.clone(), binding())))
            .await
            .unwrap());
        assert!(script.assignments.lock().unwrap().is_empty());
        let job = service.snapshot(None, None).await.unwrap().jobs.remove(0);
        assert_eq!(job.status, "pending");
        assert_eq!(job.tokens_used, 0);
        assert!(job.message.contains("token 上限"), "{}", job.message);
    }
}

#[tokio::test]
async fn opting_out_during_agent_reflection_blocks_opening_the_original() {
    struct Revoking {
        task: TaskId,
        store: Arc<Store>,
        script: Arc<Script>,
    }

    #[async_trait::async_trait]
    impl LlmClient for Revoking {
        fn agent(&self) -> Option<&dyn AgentClient> {
            Some(self)
        }
        async fn complete(&self, _: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            panic!("unexpected model completion")
        }
    }

    #[async_trait::async_trait]
    impl AgentClient for Revoking {
        async fn start(
            &self,
            assignment: AgentAssignment,
        ) -> anyhow::Result<Box<dyn AgentSession>> {
            let session = self.script.start(assignment).await?;
            self.store.set_memory_task_enabled(self.task, false).await?;
            Ok(session)
        }
    }

    let (_dir, service, task) = setup().await;
    let source = enqueue(&service, task).await;
    let script = Script::new(vec![vec![open("read", &[&source.id])]]);
    let client = Arc::new(Revoking {
        task,
        store: service.store.clone(),
        script: script.clone(),
    });
    assert!(service
        .process_next_job(Some((client, binding())))
        .await
        .unwrap());
    assert_eq!(script.assignments.lock().unwrap().len(), 1);
    assert!(script.replies.lock().unwrap().is_empty());
    let snapshot = service.snapshot(None, None).await.unwrap();
    assert!(snapshot.records.is_empty());
    assert_ne!(snapshot.jobs[0].status, "completed");
}

#[tokio::test]
async fn idle_agent_consolidation_is_a_tool_free_witness_comparison() {
    let (dir, service, first) = setup().await;
    let project = dir.path().to_str().unwrap();
    let second = task(&service, project).await;
    let a = dream_record(&service, first, project, "first").await;
    let b = dream_record(&service, second, project, "second").await;
    let decision = json!({
        "action": "merge", "target": a.id, "other": b.id,
        "reason": "Their verified rule and applicability are identical."
    });
    let script = Script::new(vec![vec![
        Text(format!("```json\n{decision}\n```")),
        finish(),
    ]]);
    let role = || Some((script.clone() as Arc<dyn LlmClient>, binding()));
    assert!(!service.dream_once(role()).await.unwrap());
    for task in [first, second] {
        service
            .store
            .set_task_status(task, TaskStatus::Succeeded)
            .await
            .unwrap();
    }
    assert!(service.dream_once(role()).await.unwrap());
    let stored = service.store.memory_record(&a.id).await.unwrap();
    assert_eq!(stored.supersedes, [b.id]);
    let assignments = script.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 1);
    assert_eq!(assignments[0].model, binding());
    assert!(assignments[0].tools.is_empty());
    assert!(assignments[0]
        .goal
        .contains("Profiling overhead measured separately in first"));
    assert!(assignments[0]
        .goal
        .contains("Profiling overhead measured separately in second"));
}

// Width and provenance must survive restarts independently. A narrow page
// was once inherited indefinitely, even by later unrelated observations.
#[tokio::test]
async fn fast_pages_restore_the_configured_width_across_sources_and_retire_at_the_end() {
    let (dir, service, task) = setup().await;
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.tuning.reflection_page_kib = 8;
    settings.tuning.reflection_recovery_pct = 50;
    service.store.save_app_settings(&settings).await.unwrap();
    let first = "蓝".repeat(115);
    let large = "蓝🧭".repeat(6200);
    let mut sources = Vec::new();
    for text in [&first, &large] {
        sources.push(service.store.memory_evidence(task, "user_statement", text).await.unwrap());
    }
    service.store.memory_enqueue(task).await.unwrap();
    let (_, key) = service.maintenance_limits(Some(task), &settings.memory, "reviewer").await.unwrap();
    sqlx::query("INSERT INTO memory_reflection_pages VALUES(?,?,?,?,?)")
        .bind(task.to_string()).bind(&sources[0].id).bind(0).bind(286).bind(key)
        .execute(&service.store.pool).await.unwrap();
    drop(service);
    let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
    let service = MemoryService::new(store.clone(), dir.path().into());
    let mut reconstructed = [String::new(), String::new()];
    let mut widths = vec![];
    let mut index = 0;
    while index < 2 {
        let script = Script::new(vec![vec![Text(r#"{"changes":[]}"#.into()), finish()]]);
        assert!(service.process_next_job(Some((script.clone(), binding()))).await.unwrap());
        let payload = script.assignments.lock().unwrap()[0].goal.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|v| v["evidence"].is_array()).unwrap();
        assert_eq!(payload["first_source_offset_chars"], reconstructed[index].chars().count());
        for piece in payload["evidence"].as_array().unwrap() {
            assert_eq!(piece["id"], sources[index].id);
            reconstructed[index].push_str(piece["content"].as_str().unwrap());
            assert!(sources[index].content.starts_with(&reconstructed[index]));
            if reconstructed[index] == sources[index].content { index += 1; }
        }
        let cursor: Option<(String, i64, i64)> = sqlx::query_as(
            "SELECT source_id,next_char,page_bytes FROM memory_reflection_pages WHERE task_id=?")
            .bind(task.to_string()).fetch_optional(&store.pool).await.unwrap();
        if index == 2 {
            assert!(cursor.is_none());
        } else {
            let (id, offset, bytes) = cursor.unwrap();
            assert_eq!(id, sources[index].id);
            assert_eq!(offset as usize, reconstructed[index].chars().count());
            widths.push(bytes);
            assert!(widths.len() <= 12, "width stayed small: {widths:?}");
        }
    }
    assert_eq!(reconstructed, [first, large]);
    assert!(widths.starts_with(&[572, 1144, 2288, 4576, 8192]), "{widths:?}");
    assert!(widths.iter().all(|&n| n<=8192));
    let later = "x".repeat(7600);
    service.store.memory_evidence(task, "user_statement", &later).await.unwrap();
    service.store.memory_enqueue(task).await.unwrap();
    let script = Script::new(vec![vec![Text(r#"{"changes":[]}"#.into()), finish()]]);
    assert!(service.process_next_job(Some((script.clone(), binding()))).await.unwrap());
    assert!(script.assignments.lock().unwrap()[0].goal.contains(&later));
    assert!(service.store.memory_reflection_evidence(task, 1).await.unwrap().is_empty());
}

#[tokio::test]
async fn zero_recovery_holds_the_width_but_a_changed_model_keeps_only_the_offset() {
    let (_dir, service, task) = setup().await;
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.tuning.reflection_page_kib = 4;
    settings.tuning.reflection_recovery_pct = 0;
    service.store.save_app_settings(&settings).await.unwrap();
    let original = "测🚲".repeat(1100);
    let source = service.store.memory_evidence(task, "user_statement", &original).await.unwrap();
    service.store.memory_enqueue(task).await.unwrap();
    let (_, key) = service.maintenance_limits(Some(task), &settings.memory, "reviewer").await.unwrap();
    sqlx::query("INSERT INTO memory_reflection_pages VALUES(?,?,?,?,?)")
        .bind(task.to_string()).bind(&source.id).bind(3).bind(256).bind(key)
        .execute(&service.store.pool).await.unwrap();
    let mut accepted: String = original.chars().take(3).collect();
    for model in [binding(), binding(), ModelId::new("other")] {
        let script = Script::new(vec![vec![Text(r#"{"changes":[]}"#.into()), finish()]]);
        assert!(service.process_next_job(Some((script.clone(), model.clone()))).await.unwrap());
        let payload = script.assignments.lock().unwrap()[0].goal.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|v| v["evidence"].is_array()).unwrap();
        assert_eq!(payload["first_source_offset_chars"], accepted.chars().count());
        let chunk = payload["evidence"][0]["content"].as_str().unwrap();
        if model.id == "reviewer" {
            assert!(chunk.len() <= 256);
        } else {
            assert!(chunk.len() > 3500);
        }
        accepted.push_str(chunk);
        assert!(original.starts_with(&accepted));
    }
}

#[tokio::test]
async fn reflection_settles_a_terminal_receipt_independently_of_accepting_the_answer() {
    use polaris_plugin_sdk::agent::AgentEvent::Finished;
    let partial = TokenUsage { output_tokens: 3, ..Default::default() };
    for (terminal, billed) in [
        (finish(), true),
        (Finished { usage: None }, false),
        (Finished { usage: Some(partial) }, false),
    ] {
        let (_dir, service, task) = setup().await;
        let source = enqueue(&service, task).await;
        let script = Script::new(vec![
            vec![terminal], // No final text: the page is not committed.
            vec![Text(r#"{"changes":[]}"#.into()), finish()],
        ]);
        let job = || Some((script.clone() as Arc<dyn LlmClient>, binding()));
        assert!(service.process_next_job(job()).await.unwrap());
        let failed = service.snapshot(None, None).await.unwrap().jobs.remove(0);
        assert_eq!(failed.status, "pending");
        assert_eq!(failed.input_tokens, billed.then_some(40));
        assert_eq!(failed.output_tokens, billed.then_some(3));
        assert_eq!(failed.cached_input_tokens, billed.then_some(12));
        assert_eq!(failed.tokens_used, if billed { 43 } else { failed.unconfirmed_tokens });
        assert_eq!(failed.unconfirmed_tokens == 0, billed);
        let pending = service.store.memory_reflection_evidence(task, 1).await.unwrap();
        assert_eq!(pending[0].1.id, source.id);
        sqlx::query("UPDATE memory_jobs SET next_run=unixepoch()-1 WHERE id=?")
            .bind(&failed.id).execute(&service.store.pool).await.unwrap();
        assert!(service.process_next_job(job()).await.unwrap());
        let done = service.snapshot(None, None).await.unwrap().jobs.remove(0);
        assert_eq!(done.status, "completed");
        assert_eq!(done.tokens_used, failed.tokens_used + 43);
        assert_eq!(done.unconfirmed_tokens, failed.unconfirmed_tokens);
        assert_eq!(done.cached_input_tokens, Some(if billed { 24 } else { 12 }));
        let daily: i64 = sqlx::query_scalar("SELECT SUM(tokens) FROM memory_budget")
            .fetch_one(&service.store.pool).await.unwrap();
        assert_eq!(daily, i64::from(done.tokens_used));
    }
}

#[tokio::test]
async fn an_output_only_receipt_cannot_release_the_reflection_reservation() {
    use polaris_plugin_sdk::agent::AgentEvent::Finished;
    let (_dir, service, task) = setup().await;
    enqueue(&service, task).await;
    let script = Script::new(vec![vec![
        Text(r#"{"changes":[]}"#.into()),
        Finished { usage: Some(TokenUsage {
            output_tokens: 3, cached_input_tokens: Some(0), ..Default::default()
        }) },
    ]]);
    assert!(service.process_next_job(Some((script, binding()))).await.unwrap());
    let job = service.snapshot(None, None).await.unwrap().jobs.remove(0);
    assert_eq!(job.status, "completed");
    assert!(job.unconfirmed_tokens > 3);
    assert_eq!(job.tokens_used, job.unconfirmed_tokens);
    assert_eq!(job.cached_input_tokens, None);
}

#[tokio::test]
async fn redacted_tool_and_review_evidence_remain_openable_and_witnessed() {
    let (_dir, service, task) = setup().await;
    let detail = format!(
        "exit=0\n{}\nopaque token=\"fake-value\"\nWitness β\n{}",
        "head\n".repeat(2000),
        "tail\n".repeat(2000)
    );
    let mut ids = Vec::new();
    for (kind, body) in [
        ("tool_observation", json!({"step":{"command":"inspect"},"observation":detail})),
        ("acceptance_result", json!({"command":"check","exit_code":0,"stdout":detail,"stderr":""})),
    ] {
        let source = service.store.memory_evidence_bounded(task, kind, &body.to_string(), true).await.unwrap();
        assert!(!source.content.contains("fake-value"));
        let witness = super::super::reflection::witnessed_text(&source).expect("valid observation");
        assert!(witness.contains("Witness β"));
        assert!(!witness.contains("inspect") && !witness.contains("check"));
        ids.push(source.id);
    }
    service.store.memory_enqueue(task).await.unwrap();
    let script = Script::new(vec![vec![
        open("read", &[&ids[0], &ids[1]]),
        Text(r#"{"changes":[]}"#.into()),
        finish(),
    ]]);
    assert!(service.process_next_job(Some((script.clone(), binding()))).await.unwrap());
    assert!(!service.process_next_job(Some((script.clone(), binding()))).await.unwrap());
    let assignments = script.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 1);
    let assignment = &assignments[0];
    assert!(!assignment.goal.contains("fake-value"));
    assert!(!assignment.goal.contains("Witness β"));
    assert_eq!(assignment.tools[0]["name"], "open_evidence");
    let replies = script.replies.lock().unwrap();
    let [AgentInput::ToolResult { content, is_error: false, .. }] = replies.as_slice() else {
        panic!("expected a single authorized response");
    };
    let body: Value = serde_json::from_str(content).unwrap();
    let opened = body["opened_evidence"].as_array().unwrap();
    assert_eq!(opened.len(), 2);
    for (item, id) in opened.iter().zip(ids) {
        assert_eq!(item["id"], id);
        assert_eq!(item["truncated"], true);
        let text = item["content"].as_str().unwrap();
        assert!(text.contains("Witness β"));
        assert!(!text.contains("fake-value"));
    }
}
