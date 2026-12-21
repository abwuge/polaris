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
            ExecutorStep::Run { command, required, .. } => {
                if *required || !is_read_only_shell_command(command) {
                    self.require("opaque shell effects");
                }
            }
            ExecutorStep::Delegate { .. } => self.require("delegated work and integration"),
            ExecutorStep::PluginTool { .. } => self.require("plugin tool side effects"),
            ExecutorStep::GenerateImage { .. } => self.require("generated image artifact"),
            ExecutorStep::Conversation { action: ConversationAction::Send { .. }
                | ConversationAction::RecordTodo { .. }
                | ConversationAction::UpdateTodo { .. }
                | ConversationAction::AutonomousPublishItem { .. }
                | ConversationAction::AutonomousUpdateSettings { .. }
                | ConversationAction::AutonomousSetWorkspacePolicy { .. }
                | ConversationAction::AutonomousSetLongTermTask { .. }
                | ConversationAction::AutonomousResolveItem { .. }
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

/// Strictly conservative allowlist for read-only shell inspection commands.
/// Any unknown command, shell redirection, subshell, command substitution,
/// background operator, or potentially mutating flag returns `false` so the
/// caller falls back to full independent verification.
pub(crate) fn is_read_only_shell_command(command: &str) -> bool {
    let Some(segments) = split_safe_shell_segments(command) else {
        return false;
    };
    !segments.is_empty() && segments.iter().all(|tokens| is_read_only_segment(tokens))
}

fn split_safe_shell_segments(command: &str) -> Option<Vec<Vec<String>>> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut current_tokens: Vec<String> = Vec::new();
    let mut current_word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = trimmed.chars().peekable();

    let flush_word = |tokens: &mut Vec<String>, word: &mut String, active: &mut bool| {
        if *active {
            tokens.push(std::mem::take(word));
            *active = false;
        }
    };

    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else if ch == '\n' || ch == '\r' {
                    return None;
                } else {
                    current_word.push(ch);
                }
            }
            Some('"') => match ch {
                '"' => quote = None,
                '\\' => {
                    let next = chars.next()?;
                    if next == '\n' || next == '\r' {
                        return None;
                    }
                    current_word.push(next);
                }
                '`' | '\n' | '\r' | '$' => return None,
                _ => current_word.push(ch),
            },
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    in_word = true;
                }
                '\\' => {
                    let next = chars.next()?;
                    if next == '\n' || next == '\r' {
                        return None;
                    }
                    current_word.push(next);
                    in_word = true;
                }
                c if c.is_ascii_whitespace() => {
                    if c == '\n' || c == '\r' {
                        return None;
                    }
                    flush_word(&mut current_tokens, &mut current_word, &mut in_word);
                }
                ';' | '>' | '<' | '`' | '(' | ')' | '$' => return None,
                '&' => {
                    if chars.next() != Some('&') {
                        return None;
                    }
                    flush_word(&mut current_tokens, &mut current_word, &mut in_word);
                    if current_tokens.is_empty() {
                        return None;
                    }
                    segments.push(std::mem::take(&mut current_tokens));
                }
                '|' => {
                    if matches!(chars.peek(), Some('&')) {
                        return None;
                    }
                    if matches!(chars.peek(), Some('|')) {
                        chars.next();
                    }
                    flush_word(&mut current_tokens, &mut current_word, &mut in_word);
                    if current_tokens.is_empty() {
                        return None;
                    }
                    segments.push(std::mem::take(&mut current_tokens));
                }
                _ => {
                    current_word.push(ch);
                    in_word = true;
                }
            },
            Some(_) => unreachable!(),
        }
    }

    if quote.is_some() {
        return None;
    }
    flush_word(&mut current_tokens, &mut current_word, &mut in_word);
    if current_tokens.is_empty() {
        return None;
    }
    segments.push(current_tokens);
    Some(segments)
}

