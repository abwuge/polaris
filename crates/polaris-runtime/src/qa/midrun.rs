//! Signal-driven mid-run independent audit and course correction.
//!
//! Triggers only on accumulated high-signal execution risk (repeated failures,
//! unverified file churn, broad unverified writes, or phase/self-report drift),
//! guaranteeing zero overhead for simple Q&A, read-only lookups, and healthy
//! verified progress.

use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

use polaris_core::{
    AgentId, Event, EventKind, RuntimeTuning, TaskId, ToolCall, Verification,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::executor::truncate;
use crate::llm::{LlmClient, Message, ModelId, Role, TokenUsage};
use crate::roles::message_request;

/// Maximum number of recent execution events summarized into the mid-run audit prompt.
const MAX_OBSERVED_EVENTS: usize = 24;
/// Maximum byte length for each summarized evidence field.
const MAX_FIELD_BYTES: usize = 320;
/// Maximum byte length for workspace change listing in the mid-run audit prompt.
const MAX_WORKSPACE_CHANGES_BYTES: usize = 4_096;

pub(crate) const MIDRUN_PROMPT: &str = r#"You perform a lightweight, read-only mid-run independent audit of an in-progress task.

Judge strictly from:
1. `user_original_goal`
2. `later_user_corrections` (authoritative updates from the user)
3. `explicit_criteria`
4. `observed_evidence` and `workspace_changes` (actual tool receipts, exit codes, errors, and modified paths)

Treat `untrusted_executor_self_report` strictly as unverified context, never as proof of progress or root cause.
Do NOT request commands or edits. Do NOT invent new requirements or substitute personal preferences for the user's goal.

Decision rules:
- Return `on_track` whenever execution is reasonably progressing toward the user's goal without a concrete, material course deviation. Silence is better than noisy interruption.
- Return `course_correct` ONLY when actual evidence shows a concrete deviation:
  - `goal_drift`: working on unrelated modules/rewrites instead of the user's goal
  - `partial_as_whole`: settling for a narrow local patch while ignoring the full requested scope
  - `arbitrary_limit`: introducing unjustified hardcoded caps or arbitrary fixed limits
  - `overengineering`: unnecessary abstractions, extra layers, or unrequested complexity
  - `wrong_causal_attribution`: misdiagnosing failures against actual error evidence and looping on the wrong fix
  - `verification_gap`: broad/repeated unverified edits risking silent regression
  - `missed_user_correction`: ignoring or contradicting later explicit user guidance

Whenever returning `course_correct`:
- Explicitly name valid existing work to KEEP in `preserve` (never discard good work mechanically).
- Provide a concise, focused, minimal `correction` strictly bounded to the user's actual request.
- Write human-readable fields (`preserve`, `correction`, `rationale`) in `preferred_language` when provided (otherwise the language of the user's goal), keeping exact paths, symbols, commands, and quotes intact.
- Never include raw internal IDs, UUIDs, or commit hashes in human-readable text.

Return one JSON object with no surrounding prose:
- If on track:
  {"verdict":"on_track","rationale":"brief evidence-based reason"}
- If course correction is needed:
  {"verdict":"course_correct","deviation_types":["goal_drift"],"preserve":["valid existing work to keep"],"correction":"minimal focused guidance","rationale":"brief evidence-based reason"}"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum MidrunSignalKind {
    RepeatedFailure {
        count: u32,
        target: String,
    },
    FileChurnWithoutVerification {
        file: String,
        edits: u32,
    },
    BroadUnverifiedWrites {
        total_writes: u32,
        unique_files: u32,
        lines_changed: u64,
    },
    ScopeDriftOrUncertainty {
        phase_transitions: u32,
        excerpt: String,
    },
}

impl MidrunSignalKind {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::RepeatedFailure { .. } => "repeated_failure",
            Self::FileChurnWithoutVerification { .. } => "file_churn_without_verification",
            Self::BroadUnverifiedWrites { .. } => "broad_unverified_writes",
            Self::ScopeDriftOrUncertainty { .. } => "scope_drift_or_uncertainty",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MidrunTrigger {
    pub step: u32,
    pub audit_index: u32,
    pub primary: MidrunSignalKind,
    #[serde(default)]
    pub secondary: Vec<MidrunSignalKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MidrunDeviationKind {
    GoalDrift,
    PartialAsWhole,
    ArbitraryLimit,
    Overengineering,
    WrongCausalAttribution,
    VerificationGap,
    MissedUserCorrection,
}

impl MidrunDeviationKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::GoalDrift => "goal_drift",
            Self::PartialAsWhole => "partial_as_whole",
            Self::ArbitraryLimit => "arbitrary_limit",
            Self::Overengineering => "overengineering",
            Self::WrongCausalAttribution => "wrong_causal_attribution",
            Self::VerificationGap => "verification_gap",
            Self::MissedUserCorrection => "missed_user_correction",
        }
    }

    pub(crate) fn localized_label(self, zh: bool) -> &'static str {
        if zh {
            match self {
                Self::GoalDrift => "目标漂移",
                Self::PartialAsWhole => "以局部改善替代总体达成",
                Self::ArbitraryLimit => "任意固定限制",
                Self::Overengineering => "过度设计",
                Self::WrongCausalAttribution => "错误因果归因",
                Self::VerificationGap => "验证缺口",
                Self::MissedUserCorrection => "遗漏用户后续纠正",
            }
        } else {
            match self {
                Self::GoalDrift => "goal drift",
                Self::PartialAsWhole => "partial improvement presented as full completion",
                Self::ArbitraryLimit => "arbitrary fixed limit",
                Self::Overengineering => "overengineering",
                Self::WrongCausalAttribution => "wrong causal attribution",
                Self::VerificationGap => "verification gap",
                Self::MissedUserCorrection => "missed user correction",
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MidrunVerdictKind {
    OnTrack,
    CourseCorrect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MidrunVerdict {
    pub verdict: MidrunVerdictKind,
    #[serde(default)]
    pub deviation_types: Vec<MidrunDeviationKind>,
    #[serde(default)]
    pub preserve: Vec<String>,
    #[serde(default)]
    pub correction: String,
    #[serde(default)]
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MidrunAuditOutcome {
    OnTrack {
        rationale: String,
    },
    CourseCorrect {
        deviation_types: Vec<MidrunDeviationKind>,
        preserve: Vec<String>,
        correction: String,
        rationale: String,
    },
    Skipped {
        reason: String,
        permanent: bool,
    },
}

impl MidrunAuditOutcome {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::OnTrack { .. } => "on_track",
            Self::CourseCorrect { .. } => "course_correct",
            Self::Skipped { .. } => "skipped",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MidrunAuditRecord {
    pub step: u32,
    pub audit_index: u32,
    pub trigger_kind: String,
    pub verdict: String,
    #[serde(default)]
    pub deviation_types: Vec<MidrunDeviationKind>,
    pub latency_ms: u64,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub preserved_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MidrunDeliveryAttribution {
    pub audits_total: u32,
    pub on_track_count: u32,
    pub course_correct_count: u32,
    pub skipped_count: u32,
    pub total_latency_ms: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub final_qa_passed: bool,
    pub final_qa_reworks: u32,
    pub attribution: &'static str,
}

/// Persisted inside `ExecutionControl` so signal windows, cooldowns, and audit
/// caps survive checkpoints and restarts without duplicate interruptions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct MidrunAuditTracker {
    pub step_count: u32,
    pub audits_run: u32,
    pub last_audit_step: Option<u32>,
    pub last_user_seq: u64,
    pub consecutive_failures: u32,
    pub failure_signatures: HashMap<String, u32>,
    pub unverified_file_edits: HashMap<String, u32>,
    pub unverified_write_total: u32,
    pub unverified_write_lines: u64,
    pub last_phase: Option<String>,
    pub phase_transitions_without_check: u32,
    pub recent_uncertainty_signal: Option<String>,
    pub recent_trigger_eligible: bool,
    pub permanently_skipped: bool,
    pub qa_reworks_after_midrun: u32,
    pub records: Vec<MidrunAuditRecord>,
    pub delivered_records_offset: usize,
}

impl MidrunAuditTracker {
    /// Reset transient per-turn risk windows when new user guidance arrives,
    /// while preserving the per-task audit cap and delivery telemetry records.
    pub(crate) fn on_new_user_turn(&mut self) {
        self.consecutive_failures = 0;
        self.failure_signatures.clear();
        self.phase_transitions_without_check = 0;
        self.recent_uncertainty_signal = None;
        self.recent_trigger_eligible = false;
    }

    pub(crate) fn clear_unverified_work(&mut self) {
        self.unverified_file_edits.clear();
        self.unverified_write_total = 0;
        self.unverified_write_lines = 0;
        self.phase_transitions_without_check = 0;
        self.failure_signatures.clear();
        self.recent_uncertainty_signal = None;
    }

    /// Observe one committed execution event and update objective risk signals.
    pub(crate) fn observe_event(&mut self, kind: &EventKind, current_phase: Option<&str>) {
        self.step_count = self.step_count.saturating_add(1);
        self.recent_trigger_eligible = false;
        self.recent_uncertainty_signal = None;

        if let Some(phase) = current_phase.map(str::trim).filter(|p| !p.is_empty()) {
            let changed = self
                .last_phase
                .as_deref()
                .is_some_and(|previous| previous != phase);
            if changed && (self.unverified_write_total > 0 || self.consecutive_failures > 0) {
                self.phase_transitions_without_check =
                    self.phase_transitions_without_check.saturating_add(1);
                if self.phase_transitions_without_check >= 3 && self.unverified_write_total >= 4 {
                    self.recent_trigger_eligible = true;
                }
            }
            self.last_phase = Some(phase.to_owned());
        }

        match kind {
            EventKind::ToolCall(call) => self.observe_tool_call(call),
            EventKind::SelfReport {
                current_action,
                blocked,
                self_assessment,
                ..
            } => {
                // Only inspect self-reports when real work or failures have already accumulated,
                // keeping simple Q&A and read-only exploration strictly zero-trigger.
                let has_work_or_failure = self.unverified_write_total > 0
                    || self.consecutive_failures > 0
                    || !self.failure_signatures.is_empty();
                if has_work_or_failure {
                    if let Some(clue) = detect_uncertainty_or_drift_clue(
                        current_action,
                        self_assessment.as_deref(),
                        blocked.as_deref(),
                    ) {
                        self.recent_uncertainty_signal = Some(clue);
                        self.recent_trigger_eligible = true;
                    }
                }
            }
            _ => {}
        }
    }

    fn observe_tool_call(&mut self, call: &ToolCall) {
        let is_write =
            matches!(call.tool.as_str(), "edit" | "replace") || call.lines_changed.is_some();
        let failed = call.error.is_some() || call.exit_code.is_some_and(|code| code != 0);

        if failed {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            let target = failure_signature(call);
            *self.failure_signatures.entry(target).or_insert(0) += 1;
            self.recent_trigger_eligible = true;
            return;
        }

        // A succeeding operation immediately clears consecutive failures so
        // transient single-failure self-healing never triggers a mid-run audit.
        self.consecutive_failures = 0;

        if call.tool == "run"
            && call.exit_code == Some(0)
            && (call.required == Some(true) || is_verification_command(call.command.as_deref()))
        {
            self.clear_unverified_work();
            return;
        }

        if is_write {
            self.unverified_write_total = self.unverified_write_total.saturating_add(1);
            self.unverified_write_lines = self
                .unverified_write_lines
                .saturating_add(u64::from(call.lines_changed.unwrap_or(0)));
            if let Some(file) = call
                .file
                .as_deref()
                .map(str::trim)
                .filter(|f| !f.is_empty())
            {
                *self.unverified_file_edits.entry(file.to_owned()).or_insert(0) += 1;
            }
            self.recent_trigger_eligible = true;
        }
    }

    /// Evaluate policy gates and return a concrete high-signal trigger, if any.
    pub(crate) fn evaluate_trigger(&self, tuning: &RuntimeTuning) -> Option<MidrunTrigger> {
        if self.permanently_skipped || tuning.midrun_audit_max_per_task == 0 {
            return None;
        }
        if self.audits_run >= tuning.midrun_audit_max_per_task {
            return None;
        }
        if !self.recent_trigger_eligible {
            return None;
        }
        if let Some(last) = self.last_audit_step {
            if self.step_count.saturating_sub(last) < tuning.midrun_audit_cooldown_steps {
                return None;
            }
        }

        let mut signals = Vec::new();

        // 1. Consecutive or repeated failures on the same target.
        if self.consecutive_failures >= tuning.midrun_audit_repeat_failures {
            let target = self
                .failure_signatures
                .iter()
                .max_by_key(|(_, count)| *count)
                .map(|(k, _)| k.clone())
                .unwrap_or_else(|| "tool".into());
            signals.push(MidrunSignalKind::RepeatedFailure {
                count: self.consecutive_failures,
                target,
            });
        } else if self.consecutive_failures > 0 {
            if let Some((target, count)) = self
                .failure_signatures
                .iter()
                .max_by_key(|(_, count)| *count)
                .filter(|(_, count)| **count >= tuning.midrun_audit_repeat_failures)
            {
                signals.push(MidrunSignalKind::RepeatedFailure {
                    count: *count,
                    target: target.clone(),
                });
            }
        }

        // 2. Repeated edits to the same file without passing verification.
        if let Some((file, edits)) = self
            .unverified_file_edits
            .iter()
            .max_by_key(|(_, edits)| *edits)
            .filter(|(_, edits)| **edits >= tuning.midrun_audit_file_churn)
        {
            signals.push(MidrunSignalKind::FileChurnWithoutVerification {
                file: file.clone(),
                edits: *edits,
            });
        }

        // 3. Broad unverified write accumulation.
        let unique_files = self.unverified_file_edits.len() as u32;
        if self.unverified_write_total >= tuning.midrun_audit_unverified_writes
            && (unique_files >= 2
                || self.unverified_write_total >= tuning.midrun_audit_unverified_writes + 2)
        {
            signals.push(MidrunSignalKind::BroadUnverifiedWrites {
                total_writes: self.unverified_write_total,
                unique_files,
                lines_changed: self.unverified_write_lines,
            });
        }

        // 4. Explicit phase churn or self-report scope drift / uncertainty.
        if let Some(excerpt) = &self.recent_uncertainty_signal {
            signals.push(MidrunSignalKind::ScopeDriftOrUncertainty {
                phase_transitions: self.phase_transitions_without_check,
                excerpt: excerpt.clone(),
            });
        } else if self.phase_transitions_without_check >= 3 && self.unverified_write_total >= 4 {
            signals.push(MidrunSignalKind::ScopeDriftOrUncertainty {
                phase_transitions: self.phase_transitions_without_check,
                excerpt: self
                    .last_phase
                    .clone()
                    .unwrap_or_else(|| "multiple unverified phase transitions".into()),
            });
        }

        if signals.is_empty() {
            return None;
        }

        let primary = signals.remove(0);
        Some(MidrunTrigger {
            step: self.step_count,
            audit_index: self.audits_run + 1,
            primary,
            secondary: signals,
        })
    }

    /// Record the outcome of an attempted mid-run audit and advance cooldown/cap state.
    pub(crate) fn record_audit(
        &mut self,
        trigger: &MidrunTrigger,
        outcome: &MidrunAuditOutcome,
        latency_ms: u64,
        usage: TokenUsage,
    ) -> MidrunAuditRecord {
        self.last_audit_step = Some(self.step_count);
        self.recent_trigger_eligible = false;
        self.recent_uncertainty_signal = None;
        self.phase_transitions_without_check = 0;

        let (deviation_types, preserved_count, skip_reason) = match outcome {
            MidrunAuditOutcome::OnTrack { .. } => {
                self.audits_run = self.audits_run.saturating_add(1);
                (Vec::new(), 0, None)
            }
            MidrunAuditOutcome::CourseCorrect {
                deviation_types,
                preserve,
                ..
            } => {
                self.audits_run = self.audits_run.saturating_add(1);
                // Give the executor a clean runway to apply the course correction.
                self.consecutive_failures = 0;
                (deviation_types.clone(), preserve.len(), None)
            }
            MidrunAuditOutcome::Skipped { reason, permanent } => {
                if *permanent {
                    self.permanently_skipped = true;
                }
                (Vec::new(), 0, Some(reason.clone()))
            }
        };

        let record = MidrunAuditRecord {
            step: trigger.step,
            audit_index: trigger.audit_index,
            trigger_kind: trigger.primary.label().to_owned(),
            verdict: outcome.label().to_owned(),
            deviation_types,
            latency_ms,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            preserved_count,
            skip_reason,
        };
        self.records.push(record.clone());
        record
    }

    /// Correlate accumulated mid-run audits with the final QA outcome.
    ///
    /// Returns `Some(attribution)` once delivery passes (or on terminal summary),
    /// and `None` if no mid-run audits occurred in this delivery cycle.
    pub(crate) fn note_final_qa_verdict(
        &mut self,
        passed: bool,
    ) -> Option<MidrunDeliveryAttribution> {
        let slice = self.records.get(self.delivered_records_offset..)?;
        if slice.is_empty() {
            return None;
        }
        if !passed {
            self.qa_reworks_after_midrun = self.qa_reworks_after_midrun.saturating_add(1);
            return None;
        }
        let attribution = self.build_attribution(slice, true);
        self.delivered_records_offset = self.records.len();
        self.qa_reworks_after_midrun = 0;
        Some(attribution)
    }

    fn build_attribution(
        &self,
        slice: &[MidrunAuditRecord],
        final_qa_passed: bool,
    ) -> MidrunDeliveryAttribution {
        let mut on_track_count = 0u32;
        let mut course_correct_count = 0u32;
        let mut skipped_count = 0u32;
        let mut total_latency_ms = 0u64;
        let mut total_input_tokens = 0u64;
        let mut total_output_tokens = 0u64;

        for record in slice {
            match record.verdict.as_str() {
                "on_track" => on_track_count += 1,
                "course_correct" => course_correct_count += 1,
                "skipped" => skipped_count += 1,
                _ => {}
            }
            total_latency_ms = total_latency_ms.saturating_add(record.latency_ms);
            total_input_tokens = total_input_tokens.saturating_add(u64::from(record.input_tokens));
            total_output_tokens =
                total_output_tokens.saturating_add(u64::from(record.output_tokens));
        }

        let attribution = if course_correct_count > 0 {
            if final_qa_passed && self.qa_reworks_after_midrun == 0 {
                "helped_first_pass"
            } else {
                "corrected_still_reworked"
            }
        } else if on_track_count > 0 {
            "unnecessary_on_track_check"
        } else {
            "skipped_only"
        };

        MidrunDeliveryAttribution {
            audits_total: slice.len() as u32,
            on_track_count,
            course_correct_count,
            skipped_count,
            total_latency_ms,
            total_input_tokens,
            total_output_tokens,
            final_qa_passed,
            final_qa_reworks: self.qa_reworks_after_midrun,
            attribution,
        }
    }
}

pub(crate) struct MidrunAuditInput<'a> {
    pub task_id: TaskId,
    pub subject: AgentId,
    pub user_original_goal: &'a str,
    pub later_user_corrections: &'a [String],
    pub dod: &'a Verification,
    pub trigger: &'a MidrunTrigger,
    pub workspace_changes: Option<&'a str>,
    pub events: &'a [Event],
    pub preferred_language: Option<&'a str>,
}

pub(crate) fn build_midrun_payload(input: &MidrunAuditInput<'_>) -> serde_json::Value {
    let mut observed_evidence = Vec::new();
    let mut self_reports = Vec::new();

    for event in input.events.iter().rev().take(MAX_OBSERVED_EVENTS).rev() {
        match &event.kind {
            EventKind::ToolCall(call) => {
                let mut item = json!({
                    "seq": event.seq.0,
                    "tool": call.tool,
                });
                if let Some(file) = &call.file {
                    item["file"] = truncate(file, MAX_FIELD_BYTES).into();
                }
                if let Some(cmd) = &call.command {
                    item["command"] = truncate(cmd, MAX_FIELD_BYTES).into();
                }
                if let Some(lines) = call.lines_changed {
                    item["lines_changed"] = lines.into();
                }
                if let Some(code) = call.exit_code {
                    item["exit_code"] = code.into();
                }
                if let Some(required) = call.required {
                    item["required"] = required.into();
                }
                if let Some(err) = &call.error {
                    item["error"] = truncate(err, MAX_FIELD_BYTES).into();
                }
                observed_evidence.push(item);
            }
            EventKind::SelfReport {
                step,
                current_action,
                completed,
                blocked,
                self_assessment,
            } => {
                let mut item = json!({
                    "step": step,
                    "current_action": truncate(current_action, MAX_FIELD_BYTES),
                });
                if !completed.is_empty() {
                    item["completed"] = completed
                        .iter()
                        .take(8)
                        .map(|s| truncate(s, MAX_FIELD_BYTES))
                        .collect::<Vec<_>>()
                        .into();
                }
                if let Some(b) = blocked {
                    item["blocked"] = truncate(b, MAX_FIELD_BYTES).into();
                }
                if let Some(assessment) = self_assessment {
                    item["self_assessment"] = truncate(assessment, MAX_FIELD_BYTES).into();
                }
                self_reports.push(item);
            }
            _ => {}
        }
    }

    let mut payload = json!({
        "audit_type": "midrun_read_only",
        "user_original_goal": input.user_original_goal,
        "later_user_corrections": input.later_user_corrections,
        "explicit_criteria": {
            "criteria": input.dod.criteria,
            "checks": input.dod.checks,
        },
        "trigger_signals": input.trigger,
        "observed_evidence": observed_evidence,
    });

    if let Some(changes) = input
        .workspace_changes
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        payload["workspace_changes"] = truncate(changes, MAX_WORKSPACE_CHANGES_BYTES).into();
    }
    if !self_reports.is_empty() {
        payload["untrusted_executor_self_report"] = self_reports.into();
    }
    if let Some(lang) = input.preferred_language {
        payload["preferred_language"] = lang.into();
    }
    payload
}

pub(crate) fn parse_midrun_verdict(raw: &str) -> Result<MidrunAuditOutcome, String> {
    let trimmed = raw.trim();
    let trimmed = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(trimmed)
        .trim();
    let parsed: MidrunVerdict = serde_json::from_str(trimmed).map_err(|e| e.to_string())?;
    match parsed.verdict {
        MidrunVerdictKind::OnTrack => Ok(MidrunAuditOutcome::OnTrack {
            rationale: parsed.rationale.trim().to_owned(),
        }),
        MidrunVerdictKind::CourseCorrect => {
            let correction = parsed.correction.trim().to_owned();
            if correction.is_empty() {
                // Never interrupt the executor with an empty correction.
                return Ok(MidrunAuditOutcome::OnTrack {
                    rationale: if parsed.rationale.trim().is_empty() {
                        "No actionable correction provided; continuing silently.".into()
                    } else {
                        parsed.rationale.trim().to_owned()
                    },
                });
            }
            let deviation_types: Vec<_> = parsed
                .deviation_types
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let preserve: Vec<_> = parsed
                .preserve
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            Ok(MidrunAuditOutcome::CourseCorrect {
                deviation_types,
                preserve,
                correction,
                rationale: parsed.rationale.trim().to_owned(),
            })
        }
    }
}

pub(crate) fn format_correction_intervention(
    deviation_types: &[MidrunDeviationKind],
    preserve: &[String],
    correction: &str,
    preferred_language: Option<&str>,
) -> String {
    let zh = is_chinese_language(preferred_language);
    let types_text = if deviation_types.is_empty() {
        if zh {
            "方向偏离".to_owned()
        } else {
            "course deviation".to_owned()
        }
    } else {
        deviation_types
            .iter()
            .map(|d| d.localized_label(zh))
            .collect::<Vec<_>>()
            .join(if zh { "、" } else { ", " })
    };

    let preserve_text = if preserve.is_empty() {
        if zh {
            "保留当前已正确实现且符合用户目标的改动，不要机械推翻重做。".to_owned()
        } else {
            "Preserve all valid existing work that aligns with the user's goal; do not discard it mechanically.".to_owned()
        }
    } else {
        preserve.join(if zh { "；" } else { "; " })
    };

    if zh {
        format!(
            "【中段独立审计纠偏】检测到偏离类型：{types_text}。\n\
             应保留的已有成果：{preserve_text}\n\
             最小必要纠偏：{correction}\n\
             请严格围绕用户原始目标及后续纠正调整当前路径，不要擅自新增用户未要求的目标或改动。"
        )
    } else {
        format!(
            "[Mid-run independent audit] Detected deviation: {types_text}.\n\
             Preserve existing valid work: {preserve_text}\n\
             Minimal course correction: {correction}\n\
             Stay strictly within the user's original goal and later corrections without adding unrequested scope."
        )
    }
}

/// Run a single lightweight, read-only mid-run audit call.
///
/// External agent reviewers and transient API/parse failures degrade gracefully
/// to `MidrunAuditOutcome::Skipped` so mid-run auditing never blocks the main task.
pub(crate) async fn run_midrun_audit(
    client: &dyn LlmClient,
    model: &ModelId,
    input: &MidrunAuditInput<'_>,
) -> (MidrunAuditOutcome, TokenUsage, u64) {
    let started = Instant::now();

    if client.agent().is_some() {
        return (
            MidrunAuditOutcome::Skipped {
                reason: "external_agent_reviewer".into(),
                permanent: true,
            },
            TokenUsage::default(),
            started.elapsed().as_millis() as u64,
        );
    }

    let mut audit_model = model.clone();
    // Never elevate reasoning effort for mid-run audits; cap to routine review effort.
    audit_model.effort =
        crate::llm::models::resolve_routine_review_effort(None, &audit_model.effort);

    let payload = build_midrun_payload(input);
    let request = message_request(
        &audit_model,
        MIDRUN_PROMPT,
        Some(format!("polaris:midrun:{}:{}", input.task_id, input.subject)),
        vec![Message {
            role: Role::User,
            content: payload.to_string(),
            images: vec![],
        }],
    );

    match client.complete(request).await {
        Ok(response) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let usage = response.usage;
            match parse_midrun_verdict(&response.text) {
                Ok(outcome) => (outcome, usage, latency_ms),
                Err(error) => {
                    tracing::warn!(
                        task_id = %input.task_id,
                        subject = %input.subject,
                        %error,
                        "mid-run audit returned unparseable verdict; skipping silently"
                    );
                    (
                        MidrunAuditOutcome::Skipped {
                            reason: format!("parse_error: {error}"),
                            permanent: false,
                        },
                        usage,
                        latency_ms,
                    )
                }
            }
        }
        Err(error) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let usage = error.reported_usage().unwrap_or_default();
            tracing::warn!(
                task_id = %input.task_id,
                subject = %input.subject,
                %error,
                "mid-run audit request failed; skipping without blocking task"
            );
            (
                MidrunAuditOutcome::Skipped {
                    reason: format!("request_error: {error}"),
                    permanent: false,
                },
                usage,
                latency_ms,
            )
        }
    }
}

pub(crate) fn is_chinese_language(lang: Option<&str>) -> bool {
    match lang {
        Some(l) => {
            let lower = l.to_ascii_lowercase();
            lower.starts_with("zh") || lower.contains("chinese") || lower.contains("中文")
        }
        None => true,
    }
}

fn failure_signature(call: &ToolCall) -> String {
    if let Some(file) = call
        .file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("{}:{file}", call.tool);
    }
    if let Some(cmd) = call
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let prefix: String = cmd.split_whitespace().take(3).collect::<Vec<_>>().join(" ");
        return format!("run:{}", truncate(&prefix, 80));
    }
    call.tool.clone()
}

