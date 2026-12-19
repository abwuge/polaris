use super::*;

const RULE: &str = "我每条对话都纠正你重启，请核实运行中的版本。";
const EXCEPTION: &str = "package only";

#[derive(Default)]
struct DeliveryActor(Mutex<Vec<String>>);

#[async_trait]
impl LlmClient for DeliveryActor {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let wire = serde_json::to_string(&request.response_input()).unwrap();
        let mut calls = self.0.lock().unwrap();
        let next = match calls.len() {
            0 => edit("toolbar.txt", "aligned"),
            1 => verify(SUCCESS_COMMAND),
            2 if wire.contains(RULE) && !wire.contains(EXCEPTION) => edit("running.txt", "aligned"),
            _ => done(),
        };
        calls.push(wire);
        Ok(response(next))
    }
}

#[tokio::test]
async fn delivery_feedback_reaches_the_assistant_and_independent_review_without_an_extra_call() {
    for (enabled, exception) in [(true, false), (true, true), (false, false)] {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        let actor = Arc::new(DeliveryActor::default());
        let qa = Script::new(vec![json!({"passed":true,"reason":"verified"})]);
        let (runner, store) = setup_with_allowance(
            &work,
            &db,
            actor.clone(),
            actor.clone(),
            actor.clone(),
            qa.clone(),
            None,
        )
        .await;
        let mut settings = store.load_app_settings().await.unwrap();
        settings.memory.enabled = true;
        settings.memory.embedding.provider = None;
        store.save_app_settings(&settings).await.unwrap();
        let memory = polaris_runtime::memory::MemoryService::new(store.clone(), db.path().into());
        let runner = runner.with_memory(memory);
        let origin = runner.prepare("earlier change".into()).await.unwrap();
        let root = store.agents(origin).await.unwrap()[0].id;
        store
            .role_message(
                origin,
                root,
                vec![],
                ChatKind::Delivery,
                "earlier delivery".into(),
                None,
            )
            .await
            .unwrap();
        store
            .send_user_message(
                origin,
                uuid::Uuid::new_v4(),
                RULE.into(),
                vec![root],
                false,
                None,
            )
            .await
            .unwrap();
        store
            .set_task_status(origin, TaskStatus::Succeeded)
            .await
            .unwrap();

        let goal = if exception {
            "Align toolbar, package only"
        } else {
            "Align toolbar"
        };
        let task = runner.prepare(goal.into()).await.unwrap();
        store.set_memory_task_enabled(task, enabled).await.unwrap();
        let result = runner.run_prepared(task).await.unwrap();
        assert_eq!(result.status, TaskStatus::Succeeded);
        let calls = actor.0.lock().unwrap();
        assert_eq!(calls.len(), if enabled && !exception { 4 } else { 3 });
        assert!(!calls[0].contains(RULE) && !calls[1].contains(RULE));
        assert_eq!(calls[2].contains(RULE), enabled);
        assert_eq!(calls[2].contains(EXCEPTION), exception);
        assert_eq!(
            work.path().join("running.txt").exists(),
            enabled && !exception
        );

        let reviews = qa.calls.lock().unwrap();
        assert_eq!(reviews.len(), 1);
        let wire = serde_json::to_string(&reviews[0].response_input()).unwrap();
        assert_eq!(wire.contains(RULE), enabled);
        assert_eq!(wire.contains(EXCEPTION), exception);
    }
}
