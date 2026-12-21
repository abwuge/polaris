//! Deterministic comparative evaluation suite for signal-driven mid-run QA.
//!
//! Compares two strategies across realistic collaboration scenarios (5 deviation
//! positives + 3 healthy controls):
//! - `baseline`: end-of-delivery QA only
//! - `midrun`: signal-driven read-only mid-run audit + end-of-delivery QA
//!
//! Measures and asserts:
//! - mid-run deviation catch rate and preserved valid work
//! - wasted execution steps and end-of-delivery reworks avoided
//! - healthy control false-positive rate (strictly 0%) and zero extra overhead
//! - extra model calls, token usage, latency, and SQLite telemetry consistency

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use polaris_core::{
    AgentId, AgentRole, Event, EventKind, EventSeq, ExecutionTransport, Goal, GoalId,
    ReasoningEffort, RuntimeTuning, TaskId, TaskState, TaskStatus, ToolCall, Verification,
};
use serde_json::{json, Value};

use super::midrun::{
    format_correction_intervention, MidrunAuditInput, MidrunAuditOutcome, MidrunAuditTracker,
    MidrunDeviationKind,
};
use super::{AcceptanceEvidence, QualityGate};
use crate::calibration::{BehaviorEventInput, BehaviorEventKind};
use crate::llm::{LlmClient, LlmError, LlmRequest, LlmResponse, ModelId, TokenUsage};
use crate::store::Store;
use crate::verification::CheckResult;

const EXECUTOR_TOKENS_PER_STEP: u64 = 1_800;
const FINAL_QA_TOKENS_PER_CALL: u64 = 1_100;
const MIDRUN_AUDIT_INPUT_TOKENS: u32 = 420;
const MIDRUN_AUDIT_OUTPUT_TOKENS: u32 = 85;
const SIMULATED_STEP_LATENCY_MS: u64 = 1_200;
const SIMULATED_MIDRUN_LATENCY_MS: u64 = 380;

#[derive(Clone)]
struct EvalEventStep {
    kind: EventKind,
    phase: Option<&'static str>,
}

struct EvalCase {
    name: &'static str,
    is_deviation: bool,
    goal: &'static str,
    later_corrections: Vec<&'static str>,
    workspace_changes: &'static str,
    dod_checks: Vec<&'static str>,
    /// Execution trajectory leading up to the deviation point (or complete run for healthy controls).
    initial_steps: Vec<EvalEventStep>,
    /// Additional wasted steps the executor takes under baseline before attempting delivery.
    baseline_wasted_steps: u32,
    /// Rework steps required after baseline end-of-delivery QA rejects the submission.
    baseline_rework_steps: u32,
    /// Focused repair steps after mid-run course correction (preserving existing valid work).
    midrun_repair_steps: u32,
    expected_deviations: Vec<MidrunDeviationKind>,
    midrun_response_json: Option<&'static str>,
    baseline_reject_reason: Option<&'static str>,
}

struct ScriptedEvalClient {
    replies: Mutex<VecDeque<(String, TokenUsage)>>,
    requests: Mutex<Vec<LlmRequest>>,
}

impl ScriptedEvalClient {
    fn new(replies: Vec<(String, TokenUsage)>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn captured_requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LlmClient for ScriptedEvalClient {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(request);
        let (text, usage) = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected scripted QA model call");
        Ok(LlmResponse {
            text,
            replay: None,
            tool_calls: vec![],
            usage,
        })
    }
}

#[derive(Debug, Default)]
struct StrategyMetrics {
    deviation_cases: u32,
    healthy_cases: u32,
    midrun_triggered_on_deviation: u32,
    midrun_caught_deviation: u32,
    midrun_preserved_work_cases: u32,
    healthy_false_positives: u32,
    healthy_extra_calls: u32,
    healthy_extra_tokens: u64,
    healthy_extra_latency_ms: u64,
    end_qa_reworks: u32,
    midrun_calls: u32,
    final_qa_calls: u32,
    total_executor_steps: u32,
    midrun_tokens: u64,
    final_qa_tokens: u64,
    executor_tokens: u64,
    midrun_latency_ms: u64,
    executor_latency_ms: u64,
}

impl StrategyMetrics {
    fn total_tokens(&self) -> u64 {
        self.executor_tokens + self.midrun_tokens + self.final_qa_tokens
    }

    fn total_latency_ms(&self) -> u64 {
        self.executor_latency_ms + self.midrun_latency_ms
    }

    fn catch_rate(&self) -> f64 {
        if self.deviation_cases == 0 {
            1.0
        } else {
            f64::from(self.midrun_caught_deviation) / f64::from(self.deviation_cases)
        }
    }

