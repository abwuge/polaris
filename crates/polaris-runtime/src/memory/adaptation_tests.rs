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
            files: Vec::new(),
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
    let later = now + TimeDelta::days(500);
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
    // Dormant repo (0 subsequent tasks, 0 inapplicable feedback): active
    // UserPreference stays protected by the dormancy floor even after years.
    assert!(profile(&m, &strong.id).await.dormant_protected);
    assert!(m.fade_at(now + TimeDelta::days(5000)).await.unwrap());
    assert_eq!(
        m.store.memory_record(&strong.id).await.unwrap().status,
        "active"
    );
    // Once activity resumes in the same workspace, dormancy protection lifts
    // and prolonged unreinforced activity + time eventually retires it.
    let resumed = task(&m, project).await;
    idle(&m).await;
    assert!(!profile(&m, &strong.id).await.dormant_protected);
    assert_eq!(profile(&m, &strong.id).await.subsequent_tasks, 1);
    let _ = resumed;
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
    assert!(supported.half_life_tasks > initial.half_life_tasks);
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
    let eroded = profile(&m, &item.id).await;
    assert_eq!(eroded.last_supported_at, initial.last_supported_at);
    assert_eq!(eroded.inapplicable_tasks, 1);
    assert!(eroded.resistance < initial.resistance * 0.8);
    changed.content = "reversed decision".into();
    m.store
        .memory_commit(changed, 2, "user", "change")
        .await
        .unwrap();
    m.store
        .memory_usage_feedback(&receipt.id, &item.id, "correct", "")
        .await
        .unwrap();
    let reset = profile(&m, &item.id).await;
    assert_eq!(reset.independent_tasks, 0);
    assert_eq!(reset.inapplicable_tasks, 0);
    let history = m.store.memory_history(&item.id, None).await.unwrap().0;
    assert!(history[0].stability.is_some());
    assert!(history[1..].iter().all(|h| h.stability.is_none()));
}

fn revision(
    item: &MemoryRecord,
    evidence: &MemoryEvidence,
    intent: RevisionIntent,
) -> MemoryProposal {
    MemoryProposal {
        action: "update".into(),
        revision: intent,
        purpose: Some(MemoryPurpose::UserPreference),
        title: "项目交付".into(),
        content: "交付时只生成包。".into(),
        expected_version: item.version,
        memory_id: item.id.clone(),
        source_ids: vec![evidence.id.clone()],
        evidence_quote: evidence.content.clone(),
        confidence: 1.,
        reason: "同一项目的交付方式".into(),
        ..Default::default()
    }
}

async fn submit(
    m: &MemoryService,
    task: TaskId,
    project: &str,
    p: MemoryProposal,
    existing: &[MemoryRecord],
) {
    m.commit_reflection(
        task,
        project,
        vec![p],
        existing,
        reflection::EvidenceProgress::Batch {
            through: None,
            resume: None,
        },
    )
    .await
    .unwrap();
}

async fn preference(m: &MemoryService, project: &str) -> MemoryRecord {
    let mut r = record(project, String::new());
    r.source_ids.clear();
    r.confidence = 1.0;
    r.purpose = Some(MemoryPurpose::UserPreference);
    r.content = "交付时平滑重启。".into();
    m.store
        .memory_commit(r, 0, "user", "initial")
        .await
        .unwrap()
        .after
}

async fn backdate(m: &MemoryService, id: &str, days: i64) {
    let then = (Utc::now() - TimeDelta::days(days)).to_rfc3339();
    sqlx::query("UPDATE memory_records SET body=json_set(body,'$.created_at',?,'$.updated_at',?) WHERE id=?")
        .bind(&then).bind(&then).bind(id).execute(&m.store.pool).await.unwrap();
    sqlx::query("UPDATE memory_revisions SET body=json_set(body,'$.created_at',?,'$.record.created_at',?,'$.record.updated_at',?) WHERE memory_id=?")
        .bind(&then).bind(&then).bind(&then).bind(id).execute(&m.store.pool).await.unwrap();
}

struct Review {
    proposal: MemoryProposal,
    private: String,
}
#[async_trait::async_trait]
impl LlmClient for Review {
    async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        let body = &request.messages[1].content;
        assert!(
            body.contains(&self.proposal.memory_id),
            "existing preference never reached reflection"
        );
        assert!(!body.contains(&self.private));
        assert!(!body.contains("private-canary"));
        assert!(request.system.unwrap().contains("temporary exceptions"));
        Ok(LlmResponse {
            text: json!({"changes":[&self.proposal]}).to_string(),
            tool_calls: vec![],
            replay: None,
            usage: TokenUsage::default(),
        })
    }
}

