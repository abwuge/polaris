//! Durable execution control state, acceptance-check tracking, armed model switch,
//! and pause-reason condensation shared by the unified `AgentActor` kernel.

use super::*;

pub(super) fn pending_effect(step: &crate::executor::ExecutorStep) -> Option<String> {
    use crate::executor::ExecutorStep;
    match step {
        ExecutorStep::GenerateImage { filename, intent, .. } => {
            Some(format!("generate image {filename:?}; intent: {intent}"))
        }
        ExecutorStep::PluginTool {
            exposed_name,
            intent,
            ..
        } => Some(format!("plugin tool {exposed_name:?}; intent: {intent}")),
        ExecutorStep::Run {
            command, intent, ..
        } => Some(format!("shell command {command:?}; intent: {intent}")),
        ExecutorStep::Edit { file, intent, .. } | ExecutorStep::Replace { file, intent, .. } => {
            Some(format!("edit {file:?}; intent: {intent}"))
        }
        ExecutorStep::Delegate { tasks, intent, .. } => {
            Some(format!("delegate {} tasks; intent: {intent}", tasks.len()))
        }
        ExecutorStep::Conversation {
            action:
                crate::conversations::ConversationAction::Send { .. }
                | crate::conversations::ConversationAction::RecordTodo { .. }
                | crate::conversations::ConversationAction::UpdateTodo { .. }
                | crate::conversations::ConversationAction::AutonomousPublishItem { .. }
                | crate::conversations::ConversationAction::AutonomousUpdateSettings { .. }
                | crate::conversations::ConversationAction::AutonomousSetWorkspacePolicy { .. }
                | crate::conversations::ConversationAction::AutonomousSetLongTermTask { .. }
                | crate::conversations::ConversationAction::AutonomousResolveItem { .. }
                | crate::conversations::ConversationAction::StartTask { .. }
                | crate::conversations::ConversationAction::StopTask { .. },
            intent,
        } => Some(format!("conversation action; intent: {intent}")),
        _ => None,
    }
}

pub(super) fn running_step_summary(step: &crate::executor::ExecutorStep) -> Option<String> {
    use crate::executor::ExecutorStep;
    let pick = |intent: &str, fallback: String| {
        let trimmed = intent.trim();
        if trimmed.is_empty() {
            fallback
        } else {
            trimmed.to_owned()
        }
    };
    match step {
        ExecutorStep::Read { file, intent, .. } => Some(pick(intent, format!("读取 {file}"))),
        ExecutorStep::Inspect { path, intent, .. } => Some(pick(intent, format!("检查 {path}"))),
        ExecutorStep::Edit { file, intent, .. } | ExecutorStep::Replace { file, intent, .. } => {
            Some(pick(intent, format!("修改 {file}")))
        }
        ExecutorStep::Run { intent, .. } => Some(pick(intent, "运行命令".into())),
        ExecutorStep::Critique { intent, .. } => Some(pick(intent, "第一性原理批判参考".into())),
        ExecutorStep::GenerateImage {
            filename, intent, ..
        } => Some(pick(intent, format!("生成图像 {filename}"))),
        ExecutorStep::PluginTool {
            exposed_name,
            intent,
            ..
        } => Some(pick(intent, format!("调用插件工具 {exposed_name}"))),
        ExecutorStep::ListModels { intent } => Some(pick(intent, "查询可委派模型".into())),
        ExecutorStep::Conversation { intent, .. } => Some(pick(intent, "查询对话与待办".into())),
        _ => None,
    }
}