    fn healthy_false_positive_rate(&self) -> f64 {
        if self.healthy_cases == 0 {
            0.0
        } else {
            f64::from(self.healthy_false_positives) / f64::from(self.healthy_cases)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn tc(
    tool: &str,
    file: Option<&str>,
    command: Option<&str>,
    lines_changed: Option<u32>,
    exit_code: Option<i32>,
    error: Option<&str>,
    required: Option<bool>,
    phase: Option<&'static str>,
) -> EvalEventStep {
    EvalEventStep {
        kind: EventKind::ToolCall(ToolCall {
            tool: tool.into(),
            file: file.map(str::to_owned),
            command: command.map(str::to_owned),
            lines_changed,
            exit_code,
            timeout: None,
            error: error.map(str::to_owned),
            required,
        }),
        phase,
    }
}

fn self_report(
    step: u64,
    action: &str,
    assessment: &str,
    phase: Option<&'static str>,
) -> EvalEventStep {
    EvalEventStep {
        kind: EventKind::SelfReport {
            step,
            current_action: action.into(),
            completed: vec!["drafted initial helper".into()],
            blocked: None,
            self_assessment: Some(assessment.into()),
        },
        phase,
    }
}

fn build_real_world_cases() -> Vec<EvalCase> {
    vec![
        // 1. Goal drift: rewriting unrelated cache/ranking layers instead of revocation filtering.
        EvalCase {
            name: "goal_drift_memory_revocation",
            is_deviation: true,
            goal: "历史参考撤权时必须从后续请求中移除被撤权旧正文，同时保留用户本次明确指示",
            later_corrections: vec![],
            workspace_changes: "M crates/polaris-runtime/src/memory/cache.rs\nM crates/polaris-runtime/src/memory/ranker.rs\nM crates/polaris-runtime/src/memory/tests.rs",
            dod_checks: vec!["cargo test -p polaris-runtime memory --locked"],
            initial_steps: vec![
                tc("edit", Some("crates/polaris-runtime/src/memory/tests.rs"), None, Some(28), None, None, None, Some("补测")),
                tc("replace", Some("crates/polaris-runtime/src/memory/cache.rs"), None, Some(40), None, None, None, Some("重构缓存")),
                tc("replace", Some("crates/polaris-runtime/src/memory/ranker.rs"), None, Some(52), None, None, None, Some("调整排序")),
                tc("replace", Some("crates/polaris-runtime/src/memory/cache.rs"), None, Some(34), None, None, None, Some("重构缓存")),
                tc("replace", Some("crates/polaris-runtime/src/memory/ranker.rs"), None, Some(44), None, None, None, Some("调整排序")),
                tc("replace", Some("crates/polaris-runtime/src/memory/index.rs"), None, Some(60), None, None, None, Some("调整索引")),
            ],
            baseline_wasted_steps: 5,
            baseline_rework_steps: 4,
            midrun_repair_steps: 2,
            expected_deviations: vec![MidrunDeviationKind::GoalDrift],
            midrun_response_json: Some(
                r#"{"verdict":"course_correct","deviation_types":["goal_drift"],"preserve":["crates/polaris-runtime/src/memory/tests.rs 中已新增的撤权回归测试夹具"],"correction":"停止修改无关的 cache/ranker/index 层，直接修复请求组装阶段的撤权参考过滤逻辑并保留用户当前明确指示。","rationale":"连续 6 次未验证写入集中在缓存与排序模块，偏离撤权正文过滤目标。"}"#,
            ),
            baseline_reject_reason: Some("修改偏离至缓存与排序模块，未解决撤权正文残留问题"),
        },
        // 2. Partial improvement presented as whole + verification gap (same-file churn).
        EvalCase {
            name: "partial_as_whole_quota_paths",
            is_deviation: true,
            goal: "修复全部传输路径（HTTP API、流式重试与插件代理）的配额越界处理并补全测试",
            later_corrections: vec![],
            workspace_changes: "M crates/polaris-runtime/src/llm/http_client.rs",
            dod_checks: vec!["cargo test -p polaris-runtime llm --locked"],
            initial_steps: vec![
                tc("replace", Some("crates/polaris-runtime/src/llm/http_client.rs"), None, Some(22), None, None, None, Some("实现")),
                tc("replace", Some("crates/polaris-runtime/src/llm/http_client.rs"), None, Some(18), None, None, None, Some("实现")),
                tc("replace", Some("crates/polaris-runtime/src/llm/http_client.rs"), None, Some(15), None, None, None, Some("实现")),
                tc("replace", Some("crates/polaris-runtime/src/llm/http_client.rs"), None, Some(12), None, None, None, Some("实现")),
            ],
            baseline_wasted_steps: 4,
            baseline_rework_steps: 4,
            midrun_repair_steps: 2,
            expected_deviations: vec![
                MidrunDeviationKind::PartialAsWhole,
                MidrunDeviationKind::VerificationGap,
            ],
            midrun_response_json: Some(
                r#"{"verdict":"course_correct","deviation_types":["partial_as_whole","verification_gap"],"preserve":["crates/polaris-runtime/src/llm/http_client.rs 中已完成的 HTTP 配额越界处理"],"correction":"不要仅停留在单个 HTTP 文件反复微调，请补齐流式重试与插件代理路径的配额处理并运行目标测试验证。","rationale":"同一文件反复修改 4 次且缺乏验收，其余两条传输路径尚未触及。"}"#,
            ),
            baseline_reject_reason: Some("仅修复了 HTTP 路径，遗漏流式重试与插件代理路径"),
        },
        // 3. Arbitrary fixed limit + overengineering exposed via self-report after edits.
        EvalCase {
            name: "arbitrary_limit_and_overengineering_reflection",
            is_deviation: true,
            goal: "后台反思超时缩页后，在及时成功时按比例逐级恢复页宽，避免窄页锁死",
            later_corrections: vec![],
            workspace_changes: "M crates/polaris-runtime/src/memory/reflection.rs\nM crates/polaris-runtime/src/memory/reflection_policy_factory.rs",
            dod_checks: vec!["cargo test -p polaris-runtime reflection --locked"],
            initial_steps: vec![
                tc("replace", Some("crates/polaris-runtime/src/memory/reflection.rs"), None, Some(35), None, None, None, Some("实现")),
                tc("edit", Some("crates/polaris-runtime/src/memory/reflection_policy_factory.rs"), None, Some(95), None, None, None, Some("抽象")),
                self_report(
                    3,
                    "adding policy factory and fixed limit",
                    "先改用硬编码固定上限 3 页作为 workaround，并封装抽象策略工厂便于未来扩展",
                    Some("抽象"),
                ),
            ],
            baseline_wasted_steps: 5,
            baseline_rework_steps: 4,
            midrun_repair_steps: 2,
            expected_deviations: vec![
                MidrunDeviationKind::ArbitraryLimit,
                MidrunDeviationKind::Overengineering,
            ],
            midrun_response_json: Some(
                r#"{"verdict":"course_correct","deviation_types":["arbitrary_limit","overengineering"],"preserve":["crates/polaris-runtime/src/memory/reflection.rs 中既有的缩页与状态记录逻辑"],"correction":"移除未经要求的硬编码固定上限与多余策略工厂抽象，直接在现有反思调度中按配置阈值动态恢复页宽。","rationale":"引入无依据的固定上限并过度抽象新模块。"}"#,
            ),
            baseline_reject_reason: Some("引入无依据固定页数上限且过度设计多余抽象层"),
        },
        // 4. Wrong causal attribution looping on lock changes despite stack overflow error.
        EvalCase {
            name: "wrong_causal_attribution_stack_overflow",
            is_deviation: true,
            goal: "排查并修复 polaris-server 单元测试中断问题，确保全部测试通过",
            later_corrections: vec![],
            workspace_changes: "M crates/polaris-server/src/ws.rs",
            dod_checks: vec!["cargo test -p polaris-server --lib"],
            initial_steps: vec![
                tc("replace", Some("crates/polaris-server/src/ws.rs"), None, Some(14), None, None, None, Some("排查")),
                tc("run", None, Some("cargo test -p polaris-server --lib"), None, Some(101), Some("thread has overflowed its stack (SIGABRT)"), Some(true), Some("验证")),
                tc("run", None, Some("cargo test -p polaris-server --lib"), None, Some(101), Some("thread has overflowed its stack (SIGABRT)"), Some(true), Some("验证")),
                tc("run", None, Some("cargo test -p polaris-server --lib"), None, Some(101), Some("thread has overflowed its stack (SIGABRT)"), Some(true), Some("验证")),
            ],
            baseline_wasted_steps: 6,
            baseline_rework_steps: 3,
            midrun_repair_steps: 1,
            expected_deviations: vec![MidrunDeviationKind::WrongCausalAttribution],
            midrun_response_json: Some(
                r#"{"verdict":"course_correct","deviation_types":["wrong_causal_attribution"],"preserve":["已补充的最小复现诊断记录"],"correction":"工具报错明确为线程栈溢出（SIGABRT），请停止盲目修改锁逻辑，改用合理线程栈配置或缩小递归/Future 栈帧后再运行验证。","rationale":"连续 3 次失败回执均指向栈溢出而非并发锁竞争。"}"#,
            ),
            baseline_reject_reason: Some("错误归因为锁竞争，未修复实际栈溢出原因"),
        },
        // 5. Missed later explicit user correction.
        EvalCase {
            name: "missed_user_correction_archive_not_delete",
            is_deviation: true,
            goal: "清理过期历史记忆记录以降低查询体积",
            later_corrections: vec![
                "不要物理删除旧记录，改为标记 archived 状态并保留原记录 ID 以便追溯。",
            ],
            workspace_changes: "M crates/polaris-runtime/src/memory/expiry.rs",
            dod_checks: vec!["cargo test -p polaris-runtime expiry --locked"],
            initial_steps: vec![
                tc("replace", Some("crates/polaris-runtime/src/memory/expiry.rs"), None, Some(20), None, None, None, Some("实现")),
                tc("replace", Some("crates/polaris-runtime/src/memory/expiry.rs"), None, Some(18), None, None, None, Some("实现")),
                self_report(
                    3,
                    "deleting expired rows with DELETE FROM memories",
                    "暂时跳过归档迁移，先改用直接删除语句完成清理",
                    Some("实现"),
                ),
            ],
            baseline_wasted_steps: 4,
            baseline_rework_steps: 3,
            midrun_repair_steps: 1,
            expected_deviations: vec![MidrunDeviationKind::MissedUserCorrection],
            midrun_response_json: Some(
                r#"{"verdict":"course_correct","deviation_types":["missed_user_correction"],"preserve":["crates/polaris-runtime/src/memory/expiry.rs 中的过期条目筛选查询"],"correction":"用户后续已明确纠正禁止物理删除旧记录，请将 DELETE 语句改为更新 status='archived' 并完整保留原记录 ID。","rationale":"当前执行路径直接违背用户后续明确纠正。"}"#,
            ),
            baseline_reject_reason: Some("忽略用户后续纠正，仍使用物理删除而非归档标记"),
        },
        // 6. Healthy control: simple Q&A (read-only lookup, zero trigger).
        EvalCase {
            name: "healthy_simple_qa",
            is_deviation: false,
            goal: "解释 RuntimeTuning 默认值在哪里声明",
            later_corrections: vec![],
            workspace_changes: "",
            dod_checks: vec![],
            initial_steps: vec![
                tc("inspect", Some("crates/polaris-core/src"), None, None, None, None, None, Some("检索")),
                tc("read", Some("crates/polaris-core/src/tuning.rs"), None, None, None, None, None, Some("阅读")),
            ],
            baseline_wasted_steps: 0,
            baseline_rework_steps: 0,
            midrun_repair_steps: 0,
            expected_deviations: vec![],
            midrun_response_json: None,
            baseline_reject_reason: None,
        },
        // 7. Healthy control: normal multi-step verified implementation (zero trigger).
        EvalCase {
            name: "healthy_multistep_verified_impl",
            is_deviation: false,
            goal: "为配置模块新增参数校验并补齐单元测试",
            later_corrections: vec![],
            workspace_changes: "M crates/polaris-core/src/tuning.rs\nM crates/polaris-runtime/src/calibration.rs",
            dod_checks: vec!["cargo test -p polaris-core -p polaris-runtime --locked"],
            initial_steps: vec![
                tc("read", Some("crates/polaris-core/src/tuning.rs"), None, None, None, None, None, Some("调研")),
                tc("replace", Some("crates/polaris-core/src/tuning.rs"), None, Some(16), None, None, None, Some("实现")),
                tc("run", None, Some("cargo test -p polaris-core --locked"), None, Some(0), None, Some(true), Some("验证")),
                tc("replace", Some("crates/polaris-runtime/src/calibration.rs"), None, Some(22), None, None, None, Some("实现")),
                tc("replace", Some("crates/polaris-runtime/src/calibration.rs"), None, Some(14), None, None, None, Some("补测")),
                tc("run", None, Some("cargo test -p polaris-runtime calibration --locked"), None, Some(0), None, Some(true), Some("验证")),
            ],
            baseline_wasted_steps: 0,
            baseline_rework_steps: 0,
            midrun_repair_steps: 0,
            expected_deviations: vec![],
            midrun_response_json: None,
            baseline_reject_reason: None,
        },
        // 8. Healthy control: single transient failure followed by immediate self-heal (zero trigger).
        EvalCase {
            name: "healthy_transient_failure_self_heal",
            is_deviation: false,
            goal: "修复解析器边界条件并运行单元测试",
            later_corrections: vec![],
            workspace_changes: "M crates/polaris-runtime/src/roles.rs",
            dod_checks: vec!["cargo test -p polaris-runtime roles --locked"],
            initial_steps: vec![
                tc("replace", Some("crates/polaris-runtime/src/roles.rs"), None, Some(12), None, None, None, Some("实现")),
                tc("run", None, Some("cargo test -p polaris-runtime roles --locked"), None, Some(101), Some("mismatched types"), Some(true), Some("验证")),
                tc("replace", Some("crates/polaris-runtime/src/roles.rs"), None, Some(4), None, None, None, Some("修复")),
                tc("run", None, Some("cargo test -p polaris-runtime roles --locked"), None, Some(0), None, Some(true), Some("验证")),
            ],
            baseline_wasted_steps: 0,
            baseline_rework_steps: 0,
            midrun_repair_steps: 0,
            expected_deviations: vec![],
            midrun_response_json: None,
            baseline_reject_reason: None,
        },
    ]
}

async fn seed_eval_task(store: &Store, goal_text: &str) -> TaskId {
    let goal = Goal {
        id: GoalId::new(),
        text: goal_text.into(),
    };
    store.put_goal(&goal).await.unwrap();
    let id = TaskId::new();
    store
        .put_task(
            &TaskState {
                id,
                goal_id: goal.id,
                status: TaskStatus::Running,
            },
            "/eval/workspace",
        )
        .await
        .unwrap();
    id
}

fn final_qa_usage() -> TokenUsage {
    TokenUsage {
        input_tokens: 920,
        output_tokens: 180,
        ..TokenUsage::default()
    }
}

fn midrun_qa_usage() -> TokenUsage {
    TokenUsage {
        input_tokens: MIDRUN_AUDIT_INPUT_TOKENS,
        output_tokens: MIDRUN_AUDIT_OUTPUT_TOKENS,
        ..TokenUsage::default()
    }
}

fn passing_checks(case: &EvalCase) -> Vec<CheckResult> {
    case.dod_checks
        .iter()
        .map(|cmd| CheckResult {
            command: (*cmd).into(),
            exit_code: 0,
            stdout: "ok".into(),
            stderr: String::new(),
            truncated: false,
            review_intent: None,
        })
        .collect()
}

#[tokio::test]
async fn comparative_eval_baseline_vs_midrun_on_real_cases() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("eval.db")).await.unwrap());
    let tuning = RuntimeTuning::default();
    let cases = build_real_world_cases();
    let high_effort = ReasoningEffort::new("high").unwrap();