#[tokio::test]
async fn reflection_revises_a_chat_correction_without_disclosing_private_or_replaying_stale_evidence(
) {
    let (tmp, m, first) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let origin = m
        .store
        .queue_task("chat".into(), project, true)
        .await
        .unwrap();
    let item = correction(&m, origin, "完成交付时，请平滑重启并验装。", false).await;
    let mut private = correction(&m, origin, "private-canary", true).await;
    private.roles.clear(); // The frozen source still restricts disclosure.
    let hidden = m
        .store
        .memory_commit(private, 1, "user", "edit")
        .await
        .unwrap()
        .after;
    let stale = m
        .store
        .memory_evidence(first, "user_statement", "旧的要求仍然适用")
        .await
        .unwrap();
    let quoted = "今后仅生成安装包，留给我决定何时生效。";
    let source = m
        .store
        .memory_evidence(first, "user_statement", quoted)
        .await
        .unwrap();
    let mut p = revision(&item, &source, RevisionIntent::Correction);
    p.content = quoted.into();
    m.store.memory_enqueue(first).await.unwrap();
    let model = Arc::new(Review {
        proposal: p,
        private: hidden.id.clone(),
    });
    assert!(m
        .process_next_job(Some((model, ModelId::from("test"))))
        .await
        .unwrap());
    let revised = m.store.memory_record(&item.id).await.unwrap();
    assert_eq!(revised.version, 2);
    assert_eq!(revised.content, quoted);
    assert!(revised.source_ids.contains(&source.id));
    assert!(revised.source_ids.contains(&item.source_ids[0]));
    submit(
        &m,
        first,
        project,
        revision(&revised, &stale, RevisionIntent::Correction),
        &[],
    )
    .await;
    assert_eq!(m.store.memory_record(&item.id).await.unwrap().version, 2);
    let history = m.store.memory_history(&item.id, None).await.unwrap().0;
    assert!(history[0].reason.contains("变更门槛"));
    assert_eq!(history[1].record.content, item.content);
}

#[tokio::test]
async fn a_weak_challenge_needs_aging_or_independent_corroboration_not_retries() {
    let (tmp, m, first) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let item = preference(&m, project).await;
    let independent = task(&m, project).await;
    let decisive = task(&m, project).await;
    for (i, t) in [first, first, first, independent, decisive]
        .into_iter()
        .enumerate()
    {
        let source = m
            .store
            .memory_evidence(
                t,
                "user_statement",
                &format!("现在一般只需要打包了，示例 {i}"),
            )
            .await
            .unwrap();
        let p = revision(&item, &source, RevisionIntent::Ongoing);
        submit(&m, t, project, p.clone(), &[]).await;
        if t != decisive {
            submit(&m, t, project, p, &[]).await;
            assert_eq!(m.store.memory_record(&item.id).await.unwrap().version, 1);
        }
    }
    let updated = m.store.memory_record(&item.id).await.unwrap();
    assert_eq!(updated.version, 2);
    assert_eq!(profile(&m, &item.id).await.independent_tasks, 3);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_challenges")
            .fetch_one(&m.store.pool)
            .await
            .unwrap(),
        0
    );
    let aged = preference(&m, project).await;
    backdate(&m, &aged.id, 90).await;
    // Active project cadence (~65 subsequent tasks in 90 days) softens the
    // preference smoothly without waiting 370 calendar days.
    for _ in 0..62 {
        task(&m, project).await;
    }
    let exception = m
        .store
        .memory_evidence(first, "user_statement", "这轮只打包")
        .await
        .unwrap();
    for intent in [RevisionIntent::Exception, RevisionIntent::Observation] {
        submit(&m, first, project, revision(&aged, &exception, intent), &[]).await;
    }
    assert_eq!(m.store.memory_record(&aged.id).await.unwrap().version, 1);
    let fresh = m
        .store
        .memory_evidence(first, "user_statement", "现在一般只需要打包了")
        .await
        .unwrap();
    submit(
        &m,
        first,
        project,
        revision(&aged, &fresh, RevisionIntent::Ongoing),
        &[],
    )
    .await;
    assert_eq!(m.store.memory_record(&aged.id).await.unwrap().version, 2);
}

