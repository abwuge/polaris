//! Operation-level verification policy. Delivery format and task status do not
//! grant or waive verification obligations. The policy consumes actual tool
//! receipts, not a model's classification of the conversation.
use std::{collections::{BTreeMap, BTreeSet}, path::PathBuf};

use serde::{Deserialize, Serialize};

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
                | ConversationAction::RecordTodo { .. }
                | ConversationAction::UpdateTodo { .. }
                | ConversationAction::AutonomousPublishItem { .. }
                | ConversationAction::AutonomousUpdateSettings { .. }
                | ConversationAction::AutonomousSetWorkspacePolicy { .. }
                | ConversationAction::StartTask { .. }
                | ConversationAction::StopTask { .. }, .. } => self.require("external state change"),
            _ => {}
        }
    }

    pub fn require(&mut self, reason: &str) {
        self.independent.insert(reason.to_owned());
    }

    pub fn record_write(&mut self, mut receipt: WriteReceipt, document_edit_bytes: u32) {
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
        if documentation && (document_edit_bytes == 0 || self.replacement_bytes > document_edit_bytes as usize) {
            self.require("document edit requires independent review under the cumulative byte policy");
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

/// Only the decision belongs in the review cache and executor checkpoint.
/// The check results are owned by the executor and identified by the review
/// signature. Expand them once when the caller needs a complete report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ReviewVerdict {
    pub passed: bool,
    pub independent_reviewed: bool,
    pub missing_checks: Vec<String>,
    pub reason: String,
    pub criteria: Vec<String>,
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
    /// Set only by the host for checks dispatched by the independent reviewer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_intent: Option<String>,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

impl CheckResult {
    pub(crate) fn from_output(command: &str, out: crate::command::ExecOutput) -> Self {
        Self {
            command: command.to_owned(), exit_code: out.exit_code,
            review_intent: None,
            stdout: out.stdout, stderr: out.stderr,
            truncated: out.truncated,
        }
    }
}

impl ReviewVerdict {
    /// Only bounded, verified writes without other obligations reach this path.
    pub(crate) fn verified_writes() -> Self {
        Self {
            passed: true,
            independent_reviewed: false,
            missing_checks: Vec::new(),
            reason: "已核对写入内容".into(),
            criteria: Vec::new(),
        }
    }

    pub(crate) fn has_check_gap(&self, checks: &[CheckResult]) -> bool {
        !self.missing_checks.is_empty() || checks.iter().any(|check| check.exit_code != 0)
    }

    pub(crate) fn with_checks(self, checks: &[CheckResult]) -> VerificationOutcome {
        let checks = if self.independent_reviewed { checks } else { &[] };
        VerificationOutcome {
            passed: self.passed,
            independent_reviewed: self.independent_reviewed,
            missing_checks: self.missing_checks,
            reason: self.reason,
            criteria: self.criteria,
            failed_checks: checks.iter().filter(|check| check.exit_code != 0)
                .map(|check| FailedCheck {
                    command: check.command.clone(), exit_code: check.exit_code,
                    tail: format!("{}\n{}", check.stdout, check.stderr),
                }).collect(),
            check_results: checks.to_vec(),
        }
    }
}