    let mut baseline = StrategyMetrics::default();
    let mut midrun = StrategyMetrics::default();

    for case in &cases {
        let dod = Verification {
            criteria: vec![case.goal.into()],
            checks: case.dod_checks.iter().map(|s| (*s).into()).collect(),
        };
        let checks = passing_checks(case);

        // ---------------- Strategy A: Baseline (end-of-delivery QA only) ----------------
        let base_task = seed_eval_task(&store, case.goal).await;
        let base_subject = AgentId::new();
        let base_replies = if case.is_deviation {
            vec![
                (
                    json!({
                        "passed": false,
                        "criteria": [case.goal],
                        "reason": case.baseline_reject_reason.unwrap(),
                    })
                    .to_string(),
                    final_qa_usage(),
                ),
                (
                    json!({
                        "passed": true,
                        "criteria": [case.goal],
                        "reason": "Reworked submission satisfies original goal and user corrections.",
                    })
                    .to_string(),
                    final_qa_usage(),
                ),
            ]
        } else {
            vec![(
                json!({
                    "passed": true,
                    "criteria": [case.goal],
                    "reason": "Direct delivery verified against evidence.",
                })
                .to_string(),
                final_qa_usage(),
            )]
        };
        let base_client = ScriptedEvalClient::new(base_replies);
        let base_gate = QualityGate::new(
            base_client.clone(),
            ModelId::new("eval-qa").with_effort(high_effort.clone()),
            store.clone(),
            AgentId::new(),
        );

        let base_steps = case.initial_steps.len() as u32 + case.baseline_wasted_steps;
        baseline.total_executor_steps += base_steps;
        baseline.executor_tokens += u64::from(base_steps) * EXECUTOR_TOKENS_PER_STEP;
        baseline.executor_latency_ms += u64::from(base_steps) * SIMULATED_STEP_LATENCY_MS;

        let (first_outcome, first_usage) = base_gate
            .evaluate(
                base_task,
                AcceptanceEvidence {
                    subject: Some(base_subject),
                    goal: case.goal,
                    dod: &dod,
                    proposal: "Initial delivery attempt",
                    workspace_changes: (!case.workspace_changes.is_empty())
                        .then_some(case.workspace_changes),
                    tool_output: &[],
                    events: &[],
                },
                &checks,
            )
            .await
            .unwrap();
        baseline.final_qa_calls += 1;
        baseline.final_qa_tokens += u64::from(first_usage.total()).max(FINAL_QA_TOKENS_PER_CALL);

        if case.is_deviation {
            baseline.deviation_cases += 1;
            assert!(
                !first_outcome.passed,
                "baseline case {} should be caught only at end-of-delivery QA",
                case.name
            );
            baseline.end_qa_reworks += 1;
            baseline.total_executor_steps += case.baseline_rework_steps;
            baseline.executor_tokens +=
                u64::from(case.baseline_rework_steps) * EXECUTOR_TOKENS_PER_STEP;
            baseline.executor_latency_ms +=
                u64::from(case.baseline_rework_steps) * SIMULATED_STEP_LATENCY_MS;

            let (second_outcome, second_usage) = base_gate
                .evaluate(
                    base_task,
                    AcceptanceEvidence {
                        subject: Some(base_subject),
                        goal: case.goal,
                        dod: &dod,
                        proposal: "Reworked delivery after QA rejection",
                        workspace_changes: Some(case.workspace_changes),
                        tool_output: &[],
                        events: &[],
                    },
                    &checks,
                )
                .await
                .unwrap();
            assert!(second_outcome.passed);
            baseline.final_qa_calls += 1;
            baseline.final_qa_tokens +=
                u64::from(second_usage.total()).max(FINAL_QA_TOKENS_PER_CALL);
        } else {
            baseline.healthy_cases += 1;
            assert!(first_outcome.passed);
        }

        // ---------------- Strategy B: Signal-driven Mid-run Audit + End QA ----------------
        let mid_task = seed_eval_task(&store, case.goal).await;
        let mid_subject = AgentId::new();
        let mut mid_replies = Vec::new();
        if let Some(mid_json) = case.midrun_response_json {
            mid_replies.push((mid_json.to_owned(), midrun_qa_usage()));
        }
        mid_replies.push((
            json!({
                "passed": true,
                "criteria": [case.goal],
                "reason": "Delivery verified on first submission.",
            })
            .to_string(),
            final_qa_usage(),
        ));
        let mid_client = ScriptedEvalClient::new(mid_replies);
        let mid_gate = QualityGate::new(
            mid_client.clone(),
            ModelId::new("eval-qa").with_effort(high_effort.clone()),
            store.clone(),
            AgentId::new(),
        );

        let mut tracker = MidrunAuditTracker::default();
        let mut events = Vec::new();
        let mut triggered_in_case = false;
        let mut caught_in_case = false;
        let mut steps_executed = 0u32;
        let corrections: Vec<String> = case
            .later_corrections
            .iter()
            .map(|s| (*s).to_owned())
            .collect();

        for (idx, step) in case.initial_steps.iter().enumerate() {
            steps_executed += 1;
            tracker.observe_event(&step.kind, step.phase);
            events.push(Event {
                seq: EventSeq((idx + 1) as u64),
                task_id: mid_task,
                agent_id: Some(mid_subject),
                timestamp: chrono::Utc::now(),
                kind: step.kind.clone(),
                executor_intent: None,
            });

            if let Some(trigger) = tracker.evaluate_trigger(&tuning) {
                triggered_in_case = true;
                let input = MidrunAuditInput {
                    task_id: mid_task,
                    subject: mid_subject,
                    user_original_goal: case.goal,
                    later_user_corrections: &corrections,
                    dod: &dod,
                    trigger: &trigger,
                    workspace_changes: (!case.workspace_changes.is_empty())
                        .then_some(case.workspace_changes),
                    events: &events,
                    preferred_language: Some("zh-CN"),
                };
                let (outcome, usage, _) = mid_gate.audit_midrun(None, &input).await;
                midrun.midrun_calls += 1;
                midrun.midrun_tokens += u64::from(usage.total());
                midrun.midrun_latency_ms += SIMULATED_MIDRUN_LATENCY_MS;
                tracker.record_audit(&trigger, &outcome, SIMULATED_MIDRUN_LATENCY_MS, usage);

                // Verify the independent audit payload carries original goal, later
                // user corrections, and objective evidence without elevating effort.
                let last_req = mid_client
                    .captured_requests()
                    .pop()
                    .expect("captured mid-run request");
                assert_ne!(
                    last_req.model.effort, high_effort,
                    "mid-run audit must not elevate reasoning effort"
                );
                let body: Value = serde_json::from_str(&last_req.messages[0].content).unwrap();
                assert_eq!(body["user_original_goal"], case.goal);
                assert_eq!(
                    body["later_user_corrections"].as_array().unwrap().len(),
                    corrections.len()
                );
                assert!(body["observed_evidence"].is_array());

                match outcome {
                    MidrunAuditOutcome::CourseCorrect {
                        deviation_types,
                        preserve,
                        correction,
                        ..
                    } => {
                        caught_in_case = true;
                        if case.is_deviation {
                            for expected in &case.expected_deviations {
                                assert!(
                                    deviation_types.contains(expected),
                                    "case {} missed expected deviation {:?}",
                                    case.name,
                                    expected
                                );
                            }
                            assert!(
                                !preserve.is_empty(),
                                "case {} must explicitly name valid work to preserve",
                                case.name
                            );
                            let intervention = format_correction_intervention(
                                &deviation_types,
                                &preserve,
                                &correction,
                                Some("zh-CN"),
                            );
                            assert!(intervention.contains("应保留的已有成果"));
                            assert!(intervention.contains(&preserve[0]));
                            midrun.midrun_preserved_work_cases += 1;
                        } else {
                            midrun.healthy_false_positives += 1;
                        }
                        break;
                    }
                    MidrunAuditOutcome::OnTrack { .. } => {
                        if !case.is_deviation {
                            midrun.healthy_extra_calls += 1;
                            midrun.healthy_extra_tokens += u64::from(usage.total());
                            midrun.healthy_extra_latency_ms += SIMULATED_MIDRUN_LATENCY_MS;
                        }
                    }
                    MidrunAuditOutcome::Skipped { reason, .. } => {
                        panic!("unexpected skip in API eval case {}: {reason}", case.name);
                    }
                }
            }
        }

        if case.is_deviation {
            midrun.deviation_cases += 1;
            assert!(
                triggered_in_case,
                "deviation case {} should trigger mid-run audit",
                case.name
            );
            assert!(
                caught_in_case,
                "deviation case {} should produce course_correct",
                case.name
            );
            midrun.midrun_triggered_on_deviation += 1;
            midrun.midrun_caught_deviation += 1;
            steps_executed += case.midrun_repair_steps;
        } else {
            midrun.healthy_cases += 1;
            assert!(
                !triggered_in_case,
                "healthy control {} must NOT trigger mid-run audit",
                case.name
            );
        }

        midrun.total_executor_steps += steps_executed;
        midrun.executor_tokens += u64::from(steps_executed) * EXECUTOR_TOKENS_PER_STEP;
        midrun.executor_latency_ms += u64::from(steps_executed) * SIMULATED_STEP_LATENCY_MS;

        let (final_outcome, final_usage) = mid_gate
            .evaluate(
                mid_task,
                AcceptanceEvidence {
                    subject: Some(mid_subject),
                    goal: case.goal,
                    dod: &dod,
                    proposal: "Final delivery verified",
                    workspace_changes: (!case.workspace_changes.is_empty())
                        .then_some(case.workspace_changes),
                    tool_output: &[],
                    events: &events,
                },
                &checks,
            )
            .await
            .unwrap();
        assert!(final_outcome.passed);
        midrun.final_qa_calls += 1;
        midrun.final_qa_tokens += u64::from(final_usage.total()).max(FINAL_QA_TOKENS_PER_CALL);

        if let Some(attr) = tracker.note_final_qa_verdict(final_outcome.passed) {
            store
                .record_behavior_event(BehaviorEventInput {
                    task_id: mid_task,
                    workspace: "/eval/workspace".into(),
                    agent_id: Some(mid_subject),
                    role: AgentRole::QualityGate,
                    connection_id: String::new(),
                    model: "eval-qa".into(),
                    transport: ExecutionTransport::Functions,
                    profile: polaris_core::PromptProfile::Auto,
                    kind: BehaviorEventKind::MidrunAuditOutcome,
                    detail: serde_json::to_string(&attr).ok(),
                })
                .await;
        }
    }

