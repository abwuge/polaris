//! Telemetry — structured extraction + rule-based anomaly detection.
//!
//! No LLM. Reads raw lines from the executor (JSON Lines), normalises into
//! [`Event`]s with monotonically increasing [`EventSeq`], and emits anomaly
//! signals (loop / stall / etc.) when rule predicates fire.

use std::collections::VecDeque;

use chrono::Utc;
use polaris_core::{Event, EventKind, EventSeq, TaskId, ToolCall};
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    #[error("malformed line: {0}")]
    Malformed(String),
}

pub type Result<T> = std::result::Result<T, TelemetryError>;

/// Raw line shape produced by the Executor stdout. Free-form on purpose:
/// the only requirement is that it deserialises into one of these variants.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RawLine {
    Tool {
        tool: String,
        #[serde(default)]
        file: Option<String>,
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        lines_changed: Option<u32>,
        #[serde(default)]
        exit_code: Option<i32>,
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        intent: Option<String>,
    },
    Report {
        step: u64,
        current_action: String,
        #[serde(default)]
        completed: Vec<String>,
        #[serde(default)]
        blocked: Option<String>,
        #[serde(default)]
        self_assessment: Option<String>,
    },
    Exit {
        exit_code: i32,
        #[serde(default)]
        reason: Option<String>,
    },
}

/// Telemetry state machine. Cheap: no allocations on the hot path beyond
/// pushing to the event ring buffer.
pub struct Telemetry {
    task_id: TaskId,
    next_seq: EventSeq,
    /// Recent tool errors for loop detection.
    recent_errors: VecDeque<String>,
    /// Steps since the last file-changing tool call (stall detector).
    stall_counter: u64,
    config: RuleConfig,
}

#[derive(Debug, Clone, Copy)]
pub struct RuleConfig {
    /// Same error N times → loop signal.
    pub loop_threshold: u32,
    /// N events without a file change → stall signal.
    pub stall_threshold: u64,
}

impl Default for RuleConfig {
    fn default() -> Self {
        Self {
            loop_threshold: 3,
            stall_threshold: 30,
        }
    }
}

/// One emit step can produce both a primary event (the parsed tool call /
/// report / exit) and an anomaly signal triggered by it.
#[derive(Debug, Default)]
pub struct EmitOutput {
    pub events: Vec<Event>,
}

impl Telemetry {
    pub fn new(task_id: TaskId, start_seq: EventSeq, config: RuleConfig) -> Self {
        Self {
            task_id,
            next_seq: EventSeq(start_seq.0 + 1),
            recent_errors: VecDeque::with_capacity(8),
            stall_counter: 0,
            config,
        }
    }

    pub fn next_seq(&self) -> EventSeq {
        self.next_seq
    }

    /// Parse one raw line and return zero or more events.
    pub fn ingest_line(&mut self, line: &str) -> Result<EmitOutput> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(EmitOutput::default());
        }
        let raw: RawLine =
            serde_json::from_str(trimmed).map_err(|e| TelemetryError::Malformed(e.to_string()))?;

        let mut out = EmitOutput::default();
        match raw {
            RawLine::Tool {
                tool,
                file,
                command,
                lines_changed,
                exit_code,
                error,
                intent,
            } => {
                let touched_file = file.is_some() && lines_changed.unwrap_or(0) > 0;
                if touched_file {
                    self.stall_counter = 0;
                } else {
                    self.stall_counter += 1;
                }

                let tc = ToolCall {
                    tool,
                    file,
                    command,
                    lines_changed,
                    exit_code,
                    error: error.clone(),
                };

                out.events.push(self.emit(EventKind::ToolCall(tc), intent));

                if let Some(err) = error {
                    self.recent_errors.push_back(err.clone());
                    while self.recent_errors.len() > self.config.loop_threshold as usize + 2 {
                        self.recent_errors.pop_front();
                    }
                    if self.is_looping(&err) {
                        out.events.push(self.emit(
                            EventKind::AnomalySignal {
                                rule: "loop".into(),
                                details: format!(
                                    "same error repeated {}+ times: {err}",
                                    self.config.loop_threshold
                                ),
                            },
                            None,
                        ));
                    }
                }

                if self.stall_counter >= self.config.stall_threshold {
                    out.events.push(self.emit(
                        EventKind::AnomalySignal {
                            rule: "stall".into(),
                            details: format!(
                                "no file change in {} consecutive tool calls",
                                self.stall_counter
                            ),
                        },
                        None,
                    ));
                    self.stall_counter = 0;
                }
            }
            RawLine::Report {
                step,
                current_action,
                completed,
                blocked,
                self_assessment,
            } => {
                let intent = Some(current_action.clone());
                out.events.push(self.emit(
                    EventKind::SelfReport {
                        step,
                        current_action,
                        completed,
                        blocked,
                        self_assessment,
                    },
                    intent,
                ));
            }
            RawLine::Exit { exit_code, reason } => {
                out.events.push(self.emit(
                    EventKind::ExecutorExited {
                        exit_code,
                        reason: reason.unwrap_or_else(|| "executor exited".into()),
                    },
                    None,
                ));
            }
        }
        Ok(out)
    }

    pub fn emit(&mut self, kind: EventKind, intent: Option<String>) -> Event {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.next();
        Event {
            seq,
            task_id: self.task_id,
            agent_id: None,
            timestamp: Utc::now(),
            kind,
            executor_intent: intent,
        }
    }

    fn is_looping(&self, latest: &str) -> bool {
        let n = self.config.loop_threshold as usize;
        if self.recent_errors.len() < n {
            return false;
        }
        self.recent_errors.iter().rev().take(n).all(|e| e == latest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Telemetry {
        Telemetry::new(TaskId::new(), EventSeq::ZERO, RuleConfig::default())
    }

    #[test]
    fn assigns_monotonic_seqs() {
        let mut t = fixture();
        let line = r#"{"type":"tool","tool":"edit","file":"a.rs","lines_changed":1}"#;
        let a = t.ingest_line(line).unwrap();
        let b = t.ingest_line(line).unwrap();
        assert_eq!(a.events[0].seq.0 + 1, b.events[0].seq.0);
    }

    #[test]
    fn detects_loop_on_repeated_error() {
        let mut t = fixture();
        let line = r#"{"type":"tool","tool":"run","command":"cargo build","error":"E0282"}"#;
        let _ = t.ingest_line(line).unwrap();
        let _ = t.ingest_line(line).unwrap();
        let third = t.ingest_line(line).unwrap();
        let has_loop = third
            .events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::AnomalySignal { rule, .. } if rule == "loop"));
        assert!(has_loop, "expected loop anomaly: {:?}", third.events);
    }

    #[test]
    fn detects_stall_on_long_run_of_no_op_tools() {
        let mut t = Telemetry::new(
            TaskId::new(),
            EventSeq::ZERO,
            RuleConfig {
                loop_threshold: 3,
                stall_threshold: 4,
            },
        );
        let line = r#"{"type":"tool","tool":"read","file":"a.rs"}"#;
        for _ in 0..3 {
            let _ = t.ingest_line(line).unwrap();
        }
        let final_out = t.ingest_line(line).unwrap();
        let stalled = final_out
            .events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::AnomalySignal { rule, .. } if rule == "stall"));
        assert!(stalled, "expected stall anomaly: {:?}", final_out.events);
    }

    #[test]
    fn ignores_blank_lines() {
        let mut t = fixture();
        assert!(t.ingest_line("   ").unwrap().events.is_empty());
    }
}
