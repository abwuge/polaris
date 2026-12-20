//! Claude Code CLI discovery, readiness probe, model catalog, and transient error classification.
use std::{
    env,
    fmt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::Result;
use polaris_core::{ModelLimits, ModelOption};
use polaris_plugin_sdk::llm::TransientKind;
use tokio::{process::Command, time::timeout};

use crate::Config;

#[derive(Debug, Clone)]
pub struct TransientFailure {
    pub kind: TransientKind,
    pub message: String,
    pub retry_after: Option<Duration>,
}

impl TransientFailure {
    pub fn new(kind: TransientKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(TransientKind::Timeout, message)
    }

    pub fn interrupted(message: impl Into<String>) -> Self {
        Self::new(TransientKind::InterruptedStream, message)
    }
}

impl fmt::Display for TransientFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransientFailure {}

pub fn transient_failure(error: &anyhow::Error) -> Option<&TransientFailure> {
    error.chain().find_map(|cause| cause.downcast_ref::<TransientFailure>())
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn has_http_error_prefix(before: &str) -> bool {
    let trimmed = before.trim_end_matches(|c: char| {
        c.is_ascii_whitespace() || matches!(c, ':' | '=' | '(' | '[' | '"' | '\'' | '#' | '-' | ',')
    });
    if trimmed.is_empty() {
        return false;
    }
    let mut tokens = trimmed
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '.')))
        .filter(|t| !t.is_empty())
        .rev();
    let Some(last) = tokens.next() else {
        return false;
    };
    let prev = tokens.next();
    if last == "http"
        || (last.starts_with("http/")
            && last.len() > 5
            && last[5..].bytes().all(|b| b.is_ascii_digit() || b == b'.'))
    {
        return true;
    }
    if matches!(
        last,
        "status"
            | "status_code"
            | "statuscode"
            | "http_status"
            | "httpstatus"
            | "error"
            | "api_error"
    ) {
        return true;
    }
    if last == "code" && matches!(prev, Some("status" | "http")) {
        return true;
    }
    false
}

fn has_http_error_suffix(after: &str, code: u16) -> bool {
    let trimmed = after.trim_start_matches(|c: char| {
        c.is_ascii_whitespace()
            || matches!(c, ':' | '-' | '(' | ')' | '[' | ']' | ',' | '"' | '\'')
    });
    if trimmed.starts_with("{\"type\":\"error\"") || trimmed.starts_with("{\"type\": \"error\"") {
        return true;
    }
    let phrases: &[&str] = match code {
        429 => &["too many requests", "rate limit", "rate_limit", "rate-limit"],
        500 => &[
            "internal server error",
            "internal_server_error",
            "api_error",
            "server error",
        ],
        502 => &["bad gateway", "bad_gateway"],
        503 => &[
            "service unavailable",
            "service_unavailable",
            "temporarily unavailable",
        ],
        504 => &["gateway timeout", "gateway time-out", "gateway_timeout"],
        529 => &["overloaded"],
        _ => &[],
    };
    phrases.iter().any(|p| trimmed.starts_with(p))
}

fn contains_http_status_code(lower: &str, code: u16) -> bool {
    let needle = code.to_string();
    let bytes = lower.as_bytes();
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find(&needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok
            && right_ok
            && (has_http_error_prefix(&lower[..start])
                || has_http_error_suffix(&lower[end..], code))
        {
            return true;
        }
        offset = end;
    }
    false
}

fn http_transient(code: u16, text: &str) -> TransientFailure {
    let label = match code {
        429 => "Claude Code 触发频率限制",
        504 => "Claude Code 上游网关超时",
        _ => "Claude Code 上游服务暂时不可用",
    };
    TransientFailure::new(TransientKind::Http(code), format!("{label}：{text}"))
}