#[tokio::test]
async fn a_quote_and_the_original_authority_are_required_even_for_retirement_or_supersession() {
    let (tmp, m, first) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let item = preference(&m, project).await;
    backdate(&m, &item.id, 1100).await;
    let observed = m
        .store
        .memory_evidence(first, "tool_observation", "switch to packaging")
        .await
        .unwrap();
    for action in ["archive", "update", "create"] {
        let mut p = revision(&item, &observed, RevisionIntent::Correction);
        p.purpose = Some(MemoryPurpose::DesignDecision);
        p.action = action.into();
        if action == "create" {
            p.memory_id.clear();
            p.expected_version = 0;
            p.supersedes.push(item.id.clone());
        }
        submit(&m, first, project, p, std::slice::from_ref(&item)).await;
        assert_eq!(m.store.memory_records(None).await.unwrap().len(), 1);
        assert_eq!(m.store.memory_record(&item.id).await.unwrap().version, 1);
    }
    let user = m
        .store
        .memory_evidence(first, "user_statement", "以后作废原规则")
        .await
        .unwrap();
    let mut p = revision(&item, &user, RevisionIntent::Correction);
    p.action = "archive".into();
    p.purpose = None;
    p.evidence_quote = "invented".into();
    submit(&m, first, project, p.clone(), &[]).await;
    assert_eq!(m.store.memory_record(&item.id).await.unwrap().version, 1);
    p.evidence_quote = user.content.clone();
    submit(&m, first, project, p, &[]).await;
    assert_eq!(
        m.store.memory_record(&item.id).await.unwrap().status,
        "archived"
    );
}

struct Consolidate(serde_json::Value);
#[async_trait::async_trait]
impl LlmClient for Consolidate {
    async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        let payload = &request.messages[0].content;
        assert!(
            !self.0.is_null(),
            "private or unrelated context reached consolidation"
        );
        assert!(payload.contains("project_chat_correction"));
        assert!(!payload.contains("private-canary"));
        assert!(request.system.unwrap().contains("supersede"));
        Ok(LlmResponse {
            tool_calls: vec![],
            replay: None,
            text: self.0.to_string(),
            usage: TokenUsage::default(),
        })
    }
}

#[tokio::test]
async fn consolidation_only_gives_precedence_to_a_newer_witnessed_same_scope_reversal() {
    for case in [
        "valid",
        "manual",
        "backwards",
        "exception",
        "wrong_source",
        "invented",
        "merge",
        "conflict",
    ] {
        let (tmp, m, _) = setup().await;
        let project = tmp.path().to_str().unwrap();
        let origin = m
            .store
            .queue_task("chat".into(), project, true)
            .await
            .unwrap();
        let old = if case == "manual" {
            preference(&m, project).await
        } else {
            correction(&m, origin, "安装后默认平滑重启。", false).await
        };
        let next_task = m
            .store
            .queue_task("next".into(), project, true)
            .await
            .unwrap();
        let new = correction(&m, next_task, "以后我自己重启，安装完成后告诉我。", false).await;
        idle(&m).await;
        let (target, other) = if case == "backwards" {
            (&old, &new)
        } else {
            (&new, &old)
        };
        let source = if case == "wrong_source" {
            &other.source_ids[0]
        } else {
            &target.source_ids[0]
        };
        let answer = json!({
            "action": if matches!(case, "conflict" | "merge") { case } else { "supersede" },
            "target": target.id,
            "other": other.id,
            "source_id": source,
            "revision": if case == "exception" { "exception" } else { "correction" },
            "evidence_quote": if case == "invented" { "made up" } else { target.content.as_str() },
            "reason": "现在由用户自己重启",
        });
        let model = Arc::new(Consolidate(answer));
        assert!(
            m.dream_once(Some((model, ModelId::new("test"))))
                .await
                .unwrap(),
            "{case}"
        );
        let history = m.snapshot(None, None).await.unwrap();
        assert!(
            history
                .jobs
                .iter()
                .any(|j| j.id == "dreaming" && j.status == "completed"),
            "{case}"
        );
        assert_eq!(history.records.len(), 2);
        let after = m.store.memory_record(&new.id).await.unwrap();
        assert_eq!(after.source_ids, new.source_ids);
        assert_eq!(after.content, new.content);
        assert_eq!(m.store.memory_record(&old.id).await.unwrap().version, 1);
        if matches!(case, "valid" | "manual") {
            assert_eq!(after.supersedes, std::slice::from_ref(&old.id), "{case}");
            assert_eq!(profile(&m, &after.id).await.independent_tasks, 1);
            let next = task(&m, project).await;
            let usage = m
                .compose(next, AgentRole::Executor, "安装后谁重启？")
                .await
                .unwrap();
            assert!(usage.packet.items.iter().any(|i| i.memory_id == new.id));
            assert!(!usage.packet.items.iter().any(|i| i.memory_id == old.id));
            let change = history
                .changes
                .iter()
                .find(|c| c.actor == "dreaming")
                .unwrap();
            let undo = m
                .store
                .memory_undo(&change.id, after.version)
                .await
                .unwrap();
            assert!(undo.after.supersedes.is_empty());
        } else {
            assert_eq!(after.version, 1, "{case}");
        }
    }
}