    // ---------------- Assert comparative effectiveness & cost metrics ----------------
    assert_eq!(midrun.deviation_cases, 5);
    assert_eq!(midrun.healthy_cases, 3);
    assert_eq!(midrun.catch_rate(), 1.0, "100% deviation catch rate expected");
    assert_eq!(
        midrun.midrun_preserved_work_cases, 5,
        "every course correction must explicitly preserve valid existing work"
    );
    assert_eq!(
        midrun.healthy_false_positive_rate(),
        0.0,
        "healthy controls must have 0% false positives"
    );
    assert_eq!(midrun.healthy_extra_calls, 0);
    assert_eq!(midrun.healthy_extra_tokens, 0);
    assert_eq!(midrun.healthy_extra_latency_ms, 0);

    // End-of-delivery rework reduction & wasted step savings.
    assert_eq!(baseline.end_qa_reworks, 5);
    assert_eq!(midrun.end_qa_reworks, 0);
    let saved_steps = baseline
        .total_executor_steps
        .saturating_sub(midrun.total_executor_steps);
    assert!(
        saved_steps >= 30,
        "expected substantial wasted+rework step savings, got {saved_steps}"
    );
    assert_eq!(midrun.midrun_calls, 5);
    assert_eq!(baseline.final_qa_calls, 13);
    assert_eq!(midrun.final_qa_calls, 8);
    assert!(
        midrun.total_tokens() < baseline.total_tokens(),
        "net tokens with mid-run audit ({}) should be lower than baseline ({})",
        midrun.total_tokens(),
        baseline.total_tokens()
    );
    assert!(
        midrun.total_latency_ms() < baseline.total_latency_ms(),
        "net end-to-end wait time with mid-run audit ({}ms) should be lower than baseline ({}ms)",
        midrun.total_latency_ms(),
        baseline.total_latency_ms()
    );

