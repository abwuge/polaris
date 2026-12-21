use std::sync::Arc;

use chrono::Utc;
use polaris_core::{
    AgentId, AgentNode, AgentRole, AgentStatus, AutonomousFeedbackKind as Action, AutonomousItem,
    AutonomousItemKind as Kind, AutonomousItemStatus as Status, ChatQuoteSource, TaskId,
    TaskStatus,
};
use polaris_runtime::{
    autonomous::{AutonomousTaskOptions, CardResponse},
    chat::UserMessage,
    llm::models::Models,
    memory::MemoryService,
    store::InitialImages,
    Store,
};
use polaris_server::{
    app::AppState,
    autonomous::{act_on_autonomous_item, resolve_autonomous_item},
    maintenance::Phase,
};
use uuid::Uuid;

struct Fixture {
    state: AppState,
    dir: tempfile::TempDir,
    task: TaskId,
}

impl Fixture {
    async fn new() -> Self {
        Self::in_workspace(false).await
    }

    async fn in_workspace(use_hub: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("state.db")).await.unwrap());
        let workspace = if use_hub {
            store.ensure_autonomous_hub_dir().await.unwrap()
        } else {
            dir.path().to_owned()
        };
        let task = store
            .queue_task("Review projects".into(), workspace.to_str().unwrap(), true)
            .await
            .unwrap();
        store
            .put_agent(&AgentNode {
                id: AgentId(Uuid::new_v4()),
                task_id: task,
                parent_id: None,
                role: AgentRole::Assistant,
                model_binding: None,
                title: String::new(),
                instruction: String::new(),
                verification: None,
                status: AgentStatus::Succeeded,
                wait_reason: None,
                wait_target: None,
                result: String::new(),
            })
            .await
            .unwrap();
        store
            .set_task_status(task, TaskStatus::Succeeded)
            .await
            .unwrap();
        let state = AppState {
            models: Arc::new(Models::new(store.clone(), vec![])),
            memory: MemoryService::new(store.clone(), dir.path().into()),
            tools: polaris_runtime::ToolRegistry::new(),
            store,
            plugins: None,
            login: Default::default(),
            pool: Default::default(),
            git_commits: Default::default(),
            global_tx: tokio::sync::broadcast::channel(16).0,
            token: "test".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };
        Self { state, dir, task }
    }

    async fn card(&self, kind: Kind, task_id: Option<TaskId>, key: &str) -> Uuid {
        let now = Utc::now();
        let item = AutonomousItem {
            id: Uuid::new_v4(),
            kind,
            status: Status::Active,
            workspace: Some(self.dir.path().to_string_lossy().into_owned()),
            task_id,
            title: key.into(),
            summary: "A proposal".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: Vec::new(),
            commit_sha: None,
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        self.state
            .store
            .put_autonomous_item_with_opportunity(&item, Some(key))
            .await
            .unwrap();
        item.id
    }

    async fn act(
        &self,
        id: Uuid,
        action: Action,
        note: &str,
        req: Uuid,
    ) -> anyhow::Result<Option<TaskId>> {
        let (_, started) =
            act_on_autonomous_item(&self.state, id, action, Some(note.into()), Some(req)).await?;
        Ok(started)
    }

    async fn reopen(&self) -> Store {
        Store::open(self.dir.path().join("state.db")).await.unwrap()
    }
}