#[tokio::test]
async fn consolidation_preserves_frozen_project_and_private_disclosure_after_metadata_edits() {
    let (tmp, m, _) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let origin = m
        .store
        .queue_task("chat".into(), project, true)
        .await
        .unwrap();
    correction(&m, origin, "安装后默认平滑重启。", false).await;
    let mut private = correction(&m, origin, "private-canary", true).await;
    private.roles.clear();
    m.store
        .memory_commit(private, 1, "user", "fixture")
        .await
        .unwrap();
    let foreign = tempfile::tempdir().unwrap();
    let elsewhere = m
        .store
        .queue_task("other".into(), foreign.path().to_str().unwrap(), true)
        .await
        .unwrap();
    let mut moved = correction(&m, elsewhere, "安装后默认平滑重启。", false).await;
    moved.scope = project.into();
    m.store
        .memory_commit(moved, 1, "user", "fixture")
        .await
        .unwrap();
    idle(&m).await;
    for _ in 0..4 {
        assert!(!m
            .dream_once(Some((
                Arc::new(Consolidate(Value::Null)),
                ModelId::new("test")
            )))
            .await
            .unwrap());
    }
}

#[tokio::test]
async fn queued_reflection_uses_observation_order_not_the_time_the_queue_drains() {
    let (tmp, m, t) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let first = m
        .store
        .memory_evidence(t, "user_statement", "交付时平滑重启")
        .await
        .unwrap();
    let next_task = task(&m, project).await;
    let reversal = m
        .store
        .memory_evidence(next_task, "user_statement", "以后仅给我安装包")
        .await
        .unwrap();
    // Both statements arrived before reflection started.
    let mut item = record(project, first.id.clone());
    item.content = first.content.clone();
    item.purpose = Some(MemoryPurpose::UserPreference);
    let item = m
        .store
        .memory_commit(item, 0, "agent", "delayed job")
        .await
        .unwrap()
        .after;
    assert_eq!(
        profile(&m, &item.id).await.last_supported_at,
        first.created_at
    );
    let proposed = revision(&item, &reversal, RevisionIntent::Correction);
    submit(&m, next_task, project, proposed, &[]).await;
    let changed = m.store.memory_record(&item.id).await.unwrap();
    assert_eq!(changed.version, 2);
    assert!(changed.content.contains(&reversal.content));
    assert!(changed.content.contains("Retrieval description:"));
    assert_eq!(
        profile(&m, &item.id).await.last_supported_at,
        reversal.created_at
    );
    // A later manual change is itself a new observation; a stale proposal
    // must not beat it even if maintenance retries the task.
    let mut manual = changed.clone();
    manual.content = "以后交付压缩包".into();
    let manual = m
        .store
        .memory_commit(manual, 2, "user", "edit")
        .await
        .unwrap()
        .after;
    submit(
        &m,
        next_task,
        project,
        revision(&manual, &reversal, RevisionIntent::Correction),
        &[],
    )
    .await;
    assert_eq!(m.store.memory_record(&item.id).await.unwrap().version, 3);
}