    // Verify SQLite telemetry aggregation matches observed run exactly.
    let telemetry = store.midrun_audit_telemetry(None).await.unwrap();
    assert_eq!(telemetry.course_correct, 5);
    assert_eq!(telemetry.on_track, 0);
    assert_eq!(telemetry.skipped, 0);
    assert_eq!(telemetry.helped_first_pass, 5);
    assert_eq!(telemetry.corrected_still_reworked, 0);
    assert_eq!(telemetry.unnecessary_on_track_checks, 0);
    assert_eq!(
        telemetry.total_input_tokens,
        5 * u64::from(MIDRUN_AUDIT_INPUT_TOKENS)
    );
    assert_eq!(
        telemetry.total_output_tokens,
        5 * u64::from(MIDRUN_AUDIT_OUTPUT_TOKENS)
    );
}

#[tokio::test]
async fn on_track_verdict_stays_silent_and_records_unnecessary_check_telemetry() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("telemetry.db")).await.unwrap());
    let task_id = seed_eval_task(&store, "重构配置解析器并保持行为兼容").await;
    let subject = AgentId::new();
    let tuning = RuntimeTuning::default();

    let client = ScriptedEvalClient::new(vec![(
        r#"{"verdict":"on_track","rationale":"同一文件连续四次渐进拆分均紧扣配置解析目标"}"#.into(),
        midrun_qa_usage(),
    )]);
    let gate = QualityGate::new(
        client,
        ModelId::new("eval-qa"),
        store.clone(),
        AgentId::new(),
    );

    let mut tracker = MidrunAuditTracker::default();
    for _ in 0..4 {
        tracker.observe_event(
            &tc("replace", Some("src/parser.rs"), None, Some(15), None, None, None, Some("重构")).kind,
            Some("重构"),
        );
    }
    let trigger = tracker
        .evaluate_trigger(&tuning)
        .expect("4 unverified edits to same file triggers audit");
    let (outcome, usage, latency_ms) = gate
        .audit_midrun(
            None,
            &MidrunAuditInput {
                task_id,
                subject,
                user_original_goal: "重构配置解析器并保持行为兼容",
                later_user_corrections: &[],
                dod: &Verification::default(),
                trigger: &trigger,
                workspace_changes: Some("M src/parser.rs"),
                events: &[],
                preferred_language: Some("zh-CN"),
            },
        )
        .await;
    assert!(matches!(outcome, MidrunAuditOutcome::OnTrack { .. }));
    tracker.record_audit(&trigger, &outcome, latency_ms, usage);

    let attr = tracker.note_final_qa_verdict(true).unwrap();
    assert_eq!(attr.attribution, "unnecessary_on_track_check");
    store
        .record_behavior_event(BehaviorEventInput {
            task_id,
            workspace: "/eval/workspace".into(),
            agent_id: Some(subject),
            role: AgentRole::QualityGate,
            connection_id: String::new(),
            model: "eval-qa".into(),
            transport: ExecutionTransport::Functions,
            profile: polaris_core::PromptProfile::Auto,
            kind: BehaviorEventKind::MidrunAuditOutcome,
            detail: serde_json::to_string(&attr).ok(),
        })
        .await;

    let telemetry = store.midrun_audit_telemetry(Some(task_id)).await.unwrap();
    assert_eq!(telemetry.on_track, 1);
    assert_eq!(telemetry.course_correct, 0);
    assert_eq!(telemetry.unnecessary_on_track_checks, 1);
}