fn is_read_only_segment(tokens: &[String]) -> bool {
    let Some((program, args)) = tokens.split_first() else {
        return false;
    };
    if program.is_empty()
        || program.contains('=')
        || program.contains('/')
        || program.contains('\\')
    {
        return false;
    }
    let bin = program.as_str();

    match bin {
        "ls" | "pwd" | "cat" | "head" | "tail" | "wc" | "grep" | "egrep" | "fgrep"
        | "stat" | "file" | "which" | "whereis" | "type" | "uname" | "whoami"
        | "id" | "hostname" | "du" | "df" | "realpath" | "readlink" | "dirname" | "basename"
        | "diff" | "cmp" | "comm" | "cut" | "tr" | "nl" | "echo" | "printf" | "true"
        | "false" | "test" | "[" | "md5" | "md5sum" | "shasum" | "sha256sum" | "cksum" | "ps"
        | "uptime" | "printenv" | "jq" => true,
        "rg" => !has_option_before_terminator(args, |arg| {
            arg == "--pre" || arg.starts_with("--pre=")
        }),
        "fd" => !has_option_before_terminator(args, |arg| {
            arg == "--exec"
                || arg.starts_with("--exec=")
                || arg == "--exec-batch"
                || arg.starts_with("--exec-batch=")
                || short_flag_contains(arg, 'x')
                || short_flag_contains(arg, 'X')
        }),
        "tree" => !has_option_before_terminator(args, |arg| {
            short_flag_contains(arg, 'o')
        }),
        "uniq" => is_read_only_uniq(args),
        "env" => args.is_empty(),
        "date" => !has_option_before_terminator(args, |arg| {
            arg == "-s" || arg == "--set" || arg.starts_with("--set=")
        }),
        "sort" => !has_option_before_terminator(args, |arg| {
            short_flag_contains(arg, 'o')
                || arg == "--output"
                || arg.starts_with("--output=")
                || arg == "--compress-program"
                || arg.starts_with("--compress-program=")
        }),
        "find" => !args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-delete"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
                    | "-fls"
            )
        }),
        "git" => is_read_only_git(args),
        "rustc" | "node" | "npm" | "pnpm" | "python" | "python3" => {
            matches!(args, [flag] if matches!(flag.as_str(), "--version" | "-V" | "-v"))
        }
        "go" => matches!(args, [sub] if sub == "version"),
        "cargo" => match args.first().map(String::as_str) {
            Some("--version" | "-V") => args.len() == 1,
            Some("metadata" | "tree" | "pkgid") => {
                let rest = &args[1..];
                let has_offline = has_option_before_terminator(rest, |arg| arg == "--offline");
                let has_locked_or_frozen = has_option_before_terminator(rest, |arg| {
                    arg == "--locked" || arg == "--frozen"
                });
                let has_config = has_option_before_terminator(rest, |arg| {
                    arg == "--config" || arg.starts_with("--config=")
                });
                has_offline && has_locked_or_frozen && !has_config
            }
            _ => false,
        },
        _ => false,
    }
}

fn has_option_before_terminator(args: &[String], predicate: impl Fn(&str) -> bool) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if predicate(arg) {
            return true;
        }
    }
    false
}

fn short_flag_contains(arg: &str, needle: char) -> bool {
    arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 1 && arg[1..].contains(needle)
}

/// `uniq [OPTION]... [INPUT [OUTPUT]]`: writing to a second positional OUTPUT
/// file (potentially outside the workspace) must never be treated as read-only.
fn is_read_only_uniq(args: &[String]) -> bool {
    let mut positional = 0usize;
    let mut i = 0;
    let mut after_terminator = false;
    while i < args.len() {
        let arg = args[i].as_str();
        if after_terminator {
            positional += 1;
            i += 1;
            continue;
        }
        if arg == "--" {
            after_terminator = true;
            i += 1;
            continue;
        }
        if matches!(
            arg,
            "-f" | "-s" | "-w" | "--skip-fields" | "--skip-chars" | "--check-chars"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') && arg != "-" {
            i += 1;
            continue;
        }
        positional += 1;
        i += 1;
    }
    positional <= 1
}