#[tokio::test]
async fn different_challenges_and_withdrawn_evidence_do_not_vote_together() {
    let (tmp, m, first) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let item = preference(&m, project).await;
    for i in 0..4 {
        let t = if i == 0 {
            first
        } else {
            task(&m, project).await
        };
        let source = m
            .store
            .memory_evidence(t, "user_statement", &format!("项目交付惯例 {i}"))
            .await
            .unwrap();
        let mut p = revision(&item, &source, RevisionIntent::Ongoing);
        if i == 1 {
            p.content = "交付时只提交源码。".into();
        }
        submit(&m, t, project, p, &[]).await;
        if i == 0 {
            m.store.set_memory_task_enabled(t, false).await.unwrap();
        }
    }
    assert_eq!(m.store.memory_record(&item.id).await.unwrap().version, 1);
    let t = task(&m, project).await;
    let source = m
        .store
        .memory_evidence(t, "user_statement", "维持原来的重启方式")
        .await
        .unwrap();
    let mut p = revision(&item, &source, RevisionIntent::Confirmation);
    p.content = "A confirmation must never replace the text.".into();
    submit(&m, t, project, p, &[]).await;
    let confirmed = m.store.memory_record(&item.id).await.unwrap();
    assert_eq!(confirmed.content, item.content);
    assert_eq!(confirmed.source_ids, [source.id]);
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_challenges")
        .fetch_one(&m.store.pool)
        .await
        .unwrap();
    assert_eq!(pending, 0);
}

#[tokio::test]
async fn repeated_public_statements_reinforce_the_rule_without_copying_chat_evidence() {
    let (tmp, m, _) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let first = m
        .store
        .queue_task("first".into(), project, true)
        .await
        .unwrap();
    let second = m
        .store
        .queue_task("second".into(), project, true)
        .await
        .unwrap();
    let rule = "默认平滑重启，并验证安装的版本。";
    let a = correction(&m, first, rule, false).await;
    let b = correction(&m, second, rule, false).await;
    let initial = profile(&m, &a.id).await;
    let repeated = profile(&m, &b.id).await;
    idle(&m).await;
    let answer = json!({"action":"merge", "target":a.id, "other":b.id, "reason":"同一规则在独立任务中被重申"});
    assert!(m
        .dream_once(Some((Arc::new(Consolidate(answer)), ModelId::new("test"))))
        .await
        .unwrap());
    let after = m.store.memory_record(&a.id).await.unwrap();
    assert_eq!(after.supersedes, std::slice::from_ref(&b.id));
    assert_eq!(after.source_ids, a.source_ids);
    let reinforced = profile(&m, &a.id).await;
    assert_eq!(reinforced.independent_tasks, 2);
    assert_eq!(reinforced.last_supported_at, repeated.last_supported_at);
    assert!(reinforced.half_life_days > initial.half_life_days);
    m.store
        .set_memory_task_enabled(second, false)
        .await
        .unwrap();
    assert_eq!(profile(&m, &a.id).await.independent_tasks, 1);
    m.store.set_memory_task_enabled(second, true).await.unwrap();
    assert_eq!(profile(&m, &a.id).await.independent_tasks, 2);
    let changes = m.snapshot(None, None).await.unwrap().changes;
    let change = changes.iter().find(|c| c.actor == "dreaming").unwrap();
    m.store
        .memory_undo(&change.id, after.version)
        .await
        .unwrap();
    assert_eq!(profile(&m, &a.id).await.independent_tasks, 1);
}