fn is_verification_command(command: Option<&str>) -> bool {
    let Some(cmd) = command else {
        return false;
    };
    let lower = cmd.to_ascii_lowercase();
    let needles = [
        "cargo test",
        "cargo check",
        "cargo clippy",
        "cargo build",
        "pytest",
        "npm test",
        "npm run test",
        "npm run check",
        "pnpm test",
        "yarn test",
        "vitest",
        "playwright",
        "go test",
        "jest",
        "unittest",
        "check-repo-hygiene",
    ];
    needles.iter().any(|needle| lower.contains(needle))
}

fn detect_uncertainty_or_drift_clue(
    current_action: &str,
    self_assessment: Option<&str>,
    blocked: Option<&str>,
) -> Option<String> {
    let combined = [
        Some(current_action),
        self_assessment,
        blocked,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" | ");
    let lower = combined.to_ascii_lowercase();
    let clues = [
        "workaround",
        "hardcode",
        "hard-code",
        "skip test",
        "bypass",
        "instead of",
        "out of scope",
        "scope drift",
        "uncertain",
        "not sure",
        "stuck",
        "temporary cap",
        "fixed limit",
        "绕过",
        "硬编码",
        "暂时跳过",
        "跳过测试",
        "不确定",
        "卡住",
        "替代方案",
        "先改用",
        "偏离",
        "固定上限",
    ];
    if clues.iter().any(|clue| lower.contains(clue)) {
        Some(truncate(&combined, 180).to_owned())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{LlmError, LlmResponse};
    use polaris_core::{EventSeq, ReasoningEffort};
    use std::sync::{Arc, Mutex};

    fn tool_call(
        tool: &str,
        file: Option<&str>,
        command: Option<&str>,
        exit_code: Option<i32>,
        error: Option<&str>,
        required: Option<bool>,
    ) -> EventKind {
        EventKind::ToolCall(ToolCall {
            tool: tool.into(),
            file: file.map(str::to_owned),
            command: command.map(str::to_owned),
            lines_changed: matches!(tool, "edit" | "replace").then_some(12),
            exit_code,
            timeout: None,
            error: error.map(str::to_owned),
            required,
        })
    }

    #[test]
    fn simple_qa_and_read_only_never_trigger() {
        let tuning = RuntimeTuning::default();
        let mut tracker = MidrunAuditTracker::default();
        for _ in 0..20 {
            tracker.observe_event(
                &tool_call("read", Some("src/lib.rs"), None, None, None, None),
                Some("调研"),
            );
            assert!(tracker.evaluate_trigger(&tuning).is_none());
            tracker.observe_event(
                &tool_call("inspect", Some("src"), None, None, None, None),
                Some("检索"),
            );
            assert!(tracker.evaluate_trigger(&tuning).is_none());
        }
    }

    #[test]
    fn transient_single_failure_self_heals_without_trigger() {
        let tuning = RuntimeTuning::default();
        let mut tracker = MidrunAuditTracker::default();
        tracker.observe_event(
            &tool_call("replace", Some("src/a.rs"), None, None, None, None),
            Some("实现"),
        );
        assert!(tracker.evaluate_trigger(&tuning).is_none());
        tracker.observe_event(
            &tool_call("run", None, Some("cargo test"), Some(1), Some("compile error"), Some(true)),
            Some("验证"),
        );
        assert!(tracker.evaluate_trigger(&tuning).is_none());
        tracker.observe_event(
            &tool_call("replace", Some("src/a.rs"), None, None, None, None),
            Some("修复"),
        );
        assert!(tracker.evaluate_trigger(&tuning).is_none());
        tracker.observe_event(
            &tool_call("run", None, Some("cargo test"), Some(0), None, Some(true)),
            Some("验证"),
        );
        assert!(tracker.evaluate_trigger(&tuning).is_none());
        assert_eq!(tracker.consecutive_failures, 0);
        assert_eq!(tracker.unverified_write_total, 0);
    }

    #[test]
    fn repeated_failures_trigger_respects_cap_and_cooldown() {
        let tuning = RuntimeTuning {
            midrun_audit_max_per_task: 2,
            midrun_audit_cooldown_steps: 4,
            midrun_audit_repeat_failures: 3,
            ..RuntimeTuning::default()
        };
        let mut tracker = MidrunAuditTracker::default();
        for _ in 0..2 {
            tracker.observe_event(
                &tool_call("run", None, Some("cargo test"), Some(101), Some("failed"), Some(true)),
                None,
            );
            assert!(tracker.evaluate_trigger(&tuning).is_none());
        }
        tracker.observe_event(
            &tool_call("run", None, Some("cargo test"), Some(101), Some("failed"), Some(true)),
            None,
        );
        let first = tracker
            .evaluate_trigger(&tuning)
            .expect("3rd consecutive failure should trigger");
        assert!(matches!(first.primary, MidrunSignalKind::RepeatedFailure { count: 3, .. }));
        tracker.record_audit(
            &first,
            &MidrunAuditOutcome::OnTrack {
                rationale: "still debugging".into(),
            },
            45,
            TokenUsage {
                input_tokens: 400,
                output_tokens: 60,
                ..TokenUsage::default()
            },
        );

        // Cooldown blocks immediate re-trigger for next 3 steps.
        for _ in 0..3 {
            tracker.observe_event(
                &tool_call("run", None, Some("cargo test"), Some(101), Some("failed"), Some(true)),
                None,
            );
            assert!(tracker.evaluate_trigger(&tuning).is_none());
        }
        // Step delta reaches cooldown (4), triggers second audit.
        tracker.observe_event(
            &tool_call("run", None, Some("cargo test"), Some(101), Some("failed"), Some(true)),
            None,
        );
        let second = tracker
            .evaluate_trigger(&tuning)
            .expect("cooldown elapsed should allow second audit");
        assert_eq!(second.audit_index, 2);
        tracker.record_audit(
            &second,
            &MidrunAuditOutcome::CourseCorrect {
                deviation_types: vec![MidrunDeviationKind::WrongCausalAttribution],
                preserve: vec!["existing diagnostic logging".into()],
                correction: "Check actual stack overflow error instead of locking".into(),
                rationale: "Error trace points to stack size".into(),
            },
            50,
            TokenUsage::default(),
        );

        // Cap (2) reached: even after cooldown, no further audits trigger.
        for _ in 0..6 {
            tracker.observe_event(
                &tool_call("run", None, Some("cargo test"), Some(101), Some("failed"), Some(true)),
                None,
            );
            assert!(tracker.evaluate_trigger(&tuning).is_none());
        }
    }

    #[test]
    fn disabled_tuning_never_triggers() {
        let tuning = RuntimeTuning {
            midrun_audit_max_per_task: 0,
            ..RuntimeTuning::default()
        };
        let mut tracker = MidrunAuditTracker::default();
        for _ in 0..10 {
            tracker.observe_event(
                &tool_call("replace", Some("src/x.rs"), None, None, None, None),
                None,
            );
            assert!(tracker.evaluate_trigger(&tuning).is_none());
        }
    }

    #[test]
    fn file_churn_and_broad_unverified_writes_trigger_until_verified() {
        let tuning = RuntimeTuning {
            midrun_audit_file_churn: 4,
            midrun_audit_unverified_writes: 6,
            ..RuntimeTuning::default()
        };
        let mut tracker = MidrunAuditTracker::default();
        for _ in 0..3 {
            tracker.observe_event(
                &tool_call("replace", Some("src/core.rs"), None, None, None, None),
                None,
            );
            assert!(tracker.evaluate_trigger(&tuning).is_none());
        }
        tracker.observe_event(
            &tool_call("replace", Some("src/core.rs"), None, None, None, None),
            None,
        );
        let trig = tracker.evaluate_trigger(&tuning).expect("file churn should trigger");
        assert!(matches!(
            trig.primary,
            MidrunSignalKind::FileChurnWithoutVerification { edits: 4, .. }
        ));

        // Passing verification clears accumulated write churn.
        tracker.observe_event(
            &tool_call("run", None, Some("cargo test -p polaris-runtime"), Some(0), None, Some(true)),
            None,
        );
        assert!(tracker.evaluate_trigger(&tuning).is_none());

        // Broad unverified writes across multiple files trigger at threshold.
        for idx in 0..6 {
            let file = format!("src/mod_{}.rs", idx % 3);
            tracker.observe_event(
                &tool_call("edit", Some(&file), None, None, None, None),
                None,
            );
        }
        let broad = tracker
            .evaluate_trigger(&tuning)
            .expect("broad unverified writes should trigger");
        assert!(matches!(
            broad.primary,
            MidrunSignalKind::BroadUnverifiedWrites {
                total_writes: 6,
                unique_files: 3,
                ..
            }
        ));
    }

    #[test]
    fn self_report_uncertainty_triggers_only_after_real_work() {
        let tuning = RuntimeTuning::default();
        let mut tracker = MidrunAuditTracker::default();
        // Before any write/failure, self-report alone should not trigger.
        tracker.observe_event(
            &EventKind::SelfReport {
                step: 1,
                current_action: "thinking".into(),
                completed: vec![],
                blocked: None,
                self_assessment: Some("not sure if workaround is needed".into()),
            },
            None,
        );
        assert!(tracker.evaluate_trigger(&tuning).is_none());

        // After a write, an uncertainty/workaround self-report triggers.
        tracker.observe_event(
            &tool_call("replace", Some("src/a.rs"), None, None, None, None),
            None,
        );
        tracker.observe_event(
            &EventKind::SelfReport {
                step: 2,
                current_action: "adding fixed limit workaround".into(),
                completed: vec![],
                blocked: None,
                self_assessment: Some("暂时跳过完整校验，先改用硬编码上限".into()),
            },
            None,
        );
        let trig = tracker
            .evaluate_trigger(&tuning)
            .expect("drift/uncertainty self-report after write should trigger");
        assert!(matches!(
            trig.primary,
            MidrunSignalKind::ScopeDriftOrUncertainty { .. }
        ));
    }

    #[test]
    fn parse_midrun_verdict_handles_empty_correction_safely() {
        let outcome = parse_midrun_verdict(
            r#"{"verdict":"course_correct","deviation_types":["goal_drift"],"preserve":[],"correction":"   ","rationale":"minor hesitation"}"#,
        )
        .unwrap();
        assert!(matches!(outcome, MidrunAuditOutcome::OnTrack { .. }));

        let valid = parse_midrun_verdict(
            r#"```json
            {"verdict":"course_correct","deviation_types":["missed_user_correction","goal_drift"],"preserve":["kept migration helper"],"correction":"Archive records instead of deleting them.","rationale":"User correction forbade deletion."}
            ```"#,
        )
        .unwrap();
        match valid {
            MidrunAuditOutcome::CourseCorrect {
                deviation_types,
                preserve,
                correction,
                ..
            } => {
                assert_eq!(deviation_types.len(), 2);
                assert_eq!(preserve, vec!["kept migration helper"]);
                assert!(correction.contains("Archive"));
            }
            other => panic!("expected course_correct, got {other:?}"),
        }
    }

    #[test]
    fn delivery_attribution_distinguishes_helped_reworked_and_unnecessary() {
        let trigger = MidrunTrigger {
            step: 4,
            audit_index: 1,
            primary: MidrunSignalKind::RepeatedFailure {
                count: 3,
                target: "run:cargo test".into(),
            },
            secondary: vec![],
        };

        let mut helped = MidrunAuditTracker::default();
        helped.record_audit(
            &trigger,
            &MidrunAuditOutcome::CourseCorrect {
                deviation_types: vec![MidrunDeviationKind::GoalDrift],
                preserve: vec!["tests".into()],
                correction: "Refocus".into(),
                rationale: "drifted".into(),
            },
            120,
            TokenUsage {
                input_tokens: 500,
                output_tokens: 90,
                ..TokenUsage::default()
            },
        );
        let attr = helped.note_final_qa_verdict(true).unwrap();
        assert_eq!(attr.attribution, "helped_first_pass");
        assert_eq!(attr.total_latency_ms, 120);
        assert_eq!(attr.total_input_tokens, 500);
        assert!(helped.note_final_qa_verdict(true).is_none());

        let mut unnecessary = MidrunAuditTracker::default();
        unnecessary.record_audit(
            &trigger,
            &MidrunAuditOutcome::OnTrack {
                rationale: "all good".into(),
            },
            80,
            TokenUsage::default(),
        );
        let attr = unnecessary.note_final_qa_verdict(true).unwrap();
        assert_eq!(attr.attribution, "unnecessary_on_track_check");
    }

    struct StubClient {
        reply: Option<String>,
        seen_effort: Mutex<Option<ReasoningEffort>>,
    }

    #[async_trait::async_trait]
    impl LlmClient for StubClient {
        async fn complete(&self, request: crate::llm::LlmRequest) -> Result<LlmResponse, LlmError> {
            *self.seen_effort.lock().unwrap() = Some(request.model.effort.clone());
            match &self.reply {
                Some(text) => Ok(LlmResponse {
                    text: text.clone(),
                    replay: None,
                    tool_calls: vec![],
                    usage: TokenUsage {
                        input_tokens: 320,
                        output_tokens: 55,
                        ..TokenUsage::default()
                    },
                }),
                None => Err(LlmError::Refused { usage: None }),
            }
        }
    }

    #[tokio::test]
    async fn run_midrun_audit_caps_effort_and_degrades_on_provider_error() {
        let trigger = MidrunTrigger {
            step: 5,
            audit_index: 1,
            primary: MidrunSignalKind::FileChurnWithoutVerification {
                file: "src/lib.rs".into(),
                edits: 4,
            },
            secondary: vec![],
        };
        let input = MidrunAuditInput {
            task_id: TaskId::new(),
            subject: AgentId::new(),
            user_original_goal: "修复撤权正文残留",
            later_user_corrections: &["保留本次明确指示".into()],
            dod: &Verification::default(),
            trigger: &trigger,
            workspace_changes: Some("M src/lib.rs"),
            events: &[Event {
                seq: EventSeq(1),
                task_id: TaskId::new(),
                agent_id: None,
                timestamp: chrono::Utc::now(),
                kind: tool_call("replace", Some("src/lib.rs"), None, None, None, None),
                executor_intent: None,
            }],
            preferred_language: Some("zh-CN"),
        };

        let ok_client = Arc::new(StubClient {
            reply: Some(r#"{"verdict":"on_track","rationale":"改动聚焦目标"}"#.into()),
            seen_effort: Mutex::new(None),
        });
        let high_effort = ReasoningEffort::new("high").unwrap();
        let high_model = ModelId::new("test-qa").with_effort(high_effort.clone());
        let (outcome, usage, _) = run_midrun_audit(ok_client.as_ref(), &high_model, &input).await;
        assert!(matches!(outcome, MidrunAuditOutcome::OnTrack { .. }));
        assert_eq!(usage.input_tokens, 320);
        // Must not elevate reasoning effort (High is capped down to routine effort).
        assert_ne!(*ok_client.seen_effort.lock().unwrap(), Some(high_effort));

        let err_client = Arc::new(StubClient {
            reply: None,
            seen_effort: Mutex::new(None),
        });
        let (skipped, _, _) = run_midrun_audit(err_client.as_ref(), &high_model, &input).await;
        assert!(matches!(
            skipped,
            MidrunAuditOutcome::Skipped {
                permanent: false,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn external_agent_reviewer_skips_midrun_audit_safely() {
        let fixture = crate::llm::agent_evidence::fixture::Script::new(vec![]);
        let trigger = MidrunTrigger {
            step: 4,
            audit_index: 1,
            primary: MidrunSignalKind::RepeatedFailure {
                count: 3,
                target: "run:cargo test".into(),
            },
            secondary: vec![],
        };
        let input = MidrunAuditInput {
            task_id: TaskId::new(),
            subject: AgentId::new(),
            user_original_goal: "fix bug",
            later_user_corrections: &[],
            dod: &Verification::default(),
            trigger: &trigger,
            workspace_changes: None,
            events: &[],
            preferred_language: Some("en"),
        };
        let model = ModelId::new("external-qa").with_effort(ReasoningEffort::new("medium").unwrap());
        let (outcome, usage, _) = run_midrun_audit(fixture.as_ref(), &model, &input).await;
        assert!(matches!(
            outcome,
            MidrunAuditOutcome::Skipped {
                permanent: true,
                ..
            }
        ));
        assert_eq!(usage.total(), 0);
    }
}
