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

pub fn classify_error_text(text: &str) -> Option<TransientFailure> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
    {
        return Some(TransientFailure::new(
            TransientKind::Http(429),
            format!("Claude Code 触发频率限制：{text}"),
        ));
    }
    if lower.contains("529")
        || lower.contains("overloaded")
        || lower.contains("503")
        || lower.contains("502")
        || lower.contains("500")
        || lower.contains("service unavailable")
    {
        return Some(TransientFailure::new(
            TransientKind::Http(529),
            format!("Claude Code 上游服务暂时不可用：{text}"),
        ));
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
    fn classifies_rate_limit_and_overload_as_transient() {
        let rl = classify_error_text("API Error: 429 rate_limit_error").unwrap();
        assert_eq!(rl.kind, TransientKind::Http(429));
        let ov = classify_error_text("529 overloaded_error").unwrap();
        assert_eq!(ov.kind, TransientKind::Http(529));
        let net = classify_error_text("fetch failed: ECONNRESET").unwrap();
        assert_eq!(net.kind, TransientKind::Connection);
        assert!(classify_error_text("invalid_api_key").is_none());
    }
}
