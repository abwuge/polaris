//! A role shares one execution contract. Only its transport selects the
//! response syntax. A model preset cannot add tools or change permissions.
use super::Executor;
use crate::profile::{
    automatic_profile, client_transport, guidance_for, model_name, resolve_execution_profile,
};
use polaris_core::{
    AgentRole, AppSettings, ExecutionKnobs, ExecutionPolicySnapshot, ExecutionTransport,
    PromptProfile, RuntimeTuning,
};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Policy {
    pub profile: PromptProfile,
    pub replace_bytes: usize,
    pub title_chars: usize,
    pub phase_chars: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self::new(PromptProfile::Generic, &RuntimeTuning::default())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Format {
    Json,
    Functions,
    Agent,
}

/// Local observation of the selected host guidance. It does not describe
/// a provider's private instructions, caching or the contents of a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DecisionProfile {
    #[serde(flatten)]
    model: crate::llm::ModelId,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_id: Option<String>,
    transport: Format,
    preset: PromptProfile,
    guidance: Guidance,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Guidance {
    Shared,
    Family,
    Model,
}

/// Match a complete family component, including gateway-prefixed model IDs.
/// OpenAI-compatible endpoints and agent hosts can serve multiple vendors.
pub(super) fn automatic(id: &str, protocol: Option<&str>) -> PromptProfile {
    automatic_profile(id, protocol)
}

impl Executor {
    /// Bind before restoring the checkpoint. A resumed role keeps its original
    /// preset and write limit, even if the settings editor has since changed.
    pub(crate) fn configure_prompt(&mut self, settings: &AppSettings) {
        let snapshot = ExecutionPolicySnapshot::from_settings(settings);
        let transport = client_transport(self.client.as_ref());
        let resolved = resolve_execution_profile(
            &snapshot,
            &self.model.id,
            self.client.provider_protocol(),
            self.role,
            transport,
        );
        self.state.prompt = Policy::from_knobs(resolved.profile, resolved.knobs, &settings.tuning);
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
        resolve_execution_profile(
            &policy,
            &self.model.id,
            self.client.provider_protocol(),
            self.role,
            self.execution_transport(),
        )
        .knobs
    }

    pub(crate) fn set_economy_worker(&mut self, worker: Option<polaris_core::RoleSettings>) {
        self.economy_worker = worker;
    }

    pub(crate) fn economy_worker(&self) -> Option<polaris_core::RoleSettings> {
        self.economy_worker.clone()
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
        let preset = self.state.prompt.profile;
        let hint = guidance(preset, model_name(&self.model.id));
        let selected = if hint.is_empty() {
            Guidance::Shared
        } else if hint == guidance(preset, "") {
            Guidance::Family
        } else {
            Guidance::Model
        };
        DecisionProfile {
            model: self.model.clone(),
            profile_id: self.state.bound_model.as_ref()
                .filter(|binding| binding.model_id == self.model.id && !binding.profile_id.is_empty())
                .map(|binding| binding.profile_id.clone()),
            transport: self.prompt_format(),
            preset,
            guidance: selected,
            revision: (!hint.is_empty()).then(|| crate::util::hash(hint)[..16].to_owned()),
        }
    }

    pub(super) fn instructions(&self) -> String {
        self.state.prompt.render(
            &self.model.id,
            self.prompt_format(),
            self.role,
            self.conversations,
            self.memory_enabled,
            self.economy_worker.as_ref(),
        )
    }
}

impl Policy {
    fn new(profile: PromptProfile, tuning: &RuntimeTuning) -> Self {
        Self {
            profile,
            replace_bytes: tuning.replace_kib as usize * 1024,
            title_chars: tuning.task_title_chars as usize,
            phase_chars: tuning.phase_chars as usize,
        }
    }

    fn from_knobs(profile: PromptProfile, knobs: ExecutionKnobs, tuning: &RuntimeTuning) -> Self {
        Self {
            profile,
            replace_bytes: knobs.replace_kib as usize * 1024,
            title_chars: tuning.task_title_chars as usize,
            phase_chars: tuning.phase_chars as usize,
        }
    }

    fn render(
        self,
        model: &str,
        format: Format,
        role: AgentRole,
        conversations: bool,
        memory: bool,
        economy_worker: Option<&polaris_core::RoleSettings>,
    ) -> String {
        let controller = super::can_delegate(role);
        let root = role == AgentRole::Assistant;
        let mut text = match role {
            AgentRole::Assistant => include_str!("../../../../prompts/root.md"),
            AgentRole::TechDirector => "You own the subsystem assigned by your parent. Plan and integrate its parts in this workspace. Return verified results and any file paths to the parent with done.\n",
            _ => include_str!("../../../../prompts/executor.md"),
        }.to_owned();
        if controller {
            text.push('\n');
            text.push_str(include_str!("../../../../prompts/controller.md"));
            if let Some(worker) = economy_worker {
                let effort_hint = worker
                    .reasoning_effort
                    .as_ref()
                    .map(|effort| format!("defaulting to {}", effort.as_str()))
                    .unwrap_or_else(|| "at your current reasoning effort".into());
                writeln!(
                    text,
                    "\nAn economy worker is available ({} {}). For a new executor with a settled approach and a check that can reject a wrong result, set economy: true in delegate and omit model (optionally pass a reasoning_effort supported by {}, or omit reasoning_effort to inherit). Give the inputs, decision, deliverable and check. Keep ambiguous diagnosis and trade-offs at the planning tier.",
                    worker.model_override, effort_hint, worker.model_override
                )
                .unwrap();
            }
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
                text.push_str("\nUse delegate for ordinary parallel work. Pass selected public tool message UUIDs via activity_ids. Start an owned task only when an independent conversation is needed, writing its goal in the user's language. Avoid workspace conflicts and never use user credentials to simulate submissions. Await actual results before delivery. A stop receipt only confirms the request.\n");
            }
        }
        if memory {
            text.push_str(crate::memory::LIVE_REFLECTION_INSTRUCTIONS);
        }
        text.push_str(guidance(self.profile, model_name(model)));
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
                text.push_str("Use handoff only for an addressed message or supervision alert during delegation. An empty handoffs list is valid.\n");
            }
            if conversations {
                text.push_str("Use conversation_send for peer coordination.\n");
            }
            if format == Format::Agent {
                text.push_str("Polaris owns workspace access, task evidence, and long-term memory centrally. Use only Polaris tools and never write to or rely on third-party local memory files or external agent scratchpads.\n");
                text.push_str("After a submission acknowledgement, end the turn without repeating it. Continue on any verification feedback.\n");
                if controller {
                    let names = if conversations {
                        "delegate or conversation_await_task"
                    } else {
                        "delegate"
                    };
                    writeln!(text, "After {names} is queued, stop and await the host's follow-up. Do not poll or assume success.").unwrap();
                }
            } else {
                text.push_str("Use the available functions directly. Send at most one function call per response.\n");
            }
        }
        text
    }
}

/// Short workflow hints for decisions observed in real work. Keep the
/// common permissions, tool contracts and acceptance criteria above.
fn guidance(profile: PromptProfile, model: &str) -> &'static str {
    guidance_for(profile, model)
}

#[cfg(test)]
mod tests;
