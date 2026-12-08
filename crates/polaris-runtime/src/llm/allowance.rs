//! Reservations apply only to a user-configured task token allowance. Every role in
//! the run settles its provider bill here before another role can spend the balance.
use super::LlmError;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

#[derive(Debug)]
pub(crate) struct TaskAllowance {
    limit: u64,
    state: Mutex<Balance>,
    changed: Notify,
}

#[derive(Debug, Default)]
struct Balance {
    billed: u64,
    reserved: u64,
}

pub(crate) struct Reservation {
    owner: Arc<TaskAllowance>,
    tokens: u64,
    pub output_limit: u32,
}

impl TaskAllowance {
    pub(crate) fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self { limit, state: Mutex::default(), changed: Notify::new() })
    }

    pub(crate) fn available(&self, caller_left: Option<u64>) -> u64 {
        let state = self.state.lock().unwrap();
        self.limit.saturating_sub(state.billed).min(caller_left.unwrap_or(u64::MAX)).saturating_sub(state.reserved)
    }

    pub(crate) async fn reserve(
        self: &Arc<Self>,
        caller_left: Option<u64>,
        input: u64,
        expected_output: u32,
        output_limit: Option<u32>,
    ) -> Result<Reservation, LlmError> {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap();
                // Caller accounting also includes operations outside text completions
                // (e.g. embeddings). Its bill and this ledger overlap: never add them.
                let remaining = self.limit.saturating_sub(state.billed)
                    .min(caller_left.unwrap_or(u64::MAX));
                let minimum = input.saturating_add(u64::from(expected_output.max(1)));
                let available = remaining.saturating_sub(state.reserved);
                if minimum <= available {
                    let output_limit = output_limit.unwrap_or(u32::MAX)
                        .min(u32::try_from(available - input).unwrap_or(u32::MAX));
                    let tokens = input.saturating_add(u64::from(output_limit));
                    state.reserved = state.reserved.saturating_add(tokens);
                    return Ok(Reservation { owner: self.clone(), tokens, output_limit });
                }
                if minimum > remaining || state.reserved == 0 {
                    return Err(LlmError::TaskBudget {
                        remaining, input: Some(input), output: expected_output, embedding_tokens: 0,
                    });
                }
            }
            // A sibling may use less than its declared response allowance. Wait
            // for the receipt before treating its outstanding reservation as spent.
            changed.await;
        }
    }
}

impl Reservation {
    pub fn finish(self, result: &Result<super::LlmResponse, super::LlmError>) {
        match result {
            Ok(response) => self.settle(response.usage.total()),
            Err(super::LlmError::Incomplete { usage: Some(usage) }) => self.settle(usage.total()),
            // The provider acknowledged generation but omitted usage. Its
            // reserved allowance remains unavailable for this task run.
            Err(super::LlmError::Incomplete { usage: None }) => {
                self.owner.state.lock().unwrap().billed += self.tokens;
            }
            Err(_) => {}
        }
    }

    pub fn settle(self, billed: u32) {
        let mut state = self.owner.state.lock().unwrap();
        state.billed = state.billed.saturating_add(u64::from(billed));
        drop(state);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut state = self.owner.state.lock().unwrap();
        state.reserved -= self.tokens;
        drop(state);
        self.owner.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn siblings_wait_for_settlement_and_cancelled_requests_release_their_claim() {
        let limit = TaskAllowance::new(100);
        let first = limit.reserve(Some(100), 40, 5, Some(50)).await.unwrap();
        let mut sibling = Box::pin(limit.reserve(Some(100), 35, 5, None));
        assert!(futures_util::poll!(&mut sibling).is_pending());
        first.settle(52);
        let next = sibling.await.unwrap();
        assert_eq!(next.output_limit, 13);
        drop(next);
        let retry = limit.reserve(Some(100), 45, 1, None).await.unwrap();
        assert_eq!(retry.output_limit, 3);
        retry.settle(46);
        assert!(matches!(limit.reserve(None, 2, 1, None).await, Err(LlmError::TaskBudget { remaining: 2, .. })));
    }
}
