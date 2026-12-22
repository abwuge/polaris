use super::*;
use crate::memory::decision::PREFIX;

async fn send(
    memory: &MemoryEnricher,
    input: LlmRequest,
    cursor: &BTreeMap<String, Value>,
    frame: crate::acquisition::Frame,
) -> (LlmRequest, BTreeMap<String, Value>, Option<&'static str>) {
    let (result, _, _) = crate::acquisition::FRAME
        .scope(
            frame,
            memory.with_context(input, cursor, |request, staged, revoked, _| async move {
                Ok(((request, staged, revoked), false))
            }),
        )
        .await
        .unwrap();
    result
}
fn page(request: &LlmRequest) -> Option<Value> {
    request
        .messages
        .iter()
        .find_map(|m| m.content.strip_prefix(PREFIX))
        .map(|p| serde_json::from_str(p).unwrap())
}

#[tokio::test]
async fn decision_page_uses_one_role_input_and_retires_even_without_optional_room() {
    let (tmp, service, seed) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let current = task(&service, project).await;
    let origin = service
        .store
        .queue_task("historical source".into(), project, true)
        .await
        .unwrap();
    let actor = service.store.agents(origin).await.unwrap().remove(0);
    service
        .store
        .submit_user_message(crate::chat::UserMessage {
            task: origin,
            id: Uuid::new_v4(),
            content: "orchid quartz PRIVATE-ONLY".into(),
            recipients: vec![actor.id],
            broadcast: false,
            private: true,
            confirmation: None,
            quote: None,
            images: vec![],
            files: Vec::new(),
        })
        .await
        .unwrap();
    let source = service
        .store
        .memory_evidence(seed, "tool_observation", "public fixture")
        .await
        .unwrap()
        .id;
    let mut history = record(project, source.clone());
    history.content = "orchid quartz PUBLIC-QUOTE".into();
    history.title = "Orchid receipt".into();
    history.paths.clear();
    history.status = "conflict".into();
    let history = service
        .store
        .memory_commit(history, 0, "user", "fixture")
        .await
        .unwrap()
        .after;
    let role = MemoryEnricher::new(
        service.clone(),
        current,
        AgentRole::Assistant,
        AgentId::new(),
    );
    let mut input = request();
    input.prompt_cache_key = Some("direct-test".into());
    input.messages[0].content = "orchid quartz".into();
    let signal = crate::acquisition::Frame {
        workspace: tmp.path().to_owned(),
        need: "orchid quartz".into(),
        decision_topic: Some("confirm orchid receipt".into()),
        decision_facts: Some("Only current evidence is known.".into()),
        ..Default::default()
    };
    let denied = crate::acquisition::FRAME
        .scope(
            signal.clone(),
            role.with_context(
                input.clone(),
                &BTreeMap::new(),
                |_: LlmRequest, _, _, _| async {
                    Err::<((), bool), _>(LlmError::Provider("fixture denies dispatch".into()))
                },
            ),
        )
        .await;
    assert!(denied.is_err());
    let receipts = service
        .store
        .usage_history(Some(project), 20)
        .await
        .unwrap();
    assert!(!receipts.iter().any(|r| r.task_id == current
        && r.packet
            .items
            .iter()
            .any(|i| i.reason.contains("已呈现供判断"))));
    let (initial, cursor, revoked) =
        send(&role, input.clone(), &BTreeMap::new(), signal.clone()).await;
    let receipts = service
        .store
        .usage_history(Some(project), 20)
        .await
        .unwrap();
    assert_eq!(
        receipts
            .iter()
            .filter(|r| r.task_id == current
                && r.packet
                    .items
                    .iter()
                    .any(|i| i.reason.contains("已呈现供判断") && i.memory_id == history.id))
            .count(),
        1
    );

    assert!(revoked.is_none());
    let evidence = page(&initial).unwrap();
    assert!(
        evidence.get("state").is_none(),
        "do not duplicate current context as history"
    );
    let candidates = evidence["candidates"].as_array().unwrap();
    assert!(candidates
        .iter()
        .any(|item| item["quotation"] == "orchid quartz PUBLIC-QUOTE"
            && item["status"] == "conflict"));
    assert!(!evidence.to_string().contains("PRIVATE-ONLY"));
    assert_eq!(
        initial
            .messages
            .iter()
            .filter(|m| m.content.contains("PUBLIC-QUOTE"))
            .count(),
        1
    );
    assert!(initial
        .system
        .as_ref()
        .unwrap()
        .contains("tentative or conflicting"));
    let stream = "memory:direct-test";
    assert!(role.authorized_cursor(&cursor[stream]).await.unwrap());

    let mut browsing = signal.clone();
    browsing.decision_topic = None;
    browsing.decision_facts = None;
    let lookup = crate::executor::MemoryLookup::Read {
        memory_id: history.id.clone(),
        version: history.version,
        offset: 0,
    };
    let (opened, cursor, _) = crate::executor::REQUESTED_MEMORY
        .scope(Some(lookup), send(&role, input.clone(), &cursor, browsing))
        .await;
    assert!(!opened
        .messages
        .iter()
        .any(|m| m.content.contains("candidate page is no longer active")));

    // Routine memory edits must not rewrite or invalidate previously sent input.
    let mut irrelevant = record(project, source);
    irrelevant.content = "Piano damper".into();
    service
        .store
        .memory_commit(irrelevant, 0, "user", "unrelated")
        .await
        .unwrap();
    assert!(role.authorized_cursor(&cursor[stream]).await.unwrap());
    let (repeat, cursor, revoked) = send(&role, input.clone(), &cursor, signal.clone()).await;
    assert!(
        page(&repeat).is_none() && revoked.is_none(),
        "one unchanged page per window"
    );
    let (new_decision, cursor, revoked) = send(
        &role,
        input.clone(),
        &cursor,
        crate::acquisition::Frame {
            decision_topic: Some("review the orchid receipt before another operation".into()),
            decision_facts: Some("A different observation, but still the orchid receipt.".into()),
            ..signal.clone()
        },
    )
    .await;
    assert!(
        page(&new_decision).is_none() && revoked.is_none()
            && !new_decision.messages.iter().any(|m| m.content.contains("candidate page is no longer active")),
        "a new query with the same eligible evidence must neither duplicate nor retire the page"
    );

    let (mut narrowed, snapshot, revoked) = send(
        &role,
        input.clone(),
        &cursor,
        crate::acquisition::Frame {
            decision_topic: None,
            decision_facts: None,
            task_tokens_left: Some(0),
            ..signal.clone()
        },
    )
    .await;
    assert!(page(&narrowed).is_none() && revoked.is_none());
    assert!(narrowed
        .messages
        .drain(..)
        .any(|m| m.content.contains("candidate page is no longer active")));
    assert!(role.authorized_cursor(&snapshot[stream]).await.unwrap());
    let mut hidden = history.clone();
    hidden.roles = vec![AgentRole::Executor];
    service
        .store
        .memory_commit(hidden, history.version, "user", "withdraw scope")
        .await
        .unwrap();
    assert!(!role.authorized_cursor(&snapshot[stream]).await.unwrap());
    let (next, _safe, revoked) = send(&role, input, &snapshot, signal).await;
    assert!(revoked.is_none());
    assert!(next
        .messages
        .iter()
        .all(|m| !m.content.contains("PUBLIC-QUOTE")));
}