#[tokio::test]
async fn project_questions_do_not_become_onboarding_conversations() {
    let f = Fixture::new().await;
    let store = &f.state.store;
    f.card(Kind::Ask, Some(f.task), "question").await;
    assert_eq!(store.latest_onboarding_task_id().await.unwrap(), None);
    let onboarding = store
        .create_submitted_autonomous_task_with_options(
            TaskId::new(),
            "intro",
            "Set preferences".into(),
            f.dir.path().to_str().unwrap(),
            true,
            false,
            TaskStatus::Running,
            InitialImages::Pasted(&[]),
            None,
            AutonomousTaskOptions {
                kind: Some(polaris_runtime::autonomous::AUTONOMOUS_KIND_ONBOARDING),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    f.card(Kind::Ask, Some(f.task), "newer project question")
        .await;
    assert_eq!(
        store.latest_onboarding_task_id().await.unwrap(),
        Some(onboarding)
    );
    store
        .set_task_status(onboarding, TaskStatus::Succeeded)
        .await
        .unwrap();
    store.set_task_archived(onboarding, true).await.unwrap();
    assert_eq!(store.latest_onboarding_task_id().await.unwrap(), None);
}

#[tokio::test]
async fn failed_actions_leave_the_original_card_available_after_reopening() {
    let f = Fixture::new().await;
    let preview = f.card(Kind::Preview, Some(f.task), "review").await;
    let ask = f.card(Kind::Ask, Some(f.task), "question").await;
    let done = f.card(Kind::Done, Some(f.task), "result").await;
    let standalone = f.card(Kind::Preview, None, "new task").await;
    let req = Uuid::new_v4();
    assert!(f.act(ask, Action::Reply, "  ", req).await.is_err());
    assert!(f.act(done, Action::Revert, "", req).await.is_err());
    // The fixture has no configured provider for a new task.
    assert!(f.act(standalone, Action::Accept, "yes", req).await.is_err());
    *f.state.pool.maintenance.admission().await = Phase::Draining;
    assert!(f.act(preview, Action::Accept, "choice", req).await.is_err());
    assert!(f.act(ask, Action::Reply, "answer", req).await.is_err());
    let reopened = f.reopen().await;
    assert!(reopened
        .list_recent_autonomous_feedback(0, 20)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        reopened.list_unread_autonomous_items().await.unwrap().len(),
        4
    );
    assert!(reopened.chat_messages(f.task).await.unwrap().is_empty());

    *f.state.pool.maintenance.admission().await = Phase::Open;
    let _pending = f.state.pool.chat_lock(f.task).await.lock_owned().await;
    assert_eq!(
        f.act(preview, Action::Accept, "choice", req).await.unwrap(),
        Some(f.task)
    );
    assert_eq!(reopened.chat_messages(f.task).await.unwrap().len(), 1);
}

#[tokio::test]
async fn simultaneous_replies_only_consume_their_own_opportunity_once() {
    let f = Fixture::in_workspace(true).await;
    let id = f.card(Kind::Ask, Some(f.task), "first").await;
    let sibling = f.card(Kind::Topic, Some(f.task), "other").await;
    let same = f.card(Kind::Ask, None, "first").await;
    // Keep the submitted message queued so this test needs no model.
    let _pending = f.state.pool.chat_lock(f.task).await.lock_owned().await;
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let (a, b) = tokio::join!(
        f.act(id, Action::Reply, "one", first),
        f.act(id, Action::Reply, "two", second),
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let (note, req) = if a.is_ok() {
        ("one", first)
    } else {
        ("two", second)
    };
    assert!(f.act(sibling, Action::Reply, note, req).await.is_err());
    assert_eq!(
        f.act(id, Action::Reply, note, req).await.unwrap(),
        Some(f.task)
    );
    assert!(f.act(id, Action::Reply, "different", req).await.is_err());
    assert!(f
        .act(id, Action::Dismiss, "", Uuid::new_v4())
        .await
        .is_err());
    let reopened = f.reopen().await;
    let messages = reopened.chat_messages(f.task).await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content, note);
    assert_eq!(
        messages[0].quote.as_ref().unwrap().source,
        ChatQuoteSource::AutonomousItem { item_id: id }
    );
    reopened
        .send_user_message(
            f.task,
            Uuid::new_v4(),
            "More detail about the first answer".into(),
            vec![],
            false,
            None,
        )
        .await
        .unwrap();
    let feedback = reopened
        .list_recent_autonomous_feedback(0, 20)
        .await
        .unwrap();
    assert_eq!(feedback.len(), 1);
    assert_eq!(feedback[0].opportunity_key.as_deref(), Some("first"));
    for handled in [id, same] {
        assert_eq!(
            reopened
                .get_autonomous_item(handled)
                .await
                .unwrap()
                .unwrap()
                .status,
            Status::Accepted
        );
    }
    let other = reopened
        .get_autonomous_item(sibling)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(other.status, Status::Active);
    assert!(other.unread);
}

#[tokio::test]
async fn identical_hub_answers_keep_the_clicked_card_and_project_after_reopening() {
    let f = Fixture::in_workspace(true).await;
    let store = &f.state.store;
    let _pending = f.state.pool.chat_lock(f.task).await.lock_owned().await;
    let first = f.card(Kind::Ask, Some(f.task), "first").await;
    let second = f.card(Kind::Ask, Some(f.task), "second").await;
    let requests = [Uuid::new_v4(), Uuid::new_v4()];
    for (id, project) in [(first, "alpha"), (second, "beta")] {
        let mut item = store.get_autonomous_item(id).await.unwrap().unwrap();
        let workspace = f.dir.path().join("private-dir").join(project);
        item.workspace = Some(workspace.to_string_lossy().into_owned());
        item.title = "核对回归结果？".into();
        item.summary = format!(
            "请核对 {} 的失败项。{}\nPRIVATE_INSTRUCTION",
            workspace.display(),
            "测".repeat(800)
        );
        item.preview_html = Some("<p>PRIVATE_MARKUP</p>".into());
        store.put_autonomous_item(&item).await.unwrap();
    }
    for (id, request) in [(first, requests[0]), (second, requests[1])] {
        assert_eq!(
            f.act(id, Action::Reply, "好", request).await.unwrap(),
            Some(f.task)
        );
    }
    let reopened = f.reopen().await;
    let messages = reopened.chat_messages(f.task).await.unwrap();
    assert_eq!(messages.len(), 2);
    for (index, (card, project)) in [(first, "alpha"), (second, "beta")].into_iter().enumerate() {
        let message = &messages[index];
        assert_eq!(message.content, "好");
        let quote = message.quote.as_ref().unwrap();
        assert_eq!(
            quote.source,
            ChatQuoteSource::AutonomousItem { item_id: card }
        );
        assert!(quote
            .text
            .starts_with(&format!("核对回归结果？ · {project}\n请核对 {project}")));
        assert!(quote.text.ends_with('…'));
        assert_eq!(
            quote.text.chars().count(),
            reopened.tuning().match_excerpt_chars as usize
        );
        assert!(!quote.text.contains("private-dir") && !quote.text.contains("PRIVATE_"));
        let replay = reopened
            .submit_card_message(
                CardResponse::Reply(card),
                f.task,
                requests[index],
                "好".into(),
            )
            .await
            .unwrap();
        assert_eq!(replay.quote, message.quote);
    }
    // Reusing a receipt must fail even if the other card is also accepted.
    for response in [CardResponse::Reply(second), CardResponse::Accept(first)] {
        assert!(reopened
            .submit_card_message(response, f.task, requests[0], "好".into())
            .await
            .is_err());
    }
    assert_eq!(reopened.chat_messages(f.task).await.unwrap().len(), 2);
    assert_eq!(
        reopened
            .list_recent_autonomous_feedback(0, 10)
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn card_redelivery_requires_the_failed_original_and_leaves_other_cards_open() {
    let f = Fixture::new().await;
    let store = &f.state.store;
    let first = f.card(Kind::Ask, Some(f.task), "first").await;
    let second = f.card(Kind::Ask, Some(f.task), "second").await;
    let other = store
        .queue_task("Other".into(), f.dir.path().to_str().unwrap(), true)
        .await
        .unwrap();
    let original = Uuid::new_v4();
    assert!(store
        .submit_card_message(CardResponse::Reply(first), other, original, "yes".into())
        .await
        .is_err());
    assert!(store.chat_messages(other).await.unwrap().is_empty());
    let message = store
        .submit_card_message(CardResponse::Reply(first), f.task, original, "yes".into())
        .await
        .unwrap();
    let retry = |task, text: &str, private, quote| UserMessage {
        task,
        id: Uuid::new_v4(),
        content: text.into(),
        recipients: message.recipients.clone(),
        broadcast: false,
        confirmation: None,
        private,
        quote,
        images: vec![],
        files: Vec::new(),
    };
    let exact = || retry(f.task, "yes", false, message.quote.clone());
    assert!(store.submit_user_message(exact()).await.is_err());
    store
        .finish_delivery(
            original,
            message.recipients[0],
            Some("interrupted connection"),
        )
        .await
        .unwrap();
    let mut forged = message.quote.clone();
    forged.as_mut().unwrap().text = "Other instructions".into();
    for bad in [
        retry(f.task, "yes", false, forged),
        retry(f.task, "yes", true, message.quote.clone()),
        retry(f.task, "no", false, message.quote.clone()),
        retry(other, "yes", false, message.quote.clone()),
    ] {
        assert!(store.submit_user_message(bad).await.is_err());
    }
    assert_eq!(
        store.submit_user_message(exact()).await.unwrap().quote,
        message.quote
    );
    assert!(store.submit_user_message(exact()).await.is_err());
    assert_eq!(
        store
            .get_autonomous_item(second)
            .await
            .unwrap()
            .unwrap()
            .status,
        Status::Active
    );
    assert_eq!(
        store
            .list_recent_autonomous_feedback(0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn private_chat_and_ambiguous_public_replies_leave_questions_open() {
    let f = Fixture::new().await;
    let store = &f.state.store;
    let id = f.card(Kind::Ask, Some(f.task), "one").await;
    let assistant = store.agents(f.task).await.unwrap()[0].id;
    store
        .submit_user_message(UserMessage {
            task: f.task,
            id: Uuid::new_v4(),
            content: "A private follow-up".into(),
            recipients: vec![assistant],
            broadcast: false,
            confirmation: None,
            private: true,
            quote: None,
            images: vec![],
            files: Vec::new(),
        })
        .await
        .unwrap();
    assert!(store.get_autonomous_item(id).await.unwrap().unwrap().unread);
    f.card(Kind::Ask, Some(f.task), "two").await;
    store
        .send_user_message(
            f.task,
            Uuid::new_v4(),
            "What is left?".into(),
            vec![],
            false,
            None,
        )
        .await
        .unwrap();
    let reopened = f.reopen().await;
    assert!(reopened
        .chat_messages(f.task)
        .await
        .unwrap()
        .iter()
        .all(|m| m.quote.is_none()));
    assert_eq!(
        reopened.list_unread_autonomous_items().await.unwrap().len(),
        2
    );
    assert!(reopened
        .list_recent_autonomous_feedback(0, 10)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_feedback_write_failure_rolls_back_the_task_ledger_and_message() {
    use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection};

    let f = Fixture::new().await;
    let store = &f.state.store;
    let card = f.card(Kind::Preview, None, "new").await;
    let ask = f.card(Kind::Ask, Some(f.task), "existing").await;
    let request = TaskId::new();
    let options = SqliteConnectOptions::new().filename(f.dir.path().join("state.db"));
    let mut db = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_feedback BEFORE INSERT ON autonomous_feedback
                 BEGIN SELECT RAISE(ABORT, 'feedback unavailable'); END",
    )
    .execute(&mut db)
    .await
    .unwrap();
    let submit = |id| {
        store.create_submitted_autonomous_task_with_options(
            id,
            "sig",
            "Apply the selected proposal".into(),
            f.dir.path().to_str().unwrap(),
            true,
            false,
            TaskStatus::Running,
            InitialImages::Pasted(&[]),
            None,
            AutonomousTaskOptions {
                response: Some(CardResponse::Accept(card)),
                ..Default::default()
            },
        )
    };
    let rejected = submit(request).await.unwrap_err();
    assert!(rejected.to_string().contains("feedback unavailable"));
    assert!(f
        .act(ask, Action::Reply, "yes", Uuid::new_v4())
        .await
        .is_err());
    assert!(store.chat_messages(f.task).await.unwrap().is_empty());
    assert!(store
        .submitted_task_digest(request, "sig")
        .await
        .unwrap()
        .is_none());
    assert_eq!(store.list_tasks().await.unwrap().len(), 1);
    assert_eq!(store.list_unread_autonomous_items().await.unwrap().len(), 2);
    sqlx::query("DROP TRIGGER refuse_feedback")
        .execute(&mut db)
        .await
        .unwrap();
    let created = submit(request).await.unwrap();
    assert_eq!(submit(request).await.unwrap(), created);
    assert!(submit(TaskId::new()).await.is_err());
    let reopened = f.reopen().await;
    assert_eq!(reopened.list_tasks().await.unwrap().len(), 2);
    assert_eq!(
        reopened
            .list_recent_autonomous_feedback(0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        reopened
            .get_autonomous_item(card)
            .await
            .unwrap()
            .unwrap()
            .status,
        Status::Accepted
    );
}

#[tokio::test]
async fn resolve_autonomous_item_closes_card_without_feedback_and_blocks_later_actions() {
    let f = Fixture::new().await;
    let card = f.card(Kind::Preview, Some(f.task), "obsolete-proposal").await;
    let mut rx = f.state.store.subscribe_autonomous_changed();

    let updated = resolve_autonomous_item(
        &f.state,
        card,
        "主线已落地相同改动".into(),
        Some("核对源码与提交记录确认完成".into()),
        Some("abcdef1".into()),
        Some(f.task),
    )
    .await
    .unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(1), rx.changed())
        .await
        .expect("resolve_autonomous_item should notify autonomous changes")
        .unwrap();

    assert_eq!(updated.status, Status::Superseded);
    assert!(!updated.unread);
    assert_eq!(
        updated.resolution.as_ref().unwrap().commit_sha.as_deref(),
        Some("abcdef1")
    );
    assert!(f
        .state
        .store
        .list_active_autonomous_items()
        .await
        .unwrap()
        .is_empty());
    assert!(f
        .state
        .store
        .list_recent_autonomous_feedback(0, 10)
        .await
        .unwrap()
        .is_empty());

    // Subsequent user actions or duplicate resolution are rejected cleanly.
    assert!(f
        .act(card, Action::Dismiss, "", Uuid::new_v4())
        .await
        .is_err());
    assert!(resolve_autonomous_item(
        &f.state,
        card,
        "重复收口".into(),
        Some("证据".into()),
        None,
        None,
    )
    .await
    .is_err());

    let reopened = f.reopen().await;
    let persisted = reopened.get_autonomous_item(card).await.unwrap().unwrap();
    assert_eq!(persisted.status, Status::Superseded);
    assert_eq!(persisted.resolution, updated.resolution);
    assert!(reopened
        .list_recent_autonomous_feedback(0, 10)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn accepting_preview_reuses_same_project_patrol_and_dispatches_cross_project_preview() {
    use polaris_core::ProviderProfile;
    use polaris_runtime::llm::{
        models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse,
    };

    #[derive(Clone, Default)]
    struct StubModel;

    #[async_trait::async_trait]
    impl ModelProvider for StubModel {
        fn protocols(&self) -> Vec<&str> {
            vec!["test"]
        }
        async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
            Ok(Arc::new(Self))
        }
    }

    #[async_trait::async_trait]
    impl LlmClient for StubModel {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            Ok(LlmResponse {
                text: r#"{"step":"done","summary":"Done."}"#.into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                replay: None,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let project_a = dir.path().join("project-a");
    let project_b = dir.path().join("project-b");
    std::fs::create_dir_all(&project_a).unwrap();
    std::fs::create_dir_all(&project_b).unwrap();
    let project_a_canon = std::fs::canonicalize(&project_a).unwrap();
    let project_b_canon = std::fs::canonicalize(&project_b).unwrap();

    #[cfg(unix)]
    let project_a_alias = {
        let link = dir.path().join("project-a-alias");
        std::os::unix::fs::symlink(&project_a_canon, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let project_a_alias = project_a_canon.clone();

    let store = Arc::new(Store::open(dir.path().join("state.db")).await.unwrap());
    store
        .put_provider(&ProviderProfile {
            id: "test".into(),
            name: "Test".into(),
            protocol: "test".into(),
            model_catalog_url: None,
            endpoint: String::new(),
            default_model: "main".into(),
        })
        .await
        .unwrap();

    // Direct-project patrol running in project A.
    let patrol_a = store
        .create_submitted_autonomous_task_with_options(
            TaskId::new(),
            "patrol-a",
            "[AUTONOMOUS_CYCLE]\nDirect patrol in project A".into(),
            &project_a_canon.to_string_lossy(),
            true,
            false,
            TaskStatus::Running,
            InitialImages::Pasted(&[]),
            None,
            AutonomousTaskOptions::global_patrol(None),
        )
        .await
        .unwrap();
    let mut root_a = store.agents(patrol_a).await.unwrap().remove(0);
    root_a.status = AgentStatus::Succeeded;
    store.put_agent(&root_a).await.unwrap();
    store
        .set_task_status(patrol_a, TaskStatus::Succeeded)
        .await
        .unwrap();

    let state = AppState {
        models: Arc::new(Models::new(store.clone(), vec![Arc::new(StubModel)])),
        memory: MemoryService::new(store.clone(), dir.path().into()),
        tools: polaris_runtime::ToolRegistry::new(),
        store: store.clone(),
        plugins: None,
        login: Default::default(),
        pool: Default::default(),
        git_commits: Default::default(),
        global_tx: tokio::sync::broadcast::channel(16).0,
        token: "test".into(),
        server_id: Uuid::new_v4(),
        server_version: "test".into(),
    };

    let now = Utc::now();
    // 1. Preview targeting the SAME project (via symlink alias) continues in patrol_a without nesting.
    let same_card = AutonomousItem {
        id: Uuid::new_v4(),
        kind: Kind::Preview,
        status: Status::Active,
        workspace: Some(project_a_alias.to_string_lossy().into_owned()),
        task_id: Some(patrol_a),
        title: "Same-project preview".into(),
        summary: "Apply directly in project A".into(),
        cost_summary: None,
        preview_artifact_id: None,
        preview_html: None,
        quick_replies: Vec::new(),
        commit_sha: None,
        resolution: None,
        unread: true,
        created_at: now,
        updated_at: now,
    };
    store
        .put_autonomous_item_with_opportunity(&same_card, Some("same-proj-preview"))
        .await
        .unwrap();

    let _hold_chat = state.pool.chat_lock(patrol_a).await.lock_owned().await;
    let (_, started_same) = act_on_autonomous_item(
        &state,
        same_card.id,
        Action::Accept,
        Some("Use option A".into()),
        Some(Uuid::new_v4()),
    )
    .await
    .unwrap();
    assert_eq!(started_same, Some(patrol_a));
    assert_eq!(store.list_tasks().await.unwrap().len(), 1);
    assert_eq!(store.chat_messages(patrol_a).await.unwrap().len(), 1);

    // 2. Preview targeting a DIFFERENT project (project B) dispatches a new task in project B.
    let cross_card = AutonomousItem {
        id: Uuid::new_v4(),
        kind: Kind::Preview,
        status: Status::Active,
        workspace: Some(project_b_canon.to_string_lossy().into_owned()),
        task_id: Some(patrol_a),
        title: "Cross-project preview".into(),
        summary: "Apply in project B".into(),
        cost_summary: None,
        preview_artifact_id: None,
        preview_html: None,
        quick_replies: Vec::new(),
        commit_sha: None,
        resolution: None,
        unread: true,
        created_at: now,
        updated_at: now,
    };
    store
        .put_autonomous_item_with_opportunity(&cross_card, Some("cross-proj-preview"))
        .await
        .unwrap();

    let (_, started_cross) = act_on_autonomous_item(
        &state,
        cross_card.id,
        Action::Accept,
        Some("Use option B".into()),
        Some(Uuid::new_v4()),
    )
    .await
    .unwrap();
    let cross_task_id = started_cross.expect("cross-project preview should start a task");
    assert_ne!(cross_task_id, patrol_a);
    let (_, cross_ws) = store.get_task(cross_task_id).await.unwrap();
    assert_eq!(
        std::fs::canonicalize(&cross_ws).unwrap(),
        project_b_canon
    );
    assert_eq!(store.list_tasks().await.unwrap().len(), 2);
}