#[derive(Debug)]
pub(super) struct ReviewedCompletion {
    pub(super) summary: String,
    pub(super) passed_branch_checks: Vec<String>,
    pub(super) revision: u64,
    pub(super) preserved_status: Option<TaskStatus>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PendingEffect {
    pub(super) description: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct ReviewProgress {
    pub(super) dod: Verification,
    #[serde(default)]
    pub(super) requested: Verification,
    pub(super) proposal: Option<(String, u64)>,
    #[serde(skip)]
    pub(super) acceptance_checks: Vec<crate::verification::CheckResult>,
    pub(super) receipt_revision: Option<(Option<[u8; 32]>, u64)>,
}

impl ReviewProgress {
    pub(super) fn clear_proposal(&mut self) {
        self.proposal = None;
    }

    pub(super) fn verification(&self, preserve_prior: bool) -> Verification {
        let mut result = if preserve_prior {
            Verification::default()
        } else {
            self.dod.clone()
        };
        for check in &self.requested.checks {
            if !result.checks.contains(check) {
                result.checks.push(check.clone());
            }
        }
        for criterion in &self.requested.criteria {
            if !result.criteria.contains(criterion) {
                result.criteria.push(criterion.clone());
            }
        }
        result
    }

    pub(super) fn begin_operation(&mut self, step: &crate::executor::ExecutorStep) {
        use crate::executor::ExecutorStep;
        if let ExecutorStep::Run {
            command,
            required: true,
            ..
        } = step
        {
            if !self.requested.checks.contains(command) {
                self.requested.checks.push(command.clone());
            }
        }
    }

    pub(super) fn retain_current_checks(
        &mut self,
        executor: &mut Executor,
        fingerprint: Option<[u8; 32]>,
        user_seq: u64,
    ) {
        if self
            .receipt_revision
            .is_some_and(|revision| revision != (fingerprint, user_seq))
        {
            self.acceptance_checks.clear();
            self.receipt_revision = None;
            executor.stage_checks(&[]);
        }
    }

    pub(super) fn record_check(
        &mut self,
        executor: &mut Executor,
        result: crate::CheckResult,
        fingerprint: Option<[u8; 32]>,
        user_seq: u64,
    ) {
        self.retain_current_checks(executor, fingerprint, user_seq);
        self.acceptance_checks
            .retain(|check| check.command != result.command);
        self.acceptance_checks.push(result);
        self.receipt_revision = Some((fingerprint, user_seq));
        executor.stage_checks(&self.acceptance_checks);
    }
}

/// The durable control plane for each actor, including objective checks
/// and in-flight side effects.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ExecutionControl {
    pub(super) round: uuid::Uuid,
    pub(super) assignment: String,
    pub(super) pending_effects: Vec<PendingEffect>,
    pub(super) review: ReviewProgress,
    #[serde(default)]
    pub(super) interrupted_notice_seq: u64,
}

impl ExecutionControl {
    pub(super) fn new(round: uuid::Uuid, node: &AgentNode) -> Self {
        Self {
            round,
            assignment: node.instruction.clone(),
            pending_effects: Vec::new(),
            review: ReviewProgress {
                dod: node.verification.clone().unwrap_or_default(),
                ..Default::default()
            },
            interrupted_notice_seq: 0,
        }
    }

    pub(super) fn interrupted_effects(&self) -> Option<String> {
        let (first, rest) = self.pending_effects.split_first()?;
        let mut description = first.description.clone();
        for effect in rest {
            description.push_str("\nDuring parallel step: ");
            description.push_str(&effect.description);
        }
        Some(description)
    }
}

impl RunContext {
    pub(super) async fn request_revision(&self, node: &AgentNode) -> Result<u64> {
        if node.id == self.root {
            Ok(self
                .runner
                .store
                .latest_root_request(self.task, node.id)
                .await?)
        } else {
            Ok(self
                .runner
                .store
                .latest_role_request(self.task, node.id)
                .await?)
        }
    }

