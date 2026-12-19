//! Keep verified decision evidence local to this actor and this assignment.
//! A hint names a question; only the typed host result describes what happened.
use super::*;
use crate::acquisition::Frame;
use crate::llm::capacity::Room;
use polaris_core::{AgentId, TaskId};

/// An unexecuted suffix may reconsider a read; retain only the transcript anchor.
pub(crate) struct BatchReadFocus(Focus);

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Frontier {
    // Anchor in the immutable operation transcript; never copy tool bodies.
    active: Option<Focus>,
    request: Option<u64>,
    #[serde(default)]
    opening: Option<u64>,
    // Rehydrate only this actor's in-scope additions on a durable resume.
    // Prompt text is not copied into the executor checkpoint.
    #[serde(skip)]
    updates: Option<Vec<String>>,
    #[serde(default)]
    restricted: bool,
    verified_write: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Focus {
    index: usize,
    witness: Witness,
    phase: Option<String>,
    verified_write: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Witness {
    Read,
    Check(i32),
    Delegation {
        merged: usize,
        workspace_changed: bool,
        last_check: Option<i32>,
    },
    Image,
    OrdinaryRead,
}

impl Executor {
    fn frontier(&mut self) -> &mut Frontier {
        // An independently addressed message while waiting has its own scope;
        // it cannot borrow or overwrite the parent assignment's active receipt.
        if self.waiting_need.is_some() {
            &mut self.addressed_frontier
        } else {
            &mut self.state.frontier
        }
    }

    pub(crate) async fn observe_request(&mut self, revision: u64) {
        if !self.memory_enabled {
            return;
        }
        let frontier = &mut self.state.frontier;
        let revision = revision.max(frontier.request.unwrap_or_default());
        if frontier.request == Some(revision) && frontier.updates.is_some() {
            return;
        }
        let Some((store, task, actor)) = &self.durable else {
            if frontier.request.is_some_and(|prior| prior != revision) {
                *frontier = Frontier::default();
                self.state.current_phase = None;
            }
            frontier.request = Some(revision);
            return;
        };
        let start = *frontier.opening.get_or_insert(revision);
        let after = frontier
            .request
            .filter(|_| frontier.updates.is_some())
            .unwrap_or_else(|| start.saturating_sub(1));
        // Already-received guidance can alter the current interpretation of an
        // earlier receipt. An unchanged revision does no work; a new one reads
        // only inbound user messages addressed to this role. Private content
        // must not be copied to a second model request or agent session.
        if revision > after {
            let updates = sqlx::query_as::<_, (i64, Option<String>)>(
                "SELECT m.seq, CASE WHEN m.private=0 AND json_extract(m.body,'$.private')=0
                        THEN json_extract(m.body,'$.content') END
                 FROM chat_messages m JOIN chat_recipients r ON r.message_id=m.id
                 WHERE m.task_id=? AND r.role=? AND m.seq>? AND m.seq<=?
                   AND m.sender_type='user' AND m.kind='message' ORDER BY m.seq",
            )
            .bind(task.to_string())
            .bind(actor.to_string())
            .bind(after as i64)
            .bind(revision as i64)
            .fetch_all(&store.pool)
            .await;
            match updates {
                Ok(rows) => {
                    for (seq, content) in rows {
                        match content {
                            Some(text) if seq as u64 > start => {
                                frontier.updates.get_or_insert_with(Vec::new).push(text)
                            }
                            None => frontier.restricted = true,
                            _ => {}
                        }
                    }
                }
                Err(_) => frontier.restricted = true,
            }
        }
        frontier.updates.get_or_insert_with(Vec::new);
        frontier.request = Some(revision);
    }

    pub(crate) fn restrict_addressed_review(&mut self) {
        self.addressed_frontier.restricted = true;
    }

    pub(super) fn accept_phase(&mut self, phase: &str) {
        if self.state.current_phase.as_deref() != Some(phase) {
            self.frontier().active = None;
            self.state.current_phase = Some(phase.to_owned());
        }
    }

    fn focus_on(&mut self, index: usize, witness: Witness) {
        if !self.memory_enabled {
            return;
        }
        let phase = self.state.current_phase.clone();
        let frontier = self.frontier();
        // Keep the most recent decision visible through ordinary tool
        // continuations. Its immutable key lets the memory layer reuse a
        // judgment without silently withdrawing it on the next model call.
        if !matches!(witness, Witness::Read) || frontier.active.is_none() {
            frontier.active = Some(Focus {
                index,
                witness,
                phase,
                verified_write: frontier.verified_write,
            });
        }
    }

    pub(super) fn observe_frontier(&mut self, event: &StepEvent) {
        if !self.memory_enabled {
            return;
        }
        let EventKind::ToolCall(call) = &event.kind else {
            return;
        };
        let Some((index, entry)) = self.history.iter().enumerate().next_back() else {
            return;
        };
        let ordinary_digest = match &entry.step {
            ExecutorStep::Read { offset: 0, .. }
                if self.state.current_phase.is_none()
                    && self.waiting_need.is_none()
                    && !self.state.assignment_private
                    && call.error.is_none()
                    && !entry.truncated
                    && !entry.observation.trim().is_empty()
                    && entry.read_total == Some(entry.observation.len()) => entry.content_digest.clone(),
            _ => None,
        };
        let witness = match &entry.step {
            ExecutorStep::Run { required: true, .. } => call.exit_code.map(Witness::Check),
            ExecutorStep::Read { .. }
                if self.state.current_phase.is_some()
                    && entry.content_digest.is_some()
                    && !entry.truncated =>
            {
                Some(Witness::Read)
            }
            ExecutorStep::GenerateImage { .. } if call.error.is_none() => Some(Witness::Image),
            _ => None,
        };
        if self.last_write.is_some() {
            // Neither trigger nor mutate an existing decision on a file edit.
            self.frontier().verified_write = true;
        } else if let Some(digest) = ordinary_digest {
            let frontier = self.frontier();
            let previous = frontier.active.as_ref().filter(|f| matches!(f.witness, Witness::OrdinaryRead))
                .map(|f| f.index);
            if !frontier.restricted && previous
                .and_then(|i| self.history.get(i))
                .and_then(|old| old.content_digest.as_ref()) != Some(&digest)
            {
                self.focus_on(index, Witness::OrdinaryRead);
            }
        } else if let Some(witness) = witness {
            self.focus_on(index, witness);
        }
    }

    // An inherited acceptance check is also a check when the caller omitted
    // required=true. The orchestrator has already matched the contract.
    pub(crate) fn note_accepted_check(&mut self, code: i32) {
        if let Some(index) = self.history.len().checked_sub(1) {
            self.focus_on(index, Witness::Check(code));
        }
    }

    pub(super) fn note_return(&mut self, step: usize, merged: usize, workspace_changed: bool) {
        if let Some(index) = step.checked_sub(1) {
            let last_check = match self.frontier().active.as_ref().map(|f| f.witness) {
                Some(Witness::Check(code)) => Some(code),
                _ => None,
            };
            self.focus_on(index, Witness::Delegation { merged, workspace_changed, last_check });
        }
    }

    pub(crate) async fn preview_batch_read(
        &mut self,
        service: &crate::memory::MemoryService,
        task: TaskId,
        actor: AgentId,
    ) -> Option<BatchReadFocus> {
        let focus = self.state.frontier.active.as_ref()?.clone();
        if !matches!(focus.witness, Witness::OrdinaryRead) || focus.index + 1 != self.history.len() {
            return None;
        }
        let mut frame = self.acquisition_frame();
        self.decision_frame(&mut frame, None).await?;
        let request = self.request(self.pending_messages());
        let room = Room::for_request(
            &request, self.model_limits, None, self.state.observed_context.as_ref(),
        );
        service.preview_batch_read(task, self.role, actor, &self.prompt_cache_key, frame, room)
            .await.then_some(BatchReadFocus(focus))
    }

    pub(crate) fn reconsider_batch_suffix(&mut self, focus: BatchReadFocus) {
        self.state.frontier.active = Some(focus.0);
        self.inject_intervention(
            "A completed read surfaced potentially relevant historical evidence. The unexecuted operation and following batch suffix were discarded. Use current receipts and any available memory to choose the next action; do not assume the discarded operations ran.".into(),
        );
    }

    pub(super) async fn decision_frame(
        &mut self,
        frame: &mut Frame,
        waiting: Option<WaitingRequest>,
    ) -> Option<()> {
        if !self.memory_enabled || self.state.assignment_private || self.frontier().restricted {
            return None;
        }
        if self.durable.is_some()
            && self.waiting_need.is_none()
            && self.state.frontier.request.is_some()
            && self.state.frontier.updates.is_none()
        {
            // A restored assignment has not yet reloaded the actor's guidance.
            return None;
        }
        let focus = self.frontier().active.clone()?;
        let entry = self.history.get(focus.index)?;
        let step = &entry.step;
        let phase = focus.phase.as_deref();
        let witness = focus.witness;
        if matches!(witness, Witness::OrdinaryRead) && waiting.is_some() {
            return None;
        }
        // A passing check or a successful read-only delegation is not in
        // itself evidence of a change awaiting delivery.
        let delivery = self.role == AgentRole::Assistant && waiting.is_none()
            && match (witness, step) {
                (Witness::Check(0), _) => focus.verified_write,
                (Witness::Delegation { merged, workspace_changed, .. }, ExecutorStep::Delegate { tasks, .. }) =>
                    workspace_changed && merged > 0 && merged == tasks.len(),
                _ => false,
            };
        let (topic, mut facts) = match (witness, step) {
            (Witness::OrdinaryRead, ExecutorStep::Read { intent, .. }) => (
                intent.clone(),
                entry.observation.clone(),
            ),
            (Witness::Check(code), ExecutorStep::Run { intent, .. }) => {
                let question = if code == 0 {
                    "检查后还需完成或核验什么，交付范围是什么？"
                } else {
                    "检查未通过，下一步如何排查或修正？"
                };
                let hint = phase.map_or_else(String::new, |p| format!("{p}；"));
                (
                    format!("{question} {hint}检查意图：{intent}"),
                    format!("宿主记录的必做检查退出码为 {code}。仅证明该次命令的退出状态。"),
                )
            }
            (Witness::Read, ExecutorStep::Read { .. }) => (
                phase?.to_owned(),
                "已完整读回本阶段请求的文件，未据此推断其他状态。".to_owned(),
            ),
            (
                Witness::Delegation { merged, workspace_changed, last_check },
                ExecutorStep::Delegate { intent, tasks, .. },
            ) => {
                let question = if delivery {
                    "根角色恢复，如何验收并交付本轮成果？用户实际使用的对象或环境还需核验哪些效果？"
                } else {
                    "收到委派结果后还需整合或核验什么？"
                };
                let mut facts = format!("委派已返回，宿主记录直接子任务合并 {merged}/{}。仅是子任务状态，不代表父任务验收或交付完成。", tasks.len());
                if workspace_changed {
                    facts.push_str("成功合并的子任务实际改动了父工作区。");
                }
                if let Some(code) = last_check {
                    facts.push_str(&format!(
                        "此前本角色必做检查退出码为 {code}，不能证明合并后状态。"
                    ));
                }
                (format!("{question}委派意图：{intent}"), facts)
            }
            (Witness::Image, ExecutorStep::GenerateImage { intent, .. }) => (
                format!("如何核验并交付生成结果？生成意图：{intent}"),
                "本机已保存并解码生成的 PNG，尚不证明交付完成。".to_owned(),
            ),
            _ => return None,
        };
        let topic = match &self.durable {
            Some((store, ..)) => store.redact(&topic).await,
            None => topic,
        };
        if focus.verified_write {
            facts.push_str("本轮有经宿主逐字节回读核验的工作区写入。");
        }
        if waiting == Some(WaitingRequest::Supervision) {
            facts.push_str("当前是委派期间的监督，不是新的用户请求。");
        }
        if let Some(updates) = self.frontier().updates.as_ref().filter(|v| !v.is_empty()) {
            facts
                .push_str("当前角色收到的本轮用户补充（时间顺序，按原文判断范围，不是执行结果）：");
            facts.push_str(&serde_json::to_string(updates).ok()?);
            if let Some((store, ..)) = &self.durable {
                facts = store.redact(&facts).await;
            }
        }
        frame.delivery = delivery;
        frame.local_read_decision = matches!(witness, Witness::OrdinaryRead);
        frame.decision_topic = Some(topic);
        frame.decision_facts = Some(facts);
        Some(())
    }
}

#[cfg(test)]
mod tests;
