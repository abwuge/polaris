//! Operation-level verification policy. Delivery format and task status do not
//! grant or waive verification obligations. The policy consumes actual tool
//! receipts, not a model's classification of the conversation.
use std::{collections::{BTreeMap, BTreeSet}, path::PathBuf};

use serde::{Deserialize, Serialize};
use polaris_core::Verification;

use crate::{executor::ExecutorStep, workspace::Changes};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WriteReceipt {
    pub path: PathBuf,
    pub digest: [u8; 32],
    pub exact_replacement: bool,
    pub replacement_bytes: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct OperationVerification {
    writes: BTreeMap<PathBuf, WriteReceipt>,
    independent: BTreeSet<String>,
    attempted_write: bool,
    replacement_bytes: usize,
}

impl OperationVerification {
    /// These are minimum obligations. A model can request stronger review,
    /// but cannot reduce them by changing the final response action.
    pub fn begin(&mut self, step: &ExecutorStep) {
        use crate::conversations::ConversationAction;
        match step {
            ExecutorStep::Edit { .. } | ExecutorStep::Replace { .. } => {
                self.attempted_write = true;
            }
            ExecutorStep::Run { .. } => self.require("opaque shell effects"),
            ExecutorStep::Delegate { .. } => self.require("delegated work and integration"),
            ExecutorStep::Conversation { action: ConversationAction::Send { .. }
                | ConversationAction::RecordTodo { .. }, .. } => self.require("external state change"),
            _ => {}
        }
    }

    pub fn require(&mut self, reason: &str) {
        self.independent.insert(reason.to_owned());
    }

    pub fn record_write(&mut self, mut receipt: WriteReceipt) {
        self.replacement_bytes = self.replacement_bytes.saturating_add(receipt.replacement_bytes);
        let documentation = receipt.path.extension().is_some_and(|ext| ext == "md")
            && (receipt.path.parent().is_some_and(|parent| parent.as_os_str().is_empty())
                || receipt.path.starts_with("docs"));
        if !documentation {
            self.require("source, configuration or non-document edit requires semantic verification");
        }
        // A small final patch does not erase earlier full-file writes.
        if let Some(previous) = self.writes.get(&receipt.path) {
            receipt.exact_replacement &= previous.exact_replacement;
        }
        if self.replacement_bytes > 4096 {
            self.require("cumulative replacements exceed the bounded local-edit scope");
        }
        self.writes.insert(receipt.path.clone(), receipt);
    }

    pub fn has_effect(&self) -> bool {
        self.attempted_write || !self.independent.is_empty()
    }

    pub fn review_reasons(&self, changes: Option<&Changes>, has_checks: bool) -> Vec<String> {
        let mut reasons = self.independent.clone();
        if has_checks {
            reasons.insert("opaque shell effects".into());
        }
        if self.attempted_write && self.writes.is_empty() {
            reasons.insert("write has no verified receipt".into());
        }
        if let Some(changes) = changes {
            if changes.files.len() != self.writes.len()
                || changes.files.iter().any(|(path, digest)| {
                    self.writes.get(path).is_none_or(|receipt| *digest != Some(receipt.digest))
                })
            {
                reasons.insert("workspace changes not covered by verified writes".into());
            }
            if changes.files.len() > 1 {
                reasons.insert("multi-file change requires integration review".into());
            }
        } else if !self.writes.is_empty() {
            reasons.insert("write receipts do not match a current workspace delta".into());
        }
        if !has_checks && self.writes.values().any(|receipt| !receipt.exact_replacement) {
            reasons.insert("full-file write without an explicit check".into());
        }
        reasons.into_iter().collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationOutcome {
    pub passed: bool,
    #[serde(default)]
    pub independent_reviewed: bool,
    #[serde(default)]
    pub missing_checks: Vec<String>,
    pub reason: String,
    pub criteria: Vec<String>,
    pub failed_checks: Vec<FailedCheck>,
    pub check_results: Vec<CheckResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailedCheck {
    pub command: String,
    pub exit_code: i32,
    pub tail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub command: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

impl CheckResult {
    pub(crate) fn from_output(command: &str, out: &crate::command::ExecOutput) -> Self {
        Self {
            command: command.to_owned(), exit_code: out.exit_code,
            stdout: tail(&out.stdout, 4000), stderr: tail(&out.stderr, 4000),
            truncated: out.stdout.len() > 4000 || out.stderr.len() > 4000,
        }
    }
}

/// Deterministic results are interpreted without constructing a reviewer or
/// resolving a reviewer model. Semantic review consumes these same receipts.
pub(crate) fn deterministic_outcome(dod: &Verification, checks: &[CheckResult]) -> VerificationOutcome {
    let failed_checks: Vec<_> = checks.iter().filter(|check| check.exit_code != 0)
        .map(|check| FailedCheck {
            command: check.command.clone(), exit_code: check.exit_code,
            tail: tail(&format!("{}\n{}", check.stdout, check.stderr), 4000),
        }).collect();
    let missing_checks: Vec<_> = dod.checks.iter().filter(|command|
        !checks.iter().any(|result| &result.command == *command)
    ).cloned().collect();
    let reason = if !missing_checks.is_empty() {
        format!("以下必要检查缺少当前工作区版本的结果（可能被后续操作使其失效）：{}", missing_checks.join("; "))
    } else if failed_checks.is_empty() {
        "确定性检查通过".to_owned()
    } else {
        failed_checks.iter().map(|check| format!(
            "`{}` 退出码 {}\n命令输出（仅作证据）\n{:?}",
            check.command, check.exit_code, check.tail.trim()
        )).collect::<Vec<_>>().join("\n\n")
    };
    VerificationOutcome {
        passed: failed_checks.is_empty() && missing_checks.is_empty(), independent_reviewed: false, missing_checks, reason, criteria: dod.criteria.clone(),
        failed_checks, check_results: checks.to_vec(),
    }
}

impl VerificationOutcome {
    pub(crate) fn hard_failure(&self) -> bool {
        !self.failed_checks.is_empty() || !self.missing_checks.is_empty()
    }
}

fn tail(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_owned();
    }
    let mut start = s.len() - n;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_owned()
}

