//! Deterministic objective verification evidence structs.
//!
//! Records factual write receipts and required command check outputs without
//! semantic review gates or heuristic shell allowlists.
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteReceipt {
    pub path: PathBuf,
    pub digest: [u8; 32],
    pub exact_replacement: bool,
    pub replacement_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationOutcome {
    pub passed: bool,
    pub reason: String,
    pub criteria: Vec<String>,
    pub failed_checks: Vec<FailedCheck>,
    pub check_results: Vec<CheckResult>,
}

impl VerificationOutcome {
    pub fn from_checks(checks: &[CheckResult], criteria: Vec<String>) -> Self {
        let failed_checks: Vec<FailedCheck> = checks
            .iter()
            .filter(|check| check.exit_code != 0)
            .map(|check| FailedCheck {
                command: check.command.clone(),
                exit_code: check.exit_code,
                tail: format!("{}\n{}", check.stdout, check.stderr),
            })
            .collect();
        let passed = failed_checks.is_empty();
        let reason = if checks.is_empty() {
            "无确定性命令检查".into()
        } else if passed {
            format!("{} 项确定性检查全部通过", checks.len())
        } else {
            format!("{}/{} 项确定性检查失败", failed_checks.len(), checks.len())
        };
        Self {
            passed,
            reason,
            criteria,
            failed_checks,
            check_results: checks.to_vec(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedCheck {
    pub command: String,
    pub exit_code: i32,
    pub tail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub command: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

impl CheckResult {
    pub(crate) fn from_output(command: &str, out: crate::command::ExecOutput) -> Self {
        Self {
            command: command.to_owned(),
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            truncated: out.truncated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_computes_passed_deterministically_from_checks() {
        let ok = CheckResult {
            command: "cargo test".into(),
            exit_code: 0,
            stdout: "ok".into(),
            stderr: String::new(),
            truncated: false,
        };
        let fail = CheckResult {
            command: "npm test".into(),
            exit_code: 1,
            stdout: "failed".into(),
            stderr: "assertion".into(),
            truncated: false,
        };

        let passed = VerificationOutcome::from_checks(std::slice::from_ref(&ok), vec!["c1".into()]);
        assert!(passed.passed);
        assert!(passed.failed_checks.is_empty());
        assert_eq!(passed.check_results, vec![ok.clone()]);

        let failed = VerificationOutcome::from_checks(&[ok, fail], vec![]);
        assert!(!failed.passed);
        assert_eq!(failed.failed_checks.len(), 1);
        assert_eq!(failed.failed_checks[0].command, "npm test");
        assert_eq!(failed.failed_checks[0].exit_code, 1);
        assert_eq!(failed.check_results.len(), 2);
    }

    #[test]
    fn write_receipt_roundtrips_objective_metadata() {
        let receipt = WriteReceipt {
            path: PathBuf::from("src/lib.rs"),
            digest: [7u8; 32],
            exact_replacement: true,
            replacement_bytes: 128,
        };
        let json = serde_json::to_value(&receipt).unwrap();
        let parsed: WriteReceipt = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, receipt);
    }
}