fn is_read_only_git(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-C" | "--git-dir" | "--work-tree" => {
                i += 2;
            }
            "--no-pager" | "-P" | "--paginate" | "-p" | "--no-optional-locks"
            | "--literal-pathspecs" => {
                i += 1;
            }
            _ if arg.starts_with("--git-dir=") || arg.starts_with("--work-tree=") => {
                i += 1;
            }
            _ if arg.starts_with('-') => return false,
            _ => break,
        }
    }
    let Some((sub, rest)) = args.get(i..).and_then(|slice| slice.split_first()) else {
        return false;
    };
    let has_output_flag = rest
        .iter()
        .any(|arg| arg == "--output" || arg.starts_with("--output="));
    if has_output_flag {
        return false;
    }
    match sub.as_str() {
        "status" | "log" | "diff" | "show" | "rev-parse" | "rev-list" | "ls-files" | "ls-tree"
        | "cat-file" | "describe" | "shortlog" | "blame" | "merge-base" | "name-rev"
        | "show-ref" | "for-each-ref" => true,
        "grep" => !has_option_before_terminator(rest, |arg| {
            short_flag_contains(arg, 'O')
                || arg == "--open-files-in-pager"
                || arg.starts_with("--open-files-in-pager=")
        }),
        "worktree" => matches!(rest.first().map(String::as_str), Some("list")),
        "stash" => matches!(rest.first().map(String::as_str), Some("list" | "show")),
        "remote" => {
            rest.is_empty()
                || matches!(
                    rest.first().map(String::as_str),
                    Some("-v" | "--verbose" | "get-url")
                )
                || (matches!(rest.first().map(String::as_str), Some("show"))
                    && has_option_before_terminator(&rest[1..], |arg| {
                        arg == "-n" || short_flag_contains(arg, 'n')
                    }))
        }
        "branch" => rest.iter().all(|arg| {
            matches!(
                arg.as_str(),
                "-a" | "--all"
                    | "-r"
                    | "--remotes"
                    | "-v"
                    | "-vv"
                    | "--verbose"
                    | "-l"
                    | "--list"
                    | "--show-current"
                    | "--merged"
                    | "--no-merged"
                    | "--color"
                    | "--no-color"
                    | "--abbrev"
                    | "--no-abbrev"
            ) || arg.starts_with("--sort=")
                || arg.starts_with("--format=")
                || arg.starts_with("--contains=")
                || arg.starts_with("--no-contains=")
                || arg.starts_with("--points-at=")
        }),
        "tag" => {
            rest.is_empty()
                || (rest.iter().any(|arg| arg == "-l" || arg == "--list")
                    && !rest.iter().any(|arg| {
                        matches!(arg.as_str(), "-d" | "--delete" | "-a" | "-s" | "-f" | "-m")
                    }))
        }
        "config" => {
            let query = rest.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "--get" | "--get-all" | "--get-regexp" | "--list" | "-l"
                )
            });
            let mutating = rest.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "--unset"
                        | "--unset-all"
                        | "--add"
                        | "--replace-all"
                        | "--remove-section"
                        | "--rename-section"
                        | "-e"
                        | "--edit"
                )
            });
            query && !mutating
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_step(command: &str, required: bool) -> ExecutorStep {
        ExecutorStep::Run {
            command: command.to_owned(),
            intent: "inspect".into(),
            required,
        }
    }

    #[test]
    fn read_only_shell_allowlist_accepts_safe_inspection_pipelines() {
        for cmd in [
            "git status -sb",
            "git status -sb && git log -n 5 --oneline",
            "git -C /tmp/repo diff --stat",
            "git worktree list && git stash list",
            "git branch --show-current",
            "git remote -v",
            "git config --get user.name",
            "ls -la | wc -l",
            "rg \"publish_review\" crates/ | head -n 20",
            "fd -e rs crates/",
            "tree -L 2 crates/",
            "uniq -c Cargo.toml",
            "uniq -f 1 Cargo.toml",
            "find crates -name '*.rs' | sort | uniq",
            "cargo metadata --no-deps --offline --locked",
            "cargo tree --offline --frozen",
            "cargo pkgid --offline --locked",
            "git remote show -n origin",
            "git grep pattern crates/",
            "rg '$literal' crates/",
            "rustc --version && node --version",
        ] {
            assert!(is_read_only_shell_command(cmd), "expected read-only: {cmd}");
        }
    }

    #[test]
    fn read_only_shell_allowlist_rejects_mutations_and_shell_escapes() {
        for cmd in [
            "",
            "   ",
            "git commit -m 'msg'",
            "git push origin main",
            "git checkout main",
            "git branch new-branch",
            "git branch -D old",
            "git -c core.fsmonitor=evil status",
            "git diff --output=patch.diff",
            "git config user.name foo",
            "echo hi > out.txt",
            "cat foo >> bar",
            "ls $(rm -rf /tmp/x)",
            "ls `whoami`",
            "ls; rm -f a",
            "ls &",
            "find . -delete",
            "find . -exec rm {} +",
            "fd -x rm {}",
            "fd -X rm",
            "fd -Hx sh -c 'touch /tmp/x'",
            "fd --exec rm {}",
            "fd --exec=rm",
            "fd --exec-batch rm",
            "fd --exec-batch=rm",
            "rg --pre sh pattern crates/",
            "rg --pre=/bin/sh pattern crates/",
            "tree -o /tmp/tree.txt",
            "tree -ao /tmp/tree.txt",
            "uniq in.txt /tmp/out.txt",
            "uniq -c in.txt /tmp/out.txt",
            "uniq -- in.txt /tmp/out.txt",
            "sort -o file.txt file.txt",
            "sort -uo /tmp/out.txt file.txt",
            "env rm -f a",
            "date -s '2026-01-01'",
            "cargo test",
            "cargo build",
            "rm -rf target",
            "python3 -c 'open(\"x\",\"w\")'",
            "FOO=bar ls",
            "ls 'unterminated",
            "/tmp/evil/ls",
            "./git status",
            "bin\\ls",
            "sort --compress-program=sh file.txt",
            "sort --compress-program sh file.txt",
            "git grep -O sh pattern",
            "git grep -iO sh pattern",
            "git grep --open-files-in-pager=sh pattern",
            "git grep --open-files-in-pager sh pattern",
            "git remote show origin",
            "cargo metadata --no-deps",
            "cargo metadata --offline",
            "cargo metadata --locked",
            "cargo metadata --offline --locked --config net.offline=false",
            "cargo tree --offline --frozen --config=build.rustc=sh",
            "echo $SECRET",
            "echo \"$SECRET\"",
            "rg $PATTERN crates/",
        ] {
            assert!(!is_read_only_shell_command(cmd), "expected non-read-only: {cmd}");
        }
    }

    #[test]
    fn plugin_tool_and_generate_image_require_independent_verification() {
        let mut plugin_ops = OperationVerification::default();
        plugin_ops.begin(&ExecutorStep::PluginTool {
            plugin: "computer-use".into(),
            tool: "click".into(),
            exposed_name: "computer_use_click".into(),
            arguments: serde_json::json!({}),
            intent: "click button".into(),
        });
        assert!(plugin_ops.has_effect());
        assert!(plugin_ops
            .review_reasons(None, false)
            .iter()
            .any(|r| r == "plugin tool side effects"));

        let mut img_ops = OperationVerification::default();
        img_ops.begin(&ExecutorStep::GenerateImage {
            prompt: "diagram".into(),
            filename: "diagram.png".into(),
            size: "1024x1024".into(),
            intent: "generate diagram".into(),
        });
        assert!(img_ops.has_effect());
        assert!(img_ops
            .review_reasons(None, false)
            .iter()
            .any(|r| r == "generated image artifact"));
    }

    #[test]
    fn read_only_shell_without_changes_exempts_independent_review_but_required_or_changes_keep_it() {
        let mut ops = OperationVerification::default();
        ops.begin(&run_step("git status -sb && git log -n 5 --oneline", false));
        assert!(!ops.has_effect());
        assert!(ops.review_reasons(None, false).is_empty());

        // Unexpected workspace mutation still triggers independent review (defense in depth).
        let changed = Changes {
            files: [(PathBuf::from("a.txt"), Some([1u8; 32]))].into_iter().collect(),
            paths: "modified: a.txt".into(),
            fingerprint: [2u8; 32],
        };
        let reasons = ops.review_reasons(Some(&changed), false);
        assert!(reasons
            .iter()
            .any(|r| r == "workspace changes not covered by verified writes"));

        // Explicit required acceptance check still requires independent review.
        let mut required_ops = OperationVerification::default();
        required_ops.begin(&run_step("git status -sb", true));
        assert!(required_ops.has_effect());
        assert!(required_ops
            .review_reasons(None, true)
            .iter()
            .any(|r| r == "opaque shell effects"));

        // Mutating shell command always requires independent review.
        let mut mutating_ops = OperationVerification::default();
        mutating_ops.begin(&run_step("cargo test", false));
        assert!(mutating_ops.has_effect());
        assert!(mutating_ops
            .review_reasons(None, false)
            .iter()
            .any(|r| r == "opaque shell effects"));
    }
}