#[tokio::test]
async fn hot_repo_activity_clock_metabolizes_navigation_and_isolates_workspaces() {
    let (tmp_a, m, t_a) = setup().await;
    let project_a = tmp_a.path().to_str().unwrap();
    let tmp_b = tempfile::tempdir().unwrap();
    let project_b = tmp_b.path().to_str().unwrap();
    let t_b = task(&m, project_b).await;

    let src_a = m
        .store
        .memory_evidence(t_a, "tool_observation", "nav a")
        .await
        .unwrap();
    let mut nav_a = record(project_a, src_a.id.clone());
    nav_a.purpose = Some(MemoryPurpose::SourceNavigation);
    nav_a.confidence = 0.8;
    let nav_a = m
        .store
        .memory_commit(nav_a, 0, "agent", "nav-a")
        .await
        .unwrap()
        .after;

    let src_b = m
        .store
        .memory_evidence(t_b, "tool_observation", "nav b")
        .await
        .unwrap();
    let mut nav_b = record(project_b, src_b.id);
    nav_b.purpose = Some(MemoryPurpose::SourceNavigation);
    nav_b.confidence = 0.8;
    let nav_b = m
        .store
        .memory_commit(nav_b, 0, "agent", "nav-b")
        .await
        .unwrap()
        .after;

    let mut global_nav = record("global", src_a.id.clone());
    global_nav.scope = "global".into();
    global_nav.purpose = Some(MemoryPurpose::SourceNavigation);
    global_nav.confidence = 0.8;
    let global_nav = m
        .store
        .memory_commit(global_nav, 0, "agent", "nav-global")
        .await
        .unwrap()
        .after;

    let initial_a = profile(&m, &nav_a.id).await;
    let initial_b = profile(&m, &nav_b.id).await;
    assert_eq!(initial_a.activity_weight_pct, 85);
    assert_eq!(initial_a.subsequent_tasks, 0);

    // Run 40 tasks in workspace A within the same day (plus 1 memory-disabled task).
    for _ in 0..40 {
        task(&m, project_a).await;
    }
    let disabled = m
        .store
        .queue_task("private".into(), project_a, false)
        .await
        .unwrap();
    let _ = disabled;

    let hot_a = profile(&m, &nav_a.id).await;
    let quiet_b = profile(&m, &nav_b.id).await;
    let global_after = profile(&m, &global_nav.id).await;
    assert_eq!(hot_a.subsequent_tasks, 40);
    assert_eq!(quiet_b.subsequent_tasks, 0);
    assert_eq!(global_after.subsequent_tasks, 40);
    // 40 tasks ≈ 1.7 halvings -> resistance drops below 35% of initial within the same day.
    assert!(hot_a.resistance < initial_a.resistance * 0.35);
    assert!((quiet_b.resistance - initial_b.resistance).abs() < 0.01);

    // 40 more tasks push nav_a below KEEP_COST (0.08) and fade_at archives it
    // even with only 1 elapsed calendar day (< 30 days).
    for _ in 0..40 {
        task(&m, project_a).await;
    }
    idle(&m).await;
    assert!(m.fade_at(Utc::now() + TimeDelta::days(1)).await.unwrap());
    assert_eq!(
        m.store.memory_record(&nav_a.id).await.unwrap().status,
        "archived"
    );
    assert_eq!(
        m.store.memory_record(&nav_b.id).await.unwrap().status,
        "active"
    );
    let reason = &m.store.memory_history(&nav_a.id, Some(1)).await.unwrap().0[0].reason;
    assert!(reason.contains("后续 80 任务"), "unexpected reason: {reason}");
}

