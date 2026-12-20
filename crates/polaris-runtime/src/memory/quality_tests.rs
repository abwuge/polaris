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
            Ok(LlmResponse { tool_calls: vec![],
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
    settings.context.enabled = false;
    service.store.save_app_settings(&settings).await.unwrap();
    let workspace = ws.path().join("child-worktree");
    std::fs::create_dir(&workspace).unwrap();
    let reviewer = Arc::new(Reviewer::default());
    let dod = Verification {
        criteria: vec!["viewport geometry".into()],
        checks: vec!["printf 'nginx production deployment server'".into()],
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
        let model = ModelId::new("reviewer").with_effort(polaris_core::ReasoningEffort::new("deep").unwrap());
        let gate = crate::qa::QualityGate::new(wrapped, ModelId::new("reviewer"),service.store.clone(),quality);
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
                Some(crate::qa::ReviewContext{root_delivery: false, model:&model, workspace:&workspace, task_tokens_left:Some(40000), information_need:"popover layout", review_reasons:&[], accepted:None, preferred_language:None, prior_published:&[]}),
                &mut None,
            )
            .await
            .unwrap();
        }
    }
    let calls = reviewer.0.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert!(calls.iter().all(|(_, _, call)| call.model.effort.as_str() == "deep"));
    for pair in calls.as_chunks::<2>().0 {
        assert!(pair[1].2.response_input().starts_with(&pair[0].2.response_input()));
    }
    for (need, dir, req) in calls.iter() {
        assert_eq!(need, "popover layout\nviewport geometry");
        assert_eq!(dir, &workspace);
        let wire = serde_json::to_string(&req.response_input()).unwrap();
        assert!(wire.contains(&ids[0]), "missing relevant memory: {wire}");
        assert!(
            !wire.contains(&ids[1]),
            "audit log contaminated the question: {wire}"
        );
        // An earlier review remains at the same position; a new submission is appended.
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
            current["new_tool_output_excerpts"][0]["evidence_id"],
            "O1"
        );
        assert_eq!(
            current["new_tool_output_excerpts"][0]["operation"],
            outputs[0]
        );
    }
}

