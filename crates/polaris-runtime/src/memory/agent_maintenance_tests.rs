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
    assert_eq!(snapshot.records[0].source_ids, [source.id]);
    let assignments = script.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 1);
    let assignment = &assignments[0];
    assert_eq!(assignment.model, binding());
    assert_eq!(assignment.tools.len(), 1);
    assert_eq!(assignment.tools[0]["name"], "open_evidence");
    assert!(assignment.instructions.contains("call the open_evidence tool"));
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