    pub(super) async fn apply_armed_model_switch(
        self: &Arc<Self>,
        node: &mut AgentNode,
        binding: Option<&mut RoleClient>,
        executor: &mut Executor,
        artifact_staging: &std::path::Path,
    ) -> Result<bool> {
        if node.id != self.root {
            return Ok(false);
        }
        let Some(selection) = self.runner.config.roles.dynamic_models() else {
            return Ok(false);
        };
        let Some(plan) = self.runner.store.task_model_plan(self.task).await? else {
            return Ok(false);
        };
        let Some(pending) = plan.pending_switch.filter(|switch| switch.armed) else {
            return Ok(false);
        };
        let mut role_settings = polaris_core::RoleSettings {
            profile_id: pending.connection_id.clone(),
            model_override: pending.model.clone(),
            reasoning_effort: Some(pending.reasoning_effort.clone()),
        };
        let new_binding = selection
            .models
            .binding_with_effort(&role_settings, &pending.reasoning_effort)
            .await
            .map_err(|error| RoleError::new(error.to_string()))?;
        if self.allowance.is_some() && new_binding.client.agent().is_some() {
            return Err(RoleError::new("代理连接无法保证任务 token 上限").into());
        }
        role_settings.model_override.clone_from(&new_binding.model.id);
        role_settings.reasoning_effort = Some(new_binding.model.effort.clone());
        let limits = selection
            .models
            .limits_for_profile(&role_settings.profile_id, &new_binding.model.id)
            .await;
        let raw_client = new_binding
            .client
            .execution_session()
            .unwrap_or_else(|| new_binding.client.clone());
        let scoped = self.runner.scoped_client(
            self.task,
            node,
            raw_client,
            self.allowance.clone(),
            limits,
        );
        executor.set_critique_client(new_binding.client.clone());
        executor.hot_swap_model(
            &role_settings.profile_id,
            scoped,
            new_binding.model.clone(),
            limits,
            Some(&selection.settings),
            Some((
                new_binding.client.clone(),
                artifact_staging.to_path_buf(),
                self.allowance.is_some(),
            )),
        );
        self.runner
            .store
            .commit_task_assistant_model(self.task, &role_settings, &new_binding.model.effort)
            .await?;
        node.model_binding = Some(role_settings);
        self.save_node(node).await?;
        if let Some(current) = binding {
            *current = new_binding.clone();
        }
        self.role_event(
            node,
            &new_binding.model,
            RoleStatus::Running,
            format!("已切换模型为 {}", new_binding.model.id),
            TokenUsage::default(),
        )
        .await?;
        (selection.changed)(self.task);
        executor.checkpoint(None::<&()>, None).await?;
        Ok(true)
    }

    pub(super) async fn record_operation_result(
        &self,
        executor: &mut Executor,
        control: &mut ExecutionControl,
        user_seq: u64,
    ) -> Result<()> {
        let _ = executor.take_write_receipt();
        if let Some(result) = executor.take_check_result().filter(|result| {
            control.review.dod.checks.contains(&result.command)
                || control.review.requested.checks.contains(&result.command)
        }) {
            let evidence = executor.workspace_evidence().await?;
            executor.note_accepted_check(result.exit_code);
            control.review.record_check(
                executor,
                result,
                evidence.as_ref().map(|e| e.fingerprint),
                user_seq,
            );
        }
        Ok(())
    }

    pub(super) async fn charge_interrupted(
        &self,
        node: &AgentNode,
        model: &ModelId,
        usage: TokenUsage,
        steps: u64,
        error: &OrchestratorError,
    ) -> Result<()> {
        self.charge(usage, steps).await?;
        if usage.input_tokens > 0 || usage.output_tokens > 0 {
            self.role_event(node, model, RoleStatus::Failed, error.to_string(), usage)
                .await?;
        }
        Ok(())
    }
}

const MAX_PAUSE_REASON_CHARS: usize = 140;

fn strip_pause_prefix(text: &str) -> &str {
    let trimmed = text.trim();
    for prefix in ["任务暂停：", "任务暂停:", "Paused:", "paused:"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim();
        }
    }
    trimmed
}

fn extract_polaris_summary_headline(raw: &str) -> Option<String> {
    let mut in_summary = false;
    let mut fallback_summary: Option<String> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if !in_summary {
            if trimmed.starts_with("```polaris-summary") {
                in_summary = true;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("title:") {
            let value = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        } else if fallback_summary.is_none() {
            if let Some(rest) = trimmed.strip_prefix("summary:") {
                let value = rest.trim().trim_matches('"').trim_matches('\'').trim();
                if !value.is_empty() {
                    fallback_summary = Some(value.to_owned());
                }
            }
        }
    }
    fallback_summary
}

fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_bracket) = rest.find('[') {
        out.push_str(&rest[..open_bracket]);
        let after_bracket = &rest[open_bracket + 1..];
        let Some(close_bracket) = after_bracket.find("](") else {
            out.push('[');
            rest = after_bracket;
            continue;
        };
        let label = &after_bracket[..close_bracket];
        let after_paren = &after_bracket[close_bracket + 2..];
        let Some(close_paren) = after_paren.find(')') else {
            out.push('[');
            rest = after_bracket;
            continue;
        };
        out.push_str(label);
        rest = &after_paren[close_paren + 1..];
    }
    out.push_str(rest);
    out
}

