use super::{LlmError, TransientKind};
#[cfg(test)]
use super::{CompactResponse, LlmClient, LlmRequest, LlmResponse};
#[cfg(test)]
use async_trait::async_trait;
use polaris_core::{AgentId, RuntimeTuning, TaskId};
#[cfg(test)]
use std::sync::Arc;
use std::{
    future::Future,
    hash::{BuildHasher, RandomState},
    time::Duration,
};
#[cfg(test)]
use tokio::time::{sleep_until, Instant};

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
        retry(RuntimeTuning::default(), Some((self.task, self.agent)), || {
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
        retry(RuntimeTuning::default(), Some((self.task, self.agent)), || {
            self.inner.complete(request.clone())
        })
        .await
    }
}

pub(crate) fn initial_backoff(tuning: RuntimeTuning) -> Duration {
    let cap = Duration::from_secs(tuning.retry_cap_secs.into());
    Duration::from_millis(tuning.retry_delay_ms.into()).min(cap)
}

pub(crate) fn next_backoff_delay(
    tuning: RuntimeTuning,
    random: &RandomState,
    retry: u32,
    backoff: Duration,
    retry_after: Option<Duration>,
) -> (Duration, Duration) {
    let cap = Duration::from_secs(tuning.retry_cap_secs.into());
    let jitter = u64::from(tuning.retry_jitter_pct);
    let delay = retry_after.unwrap_or_else(|| {
        let percent = 100 - jitter + random.hash_one(retry) % (jitter * 2 + 1);
        (backoff * (percent as u32) / 100).min(cap)
    });
    let next = (backoff * 2).min(cap);
    (delay, next)
}

pub(crate) fn retry_notice(
    kind: TransientKind,
    detail: Option<&str>,
    retry: u32,
    max_retries: u32,
) -> String {
    match detail.map(str::trim).filter(|s| !s.is_empty()) {
        Some(detail) => format!("{kind}（{detail}），正在重试 {retry}/{max_retries}"),
        None => format!("{kind}，正在重试 {retry}/{max_retries}"),
    }
}

pub(crate) async fn retry<T, F: Future<Output = Result<T, LlmError>>>(
    tuning: RuntimeTuning,
    scope: Option<(TaskId, AgentId)>,
    mut attempt: impl FnMut() -> F,
) -> Result<T, LlmError> {
    let mut result = attempt().await;
    let random = RandomState::new();
    let max_retries = tuning.max_retries;
    let mut backoff = initial_backoff(tuning);
    for retry in 1..=max_retries {
        let Err(LlmError::Transient { kind, retry_after, detail }) = &result else { break };
        // Active streams have no wall-clock deadline. Only transport inactivity
        // or a retryable provider error consumes an attempt.
        let (delay, next) = next_backoff_delay(tuning, &random, retry, backoff, *retry_after);
        tracing::warn!(
            ?scope,
            kind = %kind,
            detail = detail.as_deref().unwrap_or(""),
            retry,
            delay_ms = delay.as_millis(),
            "retrying model request"
        );
        super::stream_event(super::StreamEvent::Retry(retry_notice(
            *kind,
            detail.as_deref(),
            retry,
            max_retries,
        )));
        tokio::time::sleep(delay).await;
        // Keep the fallback inside the same retry budget.
        result = if retry == max_retries {
            super::HTTP_FALLBACK.scope((), attempt()).await
        } else {
            attempt().await
        };
        backoff = next;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::TransientKind;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(start_paused = true)]
    async fn configured_retries_back_off_with_a_cap_or_stop_immediately() {
        for (max_retries, expected_millis) in [(0, 0), (3, 2_500)] {
            let policy = RuntimeTuning {
                max_retries,
                retry_delay_ms: 500,
                retry_cap_secs: 1,
                retry_jitter_pct: 0,
                ..RuntimeTuning::default()
            };
            let mut calls = 0;
            let start = Instant::now();
            let result = retry::<(), _>(policy, None, || {
                calls += 1;
                std::future::ready(Err(LlmError::transient(TransientKind::Timeout)))
            }).await;
            assert!(result.is_err());
            assert_eq!(calls, max_retries + 1);
            assert_eq!(start.elapsed(), Duration::from_millis(expected_millis));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn permanent_errors_and_incomplete_responses_do_not_replay() {
        for error in [
            LlmError::Provider("invalid credentials".into()),
            LlmError::Parse("invalid JSON".into()),
            LlmError::Incomplete { usage: None },
            LlmError::Repetition,
        ] {
            let original = serde_json::to_value(&error).unwrap();
            let mut error = Some(error);
            let start = Instant::now();
            let result = retry::<(), _>(RuntimeTuning::default(), None, || {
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
        let result = retry(RuntimeTuning::default(), None, || {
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
        assert!(start.elapsed() >= timeout + Duration::from_millis(180));
        assert!(start.elapsed() <= timeout + Duration::from_millis(221));
    }

    #[tokio::test(start_paused = true)]
    async fn ten_retries_honor_retry_after_and_only_fall_back_on_the_last_attempt() {
        let start = Instant::now();
        let mut calls = 0;
        let result = retry::<(), _>(RuntimeTuning::default(), None, || {
            calls += 1;
            let call = calls;
            async move {
                assert_eq!(super::super::HTTP_FALLBACK.try_with(|_| ()).is_ok(), call == 11);
                Err(LlmError::Transient { kind: TransientKind::Http(429),
                    retry_after: Some(Duration::from_secs(3)), detail: None })
            }
        }).await;
        assert!(matches!(result, Err(LlmError::Transient { .. })));
        assert_eq!(calls, 11);
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn an_active_retry_can_take_longer_than_the_old_recovery_window() {
        let mut calls = 0;
        let result = retry(RuntimeTuning::default(), None, || {
            calls += 1;
            let call = calls;
            async move {
                if call == 1 { return Err(LlmError::transient(TransientKind::InterruptedStream)) }
                tokio::time::sleep(Duration::from_secs(2100)).await;
                Ok(())
            }
        }).await;
        assert!(result.is_ok());
        assert_eq!(calls, 2);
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
                        detail: None,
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