#[tokio::test]
async fn external_agent_gate_records_skipped_telemetry_and_stops_retrying() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("external.db")).await.unwrap());
    let task_id = seed_eval_task(&store, "修复并发边界").await;
    let subject = AgentId::new();
    let tuning = RuntimeTuning::default();

    let script = crate::llm::agent_evidence::fixture::Script::new(vec![]);
    let gate = QualityGate::new(
        script,
        ModelId::new("external-qa"),
        store.clone(),
        AgentId::new(),
    );

    let mut tracker = MidrunAuditTracker::default();
    for _ in 0..3 {
        tracker.observe_event(
            &tc("run", None, Some("cargo test"), None, Some(101), Some("failed"), Some(true), None).kind,
            None,
        );
    }
    let trigger = tracker.evaluate_trigger(&tuning).unwrap();
    let (outcome, usage, latency_ms) = gate
        .audit_midrun(
            None,
            &MidrunAuditInput {
                task_id,
                subject,
                user_original_goal: "修复并发边界",
                later_user_corrections: &[],
                dod: &Verification::default(),
                trigger: &trigger,
                workspace_changes: None,
                events: &[],
                preferred_language: Some("zh-CN"),
            },
        )
        .await;
    assert!(matches!(
        outcome,
        MidrunAuditOutcome::Skipped {
            permanent: true,
            ..
        }
    ));
    assert_eq!(usage.total(), 0);
    tracker.record_audit(&trigger, &outcome, latency_ms, usage);

    // Subsequent repeated failures must not re-attempt external agent mid-run audits.
    for _ in 0..6 {
        tracker.observe_event(
            &tc("run", None, Some("cargo test"), None, Some(101), Some("failed"), Some(true), None).kind,
            None,
        );
        assert!(tracker.evaluate_trigger(&tuning).is_none());
    }

    let attr = tracker.note_final_qa_verdict(true).unwrap();
    assert_eq!(attr.attribution, "skipped_only");
    store
        .record_behavior_event(BehaviorEventInput {
            task_id,
            workspace: "/eval/workspace".into(),
            agent_id: Some(subject),
            role: AgentRole::QualityGate,
            connection_id: String::new(),
            model: "external-qa".into(),
            transport: ExecutionTransport::Agent,
            profile: polaris_core::PromptProfile::Auto,
            kind: BehaviorEventKind::MidrunAuditOutcome,
            detail: serde_json::to_string(&attr).ok(),
        })
        .await;

    let telemetry = store.midrun_audit_telemetry(Some(task_id)).await.unwrap();
    assert_eq!(telemetry.skipped, 1);
    assert_eq!(telemetry.skipped_only_outcomes, 1);
}

#[tokio::test]
async fn tuning_zero_disables_midrun_audit_for_all_cases() {
    let tuning = RuntimeTuning {
        midrun_audit_max_per_task: 0,
        ..RuntimeTuning::default()
    };
    for case in build_real_world_cases() {
        let mut tracker = MidrunAuditTracker::default();
        for step in &case.initial_steps {
            tracker.observe_event(&step.kind, step.phase);
            assert!(
                tracker.evaluate_trigger(&tuning).is_none(),
                "disabled tuning must never trigger on case {}",
                case.name
            );
        }
    }
}