fn clean_markdown_line(line: &str) -> String {
    let mut s = line.trim();
    while let Some(rest) = s.strip_prefix('#').or_else(|| s.strip_prefix('>')) {
        s = rest.trim_start();
    }
    if let Some(rest) = s
        .strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("• "))
    {
        s = rest.trim_start();
    } else if let Some(dot) = s.find(". ") {
        if dot > 0 && dot <= 3 && s[..dot].bytes().all(|b| b.is_ascii_digit()) {
            s = s[dot + 2..].trim_start();
        }
    }
    let linked = strip_markdown_links(s);
    let cleaned = linked.replace("**", "").replace("__", "").replace('`', "");
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_structural_noise(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.starts_with("```") {
        return true;
    }
    if trimmed.starts_with('<') && trimmed.ends_with('>') {
        return true;
    }
    trimmed.len() >= 3
        && (trimmed.bytes().all(|b| b == b'-')
            || trimmed.bytes().all(|b| b == b'*')
            || trimmed.bytes().all(|b| b == b'_'))
}

fn contains_blocker_keyword(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.contains("阻塞")
        || text.contains("卡住")
        || text.contains("暂停原因")
        || lower.contains("blocker")
        || lower.contains("blocked")
        || lower.contains("blocking")
}

fn has_substantive_after_colon(text: &str) -> bool {
    for sep in ['：', ':'] {
        if let Some((_, after)) = text.split_once(sep) {
            if after.trim().chars().count() >= 4 {
                return true;
            }
        }
    }
    false
}

fn truncate_pause_headline(text: &str) -> String {
    let count = text.chars().count();
    if count <= MAX_PAUSE_REASON_CHARS {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(MAX_PAUSE_REASON_CHARS - 1).collect();
        out.push('…');
        out
    }
}

/// Condense a potentially long Markdown `blocked` explanation into a clean,
/// readable single-line headline suitable for the compact pause banner.
pub(crate) fn summarize_pause_reason(raw: &str) -> String {
    let stripped = strip_pause_prefix(raw);
    if stripped.is_empty() {
        return "请查看对话中的详细说明".into();
    }
    if let Some(headline) = extract_polaris_summary_headline(stripped) {
        let clean = clean_markdown_line(&headline);
        if !clean.is_empty() {
            return truncate_pause_headline(&clean);
        }
    }

    let lines: Vec<&str> = stripped.lines().collect();
    if lines.len() > 1 {
        let mut in_fence = false;
        let mut in_details = false;
        let mut pending_blocker_heading = false;
        for line in &lines {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }
            let lower_trim = trimmed.to_ascii_lowercase();
            if lower_trim.starts_with("<details") {
                in_details = true;
                continue;
            }
            if lower_trim.starts_with("</details") {
                in_details = false;
                continue;
            }
            if in_details || is_structural_noise(trimmed) {
                continue;
            }
            let cleaned = clean_markdown_line(trimmed);
            if cleaned.is_empty() {
                continue;
            }
            if pending_blocker_heading {
                return truncate_pause_headline(&cleaned);
            }
            let is_heading_or_bold_lead = trimmed.starts_with('#')
                || trimmed.starts_with("**")
                || trimmed.starts_with("- **")
                || trimmed.starts_with("* **");
            if is_heading_or_bold_lead && contains_blocker_keyword(&cleaned) {
                if has_substantive_after_colon(&cleaned) {
                    return truncate_pause_headline(&cleaned);
                }
                pending_blocker_heading = true;
            }
        }
    }

    let mut in_fence = false;
    for line in &lines {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || is_structural_noise(trimmed) {
            continue;
        }
        let cleaned = clean_markdown_line(trimmed);
        if !cleaned.is_empty() {
            return truncate_pause_headline(&cleaned);
        }
    }
    "请查看对话中的详细说明".into()
}

#[cfg(test)]
mod pause_reason_tests {
    use super::*;

    #[test]
    fn summarize_pause_reason_prefers_polaris_summary_title_and_blocker_heading() {
        let md = "```polaris-summary\ntitle: 需要登录凭证\nstatus: warn\nsummary: 缺少 API key\n```\n\n详细说明";
        assert_eq!(summarize_pause_reason(md), "需要登录凭证");

        let md2 = "进展正常。\n\n## 阻塞原因\n需要用户在浏览器完成 2FA 授权\n";
        assert_eq!(
            summarize_pause_reason(md2),
            "需要用户在浏览器完成 2FA 授权"
        );
    }

    #[test]
    fn summarize_pause_reason_preserves_plain_single_line_and_strips_markdown() {
        assert_eq!(
            summarize_pause_reason("任务暂停：请先执行 `git config user.signingkey`"),
            "请先执行 git config user.signingkey"
        );
    }
}
