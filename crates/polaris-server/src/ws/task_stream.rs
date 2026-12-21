use std::collections::{HashMap, HashSet};
use std::time::Duration;

use polaris_core::{EventKind, EventSeq, TaskId, TaskStatus};
use polaris_protocol::{ModelAssignment, ProgressView, ServerEvent};
use polaris_runtime::{store::TaskUpdate, Store};
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::app::AppState;

const LAGGED_REBUILD_DEBOUNCE: Duration = Duration::from_millis(150);

pub(super) struct TaskProjection {
    cursor: EventSeq,
    progress: ProgressView,
    descendant_seqs: HashMap<TaskId, EventSeq>,
    non_descendants: HashSet<TaskId>,
    non_descendant_limit: usize,
}

pub(super) async fn build_snapshot(
    state: &AppState,
    task_id: TaskId,
) -> anyhow::Result<(ServerEvent, TaskProjection)> {
    let store = &state.store;
    let (task, workspace) = store.get_task(task_id).await?;
    let can_resume = matches!(
        task.status,
        TaskStatus::Aborted | TaskStatus::Failed | TaskStatus::Halted
    ) && std::path::Path::new(&workspace).is_dir();
    let goal = store.get_goal(task.goal_id).await?;
    let (autonomous, autonomous_kind, display_goal) = store.task_autonomous_display(task_id).await?;
    let visible_goal = polaris_runtime::autonomous::user_visible_goal_text(
        autonomous,
        autonomous_kind.as_deref(),
        display_goal.as_deref(),
        &goal.text,
    );
    let stored_title = store
        .task_title(task_id)
        .await?
        .filter(|t| !t.trim().is_empty());
    let tuning = store.tuning();
    let recent_events = store.recent_events(task_id, tuning.recent_events_limit).await?;
    // Include a title updated after task_title and before the event cursor.
    let title = recent_events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            polaris_core::EventKind::TaskTitleChanged { title } => Some(title.clone()),
            _ => None,
        })
        .or(stored_title)
        .or_else(|| {
            polaris_runtime::autonomous::fallback_autonomous_title(
                autonomous,
                autonomous_kind.as_deref(),
                &goal.text,
            )
        });
    let decisions = store.list_decisions(task_id).await?;
    let (steps, tokens_used, wall_clock_secs, pct_used) =
        store.get_progress(task_id).await?.unwrap_or_default();
    let through = recent_events
        .last()
        .map_or(EventSeq::ZERO, |event| event.seq);
    let recorded_usage = store.recorded_usage(task_id, through).await?;
    let (subtree_usage, descendant_seqs) = store.subtree_usage_and_seqs(task_id, through).await?;
    let progress = ProgressView {
        steps,
        tokens_used,
        wall_clock_secs,
        pct_used,
        recorded_usage,
        subtree_usage,
    };
    let (models, pending_model_switch) = task_models(store, task_id).await?;
    let projection = TaskProjection {
        cursor: through,
        progress: progress.clone(),
        descendant_seqs,
        non_descendants: HashSet::new(),
        non_descendant_limit: tuning.relation_cache_entries as usize,
    };
    Ok((
        ServerEvent::TaskSnapshot {
            task_id,
            title,
            can_resume,
            recent_events,
            models,
            pending_model_switch,
            agents: store.agents(task_id).await?,
            messages: store.chat_messages(task_id).await?,
            use_memory: store.memory_task_enabled(task_id).await?,
            decisions,
            status: task.status,
            goal_text: visible_goal,
            initial_images: store.initial_images(task_id).await?,
            initial_artifacts: store.initial_artifacts(task_id).await?,
            progress,
        },
        projection,
    ))
}

pub(super) async fn task_models(
    store: &Store,
    task_id: TaskId,
) -> anyhow::Result<(Vec<ModelAssignment>, Option<polaris_core::PendingModelSwitch>)> {
    Ok(store
        .task_model_plan(task_id)
        .await?
        .map(|mut plan| {
            let pending = plan.pending_switch.take();
            // The assistant owns the task-level effort. Other role assignments
            // may not have resolved their inherited level yet.
            plan.assistant.reasoning_effort = Some(plan.reasoning_effort);
            let models = [
                ("assistant", plan.assistant),
                ("tech_director", plan.tech_director),
                ("executor", plan.executor),
                ("quality_gate", plan.quality_gate),
                ("reflection", plan.reflection),
            ]
            .into_iter()
            .filter_map(|(role, binding)| {
                (!binding.model_override.is_empty()).then_some(ModelAssignment {
                    role: role.into(),
                    connection_id: binding.profile_id,
                    model: binding.model_override,
                    reasoning_effort: binding.reasoning_effort,
                })
            })
            .collect();
            (models, pending)
        })
        .unwrap_or_default())
}

