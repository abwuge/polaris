use super::LlmError;
#[cfg(test)]
use super::{CompactResponse, LlmClient, LlmRequest, LlmResponse};
#[cfg(test)]
use async_trait::async_trait;
use polaris_core::{AgentId, TaskId};
#[cfg(test)]
use std::sync::Arc;
use std::{
    future::Future,
    hash::{BuildHasher, RandomState},
    time::Duration,
};
use tokio::time::{sleep_until, timeout_at, Instant};

pub(crate) const RECOVERY_WINDOW: Duration = Duration::from_secs(30 * 60);
const BACKOFF_CAP: Duration = Duration::from_secs(60);

#[cfg(test)]
pub(crate) fn scoped(
    inner: Arc<dyn LlmClient>,
    task: TaskId,
    agent: AgentId,
) -> Arc<dyn LlmClient> {
    Arc::new(Client { inner, task, agent })
}

#[cfg(test)]
struct Client {
    inner: Arc<dyn LlmClient>,
    task: TaskId,
    agent: AgentId,
}

#[cfg(test)]
#[async_trait]
impl LlmClient for Client {
    fn uses_remote_compaction(&self, model: &polaris_plugin_sdk::llm::ModelId) -> bool { self.inner.uses_remote_compaction(model) }
    fn execution_identity(&self) -> Option<u64> {
        self.inner.execution_identity()
    }

    fn execution_session(&self) -> Option<Arc<dyn LlmClient>> {
        self.inner
            .execution_session()
            .map(|inner| scoped(inner, self.task, self.agent))
    }

    async fn compact(&self, request: LlmRequest) -> Result<CompactResponse, LlmError> {
        retry(RECOVERY_WINDOW, Some((self.task, self.agent)), || {
            self.inner.compact(request.clone())
        })
        .await
    }

    fn supports_single_dispatch(&self) -> bool { self.inner.supports_single_dispatch() }
    fn output_token_ceiling(&self, model: &super::ModelId) -> Option<u32> { self.inner.output_token_ceiling(model) }
    async fn input_token_bound(&self, request: &LlmRequest) -> Option<u64> {
        self.inner.input_token_bound(request).await
    }
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        retry(RECOVERY_WINDOW, Some((self.task, self.agent)), || {
            self.inner.complete(request.clone())
        })
        .await
    }
}