pub fn classify_error_text(text: &str) -> Option<TransientFailure> {
    let lower = text.to_ascii_lowercase();

    for code in [429u16, 529, 504, 503, 502, 500] {
        if contains_http_status_code(&lower, code) {
            return Some(http_transient(code, text));
        }
    }

    if lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
    {
        return Some(http_transient(429, text));
    }
    if lower.contains("overloaded") {
        return Some(http_transient(529, text));
    }
    if lower.contains("gateway timeout") || lower.contains("gateway time-out") {
        return Some(http_transient(504, text));
    }
    if lower.contains("service unavailable") {
        return Some(http_transient(503, text));
    }
    if lower.contains("bad gateway") {
        return Some(http_transient(502, text));
    }
    if lower.contains("internal server error") {
        return Some(http_transient(500, text));
    }
    if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("econnreset")
        || lower.contains("econnrefused")
        || lower.contains("enotfound")
        || lower.contains("network error")
        || lower.contains("fetch failed")
        || lower.contains("connection reset")
    {
        return Some(TransientFailure::new(
            TransientKind::Connection,
            format!("Claude Code 网络连接异常：{text}"),
        ));
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn resolve_binary(config: &Config) -> Option<PathBuf> {
    if let Some(explicit) = &config.cli_path {
        let path = PathBuf::from(explicit);
        if is_executable_file(&path) {
            return Some(path);
        }
    }
    if let Some(env_bin) = env::var_os("CLAUDE_CLI_BIN").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(env_bin);
        if is_executable_file(&path) {
            return Some(path);
        }
    }

    #[cfg(windows)]
    let names: &[&str] = &["claude.exe", "claude.cmd", "claude.bat", "claude"];
    #[cfg(not(windows))]
    let names: &[&str] = &["claude"];

    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }

    if let Some(home) = dirs::home_dir() {
        for rel in [
            ".local/bin/claude",
            ".claude/local/claude",
            ".npm-global/bin/claude",
        ] {
            let candidate = home.join(rel);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    #[cfg(unix)]
    for fallback in ["/opt/homebrew/bin/claude", "/usr/local/bin/claude"] {
        let candidate = PathBuf::from(fallback);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    None
}

/// Minimal safe environment allowlist forwarded to the external `claude` CLI.
/// Keeps `POLARIS_CREDENTIALS_DIR`, `POLARIS_PLUGIN_DATA`, `POLARIS_PLUGIN_POLICY`,
/// and ambient `ANTHROPIC_API_KEY` / `ANTHROPIC_BASE_URL` out of the child process.
const SAFE_ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LANG",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "SystemRoot",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

pub fn base_command(config: &Config) -> Result<Command> {
    let bin = resolve_binary(config).ok_or_else(|| {
        anyhow::anyhow!("未找到 claude CLI，请先安装 Claude Code 或在插件设置中指定 cli-path")
    })?;
    let mut cmd = Command::new(bin);
    cmd.env_clear();
    for key in SAFE_ENV_ALLOWLIST {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .kill_on_drop(true);
    Ok(cmd)
}

pub async fn ready(config: &Config) -> Result<bool> {
    let Ok(mut cmd) = base_command(config) else {
        return Ok(false);
    };
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    match timeout(config.open, cmd.output()).await {
        Ok(Ok(output)) => Ok(output.status.success()),
        Ok(Err(_)) | Err(_) => Ok(false),
    }
}

pub fn models() -> Vec<ModelOption> {
    let efforts = Some(vec!["low".into(), "medium".into(), "high".into()]);
    vec![
        ModelOption {
            id: "claude-sonnet-4-6".into(),
            name: "Claude Sonnet 4.6".into(),
            capabilities: Some("agent,tools,vision,reasoning".into()),
            cost_hint: Some("Balanced Claude Code default".into()),
            reasoning_efforts: efforts.clone(),
            default_reasoning_effort: Some("medium".into()),
            limits: Some(ModelLimits {
                context: Some(200_000),
                input: Some(200_000),
                output: Some(64_000),
            }),
        },
        ModelOption {
            id: "claude-opus-4-6".into(),
            name: "Claude Opus 4.6".into(),
            capabilities: Some("agent,tools,vision,reasoning".into()),
            cost_hint: Some("Highest reasoning capability".into()),
            reasoning_efforts: efforts.clone(),
            default_reasoning_effort: Some("high".into()),
            limits: Some(ModelLimits {
                context: Some(200_000),
                input: Some(200_000),
                output: Some(64_000),
            }),
        },
        ModelOption {
            id: "claude-haiku-4-5".into(),
            name: "Claude Haiku 4.5".into(),
            capabilities: Some("agent,tools,vision".into()),
            cost_hint: Some("Fast & economical".into()),
            reasoning_efforts: efforts,
            default_reasoning_effort: Some("low".into()),
            limits: Some(ModelLimits {
                context: Some(200_000),
                input: Some(200_000),
                output: Some(64_000),
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_http_status_codes_precisely_and_rejects_non_http_numbers() {
        assert_eq!(
            classify_error_text("API Error: 429 rate_limit_error")
                .unwrap()
                .kind,
            TransientKind::Http(429)
        );
        assert_eq!(
            classify_error_text("HTTP 500 Internal Server Error")
                .unwrap()
                .kind,
            TransientKind::Http(500)
        );
        assert_eq!(
            classify_error_text("API Error: 500 {\"type\":\"error\",\"error\":{\"type\":\"api_error\"}}")
                .unwrap()
                .kind,
            TransientKind::Http(500)
        );
        assert_eq!(
            classify_error_text("Request failed with status code 502")
                .unwrap()
                .kind,
            TransientKind::Http(502)
        );
        assert_eq!(
            classify_error_text("HTTP/1.1 503 Service Unavailable")
                .unwrap()
                .kind,
            TransientKind::Http(503)
        );
        assert_eq!(
            classify_error_text("HTTP/2 504 Gateway Timeout")
                .unwrap()
                .kind,
            TransientKind::Http(504)
        );
        assert_eq!(
            classify_error_text("upstream gateway timeout")
                .unwrap()
                .kind,
            TransientKind::Http(504)
        );
        assert_eq!(
            classify_error_text("529 overloaded_error").unwrap().kind,
            TransientKind::Http(529)
        );
        assert_eq!(
            classify_error_text("fetch failed: ECONNRESET")
                .unwrap()
                .kind,
            TransientKind::Connection
        );

        // Non-HTTP numbers must never be misclassified as transient HTTP errors.
        for non_transient in [
            "invalid_api_key",
            "Prompt is too long: 250000 tokens > 200000 maximum",
            "SyntaxError at line 429: unexpected token",
            "Error: SyntaxError at line 429 in main.rs",
            "Cannot bind port 5030",
            "Cannot bind port 503",
            "Process failed with exit code 500",
            "Processed 502 files in 500ms",
            "Invalid offset 529 in buffer",
            "Error: unknown field at column 504",
        ] {
            assert!(
                classify_error_text(non_transient).is_none(),
                "must not classify as transient: {non_transient}"
            );
        }
    }
}
