//! Independent snapshot review and intervention decisions.
use super::*;
impl RunContext {
    pub(super) async fn review(
        &self,
        node: &AgentNode,
        evidence: String,
        events: Vec<Event>,
        applies_at: EventSeq,
        user_seq: u64,
        acceptance: Option<QaOutcome>,
    ) -> Result<Review> {
        let quality = self.quality_node().await?;
        let subgoal = Goal {
            id: self.goal.id,
            text: node.instruction.clone(),
            dod: node.dod.clone(),
        };
        let report = if let Some(outcome) = &acceptance {
            DeviationReport {
                deviation: if outcome.passed {
                    DeviationLevel::None
                } else {
                    DeviationLevel::Moderate
                },
                confidence: 1.0,
                rationale: outcome.reason.clone(),
                evidence: outcome
                    .check_results
                    .iter()
                    .map(|c| format!("{}: {}", c.command, c.exit_code))
                    .collect(),
            }
        } else {
            let analyzer = DeviationAnalyzer::new(
                self.runner.client(self.task, &quality),
                self.runner.config.quality_gate.model.clone(),
            );
            self.call(
                &quality,
                "检查执行快照",
                analyzer.analyze(&subgoal, &events, &evidence),
            )
            .await?
        };
        let root = self
            .runner
            .store
            .agents(self.task)
            .await?
            .into_iter()
            .find(|n| n.role == AgentRole::Assistant && n.parent_id.is_none())
            .unwrap();
        // Monitoring bypasses intermediate command nodes. Clean reports do not disturb the assistant.
        let mut decision = if acceptance.is_none() && report.deviation == DeviationLevel::None {
            Decision {
                id: DecisionId::new(),
                task_id: self.task,
                agent_id: node.id,
                applies_at,
                deviation: report.deviation,
                level: InterventionLevel::Allow,
                rationale: report.rationale.clone(),
                instruction: None,
                confidence: report.confidence,
            }
        } else {
            let assistant = Assistant::new(
                self.runner.client(self.task, &root),
                self.runner.config.assistant.model.clone(),
            );
            let previous = self
                .runner
                .store
                .list_decisions(self.task)
                .await?
                .into_iter()
                .rev()
                .find(|d| d.agent_id == node.id);
            self.call(
                &root,
                "根据质检决定是否干预",
                assistant.decide(
                    node,
                    &subgoal,
                    applies_at,
                    &report,
                    previous.as_ref(),
                    acceptance.as_ref(),
                ),
            )
            .await?
        };
        if matches!(
            decision.level,
            InterventionLevel::Remind | InterventionLevel::Correct
        ) {
            // Technical reasoning stays above inexpensive workers. The root may supply its own correction.
            let controller = if node.role == AgentRole::Executor {
                self.runner
                    .store
                    .agent(
                        self.task,
                        node.parent_id
                            .ok_or_else(|| RoleError::new("worker has no parent"))?,
                    )
                    .await?
            } else {
                node.clone()
            };
            let binding = self.runner.binding(controller.role);
            let director = TechDirector::new(
                self.runner.client(self.task, &controller),
                binding.model.clone(),
            );
            decision.instruction = Some(
                self.call(
                    &controller,
                    "生成可执行的纠正指令",
                    director.direct(&subgoal, &decision, &report, &evidence, acceptance.as_ref()),
                )
                .await?,
            );
        }
        self.runner.store.put_decision(&decision).await?;
        Ok(Review { decision, user_seq })
    }
}