#[tokio::test]
async fn historical_role_chat_uses_the_addressed_question_and_replans_under_real_pressure() {
    use polaris_core::{ChatKind,ChatQuote,ChatQuoteSource,ImageAttachment,ImageMime};
    use crate::chat::{respond_pending_with_context,ReplyContext,UserMessage};

    #[derive(Default)]
    struct Limited(Mutex<Vec<(String,std::path::PathBuf,LlmRequest)>>);
    #[async_trait::async_trait]
    impl LlmClient for Limited {
        async fn complete(&self,request:LlmRequest)->std::result::Result<LlmResponse,LlmError>{
            let (need,workspace)=crate::acquisition::FRAME.with(|f|(f.need.clone(),f.workspace.clone()));
            let bytes=crate::llm::capacity::ObservedContext::base_bytes(&request);
            let limit=if request.has_images(){32_000}else{20_000};
            self.0.lock().unwrap().push((need,workspace,request));
            if bytes>limit {return Err(LlmError::ContextLength);}
            Ok(LlmResponse{ tool_calls: vec![],text:r#"{"reply":"Reviewed the addressed evidence","handoffs":[]}"#.into(),
                usage:Default::default(),replay:None})
        }
    }
    let (dir,service,_) = setup().await;
    let project=dir.path().to_str().unwrap();
    let task=service.store.queue_task("nginx production deployment server".into(),project,true).await.unwrap();
    let root=service.store.agents(task).await.unwrap().remove(0);
    let worker=AgentId::new();
    service.store.put_agent(&AgentNode{id:worker,parent_id:Some(root.id),role:AgentRole::Executor,
        instruction:"nginx production deployment server".into(),..root.clone()}).await.unwrap();
    let private_workspace=dir.path().join("worker");
    std::fs::create_dir(&private_workspace).unwrap();
    service.store.put_context_state(task,worker,"child-workspace",&json!({"path":private_workspace})).await.unwrap();
    let mut ids=vec![];
    for (title,body) in [("popover layout","Verify the bounding rectangle against viewport width."),
        ("nginx production deployment server","Pin the certificate during remote rollout.")] {
        let source=service.store.memory_evidence(task,"user_statement",title).await.unwrap();
        let mut m=record(project,source.id);
        m.title=title.into();m.content=body.into();m.purpose=Some(MemoryPurpose::UserPreference);m.paths.clear();
        ids.push(service.store.memory_commit(m,0,"user","fixture").await.unwrap().after.id);
    }
    let text=format!("popover layout\n{}END_OF_CAPTURE", "宽".repeat(1200));
    let quoted=service.store.role_message(task,worker,vec![],ChatKind::Tool,text.clone(),None).await.unwrap();
    for i in 0..44 {
        let body=if i%5==0 {format!("popover layout item {i} {}", "x".repeat(3000))}
            else{format!("nginx production deployment server log {i}")};
        service.store.role_message(task,worker,vec![],ChatKind::Tool,body,None).await.unwrap();
    }
    let message=service.store.submit_user_message(UserMessage{task,id:Uuid::new_v4(),content:"popover layout".into(),
        recipients:vec![worker],broadcast:false,confirmation:None,private:true,images:vec![],
        quote:Some(ChatQuote{source:ChatQuoteSource::Message{message_id:quoted.id},text:"END_OF_CAPTURE".into()}),
        files: Vec::new(),}).await.unwrap();
    let limited=Arc::new(Limited::default());
    let model=crate::chat::persistent_reply_client(&service.store,task,worker,limited.clone());
    let context=||ReplyContext{memory:Some(&service),models:None,task_tokens_left:None};
    let (sent,_)=respond_pending_with_context(&service.store,task,worker,&model,&ModelId::new("limited"),context()).await.unwrap();
    assert!(sent);
    {
        let calls=limited.0.lock().unwrap();
        assert!(calls.len()>1);
        let serialized=|r:&LlmRequest|serde_json::to_string(&r.response_input()).unwrap();
        assert!(calls[0].2.messages.iter().any(|m|
            serde_json::from_str::<Value>(&m.content).is_ok_and(|v|v["content"]==text)),
            "old source was silently clipped");
        for (need,workspace,req) in calls.iter(){
            assert_eq!(need,"popover layout");
            assert_eq!(workspace,&private_workspace);
            let wire=serialized(req);
            assert!(wire.contains(&message.id.to_string()) && wire.contains("END_OF_CAPTURE"));
            assert!(!wire.contains(&ids[1]) && !wire.contains("deployment server log"));
        }
        assert!(serialized(&calls[0].2).contains(&ids[0]));
    }
    let recovery=service.store.retry_context(task,worker).await.unwrap().continuation();
    assert_eq!(recovery["history"]["activity"]["first"]["seq"],quoted.seq);
    assert!(recovery["history"]["activity"]["count"].as_u64().unwrap()>40);
    assert!(!recovery.to_string().contains("deployment server log 1"));
    assert_eq!(recovery["requests"][0]["id"],message.id.to_string());

    let image=ImageAttachment{mime:ImageMime::Png,data:"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".into()};
    service.store.submit_user_message(UserMessage{task,id:Uuid::new_v4(),content:String::new(),recipients:vec![worker],
        broadcast:false,confirmation:None,private:true,images:vec![image],quote:None,
files: Vec::new(),}).await.unwrap();
    assert!(respond_pending_with_context(&service.store,task,worker,&model,&ModelId::new("limited"),context()).await.unwrap().0);
    let calls=limited.0.lock().unwrap();
    let (need,_,last)=calls.last().unwrap();
    assert!(need.is_empty() && last.has_images());
    let wire=serde_json::to_string(&last.response_input()).unwrap();
    assert!(wire.contains(&ids[0]), "the previously presented memory must remain in the original prefix");
    assert!(!wire.contains(&ids[1]), "an image-only question must not recall unrelated log text");
    let prior = calls[..calls.len()-1].iter().rev().find(|(_,_,req)|
        crate::llm::capacity::ObservedContext::base_bytes(req) <= 20_000 && !req.has_images()).unwrap();
    assert!(last.response_input().starts_with(&prior.2.response_input()));
}