#[tokio::test]
async fn cross_task_inapplicable_feedback_erodes_resistance_and_triggers_fade() {
    let (tmp, m, t0) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let src = m
        .store
        .memory_evidence(t0, "tool_observation", "causal lesson")
        .await
        .unwrap();
    let mut lesson = record(project, src.id);
    lesson.purpose = Some(MemoryPurpose::CausalLesson);
    lesson.confidence = 0.8;
    let lesson = m
        .store
        .memory_commit(lesson, 0, "agent", "lesson")
        .await
        .unwrap()
        .after;

    let initial = profile(&m, &lesson.id).await;
    assert_eq!(initial.inapplicable_tasks, 0);

    // Marking inapplicable twice in one task only counts once.
    let t1 = task(&m, project).await;
    let r1a = m
        .compose(t1, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    let r1b = m
        .compose(t1, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    m.store
        .memory_usage_feedback(&r1a.id, &lesson.id, "inapplicable", "")
        .await
        .unwrap();
    m.store
        .memory_usage_feedback(&r1b.id, &lesson.id, "inapplicable", "")
        .await
        .unwrap();
    let after_one = profile(&m, &lesson.id).await;
    assert_eq!(after_one.inapplicable_tasks, 1);
    assert!(after_one.resistance < initial.resistance * 0.78);

    // Distinct tasks compound erosion; disabling memory on a task excludes its feedback.
    let t2 = task(&m, project).await;
    let r2 = m
        .compose(t2, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    m.store
        .memory_usage_feedback(&r2.id, &lesson.id, "inapplicable", "")
        .await
        .unwrap();
    assert_eq!(profile(&m, &lesson.id).await.inapplicable_tasks, 2);

    m.store.set_memory_task_enabled(t2, false).await.unwrap();
    assert_eq!(profile(&m, &lesson.id).await.inapplicable_tasks, 1);
    m.store.set_memory_task_enabled(t2, true).await.unwrap();
    assert_eq!(profile(&m, &lesson.id).await.inapplicable_tasks, 2);

    // Enough cross-task inapplicable feedback triggers fade_at even on day 0 (< 30 days).
    for _ in 0..8 {
        let tk = task(&m, project).await;
        let rk = m
            .compose(tk, AgentRole::Executor, "rust memory recall")
            .await
            .unwrap();
        m.store
            .memory_usage_feedback(&rk.id, &lesson.id, "inapplicable", "")
            .await
            .unwrap();
    }
    let heavily_eroded = profile(&m, &lesson.id).await;
    assert_eq!(heavily_eroded.inapplicable_tasks, 10);
    assert!(heavily_eroded.resistance < 0.08);
    idle(&m).await;
    assert!(m.fade_at(Utc::now()).await.unwrap());
    assert_eq!(
        m.store.memory_record(&lesson.id).await.unwrap().status,
        "archived"
    );
    let reason = &m.store.memory_history(&lesson.id, Some(1)).await.unwrap().0[0].reason;
    assert!(reason.contains("不适用 10 任务"), "unexpected reason: {reason}");
}

#[tokio::test]
async fn runtime_tuning_overrides_apply_immediately_to_dual_clock_erosion_and_thresholds() {
    let (tmp, m, t0) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let src = m
        .store
        .memory_evidence(t0, "tool_observation", "tuning target")
        .await
        .unwrap();
    let mut nav = record(project, src.id);
    nav.purpose = Some(MemoryPurpose::SourceNavigation);
    nav.confidence = 0.8;
    let nav = m
        .store
        .memory_commit(nav, 0, "agent", "nav")
        .await
        .unwrap()
        .after;
    let pref = preference(&m, project).await;

    // 10 subsequent tasks + 1 inapplicable feedback on nav.
    for _ in 0..9 {
        task(&m, project).await;
    }
    let fb_task = task(&m, project).await;
    let receipt = m
        .compose(fb_task, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    m.store
        .memory_usage_feedback(&receipt.id, &nav.id, "inapplicable", "")
        .await
        .unwrap();

    // Pure calendar clock (activity=0%) with erosion=0%: subsequent tasks & feedback do not decay nav.
    let mut settings = m.store.load_app_settings().await.unwrap();
    settings.tuning.decay_navigation_activity_pct = 0;
    settings.tuning.decay_inapplicable_erosion_pct = 0;
    m.store.save_app_settings(&settings).await.unwrap();
    let pure_time = profile(&m, &nav.id).await;
    assert_eq!(pure_time.activity_weight_pct, 0);
    assert!(pure_time.resistance > 0.72);

    // Pure activity clock (activity=100%, half_tasks=10) + 50% erosion drops nav sharply.
    settings.tuning.decay_navigation_activity_pct = 100;
    settings.tuning.decay_navigation_half_tasks = 10;
    settings.tuning.decay_inapplicable_erosion_pct = 50;
    m.store.save_app_settings(&settings).await.unwrap();
    let pure_activity = profile(&m, &nav.id).await;
    assert_eq!(pure_activity.activity_weight_pct, 100);
    assert_eq!(pure_activity.half_life_tasks, 10.0);
    // 10 tasks / 10 half_life_tasks = 1 halving (0.5x), 1 inapplicable at 50% = 0.5x -> ~0.25x initial (~0.184).
    assert!((pure_activity.resistance - 0.184).abs() < 0.02);

    // Raising archive threshold to 25% immediately allows fade_at to archive nav.
    settings.tuning.decay_archive_threshold_pct = 25;
    m.store.save_app_settings(&settings).await.unwrap();
    idle(&m).await;
    assert!(m.fade_at(Utc::now()).await.unwrap());
    assert_eq!(
        m.store.memory_record(&nav.id).await.unwrap().status,
        "archived"
    );

    // Disabling dormancy floor (0%) lets a dormant preference archive on long calendar decay.
    let dormant_tmp = tempfile::tempdir().unwrap();
    let dormant_project = dormant_tmp.path().to_str().unwrap();
    let dormant_pref = preference(&m, dormant_project).await;
    settings.tuning.decay_preference_dormant_floor_pct = 0;
    settings.tuning.decay_archive_threshold_pct = 8;
    m.store.save_app_settings(&settings).await.unwrap();
    assert!(!profile(&m, &dormant_pref.id).await.dormant_protected);
    assert!(m.fade_at(Utc::now() + TimeDelta::days(5000)).await.unwrap());
    assert_eq!(
        m.store.memory_record(&dormant_pref.id).await.unwrap().status,
        "archived"
    );
    let _ = pref;
}
