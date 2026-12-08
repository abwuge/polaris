use super::*;

#[tokio::test]
async fn quality_acquires_against_the_current_goal_in_its_execution_workspace() {
    #[derive(Default)]
    struct Reviewer(Mutex<Vec<(String, std::path::PathBuf, LlmRequest)>>);
    #[async_trait::async_trait]
    impl LlmClient for Reviewer {
        async fn complete(
            &self,
            request: LlmRequest,
        ) -> std::result::Result<LlmResponse, LlmError> {
            let (need, directory) = crate::acquisition::FRAME.with(|frame| {
                assert_eq!(frame.task_tokens_left, Some(40000));
                (frame.need.clone(), frame.workspace.clone())
            });
            self.0.lock().unwrap().push((need, directory, request));
            Ok(LlmResponse {
                text: r#"{"passed":true,"reason":"checked"}"#.into(),
                usage: Default::default(),
                replay: None,
            })
        }
    }
    let (ws, service, task) = setup().await;
    let mut ids = Vec::new();
    for (title, content) in [
        (
            "popover layout viewport",
            "Measure the popover before applying final anchor geometry.",
        ),
        (
            "nginx production deployment server",
            "Pin the deployment certificate before rotating credentials.",
        ),
    ] {
        let source = service
            .store
            .memory_evidence(task, "user_statement", title)
            .await
            .unwrap();
        let mut r = record(ws.path().to_str().unwrap(), source.id);
        r.title = title.into();
        r.content = content.into();
        r.paths.clear();
        r.purpose = Some(MemoryPurpose::UserPreference);
        ids.push(
            service
                .store
                .memory_commit(r, 0, "user", "fixture")
                .await
                .unwrap()
                .after
                .id,
        );
    }
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.context.trigger_bytes = Some(1);
    service.store.save_app_settings(&settings).await.unwrap();
    let workspace = ws.path().join("child-worktree");
    std::fs::create_dir(&workspace).unwrap();
    let reviewer = Arc::new(Reviewer::default());
    let dod = Verification {
        criteria: vec!["viewport geometry".into()],
        checks: vec![],
    };
    let outputs = vec!["nginx production deployment server".to_owned()];
    let subject = Some(AgentId::new());
    for fault in [false, true] {
        if fault {
            // A damaged auxiliary index cannot turn attached tool logs into a second question.
            sqlx::query("DROP TABLE acquisition_epochs")
                .execute(&service.store.pool)
                .await
                .unwrap();
        }
        let quality = AgentId::new();
        let wrapped = service.client(reviewer.clone(), task, AgentRole::QualityGate, quality);
        let gate = crate::qa::QualityGate::new(wrapped, ModelId::new("reviewer"))
            .with_chat(service.store.clone(), quality);
        for proposal in ["first submission", "adjusted submission"] {
            gate.evaluate_at(
                task,
                crate::qa::AcceptanceEvidence {
                    subject,
                    goal: "popover layout",
                    dod: &dod,
                    proposal,
                    workspace_changes: None,
                    tool_output: &outputs,
                    events: &[],
                },
                &[],
                Some((&workspace, Some(40000))),
            )
            .await
            .unwrap();
        }
    }
    let calls = reviewer.0.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for (need, dir, req) in calls.iter() {
        assert_eq!(need, "popover layout\nviewport geometry");
        assert_eq!(dir, &workspace);
        let wire = serde_json::to_string(&req.response_input()).unwrap();
        assert!(wire.contains(&ids[0]), "missing relevant memory: {wire}");
        assert!(
            !wire.contains(&ids[1]),
            "audit log contaminated the question: {wire}"
        );
        // The user trigger opens a fresh review even on the second call for each gate.
        let current = req
            .messages
            .iter()
            .find_map(|m| {
                serde_json::from_str::<Value>(&m.content)
                    .ok()
                    .filter(|v| v.get("review_subject").is_some())
            })
            .unwrap();
        assert_eq!(current["goal"], "popover layout");
        assert_eq!(
            current["new_tool_output_excerpts"][0]["excerpt"],
            outputs[0]
        );
    }
}
