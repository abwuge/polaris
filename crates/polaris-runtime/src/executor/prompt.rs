//! A role shares one execution contract. Only its transport selects the
//! response syntax. A model preset cannot add tools or change permissions.
use super::Executor;
use polaris_core::{AgentRole, AppSettings, PromptProfile, RuntimeTuning};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Policy {
    pub profile: PromptProfile,
    pub replace_bytes: usize,
    pub title_chars: usize,
    pub phase_chars: usize,
    pub economy_delegation: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self::new(PromptProfile::Generic, &RuntimeTuning::default())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Json,
    Functions,
    Agent,
}

fn model_name(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// Match a complete family component, including gateway-prefixed model IDs.
/// OpenAI-compatible endpoints and agent hosts can serve multiple vendors.
pub(super) fn automatic(id: &str, protocol: Option<&str>) -> PromptProfile {
    use PromptProfile::*;
    let name = model_name(id).to_ascii_lowercase();
    match name.split(['-', ':', '@']).next().unwrap_or_default() {
        "gpt" | "chatgpt" | "o1" | "o3" | "o4" => Gpt,
        "gemini" => Gemini,
        "claude" => Claude,
        "deepseek" => Deepseek,
        "grok" => Grok,
        _ => match protocol {
            Some("anthropic") => Claude,
            Some("gemini") => Gemini,
            Some("deepseek") => Deepseek,
            Some("xai") => Grok,
            Some("ollama") => Local,
            _ => Generic,
        },
    }
}

impl Executor {
    /// Bind before restoring the checkpoint. A resumed role keeps its original
    /// preset and write limit, even if the settings editor has since changed.
    pub(crate) fn configure_prompt(&mut self, settings: &AppSettings) {
        let profile = match settings.prompt_profile(&self.model.id) {
            PromptProfile::Auto => automatic(&self.model.id, self.client.provider_protocol()),
            selected => selected,
        };
        self.state.prompt = Policy::new(profile, &settings.tuning);
    }

    pub(crate) fn set_economy_worker(&mut self, worker: Option<polaris_core::RoleSettings>) {
        self.state.prompt.economy_delegation = worker.is_some();
        self.economy_worker = worker;
    }

    pub(crate) fn economy_worker(&self) -> Option<polaris_core::RoleSettings> {
        self.economy_worker.clone()
    }

    pub(super) fn instructions(&self) -> String {
        let format = if self.client.agent().is_some() {
            Format::Agent
        } else if self.client.supports_native_tools() {
            Format::Functions
        } else {
            Format::Json
        };
        self.state.prompt.render(
            &self.model.id,
            format,
            self.role,
            self.conversations,
            self.memory_enabled,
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
            economy_delegation: false,
        }
    }

    fn render(
        self,
        model: &str,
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
        }.to_owned();
        if controller {
            text.push('\n');
            text.push_str(include_str!("../../../../prompts/controller.md"));
            if self.economy_delegation {
                text.push_str("\nAn economy worker is available. In the same delegate call, set economy: true for a new executor with a settled approach, narrow ownership, and a check that can reject a wrong result. Give it the exact inputs, decision already made, deliverable and check; keep architecture, ambiguous diagnosis, and trade-offs at the planning tier. Do not make a separate model-selection call.\n");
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
            text.push_str("Never print a tool invocation in a message. Wait for the receipt before a dependent action.\n");
            if root {
                text.push_str("Answer ordinary questions with a plain assistant message.\n");
            }
            if controller {
                text.push_str("Use handoff only for an addressed message or supervision alert during delegation. An empty handoffs list is valid.\n");
            }
            if conversations {
                text.push_str("Use conversation_send for peer coordination.\n");
            }
            if format == Format::Agent {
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

/// Short workflow hints only. Exact variants address observed overlong shell
/// output, guessed file offsets and conflicts on stale replacements.
fn guidance(profile: PromptProfile, model: &str) -> &'static str {
    use PromptProfile::*;
    match profile {
        Gpt if model.eq_ignore_ascii_case("gpt-6.3-astra") =>
            "\nUse inspect for literal searches and read with max_bytes for matching regions. When a command is necessary, bound large listings and logs at the source. Avoid resubmitting unchanged claims after review.\n",
        Gpt =>
            "\nUse the smallest relevant file ranges and command output. After an interruption, check for the actual effect before repeating a command.\n",
        Gemini if model.eq_ignore_ascii_case("gemini-4-neon") =>
            "\nCopy the file's next_offset exactly. Never estimate UTF-8 positions from characters. For replace, choose a short unique anchor. On a conflict, re-read the affected region and revise the match.\n",
        Gemini =>
            "\nKeep file, receipt and transcript cursors separate. Continue only from the corresponding returned cursor. Recheck totals against the latest complete results.\n",
        Claude =>
            "\nKeep quoted examples separate from live instructions. Use exact field names and argument types. Make the current decision without adding an explanatory wrapper.\n",
        Deepseek =>
            "\nPreserve string, number and boolean types. Keep reasoning out of operation arguments and return only the selected action or answer in the required format.\n",
        Grok =>
            "\nBase current-state claims on dated evidence or fresh observations. Use only the capabilities supplied for this role and state any remaining uncertainty.\n",
        Local =>
            "\nWork in narrow ranges. Prefer a short exact change to regenerating an unchanged file. Keep observations focused on the next decision.\n",
        Generic | Auto => "",
    }
}

#[cfg(test)]
mod tests;