pub(super) async fn stream_task_updates(
    state: AppState,
    out: super::Output,
    task: TaskId,
    projection: TaskProjection,
    updates: broadcast::Receiver<TaskUpdate>,
) -> anyhow::Result<()> {
    stream_task_updates_with_debounce(state, out, task, projection, updates, LAGGED_REBUILD_DEBOUNCE)
        .await
}

async fn stream_task_updates_with_debounce(
    state: AppState,
    out: super::Output,
    task: TaskId,
    mut projection: TaskProjection,
    mut updates: broadcast::Receiver<TaskUpdate>,
    lagged_debounce: Duration,
) -> anyhow::Result<()> {
    let store = &state.store;
    let send = async |event| out.send((None, event)).await.is_ok();
    let mut pending_rebuild: Option<Instant> = None;
    loop {
        let update = if let Some(deadline) = pending_rebuild {
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => {
                    pending_rebuild = None;
                    updates = store.subscribe_updates();
                    let (snapshot, rebuilt) = build_snapshot(&state, task).await?;
                    projection = rebuilt;
                    if !send(snapshot).await {
                        break;
                    }
                    continue;
                }
                res = updates.recv() => match res {
                    // Coalesce all lagged bursts and intermediate updates until the
                    // debounced snapshot rebuild fires, preventing storm rebuilds
                    // from high-frequency unrelated task traffic.
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        } else {
            match updates.recv().await {
                Ok(update) => update,
                Err(broadcast::error::RecvError::Closed) => break,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    pending_rebuild = Some(Instant::now() + lagged_debounce);
                    continue;
                }
            }
        };
        let previous = projection.progress.clone();
        if update.task_id() == task {
            let event = match update {
                TaskUpdate::Event(event) => {
                    if event.seq <= projection.cursor {
                        continue;
                    }
                    projection.cursor = event.seq;
                    projection.progress.recorded_usage.observe(&event.kind);
                    projection.progress.subtree_usage.observe(&event.kind);
                    Some(ServerEvent::TaskEvent {
                        task_id: task,
                        event: *event,
                    })
                }
                TaskUpdate::Progress(_, (steps, tokens_used, wall_clock_secs, pct_used)) => {
                    let progress = &mut projection.progress;
                    progress.steps = steps;
                    progress.tokens_used = tokens_used;
                    progress.wall_clock_secs = wall_clock_secs;
                    progress.pct_used = pct_used;
                    None
                }
                TaskUpdate::Generation {
                    task_id,
                    agent_id,
                    status,
                    text,
                    detail,
                } => Some(ServerEvent::TaskGeneration {
                    task_id,
                    agent_id,
                    status,
                    text,
                    detail,
                }),
                TaskUpdate::Chat(_, ids) => {
                    let messages = store.chat_since(task, u64::MAX, &ids).await?;
                    if messages.is_empty() {
                        continue;
                    }
                    Some(ServerEvent::TaskChat {
                        task_id: task,
                        messages,
                    })
                }
                TaskUpdate::Status(_, status) => Some(ServerEvent::TaskStatusChanged {
                    task_id: task,
                    status,
                }),
                TaskUpdate::Decision(decision) => Some(ServerEvent::TaskDecision {
                    task_id: task,
                    decision,
                }),
            };
            if let Some(event) = event {
                if !send(event).await {
                    break;
                }
            }
        } else if let TaskUpdate::Event(event) = update {
            if !matches!(event.kind, EventKind::RoleActivity { input_tokens, output_tokens, .. }
                if input_tokens != 0 || output_tokens != 0)
            {
                continue;
            }
            let other = event.task_id;
            if let Some(seen) = projection.descendant_seqs.get_mut(&other) {
                if event.seq > *seen {
                    *seen = event.seq;
                    projection.progress.subtree_usage.observe(&event.kind);
                }
            } else if !projection.non_descendants.contains(&other) {
                // A child may have joined the tree since the snapshot. Reload totals
                // and their high-water marks together before processing queued events.
                if store.task_subtree(task).await?.contains(&other) {
                    (
                        projection.progress.subtree_usage,
                        projection.descendant_seqs,
                    ) = store
                        .subtree_usage_and_seqs(task, projection.cursor)
                        .await?;
                } else if projection.non_descendant_limit > 0 {
                    if projection.non_descendants.len() >= projection.non_descendant_limit {
                        projection.non_descendants.clear();
                    }
                    projection.non_descendants.insert(other);
                }
            }
        }
        if previous != projection.progress
            && !send(ServerEvent::TaskProgress {
                task_id: task,
                progress: projection.progress.clone(),
            })
            .await
        {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn task_models_only_reports_efforts_known_to_the_plan() {
    use polaris_core::{ReasoningEffort, RoleSettings};
    use polaris_runtime::{llm::models::ModelPlan, store::InitialImages};

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("models.db")).await.unwrap();
    let role = RoleSettings {
        profile_id: "local".into(),
        model_override: "suite".into(),
        reasoning_effort: None,
    };
    let plan = ModelPlan {
        assistant: role.clone(),
        reasoning_effort: ReasoningEffort::new("deep").unwrap(),
        executor: RoleSettings {
            reasoning_effort: Some(ReasoningEffort::new("quick").unwrap()),
            ..role.clone()
        },
        reflection: role,
        ..Default::default()
    };
    let id = store.create_submitted_task(
        TaskId::new(), "request", "goal".into(), "project", true, TaskStatus::Running,
        InitialImages::Pasted(&[]), Some(&plan),
    ).await.unwrap();
    let (models, pending) = task_models(&store, id).await.unwrap();
    assert!(pending.is_none());
    let efforts: Vec<_> = models.iter().map(|item| {
        (item.role.as_str(), item.reasoning_effort.as_ref().map(ReasoningEffort::as_str))
    }).collect();
    assert_eq!(efforts, [
        ("assistant", Some("deep")), ("executor", Some("quick")), ("reflection", None),
    ]);
}

#[cfg(test)]
#[tokio::test]
async fn stream_task_updates_debounces_lagged_bursts_into_single_snapshot() {
    use std::sync::Arc;
    use polaris_runtime::{llm::models::Models, memory::MemoryService, store::InitialImages, ToolRegistry};
    use tokio::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("lagged.db")).await.unwrap());
    let task_id = store
        .create_submitted_task(
            TaskId::new(),
            "req-1",
            "goal".into(),
            dir.path().to_str().unwrap(),
            true,
            TaskStatus::Running,
            InitialImages::Pasted(&[]),
            None,
        )
        .await
        .unwrap();

    let models = Arc::new(Models::new(store.clone(), vec![]));
    let memory = MemoryService::new(store.clone(), dir.path().to_path_buf())
        .with_models(models.clone());
    let (global_tx, _) = broadcast::channel(32);
    let state = AppState {
        plugins: None,
        models,
        login: Arc::new(tokio::sync::Mutex::new(None)),
        memory,
        tools: ToolRegistry::new(),
        store: store.clone(),
        pool: Arc::new(crate::runtime_pool::RuntimePool::new()),
        git_commits: Arc::new(crate::git_commits::GitCommitCache::new()),
        global_tx,
        token: "test".into(),
        server_id: uuid::Uuid::new_v4(),
        server_version: "test".into(),
    };

    let (_, projection) = build_snapshot(&state, task_id).await.unwrap();
    let (out_tx, mut out_rx) = mpsc::channel(32);
    // Tiny capacity broadcast channel to trigger repeated RecvError::Lagged from unrelated tasks.
    let (upd_tx, upd_rx) = broadcast::channel(2);

    let stream = tokio::spawn(stream_task_updates_with_debounce(
        state,
        out_tx,
        task_id,
        projection,
        upd_rx,
        Duration::from_millis(80),
    ));

    // Emit multiple bursts of unrelated task events that overflow the capacity-2 channel.
    let unrelated = TaskId::new();
    for burst in 0..5u64 {
        for step in 0..8u64 {
            let _ = upd_tx.send(TaskUpdate::Progress(unrelated, (burst * 10 + step, 0, 0, 0)));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Wait past the 80ms debounce window and check how many snapshots were emitted.
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(upd_tx);
    stream.abort();

    let mut snapshots = 0usize;
    while let Ok((_, ev)) = out_rx.try_recv() {
        if matches!(ev, ServerEvent::TaskSnapshot { .. }) {
            snapshots += 1;
        }
    }
    assert_eq!(
        snapshots, 1,
        "repeated Lagged bursts within debounce window must coalesce into one snapshot rebuild"
    );
}
