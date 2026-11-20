//! Execution event decoding and sequencing.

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
}

#[derive(Debug, Default)]
pub struct EmitOutput {
    pub events: Vec<Event>,
}

impl Telemetry {
    pub fn new(task_id: TaskId, start_seq: EventSeq) -> Self {
        Self {
            task_id,
            next_seq: EventSeq(start_seq.0 + 1),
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
                let tc = ToolCall {
                    tool,
                    file,
                    command,
                    lines_changed,
                    exit_code,
                    error,
                };

                out.events.push(self.emit(EventKind::ToolCall(tc), intent));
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Telemetry {
        Telemetry::new(TaskId::new(), EventSeq::ZERO)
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
    fn ignores_blank_lines() {
        let mut t = fixture();
        assert!(t.ingest_line("   ").unwrap().events.is_empty());
    }
}