pub(crate) async fn retry<T, F: Future<Output = Result<T, LlmError>>>(
    recovery_window: Duration,
    scope: Option<(TaskId, AgentId)>,
    mut attempt: impl FnMut() -> F,
) -> Result<T, LlmError> {
    // The transport sets its attempt deadline. The recovery window starts
    // after the initial failure and covers both backoff and in-flight retries.
    let mut result = attempt().await;
    if !matches!(result, Err(LlmError::Transient { .. })) {
        return result;
    }
    let deadline = Instant::now() + recovery_window;
    let random = RandomState::new();
    let mut backoff = Duration::from_secs(1);
    let mut retries = 0_u32;
    loop {
        let Err(LlmError::Transient { kind, retry_after }) = &result else {
            return result;
        };
        let now = Instant::now();
        let jitter =
            Duration::from_millis(random.hash_one(retries) % (backoff.as_millis() as u64 / 2 + 1));
        let delay = (backoff / 2 + jitter).max(retry_after.unwrap_or_default());
        if delay >= deadline.saturating_duration_since(now) {
            return result;
        }
        retries += 1;
        tracing::warn!(?scope, kind = %kind, retry = retries, delay_ms = delay.as_millis(), "retrying model request");
        sleep_until(now + delay).await;
        if Instant::now() >= deadline {
            return result;
        }
        result = match timeout_at(deadline, attempt()).await {
            Ok(next) => next,
            Err(_) => return result,
        };
        backoff = (backoff * 2).min(BACKOFF_CAP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::TransientKind;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(start_paused = true)]
    async fn permanent_errors_and_retry_after_outside_window_do_not_replay() {
        for error in [
            LlmError::Provider("invalid credentials".into()),
            LlmError::Parse("invalid JSON".into()),
            LlmError::Transient {
                kind: TransientKind::Http(429),
                retry_after: Some(Duration::from_secs(3)),
            },
        ] {
            let original = serde_json::to_value(&error).unwrap();
            let mut error = Some(error);
            let start = Instant::now();
            let result = retry::<(), _>(Duration::from_secs(3), None, || {
                std::future::ready(Err(error.take().expect("unexpected replay")))
            })
            .await;
            assert_eq!(serde_json::to_value(result.unwrap_err()).unwrap(), original);
            assert_eq!(Instant::now(), start);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn initial_attempt_timeout_recovers_once() {
        let mut calls = 0;
        let timeout = Duration::from_secs(300);
        let start = Instant::now();
        let result = retry(RECOVERY_WINDOW, None, || {
            calls += 1;
            let call = calls;
            async move {
                if call == 1 {
                    sleep_until(start + timeout).await;
                    Err(LlmError::transient(TransientKind::Timeout))
                } else {
                    Ok("completed response")
                }
            }
        })
        .await;
        assert_eq!(result.unwrap(), "completed response");
        assert_eq!(calls, 2);
        assert!(start.elapsed() >= timeout + Duration::from_millis(500));
        assert!(start.elapsed() <= timeout + Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn recovery_window_starts_after_initial_timeout_and_cancels_in_flight_retry() {
        let start = Instant::now();
        let window = Duration::from_secs(5);
        let attempt_timeout = Duration::from_secs(10);
        let mut calls = 0;
        let result = retry(window, None, || {
            calls += 1;
            let call = calls;
            async move {
                if call == 1 {
                    sleep_until(start + attempt_timeout).await;
                    return Err(LlmError::Transient {
                        kind: TransientKind::Timeout,
                        retry_after: Some(Duration::from_secs(2)),
                    });
                }
                assert_eq!(
                    Instant::now(),
                    start + attempt_timeout + Duration::from_secs(2)
                );
                std::future::pending::<Result<(), LlmError>>().await
            }
        })
        .await;
        assert_eq!(calls, 2);
        assert_eq!(Instant::now(), start + attempt_timeout + window);
        assert!(matches!(
            result,
            Err(LlmError::Transient {
                kind: TransientKind::Timeout,
                ..
            })
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_one_recovery_scope_leaves_another_free_to_compact() {
        struct CompactClient(AtomicUsize);
        #[async_trait]
        impl LlmClient for CompactClient {
            fn execution_identity(&self) -> Option<u64> {
                Some(7)
            }
            async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
                unreachable!()
            }
            async fn compact(&self, _: LlmRequest) -> Result<CompactResponse, LlmError> {
                if self.0.fetch_add(1, Ordering::Relaxed) < 2 {
                    return Err(LlmError::Transient {
                        kind: TransientKind::Timeout,
                        retry_after: Some(Duration::from_secs(2)),
                    });
                }
                Ok(CompactResponse {
                    output: vec![],
                    usage: Default::default(),
                })
            }
        }
        let model = Arc::new(CompactClient(AtomicUsize::new(0)));
        let task = TaskId::new();
        let a = scoped(model.clone(), task, AgentId::new());
        let b = scoped(model.clone(), task, AgentId::new());
        assert_eq!(a.execution_identity(), Some(7));
        let request = LlmRequest { tools: vec![], replay: None,
            model: "gpt-test".into(),
            system: None,
            messages: vec![],
            temperature: None,
            max_tokens: None,
            context_items: vec![],
            prompt_cache_key: Some("stable-key".into()),
            reasoning_effort: None,
        };
        let mut cancelled = a.compact(request.clone());
        assert!(futures_util::poll!(&mut cancelled).is_pending());
        assert_eq!(model.0.load(Ordering::Relaxed), 1);
        drop(cancelled);
        let start = Instant::now();
        assert!(b.compact(request).await.is_ok());
        assert_eq!(Instant::now(), start + Duration::from_secs(2));
        assert_eq!(model.0.load(Ordering::Relaxed), 3);
    }
}