#[test]
fn decision_page_counts_quoted_utf8_against_both_wire_limits() {
    let mut sample = record("/work", "source".into());
    sample.content = "引用 \"带引号\" \\\\ 和换行\n".repeat(3);
    let holder = decision::Current { agent: AgentId::new() };
    let page = holder
        .prepare(&[&sample], &HashMap::new(), Room::default())
        .unwrap();
    let encoded = serde_json::to_string(&page.message).unwrap();
    let room = Room {
        bytes: encoded.len() as u32,
        chars: encoded.chars().count() as u32,
    };
    assert!(holder.prepare(&[&sample], &HashMap::new(), room).is_some());
    assert!(holder
        .prepare(
            &[&sample],
            &HashMap::new(),
            Room {
                chars: room.chars - 1,
                ..room
            }
        )
        .is_none());
    assert!(holder
        .prepare(
            &[&sample],
            &HashMap::new(),
            Room {
                bytes: room.bytes - 1,
                ..room
            }
        )
        .is_none());
}

#[test]
fn candidate_identity_ignores_ranking_but_not_revisions() {
    let first = record("/work", "first".into());
    let second = record("/work", "second".into());
    let holder = decision::Current { agent: AgentId::new() };
    let make = |rows: &[&MemoryRecord]| holder.prepare(rows, &HashMap::new(), Room::default()).unwrap();
    let mut history = decision::History::default();
    history.append(&mut request(), Some(make(&[&first, &second])));
    assert!(history.active(&make(&[&second, &first])));
    let mut revised = first.clone();
    revised.version += 1;
    assert!(!history.active(&make(&[&revised, &second])));
    assert!(!history.active(&make(&[&second])));
}

