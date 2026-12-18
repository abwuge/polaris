//! Standalone member replies are read-only assignments. The task owns the
//! transcript, recipients and atomic delivery, including any handoff.
use super::{ChatReply, Handoff};
use crate::{
    acquisition::{Frame, FRAME},
    llm::{agent_evidence, Message, ModelId, TokenUsage},
    roles::{RoleError, RoleResult},
};
use polaris_plugin_sdk::agent::{AgentAssignment, AgentClient};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    reply: String,
    handoffs: Vec<Handoff>,
    blocked_reason: Option<String>,
}

pub(super) async fn reply(
    agent: &dyn AgentClient,
    model: &ModelId,
    instructions: &str,
    messages: Vec<Message>,
    frame: Frame,
    tuning: polaris_core::RuntimeTuning,
    scope: Option<(polaris_core::TaskId, polaris_core::AgentId)>,
) -> RoleResult<ChatReply> {
    if frame.task_tokens_left.is_some() {
        return Err(RoleError {
            message: "成员代理无法预留 token。请选择支持该限制的连接或取消任务 token 上限。".into(),
            usage: TokenUsage::default(),
            budget_blocked: true,
        });
    }
    let mut goal = String::from("Answer the addressed member message using this role's authorized history. Return just the reply JSON.");
    let mut images = Vec::new();
    for message in messages {
        goal.push('\n');
        goal.push_str(&message.content);
        if !message.images.is_empty() {
            // The transport puts images after the prompt. Preserve which
            // transcript entry owns each one, including earlier attachments.
            let first = images.len() + 1;
            images.extend(message.images);
            let indices: Vec<_> = (first..=images.len()).collect();
            goal.push('\n');
            goal.push_str(&serde_json::json!({"images_for_previous_entry": indices}).to_string());
        }
    }
    let assignment = AgentAssignment {
        model: model.clone(),
        instructions: instructions.into(),
        goal,
        images,
        tools: vec![],
        fork_from: None,
        session_key: None,
        resume: false,
    };
    let (text, usage) = FRAME
        .scope(
            frame,
            crate::llm::retry::retry(tuning, scope, || {
                agent_evidence::run(agent, assignment.clone(), None)
            }),
        )
        .await
        .map_err(|err| RoleError::from_model(err, TokenUsage::default()))?;
    let reply = serde_json::from_str::<Reply>(agent_evidence::json_body(&text)).map_err(|err| {
        RoleError {
            message: format!("成员代理回复格式无效。{err}"),
            usage,
            budget_blocked: false,
        }
    })?;
    Ok((
        ChatReply {
            reply: reply.reply,
            handoffs: reply.handoffs,
            blocked_reason: reply.blocked_reason,
            complete: false,
            stop_children: vec![],
        },
        usage,
    ))
}

#[cfg(test)]
mod tests;
