use super::*;
use crate::llm::{FunctionCall, LlmClient, LlmRequest, LlmResponse};
use polaris_plugin_sdk::agent::AgentSession;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(crate) struct Script {
    pub assignments: Mutex<Vec<AgentAssignment>>,
    pub replies: Arc<Mutex<Vec<AgentInput>>>,
    pub forgotten: Mutex<Vec<String>>,
    sessions: Mutex<VecDeque<Vec<AgentEvent>>>,
}

impl Script {
    pub fn new(sessions: Vec<Vec<AgentEvent>>) -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::new(sessions.into()),
            ..Default::default()
        })
    }
}

pub(crate) fn open(call_id: &str, ids: &[&str]) -> AgentEvent {
    AgentEvent::Tool(FunctionCall {
        name: "open_evidence".into(),
        arguments: json!({"ids": ids}).to_string(),
        call_id: call_id.into(),
    })
}

pub(crate) fn finish() -> AgentEvent {
    AgentEvent::Finished {
        usage: Some(TokenUsage {
            input_tokens: 40,
            output_tokens: 3,
            cached_input_tokens: Some(12),
            ..Default::default()
        }),
    }
}

#[async_trait::async_trait]
impl LlmClient for Script {
    fn agent(&self) -> Option<&dyn AgentClient> {
        Some(self)
    }

    async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
        panic!("an agent cannot supply raw inference")
    }
}

#[async_trait::async_trait]
impl AgentClient for Script {
    async fn start(&self, assignment: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
        self.assignments.lock().unwrap().push(assignment);
        let events = self
            .sessions
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected assignment");
        Ok(Box::new(Session {
            events: Mutex::new(events.into()),
            replies: self.replies.clone(),
        }))
    }

    async fn forget(&self, session_key: &str) -> anyhow::Result<()> {
        self.forgotten.lock().unwrap().push(session_key.to_owned());
        Ok(())
    }
}

struct Session {
    events: Mutex<VecDeque<AgentEvent>>,
    replies: Arc<Mutex<Vec<AgentInput>>>,
}

#[async_trait::async_trait]
impl AgentSession for Session {
    async fn input(&self, input: AgentInput) -> anyhow::Result<()> {
        self.replies.lock().unwrap().push(input);
        Ok(())
    }

    async fn poll(&self) -> anyhow::Result<Vec<AgentEvent>> {
        let event = self
            .events
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected poll");
        Ok(vec![event])
    }
}