#[tokio::test]
async fn delivery_feedback_follows_the_stage_even_without_a_shared_keyword_or_encoder() {
    let (tmp, service, _) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let store = &service.store;
    let origin = store.queue_task("earlier work".into(), project, true).await.unwrap();
    let root = store.agents(origin).await.unwrap()[0].id;
    let correction = "我每条对话都纠正你重启，你的记忆呢？";
    let source = Uuid::new_v4();
    store.role_message(origin, root, vec![], ChatKind::Delivery,
        "PRIVATE_FIXTURE_NOT_FOR_REPLAY".into(), None).await.unwrap();
    store.send_user_message(origin, source, correction.into(), vec![root], false, None).await.unwrap();
    assert!(store
        .capture_semantic_chat_correction(
            origin,
            root,
            source,
            &[(correction, "交付前务必重启服务并验证")],
        )
        .await
        .unwrap());
    store.send_user_message(origin, Uuid::new_v4(), "Project correction: unrelated convention".into(),
        vec![root], false, None).await.unwrap();
    store.set_task_status(origin, TaskStatus::Succeeded).await.unwrap();
    let current = store.queue_task("align toolbar".into(), project, true).await.unwrap();
    let mut input = request();
    input.prompt_cache_key = Some("delivery-fixture".into());
    input.messages[0].content = "align toolbar".into();
    let frame = crate::acquisition::Frame {
        workspace: tmp.path().to_owned(),
        need: "align toolbar".into(),
        decision_topic: Some("verify current result".into()),
        decision_facts: Some("reviewing the patch".into()),
        delivery: true,
        ..Default::default()
    };
    for kind in [AgentRole::Assistant, AgentRole::QualityGate, AgentRole::Executor] {
        let role = MemoryEnricher::new(service.clone(), current, kind, AgentId::new());
        let mut ordinary = frame.clone();
        ordinary.delivery = false;
        let (first, cursor, _) = send(&role, input.clone(), &BTreeMap::new(), ordinary).await;
        assert!(page(&first).is_none());
        let (review, cursor, _) = send(&role, input.clone(), &cursor, frame.clone()).await;
        let wire = serde_json::to_string(&review.response_input()).unwrap();
        assert_eq!(wire.contains(correction), kind != AgentRole::Executor, "{kind:?}");
        assert!(!wire.contains("unrelated convention"));
        assert!(!wire.contains("PRIVATE_FIXTURE_NOT_FOR_REPLAY"));
        if kind != AgentRole::Executor {
            assert_eq!(page(&review).unwrap()["candidates"][0]["source_ids"][0], source.to_string());
        }
        let (continued, _, _) = send(&role, input.clone(), &cursor, frame.clone()).await;
        assert!(page(&continued).is_none(), "unchanged page was sent twice");
    }
    let other = tempfile::tempdir().unwrap();
    let foreign = task(&service, other.path().to_str().unwrap()).await;
    for disabled in [foreign, current] {
        if disabled == current {
            store.set_memory_task_enabled(origin, false).await.unwrap();
        }
        let role = MemoryEnricher::new(service.clone(), disabled, AgentRole::Assistant, AgentId::new());
        let (review, _, _) = send(&role, input.clone(), &BTreeMap::new(), frame.clone()).await;
        assert!(page(&review).is_none());
    }
}

#[tokio::test]
async fn delivery_feedback_rechecks_source_opt_out_on_empty_continuations() {
    let (tmp, service, current) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let project_scope = scope(project);
    let store = &service.store;
    let origin = store
        .queue_task("earlier work".into(), project, true)
        .await
        .unwrap();
    let root = store.agents(origin).await.unwrap()[0].id;
    store
        .role_message(
            origin,
            root,
            vec![],
            ChatKind::Delivery,
            "Previous result".into(),
            None,
        )
        .await
        .unwrap();
    store
        .send_user_message(
            origin,
            Uuid::new_v4(),
            "项目纠正：务必重启并验证实例".into(),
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

    let mut input = request();
    input.prompt_cache_key = Some("delivery-continuations".into());
    input.messages.clear();
    let frame = crate::acquisition::Frame {
        workspace: tmp.path().to_owned(),
        need: "align toolbar".into(),
        delivery: true,
        ..Default::default()
    };
    for kind in [AgentRole::Assistant, AgentRole::QualityGate] {
        let role = MemoryEnricher::new(service.clone(), current, kind, AgentId::new());
        let mut cursor = BTreeMap::new();
        for enabled in [true, false, true, false, true] {
            store
                .set_memory_task_enabled(origin, enabled)
                .await
                .unwrap();
            let (next, updated, _) = send(&role, input.clone(), &cursor, frame.clone()).await;
            assert_eq!(page(&next).is_some(), enabled);
            let wire = serde_json::to_string(&next.response_input()).unwrap();
            assert_eq!(wire.contains("务必重启并验证实例"), enabled);
            assert_eq!(
                wire.contains("candidate page is no longer active"),
                !enabled
            );
            let epoch = service.recall_epoch(&project_scope).await.unwrap();
            store
                .set_memory_task_enabled(origin, enabled)
                .await
                .unwrap();
            assert_eq!(service.recall_epoch(&project_scope).await.unwrap(), epoch);
            let (repeated, unchanged, _) =
                send(&role, input.clone(), &updated, frame.clone()).await;
            assert!(
                repeated.messages.is_empty(),
                "unchanged continuation replayed evidence"
            );
            cursor = unchanged;
        }
    }
}