#[tokio::test]
async fn only_a_prior_public_delivery_by_the_reviewed_role_closes_its_evidence() {
    use polaris_core::ChatKind;
    let (_workspace,service,task)=setup().await;
    let subject=AgentId::new();
    let other=AgentId::new();
    let store=&service.store;
    let before=store.role_message(task,subject,vec![],ChatKind::Tool,"previous work".into(),None).await.unwrap();
    store.role_message(task,subject,vec![],ChatKind::Reply,"progress".into(),None).await.unwrap();
    store.role_message(task,other,vec![],ChatKind::Delivery,"another role finished".into(),None).await.unwrap();
    let directed=store.role_message(task,subject,vec![other],ChatKind::Delivery,"private audience".into(),None).await.unwrap();
    assert!(store.accepted_delivery_before(task,subject,directed.seq).await.unwrap().is_none());
    let delivery=store.role_message(task,subject,vec![],ChatKind::Delivery,"accepted result".into(),None).await.unwrap();
    let after=store.role_message(task,subject,vec![],ChatKind::Tool,"current work".into(),None).await.unwrap();
    assert!(store.accepted_delivery_before(task,subject,before.seq).await.unwrap().is_none());
    let boundary=store.accepted_delivery_before(task,subject,after.seq).await.unwrap().unwrap();
    assert_eq!(boundary.id,delivery.id);
    assert_eq!(store.recent_tool_output(task,subject,boundary.seq).await.unwrap(),vec!["current work"]);
}

#[tokio::test]
async fn review_agent_keeps_guidance_and_memory_out_of_original_receipts() {
    use crate::chat::UserMessage;
    use crate::llm::agent_evidence::fixture::{finish, open, Script};
    use crate::llm::pipeline::TurnPipeline;
    use crate::qa::{AcceptanceEvidence, QualityGate, ReviewContext};
    use polaris_plugin_sdk::agent::{AgentEvent::Text, AgentInput};

    let (dir, service, earlier) = setup().await;
    let project = dir.path().to_str().unwrap();
    let store = &service.store;
    let task = store
        .queue_task("popover".into(), project, true)
        .await
        .unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    let quality = AgentId::new();
    store
        .put_agent(&AgentNode {
            id: quality,
            role: AgentRole::QualityGate,
            parent_id: Some(root.id),
            ..root.clone()
        })
        .await
        .unwrap();
    for (recipient, text) in [(quality, "reviewer-note"), (root.id, "assistant-only")] {
        store
            .submit_user_message(UserMessage {
                task,
                id: Uuid::new_v4(),
                content: text.into(),
                recipients: vec![recipient],
                private: true,
                broadcast: false,
                confirmation: None,
                images: vec![],
                quote: None,
                files: Vec::new(),
            })
            .await
            .unwrap();
    }
    for (title, text) in [
        (
            "popover layout viewport",
            "Measure the anchor before applying final geometry.",
        ),
        ("nginx production server", "Separate deployment note."),
    ] {
        let source = store
            .memory_evidence(earlier, "user_statement", title)
            .await
            .unwrap();
        let mut rule = record(project, source.id);
        rule.title = title.into();
        rule.content = text.into();
        rule.purpose = Some(MemoryPurpose::UserPreference);
        rule.paths.clear();
        store
            .memory_commit(rule, 0, "user", "fixture")
            .await
            .unwrap();
    }

    let outputs = ["nginx production server".to_owned()];
    let id = "O1";
    let script = Script::new(
        ["first", "second"]
            .into_iter()
            .map(|name| {
                vec![
                    open(name, &[id]),
                    Text(r#"{"passed":true,"reason":"Verified the current receipt"}"#.into()),
                    finish(),
                ]
            })
            .collect(),
    );
    let client = TurnPipeline::role(
        script.clone(),
        store.clone(),
        task,
        AgentRole::QualityGate,
        quality,
        Some(service.clone()),
        None,
        None,
    );
    let model = ModelId::new("quality-reviewer");
    let gate = QualityGate::new(client, model.clone(), store.clone(), quality);
    let dod = Verification {
        criteria: vec!["viewport".into()],
        checks: vec![],
    };
    for (proposal, enabled) in [("prior", true), ("revision", false)] {
        store.set_memory_task_enabled(task, enabled).await.unwrap();
        gate.evaluate_at(
            task,
            AcceptanceEvidence {
                subject: Some(root.id),
                goal: "popover layout",
                dod: &dod,
                proposal,
                workspace_changes: None,
                tool_output: &outputs,
                events: &[],
            },
            &[],
            Some(ReviewContext {
                root_delivery: false,
                model: &model,
                workspace: dir.path(),
                task_tokens_left: None,
                information_need: "popover layout", review_reasons: &[],
                accepted: None,
                preferred_language: None,
                prior_published: &[],
            }),
            &mut None,
        )
        .await
        .unwrap();
    }
    let assignments = script.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 2);
    assert!(assignments[0].goal.contains("Measure the anchor"));
    assert!(!assignments[1].goal.contains("Measure the anchor"));
    for request in &*assignments {
        assert!(request.goal.contains("reviewer-note"));
        assert!(!request.goal.contains("assistant-only"));
        assert!(!request.goal.contains("Separate deployment note."));
    }
    let expected = json!({"opened_evidence": [{"evidence_id": id, "excerpt": outputs[0]}]});
    let replies = script.replies.lock().unwrap();
    assert_eq!(replies.len(), 2);
    for reply in &*replies {
        let AgentInput::ToolResult {
            content,
            is_error: false,
            ..
        } = reply
        else {
            panic!("expected a scoped original");
        };
        assert_eq!(serde_json::from_str::<Value>(content).unwrap(), expected);
    }
}

