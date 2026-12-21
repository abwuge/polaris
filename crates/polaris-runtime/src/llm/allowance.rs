//! Reservations apply only to a user-configured task token allowance. Every role in
//! the run settles its provider bill here before another role can spend the balance.
use super::LlmError;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

pub(crate) struct TaskAllowance {
    limit: u64,
    persistent: Option<(Arc<crate::Store>, polaris_core::TaskId)>,
    delegated: Arc<Mutex<std::collections::HashSet<polaris_core::AgentId>>>,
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
    attempt: Option<String>,
    pub output_limit: u32,
}

impl TaskAllowance {
    pub(crate) fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            limit,
            persistent: None,
            delegated: Default::default(),
            state: Mutex::default(),
            changed: Notify::new(),
        })
    }

    /// Old databases have a persisted task total and per-request durable
    /// receipts but no pre-dispatch reservations. Seed once; subsequent
    /// restarts use the transactionally updated ledger.
    pub(crate) async fn persisted(
        limit: u64,
        store: Arc<crate::Store>,
        task: polaris_core::TaskId,
        delegated: Arc<Mutex<std::collections::HashSet<polaris_core::AgentId>>>,
    ) -> crate::store::Result<(Arc<Self>, u64)> {
        let root = store.task_root(task).await?;
        let tree = store.task_subtree(root).await?;
        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        let id = task.to_string();
        // Previous releases and an intervening unlimited run can add receipts
        // outside this ledger. Bring the known cumulative total forward, without
        // ever releasing an uncertain attempt or adding the same bill twice.
        for member in tree {
            let id = member.to_string();
            let recorded:i64=sqlx::query_scalar("SELECT COALESCE(SUM(tokens),0) FROM task_request_costs WHERE task_id=? AND state='billed'")
                .bind(&id).fetch_one(&mut *tx).await?;
            let progress: i64 = sqlx::query_scalar(
                "SELECT COALESCE((SELECT tokens_used FROM task_progress WHERE task_id=?),0)",
            )
            .bind(&id)
            .fetch_one(&mut *tx)
            .await?;
            let receipts: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(COALESCE(json_extract(body,'$.usage.input_tokens'),0) + COALESCE(json_extract(body,'$.usage.output_tokens'),0) + COALESCE(json_extract(body,'$.usage.embedding_tokens'),0)),0) FROM context_events WHERE task_id=? AND kind='response' AND stream LIKE 'model:%'")
                .bind(&id).fetch_one(&mut *tx).await?;
            let delta = progress.max(receipts).saturating_sub(recorded).max(0);
            let now = chrono::Utc::now().to_rfc3339();
            sqlx::query("INSERT INTO task_request_costs(task_id,attempt,state,tokens,recorded_at) VALUES(?,'prior','billed',?,?) ON CONFLICT(task_id,attempt) DO UPDATE SET tokens=tokens+excluded.tokens, recorded_at=CASE WHEN excluded.tokens > 0 THEN excluded.recorded_at ELSE task_request_costs.recorded_at END")
                .bind(&id).bind(delta).bind(&now).execute(&mut *tx).await?;
        }
        let (billed,held):(i64,i64)=sqlx::query_as("SELECT COALESCE(SUM(CASE WHEN state='billed' THEN tokens ELSE 0 END),0),COALESCE(SUM(CASE WHEN state!='billed' THEN tokens ELSE 0 END),0) FROM task_request_costs WHERE task_id=?")
            .bind(&id).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        let initial = u64::try_from(billed).unwrap_or(u64::MAX);
        let used = initial.saturating_add(u64::try_from(held).unwrap_or(u64::MAX));
        Ok((
            Arc::new(Self {
                limit,
                persistent: Some((store, task)),
                delegated,
                state: Mutex::new(Balance {
                    billed: used,
                    reserved: 0,
                }),
                changed: Notify::new(),
            }),
            initial,
        ))
    }

    pub(crate) fn has_delegated_work(&self) -> bool {
        !self.delegated.lock().unwrap().is_empty()
    }

    pub(crate) fn available(&self, caller_left: Option<u64>) -> u64 {
        let state = self.state.lock().unwrap();
        self.limit
            .saturating_sub(state.billed)
            .min(caller_left.unwrap_or(u64::MAX))
            .saturating_sub(state.reserved)
    }

    async fn tree_available(&self) -> Result<u64, LlmError> {
        let Some((store, task)) = &self.persistent else { return Ok(self.limit); };
        let used: i64 = sqlx::query_scalar(TREE_SPENT).bind(task.to_string())
            .fetch_one(&store.pool).await.map_err(ledger_error)?;
        Ok(self.limit.saturating_sub(used.max(0) as u64))
    }

    pub(crate) async fn reserve(
        self: &Arc<Self>,
        caller_left: Option<u64>,
        input: u64,
        expected_output: u32,
        output_limit: Option<u32>,
    ) -> Result<Reservation, LlmError> {
        loop {
            let tree_available = self.tree_available().await?;
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap();
                // Caller accounting also includes operations outside text completions
                // (e.g. embeddings). Its bill and this ledger overlap: never add them.
                let remaining = self
                    .limit
                    .saturating_sub(state.billed)
                    .min(caller_left.unwrap_or(u64::MAX));
                let minimum = input.saturating_add(u64::from(expected_output.max(1)));
                let available = remaining.saturating_sub(state.reserved).min(tree_available);
                if minimum <= available {
                    let output_limit = output_limit
                        .unwrap_or(u32::MAX)
                        .min(u32::try_from(available - input).unwrap_or(u32::MAX));
                    let tokens = input.saturating_add(u64::from(output_limit));
                    state.reserved = state.reserved.saturating_add(tokens);
                    return Ok(Reservation {
                        owner: self.clone(),
                        tokens,
                        attempt: None,
                        output_limit,
                    });
                }
                if minimum > remaining || state.reserved == 0 {
                    return Err(LlmError::TaskBudget {
                        remaining: remaining.min(tree_available),
                        input: Some(input),
                        output: expected_output,
                        embedding_tokens: 0,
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
    /// Insert the full possible fee immediately before invoking the transport.
    /// A process kill or dropped future leaves this row held. It is not a bill.
    pub async fn mark_sending(&mut self) -> Result<(), LlmError> {
        let Some((store, task)) = &self.owner.persistent else {
            return Ok(());
        };
        let attempt = uuid::Uuid::new_v4().to_string();
        let amount = i64::try_from(self.tokens).map_err(|_| {
            LlmError::Provider("Requested reservation exceeds ledger range.".into())
        })?;
        let limit = i64::try_from(self.owner.limit).unwrap_or(i64::MAX);
        let mut tx = store
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(ledger_error)?;
        let used: i64 = sqlx::query_scalar(
            TREE_SPENT,
        )
        .bind(task.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(ledger_error)?;
        if amount > limit.saturating_sub(used) {
            return Err(LlmError::TaskBudget {
                remaining: limit.saturating_sub(used).max(0) as u64,
                input: Some(self.tokens - u64::from(self.output_limit)),
                output: self.output_limit,
                embedding_tokens: 0,
            });
        }
        let recorded_at = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO task_request_costs(task_id,attempt,state,tokens,recorded_at) VALUES(?,?,'sent_or_unknown',?,?)")
            .bind(task.to_string()).bind(&attempt).bind(amount).bind(&recorded_at).execute(&mut *tx).await.map_err(ledger_error)?;
        tx.commit().await.map_err(ledger_error)?;
        self.attempt = Some(attempt);
        Ok(())
    }

    pub async fn finish(
        mut self,
        result: &Result<super::LlmResponse, super::LlmError>,
    ) -> Result<(), LlmError> {
        let usage = match result {
            Ok(response) => Some(response.usage),
            Err(error) => error.reported_usage(),
        };
        if let Some(usage) = usage.filter(|u| u.input_tokens > 0) {
            if let (Some((store, task)), Some(attempt)) = (&self.owner.persistent, &self.attempt) {
                let recorded_at = chrono::Utc::now().to_rfc3339();
                let updated=sqlx::query("UPDATE task_request_costs SET tokens=?,state='billed',recorded_at=? WHERE task_id=? AND attempt=? AND state='sent_or_unknown'")
                    .bind(i64::from(usage.total())).bind(&recorded_at).bind(task.to_string()).bind(attempt).execute(&store.pool).await.map_err(ledger_error)?;
                if updated.rows_affected() != 1 {
                    return Err(LlmError::Provider(
                        "Cannot settle this model request reservation.".into(),
                    ));
                }
            }
            self.attempt = None;
            self.settle(usage.total());
        } else if self.attempt.is_none()
            && matches!(result, Ok(_) | Err(LlmError::Incomplete { .. } | LlmError::Refused { .. }
                | LlmError::ToolStreamInterrupted { .. } | LlmError::Repetition))
        {
            // Without authoritative input metering, hold the same reservation
            // as the persistent ledger. Output counts alone do not free it.
            let mut state = self.owner.state.lock().unwrap();
            state.billed = state.billed.saturating_add(self.tokens);
        }
        Ok(())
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
        if self.attempt.is_some() {
            // No authoritative usage returned after dispatch/cancellation. Keep
            // that money unavailable here as well as in the persistent ledger.
            state.billed = state.billed.saturating_add(self.tokens);
        }
        state.reserved -= self.tokens;
        drop(state);
        self.owner.changed.notify_waiters();
    }
}

// Charge each request to its own task. Recursive ownership is only a
// projection for admission; no duplicate parent ledger rows are written.
const TREE_SPENT: &str = "WITH RECURSIVE ancestors(id, owner) AS (
    SELECT id, owner_task_id FROM tasks WHERE id=? UNION ALL
    SELECT p.id, p.owner_task_id FROM tasks p JOIN ancestors a ON p.id=a.owner
), tree(id) AS (
    SELECT id FROM ancestors WHERE owner IS NULL
    UNION ALL SELECT t.id FROM tasks t JOIN tree ON t.owner_task_id=tree.id
)
SELECT COALESCE(SUM(c.tokens),0) FROM tree JOIN task_request_costs c ON c.task_id=tree.id";

fn ledger_error(error: sqlx::Error) -> LlmError {
    LlmError::Provider(format!("模型额度账本不可用：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn owned_task_reservations_share_the_root_grant_without_duplicate_charges() {
        use polaris_core::{TaskId, TaskOwner, TaskStatus, AgentStatus};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::Store::open(dir.path().join("tree.db")).await.unwrap());
        let root = store.queue_task("parent".into(), ".", false).await.unwrap();
        store.set_task_status(root, TaskStatus::Running).await.unwrap();
        let mut role = store.agents(root).await.unwrap().remove(0);
        role.status = AgentStatus::Running;
        store.put_agent(&role).await.unwrap();
        let child = store.queue_owned_task(TaskId::new(), TaskOwner { task_id:root,agent_id:role.id },
            "child".into(), ".", false).await.unwrap();
        let unrelated = store.queue_task("unrelated".into(), ".", false).await.unwrap();
        let (parent, _) = TaskAllowance::persisted(1000, store.clone(), root, Default::default()).await.unwrap();
        let (child_account, _) = TaskAllowance::persisted(1000, store.clone(), child, Default::default()).await.unwrap();
        let mut first = parent.reserve(None, 400, 100, Some(100)).await.unwrap();
        first.mark_sending().await.unwrap();
        assert!(child_account.reserve(None, 501, 1, Some(1)).await.is_err());
        let mut second = child_account.reserve(None, 400, 100, Some(100)).await.unwrap();
        second.mark_sending().await.unwrap();
        assert_eq!(parent.tree_available().await.unwrap(),0);
        let usage = |input_tokens,output_tokens| Ok(super::super::LlmResponse { tool_calls: vec![],
            text:String::new(),replay:None,usage:super::super::TokenUsage {
                input_tokens, output_tokens, ..Default::default()
            },
        });
        first.finish(&usage(400,25)).await.unwrap();
        second.finish(&usage(400,25)).await.unwrap();
        assert_eq!(parent.tree_available().await.unwrap(),150);
        assert_eq!(child_account.tree_available().await.unwrap(),150);
        let (peer, _) = TaskAllowance::persisted(1000, store.clone(), unrelated, Default::default()).await.unwrap();
        assert_eq!(peer.tree_available().await.unwrap(),1000);
        let (reopened,own_billed) = TaskAllowance::persisted(1000, store.clone(), child, Default::default()).await.unwrap();
        assert_eq!(own_billed,425);
        assert_eq!(reopened.tree_available().await.unwrap(),150);
    }

    #[tokio::test]
    async fn separate_connections_hold_unknown_fees_and_settle_once_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let a = Arc::new(crate::Store::open(&path).await.unwrap());
        let task = a.queue_task("work".into(), ".", false).await.unwrap();
        a.put_progress(task, 0, 295240, 0, 0).await.unwrap();
        let b = Arc::new(crate::Store::open(&path).await.unwrap());
        let (first, paid) = TaskAllowance::persisted(365240, a.clone(), task, Default::default())
            .await
            .unwrap();
        let (second, _) = TaskAllowance::persisted(365240, b, task, Default::default()).await.unwrap();
        assert_eq!(paid, 295240);
        let (mut left, mut right) = (
            first.reserve(None, 62122, 1, None).await.unwrap(),
            second.reserve(None, 62122, 1, None).await.unwrap(),
        );
        let (l, r) = tokio::join!(left.mark_sending(), right.mark_sending());
        assert_ne!(l.is_ok(), r.is_ok());
        drop((left, right)); // one transport started, no receipt arrived
        let (after, paid) = TaskAllowance::persisted(365240, a.clone(), task, Default::default())
            .await
            .unwrap();
        assert_eq!(paid, 295240);
        assert_eq!(after.available(None), 0);
        let (increased, _) = TaskAllowance::persisted(435240, a.clone(), task, Default::default())
            .await
            .unwrap();
        let mut grant = increased.reserve(None, 61916, 1, None).await.unwrap();
        grant.mark_sending().await.unwrap();
        grant
            .finish(&Ok(super::super::LlmResponse { tool_calls: vec![],
                text: String::new(),
                usage: super::super::TokenUsage {
                    input_tokens: 61916,
                    output_tokens: 132,
                    ..Default::default()
                },
                replay: None,
            }))
            .await
            .unwrap();
        let (again, billed) = TaskAllowance::persisted(435240, a, task, Default::default()).await.unwrap();
        assert_eq!(billed, 295240 + 61916 + 132);
        assert_eq!(again.available(None), 70000 - 61916 - 132);
    }
    #[tokio::test]
    async fn only_authoritative_terminal_usage_releases_the_reserved_difference() {
        let output_only = super::super::TokenUsage { output_tokens: 5, ..Default::default() };
        let measured = super::super::TokenUsage { input_tokens: 20, ..output_only };
        for (error, available) in [
            (LlmError::Incomplete { usage: None }, 10),
            (LlmError::Incomplete { usage: Some(output_only) }, 10),
            (LlmError::Refused { usage: Some(output_only) }, 10),
            (LlmError::Incomplete { usage: Some(measured) }, 75),
            (LlmError::Refused { usage: Some(measured) }, 75),
        ] {
            let limit = TaskAllowance::new(100);
            let reservation = limit.reserve(None, 40, 5, Some(50)).await.unwrap();
            reservation.finish(&Err(error)).await.unwrap();
            assert_eq!(limit.available(None), available);
        }
    }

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
        assert!(matches!(
            limit.reserve(None, 2, 1, None).await,
            Err(LlmError::TaskBudget { remaining: 2, .. })
        ));
    }

    #[tokio::test]
    async fn persisted_cost_rows_record_utc_rfc3339_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::Store::open(&dir.path().join("state.db")).await.unwrap());
        let workspace = dir.path().to_string_lossy().to_string();
        let task = store
            .queue_task("metered task".into(), &workspace, true)
            .await
            .unwrap();

        let (allowance, _) =
            TaskAllowance::persisted(10_000, store.clone(), task, Default::default())
                .await
                .unwrap();
        let mut reservation = allowance.reserve(Some(1000), 100, 50, Some(200)).await.unwrap();
        reservation.mark_sending().await.unwrap();
        let resp = super::super::LlmResponse {
            text: String::new(),
            replay: None,
            tool_calls: Vec::new(),
            usage: super::super::TokenUsage {
                input_tokens: 120,
                output_tokens: 30,
                ..Default::default()
            },
        };
        reservation.finish(&Ok(resp)).await.unwrap();

        let timestamps: Vec<Option<String>> =
            sqlx::query_scalar("SELECT recorded_at FROM task_request_costs WHERE task_id = ?")
                .bind(task.to_string())
                .fetch_all(&store.pool)
                .await
                .unwrap();
        assert!(!timestamps.is_empty());
        for ts in timestamps {
            let raw = ts.expect("recorded_at should be populated");
            assert!(chrono::DateTime::parse_from_rfc3339(&raw).is_ok());
        }
    }
}
