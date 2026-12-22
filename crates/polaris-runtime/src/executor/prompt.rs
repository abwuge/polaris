//! A role shares one execution contract. Only its transport selects the
//! response syntax.
use super::Executor;
use crate::profile::{client_transport, resolve_execution_profile};
use polaris_core::{
    AgentRole, AppSettings, ExecutionKnobs, ExecutionPolicySnapshot, ExecutionTransport,
    RuntimeTuning,
};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Policy {
    pub replace_bytes: usize,
    pub title_chars: usize,
    pub phase_chars: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self::new(&RuntimeTuning::default())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Format {
    Json,
    Functions,
    Agent,
}

/// Local observation of the active model binding and transport.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DecisionProfile {
    #[serde(flatten)]
    model: crate::llm::ModelId,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_id: Option<String>,
    transport: Format,
}

impl Executor {
    /// Bind before restoring the checkpoint. A resumed role keeps its original
    /// write limit, even if the settings editor has since changed.
    pub(crate) fn configure_prompt(&mut self, settings: &AppSettings) {
        let snapshot = ExecutionPolicySnapshot::from_settings(settings);
        let transport = client_transport(self.client.as_ref());
        let knobs = resolve_execution_profile(&snapshot, &self.model.id, self.role, transport);
        self.state.prompt = Policy::from_knobs(knobs, &settings.tuning);
    }

    pub(crate) fn execution_transport(&self) -> ExecutionTransport {
        client_transport(self.client.as_ref())
    }

    pub(crate) fn effective_knobs(&self) -> ExecutionKnobs {
        let policy = self
            .durable
            .as_ref()
            .map(|(store, ..)| store.execution_policy())
            .unwrap_or_default();
        resolve_execution_profile(&policy, &self.model.id, self.role, self.execution_transport())
    }

    fn prompt_format(&self) -> Format {
        if self.client.agent().is_some() {
            Format::Agent
        } else if self.client.supports_native_tools() {
            Format::Functions
        } else {
            Format::Json
        }
    }

    pub(crate) fn decision_profile(&self) -> DecisionProfile {
        DecisionProfile {
            model: self.model.clone(),
            profile_id: self
                .state
                .bound_model
                .as_ref()
                .filter(|binding| {
                    binding.model_id == self.model.id && !binding.profile_id.is_empty()
                })
                .map(|binding| binding.profile_id.clone()),
            transport: self.prompt_format(),
        }
    }

    pub(super) fn instructions(&self) -> String {
        self.state.prompt.render(
            self.prompt_format(),
            self.role,
            self.conversations,
            self.memory_enabled,
        )
    }
}

impl Policy {
    fn new(tuning: &RuntimeTuning) -> Self {
        Self {
            replace_bytes: tuning.replace_kib as usize * 1024,
            title_chars: tuning.task_title_chars as usize,
            phase_chars: tuning.phase_chars as usize,
        }
    }

    fn from_knobs(knobs: ExecutionKnobs, tuning: &RuntimeTuning) -> Self {
        Self {
            replace_bytes: knobs.replace_kib as usize * 1024,
            title_chars: tuning.task_title_chars as usize,
            phase_chars: tuning.phase_chars as usize,
        }
    }

    fn render(
        self,
        format: Format,
        role: AgentRole,
        conversations: bool,
        memory: bool,
    ) -> String {
        let controller = super::can_delegate(role);
        let root = role == AgentRole::Assistant;
        let mut text = match role {
            AgentRole::Assistant => include_str!("../../../../prompts/root.md"),
            AgentRole::TechDirector => "You own the subsystem assigned by your parent. Plan and integrate its parts in this workspace. Return verified results and any file paths to the parent with done.\n",
            _ => include_str!("../../../../prompts/executor.md"),
        }
        .to_owned();
        if controller {
            text.push('\n');
            text.push_str(include_str!("../../../../prompts/controller.md"));
        }
        text.push('\n');
        text.push_str(include_str!("../../../../prompts/common.md"));
        if self.phase_chars != RuntimeTuning::default().phase_chars as usize {
            writeln!(text, "Limit phase labels to {} characters.", self.phase_chars).unwrap();
        }
        writeln!(
            text,
            "\nFor replace, old and new together may use at most {} UTF-8 bytes.",
            self.replace_bytes
        )
        .unwrap();
        if conversations {
            text.push('\n');
            text.push_str(include_str!("../../../../prompts/conversations.md"));
            if controller {
                text.push_str("\nUse delegate for parallel isolated child work. Start an owned task only when a separate independent conversation is needed, writing its goal in the user's language. Owned tasks settle asynchronously via mailbox events and do not block done.\n");
            }
        }
        if memory {
            text.push_str(crate::memory::LIVE_REFLECTION_INSTRUCTIONS);
        }
        text.push('\n');
        if format == Format::Json {
            text.push_str(include_str!("../../../../prompts/json/actions.md"));
            if root {
                text.push_str(include_str!("../../../../prompts/json/root.md"));
            }
            if controller {
                text.push_str(include_str!("../../../../prompts/json/controller.md"));
            }
            if conversations {
                text.push_str(include_str!("../../../../prompts/json/conversations.md"));
                if memory {
                    text.push_str("Use action ancestor_sources to locate earlier evidence.\n");
                }
                if controller {
                    text.push_str(include_str!("../../../../prompts/json/owned_tasks.md"));
                }
            }
        } else {
            text.push_str("Never print a tool invocation in a message. Group small independent lookups in read.also or inspect.also (8 KiB shared). Wait for the receipt before a dependent action.\n");
            if root {
                text.push_str("Answer ordinary questions with a plain assistant message. To send a non-terminal initial reply or progress update while continuing work, either include brief user-facing text alongside a tool call or call send_update (do not duplicate the same message in both).\n");
            }
            if controller {
                text.push_str("delegate, agent_send, agent_cancel, agent_status, and agent_merge return immediately so you can keep working in parallel. Call idle (or emit a plain reply) when you have no independent work left while active children are running.\n");
            }
            if conversations {
                text.push_str("Use conversation_send for peer coordination.\n");
            }
            if format == Format::Agent {
                text.push_str("Polaris owns workspace access, task evidence, and long-term memory centrally. Use only Polaris tools and never write to or rely on third-party local memory files or external agent scratchpads.\n");
                text.push_str("After a done/deliver/blocked/idle acknowledgement, end the turn without repeating it. Continue on any verification feedback or next event.\n");
            } else {
                text.push_str("Use the available functions directly. Send at most one function call per response.\n");
            }
        }
        text
    }
}

#[cfg(test)]
mod tests;