#[tokio::test]
async fn pending_review_revalidates_memory_before_sending_a_check_result() {
    use crate::llm::agent_evidence::fixture::{finish, Script};
    use crate::qa::{AcceptanceEvidence, QualityGate, ReviewContext};
    use polaris_plugin_sdk::agent::AgentEvent::Text;

    let (dir, service, task) = setup().await;
    let store = &service.store;
    let source = store.memory_evidence(task, "user_statement", "rust memory recall").await.unwrap();
    let mut rule = record(dir.path().to_str().unwrap(), source.id);
    rule.content = "Review the rust memory recall index.".into();
    rule.purpose = Some(MemoryPurpose::UserPreference);
    rule.paths.clear();
    store.memory_commit(rule, 0, "user", "fixture").await.unwrap();

    let script = Script::new(vec![vec![
        Text(r#"{"run_check":{"command":"probe","intent":"verify the index"}}"#.into()),
        finish(),
        Text(r#"{"passed":true,"reason":"verified"}"#.into()),
        finish(),
    ]]);
    let quality = AgentId::new();
    let wrapped = service.client(script.clone(), task, AgentRole::QualityGate, quality);
    let model = ModelId::new("quality-reviewer");
    let gate = QualityGate::new(wrapped, model.clone(), store.clone(), quality);
    let subject = Some(AgentId::new());
    let outputs = ["project evidence".to_owned()];
    let dod = Verification::default();
    let evidence = || AcceptanceEvidence {
        subject,
        goal: "rust memory recall",
        dod: &dod,
        proposal: "candidate",
        workspace_changes: None,
        tool_output: &outputs,
        events: &[],
    };
    let context = || Some(ReviewContext {
        root_delivery: false,
        model: &model, workspace: dir.path(), task_tokens_left: None,
        information_need: "rust memory recall", review_reasons: &[], accepted: None,
        preferred_language: None,
        prior_published: &[],
    });
    let mut pending = None;
    gate.evaluate_at(task, evidence(), &[], context(), &mut pending).await.unwrap();
    assert!(script.assignments.lock().unwrap()[0].goal.contains("Review the rust memory recall index."));
    store.set_memory_task_enabled(task, false).await.unwrap();
    let checks = [crate::CheckResult {
        command: "probe".into(),
        review_intent: Some("verify the index".into()),
        stdout: "index result".into(),
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    }];
    let (step, _) = gate.evaluate_at(task, evidence(), &checks, context(), &mut pending).await.unwrap();
    assert!(matches!(step, crate::qa::ReviewStep::Verdict(verdict) if verdict.passed));
    assert_eq!(script.replies.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn closed_agent_chat_rebuilds_the_roles_visible_history_and_honors_memory_opt_out() {
    use crate::chat::{
        persistent_reply_client, respond_pending_with_context, ReplyContext, UserMessage,
    };
    use crate::llm::agent_evidence::fixture::{finish, Script};
    use polaris_core::{
        ChatQuote, ChatQuoteSource, DeliveryStatus, ImageAttachment, ImageMime, ReasoningEffort,
    };
    use polaris_plugin_sdk::agent::AgentEvent::Text;
    let (dir, service, earlier) = setup().await;
    let store = &service.store;
    let project = dir.path().to_str().unwrap();
    let source = store
        .memory_evidence(earlier, "user_statement", "popover")
        .await
        .unwrap();
    let mut rule = record(project, source.id);
    rule.title = "popover layout".into();
    rule.content = "Measure the anchor separately.".into();
    rule.purpose = Some(MemoryPurpose::UserPreference);
    rule.paths.clear();
    store
        .memory_commit(rule, 0, "user", "fixture")
        .await
        .unwrap();
    let task = store
        .queue_task("private-parent-goal".into(), project, true)
        .await
        .unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    let worker = AgentId::new();
    let sibling = AgentId::new();
    for (id, instruction) in [
        (worker, "member-only assignment"),
        (sibling, "sibling-only assignment"),
    ] {
        store
            .put_agent(&AgentNode {
                id,
                parent_id: Some(root.id),
                role: AgentRole::Executor,
                instruction: instruction.into(),
                ..root.clone()
            })
            .await
            .unwrap();
    }
    store
        .set_task_status(task, TaskStatus::Succeeded)
        .await
        .unwrap();
    let original = store
        .role_message(
            task,
            worker,
            vec![],
            ChatKind::Tool,
            "viewport measured at 318px".into(),
            None,
        )
        .await
        .unwrap();
    let image = ImageAttachment { mime: ImageMime::Png, data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".into() };
    let send = |recipient, text: &str| UserMessage {
        task,
        id: Uuid::new_v4(),
        content: text.to_owned(),
        recipients: vec![recipient],
        private: true,
        broadcast: false,
        confirmation: None,
        quote: None,
        images: vec![],
        files: Vec::new(),
    };
    store
        .submit_user_message(send(sibling, "popover sibling-only message"))
        .await
        .unwrap();
    let script = Script::new(vec![
        vec![Text("```JSON\n{\"reply\":\"318px confirmed\",\"handoffs\":[]}\n```".into()), finish()],
        vec![Text(r#"{"reply":"Resume execution to edit.","handoffs":[],"blocked_reason":"This chat cannot edit."}"#.into()),finish()],
    ]);
    let selected = ModelId::new("agent").with_effort(ReasoningEffort::new("extra").unwrap());
    let binding = persistent_reply_client(store, task, worker, script.clone());
    for (index, text) in ["popover layout explanation", "edit popover layout"]
        .iter()
        .enumerate()
    {
        let mut request = send(worker, text);
        if index == 0 {
            request.images.push(image.clone());
            request.quote = Some(ChatQuote {
                source: ChatQuoteSource::Message {
                    message_id: original.id,
                },
                text: "318px".into(),
            });
        } else {
            store.set_memory_task_enabled(task, false).await.unwrap();
        }
        let message = store.submit_user_message(request).await.unwrap();
        let (sent, usage) = respond_pending_with_context(
            store,
            task,
            worker,
            &binding,
            &selected,
            ReplyContext {
                memory: Some(&service),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(sent);
        assert_eq!(usage.total(), 43);
        let history = store.role_chat(task, worker).await.unwrap();
        let status = history
            .iter()
            .find(|m| m.id == message.id)
            .unwrap()
            .deliveries[0]
            .status;
        assert_eq!(
            status,
            if index == 0 {
                DeliveryStatus::Delivered
            } else {
                DeliveryStatus::Interrupted
            }
        );
        assert!(history.iter().any(|m| m.reply_to == Some(message.id)));
        assert!(store.pending_chat(task, worker).await.unwrap().is_none());
    }
    let assignments = script.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 2);
    assert!(assignments[0].goal.contains("Measure the anchor"));
    assert!(!assignments[1].goal.contains("Measure the anchor"));
    assert!(assignments[0].goal.contains("viewport measured at 318px"));
    assert!(assignments[1].goal.contains("318px confirmed"));
    for assignment in &*assignments {
        assert_eq!(assignment.model, selected);
        assert!(assignment.tools.is_empty());
        assert_eq!(assignment.images.as_slice(), std::slice::from_ref(&image));
        assert!(assignment.goal.contains("member-only assignment"));
        assert!(assignment.goal.contains("popover layout explanation"));
        assert!(!assignment.goal.contains("sibling-only"));
        assert!(!assignment.goal.contains(&sibling.to_string()));
        assert!(!assignment.goal.contains("private-parent-goal"));
    }
}
