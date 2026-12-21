use super::{LlmError, TransientKind};
#[cfg(test)]
use super::{CompactResponse, LlmClient, LlmRequest, LlmResponse};
#[cfg(test)]
use async_trait::async_trait;
use polaris_core::{AgentId, RuntimeTuning, TaskId};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::{
    future::Future,
    hash::{BuildHasher, RandomState},
    time::Duration,
};
use tokio::sync::watch;
#[cfg(test)]
use tokio::time::{sleep_until, Instant};

#[derive(Clone)]
pub(crate) struct UpdateScope {
    signal: watch::Receiver<bool>,
    interrupted: Arc<AtomicBool>,
}

impl UpdateScope {
    pub(crate) fn new(signal: watch::Receiver<bool>) -> Self {
        Self {
            signal,
            interrupted: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn take_interrupted(&self) -> bool {
        self.interrupted.swap(false, Ordering::AcqRel)
    }
}

tokio::task_local! {
    static UPDATE_SCOPE: UpdateScope;
}

pub(crate) async fn scope_update<F: Future>(scope: UpdateScope, future: F) -> F::Output {
    UPDATE_SCOPE.scope(scope, future).await
}

/// Sleep for `delay` before a retry attempt. Returns `false` immediately if a
/// graceful Polaris update begins draining, marking the current `UpdateScope`
/// so callers yield `PausedForUpdate` instead of marking the task failed.
pub(crate) async fn sleep_for_retry(delay: Duration) -> bool {
    let scope = UPDATE_SCOPE.try_with(Clone::clone).ok();
    let Some(mut scope) = scope else {
        tokio::time::sleep(delay).await;
        return true;
    };
    if *scope.signal.borrow() {
        scope.interrupted.store(true, Ordering::Release);
        return false;
    }
    tokio::select! {
        biased;
        Ok(_) = scope.signal.wait_for(|updating| *updating) => {
            scope.interrupted.store(true, Ordering::Release);
            false
        }
        _ = tokio::time::sleep(delay) => true,
    }
}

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

pub(crate) fn is_network_outage(kind: TransientKind) -> bool {
    matches!(kind, TransientKind::Connection)
}

pub(crate) fn outage_wait_budget(tuning: RuntimeTuning) -> Duration {
    if tuning.max_retries == 0 {
        return Duration::ZERO;
    }
    let scaled = u64::from(tuning.retry_cap_secs).saturating_mul(15);
    Duration::from_secs(scaled.clamp(15, 15 * 60))
}

const MAX_RETRY_AFTER_SECS: u64 = 300;

pub(crate) fn next_backoff_delay(
    tuning: RuntimeTuning,
    random: &RandomState,
    retry: u32,
    backoff: Duration,
    retry_after: Option<Duration>,
) -> (Duration, Duration) {
    let cap = Duration::from_secs(tuning.retry_cap_secs.into());
    let retry_after_cap = cap.min(Duration::from_secs(MAX_RETRY_AFTER_SECS));
    let jitter = u64::from(tuning.retry_jitter_pct);
    let delay = retry_after
        .map(|d| d.min(retry_after_cap))
        .unwrap_or_else(|| {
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

fn format_wait_span(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

pub(crate) fn outage_wait_notice(
    detail: Option<&str>,
    waited: Duration,
    budget: Duration,
) -> String {
    let progress = format!("{}/{}", format_wait_span(waited), format_wait_span(budget));
    match detail.map(str::trim).filter(|s| !s.is_empty()) {
        Some(detail) => format!("网络中断（{detail}），等待网络恢复后自动继续（已等待 {progress}）"),
        None => format!("网络中断，等待网络恢复后自动继续（已等待 {progress}）"),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RetryWait {
    pub(crate) delay: Duration,
    pub(crate) notice: String,
    pub(crate) attempt: u32,
    pub(crate) outage_probe: bool,
    pub(crate) use_http_fallback: bool,
}

/// Manages fast transient retries plus an extended patience window for
/// `TransientKind::Connection` outages (e.g., laptop sleep or temporary Wi-Fi
/// loss) so running tasks recover automatically once connectivity returns.
pub(crate) struct RetryBudget {
    tuning: RuntimeTuning,
    random: RandomState,
    backoff: Duration,
    retries: u32,
    outage_waited: Duration,
    outage_probes: u32,
}

impl RetryBudget {
    pub(crate) fn new(tuning: RuntimeTuning) -> Self {
        Self {
            tuning,
            random: RandomState::new(),
            backoff: initial_backoff(tuning),
            retries: 0,
            outage_waited: Duration::ZERO,
            outage_probes: 0,
        }
    }

    pub(crate) fn next_wait(
        &mut self,
        kind: TransientKind,
        retry_after: Option<Duration>,
        detail: Option<&str>,
    ) -> Option<RetryWait> {
        let max_retries = self.tuning.max_retries;
        if max_retries == 0 {
            return None;
        }
        if self.retries < max_retries {
            self.retries += 1;
            let (delay, next) = next_backoff_delay(
                self.tuning,
                &self.random,
                self.retries,
                self.backoff,
                retry_after,
            );
            self.backoff = next;
            return Some(RetryWait {
                delay,
                notice: retry_notice(kind, detail, self.retries, max_retries),
                attempt: self.retries,
                outage_probe: false,
                use_http_fallback: self.retries == max_retries,
            });
        }
        if !is_network_outage(kind) {
            return None;
        }
        let budget = outage_wait_budget(self.tuning);
        if self.outage_waited >= budget {
            return None;
        }
        self.outage_probes += 1;
        let cap = Duration::from_secs(self.tuning.retry_cap_secs.into());
        let remaining = budget.saturating_sub(self.outage_waited);
        let delay = retry_after
            .unwrap_or(cap)
            .min(cap)
            .min(Duration::from_secs(MAX_RETRY_AFTER_SECS))
            .min(remaining)
            .max(Duration::from_millis(1));
        self.outage_waited = self.outage_waited.saturating_add(delay);
        Some(RetryWait {
            delay,
            notice: outage_wait_notice(detail, self.outage_waited, budget),
            attempt: self.retries + self.outage_probes,
            outage_probe: true,
            use_http_fallback: self.outage_waited >= budget,
        })
    }
}

pub(crate) async fn retry<T, F: Future<Output = Result<T, LlmError>>>(
    tuning: RuntimeTuning,
    scope: Option<(TaskId, AgentId)>,
    mut attempt: impl FnMut() -> F,
) -> Result<T, LlmError> {
    let mut result = attempt().await;
    let mut budget = RetryBudget::new(tuning);
    while let Err(LlmError::Transient { kind, retry_after, detail }) = &result {
        // Active streams have no wall-clock deadline. Only transport inactivity
        // or a retryable provider error consumes an attempt.
        let Some(wait) = budget.next_wait(*kind, *retry_after, detail.as_deref()) else { break };
        tracing::warn!(
            ?scope,
            kind = %kind,
            detail = detail.as_deref().unwrap_or(""),
            retry = wait.attempt,
            outage_probe = wait.outage_probe,
            delay_ms = wait.delay.as_millis(),
            "retrying model request"
        );
        super::stream_event(super::StreamEvent::Retry(wait.notice));
        if !sleep_for_retry(wait.delay).await {
            break;
        }
        // Keep the fallback inside the same retry budget.
        result = if wait.use_http_fallback {
            super::HTTP_FALLBACK.scope((), attempt()).await
        } else {
            attempt().await
        };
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
            LlmError::Refused { usage: None },
            LlmError::ToolStreamInterrupted { usage: None },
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

    #[tokio::test]
    async fn retry_backoff_yields_immediately_when_update_signal_fires() {
        let (tx, rx) = watch::channel(false);
        let scope = UpdateScope::new(rx);
        let check = scope.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_task = calls.clone();
        let policy = RuntimeTuning {
            max_retries: 5,
            retry_delay_ms: 10_000,
            retry_cap_secs: 60,
            retry_jitter_pct: 0,
            ..RuntimeTuning::default()
        };
        let handle = tokio::spawn(scope_update(scope, async move {
            retry::<(), _>(policy, None, || {
                calls_for_task.fetch_add(1, Ordering::SeqCst);
                std::future::ready(Err(LlmError::Transient {
                    kind: TransientKind::Timeout,
                    retry_after: Some(Duration::from_secs(300)),
                    detail: Some("simulated slow backoff".into()),
                }))
            })
            .await
        }));
        tokio::time::sleep(Duration::from_millis(20)).await;
        tx.send_replace(true);
        let result = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("retry backoff must exit promptly on update signal")
            .unwrap();
        assert!(matches!(result, Err(LlmError::Transient { .. })));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(check.take_interrupted());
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

    #[tokio::test(start_paused = true)]
    async fn connection_outage_waits_beyond_fast_retries_and_recovers() {
        let start = Instant::now();
        let outage_duration = Duration::from_secs(6 * 60);
        let mut calls = 0;
        let result = retry(RuntimeTuning::default(), None, || {
            calls += 1;
            async move {
                if start.elapsed() < outage_duration {
                    Err(LlmError::transient_detail(
                        TransientKind::Connection,
                        "network unreachable",
                    ))
                } else {
                    Ok("recovered after outage")
                }
            }
        })
        .await;
        assert_eq!(result.unwrap(), "recovered after outage");
        // Must have crossed past the 10 fast retries (~2.7m) into outage wait mode.
        assert!(calls > 11, "expected outage probes beyond fast retries, got {calls}");
        assert!(start.elapsed() >= outage_duration);
    }

    #[tokio::test(start_paused = true)]
    async fn connection_outage_respects_zero_retries_and_bounded_budget() {
        let disabled = RuntimeTuning {
            max_retries: 0,
            ..RuntimeTuning::default()
        };
        let mut calls = 0;
        let result = retry::<(), _>(disabled, None, || {
            calls += 1;
            std::future::ready(Err(LlmError::transient(TransientKind::Connection)))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls, 1);

        let bounded = RuntimeTuning {
            max_retries: 2,
            retry_delay_ms: 500,
            retry_cap_secs: 1,
            retry_jitter_pct: 0,
            ..RuntimeTuning::default()
        };
        let start = Instant::now();
        let mut bounded_calls = 0;
        let bounded_result = retry::<(), _>(bounded, None, || {
            bounded_calls += 1;
            std::future::ready(Err(LlmError::transient(TransientKind::Connection)))
        })
        .await;
        assert!(bounded_result.is_err());
        // 2 fast retries (0.5s + 1s = 1.5s) + 15s bounded outage wait = 16.5s.
        assert_eq!(start.elapsed(), Duration::from_millis(16_500));
        assert!(bounded_calls > 3);
    }

    #[test]
    fn next_backoff_delay_caps_excessive_retry_after() {
        let tuning = RuntimeTuning {
            retry_cap_secs: 60,
            ..RuntimeTuning::default()
        };
        let random = RandomState::new();
        let (delay, _) = next_backoff_delay(
            tuning,
            &random,
            1,
            Duration::from_secs(1),
            Some(Duration::from_secs(86_400)),
        );
        assert_eq!(delay, Duration::from_secs(60));

        // Even with a very large retry_cap_secs, MAX_RETRY_AFTER_SECS bounds retry_after.
        let huge_cap = RuntimeTuning {
            retry_cap_secs: 3600,
            ..RuntimeTuning::default()
        };
        let (delay_hard_cap, _) = next_backoff_delay(
            huge_cap,
            &random,
            1,
            Duration::from_secs(1),
            Some(Duration::from_secs(u64::MAX)),
        );
        assert_eq!(delay_hard_cap, Duration::from_secs(MAX_RETRY_AFTER_SECS));

        // Normal retry_after below cap is honored verbatim.
        let (normal, _) = next_backoff_delay(
            tuning,
            &random,
            1,
            Duration::from_secs(1),
            Some(Duration::from_secs(3)),
        );
        assert_eq!(normal, Duration::from_secs(3));
    }
}
