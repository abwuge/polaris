//! Sequence typed runtime events before durable publication.
use chrono::Utc;
use polaris_core::{Event, EventKind, EventSeq, TaskId};

pub struct Telemetry {
    task_id: TaskId,
    next_seq: EventSeq,
}

impl Telemetry {
    pub fn new(task_id: TaskId, start_seq: EventSeq) -> Self {
        Self { task_id, next_seq: start_seq.next() }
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
    #[test]
    fn assigns_monotonic_seqs() {
        let mut t = Telemetry::new(TaskId::new(), EventSeq::ZERO);
        let make = || EventKind::ExecutorExited { exit_code: 0, reason: "done".into() };
        let a = t.emit(make(), None);
        let b = t.emit(make(), None);
        assert_eq!(a.seq.next(), b.seq);
    }
}
