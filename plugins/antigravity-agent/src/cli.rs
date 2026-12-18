//! Only agy handles Google sign-in. No OAuth material crosses this boundary.
use std::{
    env, fmt, fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use polaris_plugin_sdk::llm::{models::AccountLoginMode, TransientKind};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, Command},
    sync::{oneshot, watch, Mutex},
    time::timeout,
};

use crate::Config;

const INSTALL: &str = "请在运行 Polaris 服务的电脑上安装或更新 Antigravity CLI（agy）";
const LOGIN: &str = "请在运行 Polaris 服务的电脑上通过 agy 登录 Google 账号后重新连接";

/// A retryable transport, timeout, or upstream error emitted by the plugin.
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

    pub fn connection(message: impl Into<String>) -> Self {
        Self::new(TransientKind::Connection, message)
    }

    pub fn interrupted_stream(message: impl Into<String>) -> Self {
        Self::new(TransientKind::InterruptedStream, message)
    }

    pub fn rate_limited(message: impl Into<String>) -> Self {
        Self::new(TransientKind::Http(429), message)
    }

    pub fn upstream(message: impl Into<String>) -> Self {
        Self::new(TransientKind::Upstream, message)
    }
}

impl fmt::Display for TransientFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransientFailure {}

pub fn transient_failure(error: &anyhow::Error) -> Option<&TransientFailure> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<TransientFailure>())
}

fn private_dir() -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("polaris-agy-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    Ok(builder.tempdir()?)
}

fn executable() -> Result<PathBuf> {
    let name = format!("agy{}", env::consts::EXE_SUFFIX);
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .chain(dirs::home_dir().map(|p| p.join(".local/bin")))
        .map(|p| p.join(&name))
        .find(|p| p.is_file())
        .context(INSTALL)
}

/// agy uses the OS user's normal login. Keep the inherited environment small:
/// no API keys, endpoint overrides, server credentials or project variables.
fn command() -> Result<Command> {
    let mut cli = Command::new(executable()?);
    cli.env_clear();
    for key in [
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
    ] {
        if let Some(value) = env::var_os(key) {
            cli.env(key, value);
        }
    }
    cli.env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    Ok(cli)
}

#[derive(Clone)]
enum ProbeOutcome {
    Ok(Option<String>),
    Transient(TransientFailure),
    Permanent(String),
}

impl ProbeOutcome {
    fn into_result(self) -> Result<Option<String>> {
        match self {
            Self::Ok(email) => Ok(email),
            Self::Transient(err) => Err(err.into()),
            Self::Permanent(msg) => bail!(msg),
        }
    }
}

struct InFlightProbe {
    timeout: Duration,
    rx: watch::Receiver<Option<ProbeOutcome>>,
}

static IDENTITY_PROBE: OnceLock<StdMutex<Option<Arc<InFlightProbe>>>> = OnceLock::new();

struct ProbeSlotGuard(Arc<InFlightProbe>);

impl Drop for ProbeSlotGuard {
    fn drop(&mut self) {
        let slot = IDENTITY_PROBE.get_or_init(|| StdMutex::new(None));
        if let Ok(mut guard) = slot.lock() {
            if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &self.0)) {
                *guard = None;
            }
        }
    }
}

pub fn looks_like_connection_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "timeout",
        "timed out",
        "deadline exceeded",
        "econn",
        "enotfound",
        "eai_again",
        "etimedout",
        "ehostunreach",
        "enetunreach",
        "fetch failed",
        "network",
        "socket",
        "tls",
        "dns",
        "proxy",
        "connection",
        "unreachable",
        "offline",
        "unavailable",
        "reset by peer",
        "broken pipe",
        "dial tcp",
        "dial udp",
        "no such host",
        "server misbehaving",
        "temporary failure in name resolution",
        "unexpected eof",
        ": eof",
        "stream error",
        "bad gateway",
        "gateway timeout",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn looks_like_network_error(stderr: &str) -> bool {
    if looks_like_connection_error(stderr) {
        return true;
    }
    let lower = stderr.to_ascii_lowercase();
    ["502", "503", "504", "429", "resource_exhausted"]
        .iter()
        .any(|marker| lower.contains(marker))
}

async fn run_identity_probe(status_timeout: Duration) -> ProbeOutcome {
    let cwd = match private_dir() {
        Ok(dir) => dir,
        Err(err) => return ProbeOutcome::Permanent(err.to_string()),
    };
    let mut cmd = match command() {
        Ok(cmd) => cmd,
        Err(err) => return ProbeOutcome::Permanent(err.to_string()),
    };
    let output = match timeout(
        status_timeout,
        cmd.current_dir(cwd.path())
            .args(["login", "--status"])
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => return ProbeOutcome::Permanent(INSTALL.into()),
        Err(_) => {
            return ProbeOutcome::Transient(TransientFailure::timeout(
                "检查 Antigravity 登录状态超时",
            ))
        }
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(1) && stderr.contains("not signed in") {
        return ProbeOutcome::Ok(None);
    }
    if !output.status.success() {
        if looks_like_network_error(&stderr) {
            return ProbeOutcome::Transient(TransientFailure::connection(
                "检查 Antigravity 登录状态时网络异常，请检查网络连接",
            ));
        }
        return ProbeOutcome::Permanent(
            "无法检查 Google 登录状态，请在服务端运行 agy login --status".into(),
        );
    }
    match google_email(&String::from_utf8_lossy(&output.stdout)) {
        Ok(email) => ProbeOutcome::Ok(Some(email)),
        Err(err) => ProbeOutcome::Permanent(err.to_string()),
    }
}

async fn identity(config: &Config) -> Result<Option<String>> {
    let slot = IDENTITY_PROBE.get_or_init(|| StdMutex::new(None));
    let (mut rx, owner) = {
        let mut guard = slot.lock().unwrap();
        if let Some(existing) = guard.as_ref().filter(|probe| probe.timeout == config.status) {
            (existing.rx.clone(), None)
        } else {
            let (tx, rx) = watch::channel(None);
            let probe = Arc::new(InFlightProbe {
                timeout: config.status,
                rx: rx.clone(),
            });
            *guard = Some(probe.clone());
            (rx, Some((probe, tx)))
        }
    };
    if let Some((probe, tx)) = owner {
        let status_timeout = config.status;
        // Run in a detached task so cancelling one caller never breaks peers
        // sharing the same in-flight probe. Clear the slot before waking
        // waiters so any subsequent sequential check observes fresh state.
        tokio::spawn(async move {
            let guard = ProbeSlotGuard(probe);
            let outcome = run_identity_probe(status_timeout).await;
            drop(guard);
            let _ = tx.send(Some(outcome));
        });
    }
    let _ = rx.wait_for(|v| v.is_some()).await;
    let outcome = rx.borrow().clone().unwrap_or_else(|| {
        ProbeOutcome::Transient(TransientFailure::timeout("检查 Antigravity 登录状态超时"))
    });
    outcome.into_result()
}

fn google_email(status: &str) -> Result<String> {
    let email = status
        .trim()
        .strip_prefix("Signed in as ")
        .and_then(|s| s.strip_suffix(" (Google OAuth)."))
        .filter(|s| s.contains('@') && !s.chars().any(|c| c.is_control() || c.is_whitespace()))
        .context(LOGIN)?;
    Ok(email.to_owned())
}

pub enum LoginStart {
    Reused(String),
    Completed,
    Pending(PendingCliLogin),
}

pub struct PendingCliLogin {
    url: String,
    needs_code: bool,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    cancel_tx: StdMutex<Option<oneshot::Sender<()>>>,
    done_rx: Mutex<Option<oneshot::Receiver<Result<()>>>>,
    exited: watch::Receiver<bool>,
}

impl Drop for PendingCliLogin {
    fn drop(&mut self) {
        if let Ok(mut tx) = self.cancel_tx.lock() {
            if let Some(tx) = tx.take() {
                let _ = tx.send(());
            }
        }
    }
}

impl PendingCliLogin {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn needs_code(&self) -> bool {
        self.needs_code
    }

    pub async fn submit_code(&self, code: &str) -> Result<()> {
        let code = validate_login_code(code)?;
        let mut stdin = {
            let mut guard = self.stdin.lock().await;
            guard.take().context("当前登录会话已提交授权码或已结束")?
        };
        timeout(Duration::from_secs(5), async {
            stdin.write_all(format!("{code}\n").as_bytes()).await?;
            stdin.flush().await
        })
        .await
        .context("提交授权码超时")?
        .context("向登录进程写入授权码失败，登录可能已结束")?;
        drop(stdin);
        Ok(())
    }

    pub async fn cancel(&self) {
        if let Ok(mut tx) = self.cancel_tx.lock() {
            if let Some(tx) = tx.take() {
                let _ = tx.send(());
            }
        }
        let _ = self.stdin.lock().await.take();
        let mut exited = self.exited.clone();
        let _ = timeout(Duration::from_secs(3), exited.wait_for(|done| *done)).await;
    }

    pub async fn wait(&self, config: &Config) -> Result<String> {
        let done_rx = {
            let mut guard = self.done_rx.lock().await;
            guard.take().context("此登录请求已在等待中或已结束")?
        };
        match timeout(config.login, done_rx).await {
            Ok(Ok(Ok(()))) => signed_in_email(config).await,
            Ok(Ok(Err(err))) => Err(err),
            Ok(Err(_)) => bail!("Google 登录进程意外终止，请重试"),
            Err(_) => {
                self.cancel().await;
                bail!("Google 登录超时，请重新连接")
            }
        }
    }
}

fn validate_login_code(raw: &str) -> Result<&str> {
    let code = raw.trim();
    ensure!(!code.is_empty(), "授权码不能为空");
    ensure!(!code.chars().any(char::is_control), "授权码不能包含换行或控制字符");
    Ok(code)
}

fn extract_https_url(text: &str, allow_unterminated: bool) -> Option<String> {
    let start = text.find("https://")?;
    let rest = &text[start..];
    let end = rest.find(|c: char| c.is_whitespace() || c.is_control());
    let raw = match end {
        Some(idx) => &rest[..idx],
        None if allow_unterminated => rest,
        None => return None,
    };
    let trimmed = raw.trim_end_matches(|c: char| matches!(c, ')' | ']' | '>' | '"' | '\'' | '.' | ','));
    (trimmed.len() > "https://".len()).then(|| trimmed.to_owned())
}

pub async fn signed_in_email(config: &Config) -> Result<String> {
    identity(config).await?.context(LOGIN)
}

pub async fn start_login(config: &Config, mode: Option<AccountLoginMode>) -> Result<LoginStart> {
    if mode.is_none() {
        if let Some(email) = identity(config).await? {
            return Ok(LoginStart::Reused(email));
        }
    }
    let cwd = private_dir()?;
    let mut cmd = command()?;
    cmd.current_dir(cwd.path()).arg("login");
    if mode == Some(AccountLoginMode::Code) {
        cmd.arg("--no-browser");
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context(INSTALL)?;
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take().context("无法读取 agy login 输出")?;
    let stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        if let Some(mut stderr) = stderr {
            let mut sink = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut sink).await {
                if n == 0 {
                    break;
                }
            }
        }
    });

    let probe_window = config.status.max(Duration::from_secs(6));
    let deadline = tokio::time::Instant::now() + probe_window;
    let mut captured = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut eof = false;
    loop {
        let text = String::from_utf8_lossy(&captured);
        let url = extract_https_url(&text, eof);
        let saw_code_prompt = text.contains("Paste the authorization code");
        let saw_waiting = text.contains("Waiting for sign-in");
        if url.is_some() && (saw_code_prompt || saw_waiting) {
            break;
        }
        if eof || captured.len() >= 64 * 1024 {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match timeout(remaining, stdout.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) => eof = true,
            Ok(Ok(n)) => captured.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }

    let text = String::from_utf8_lossy(&captured);
    let url = extract_https_url(&text, true);
    let needs_code =
        mode == Some(AccountLoginMode::Code) || text.contains("Paste the authorization code");

    let exited_status = if eof && url.is_none() {
        match timeout(Duration::from_secs(2), child.wait()).await {
            Ok(res) => Some(res.context(INSTALL)?),
            Err(_) => None,
        }
    } else {
        child.try_wait().context(INSTALL)?
    };

    if let Some(status) = exited_status {
        stderr_task.abort();
        if status.success() {
            return Ok(LoginStart::Completed);
        }
        bail!(
            "Google 登录进程启动失败（退出码 {:?}），请检查本机 agy login",
            status.code()
        );
    }

    let stdout_task = tokio::spawn(async move {
        let mut sink = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut sink).await {
            if n == 0 {
                break;
            }
        }
    });

    let (cancel_tx, cancel_rx) = oneshot::channel();
    let (done_tx, done_rx) = oneshot::channel();
    let (exited_tx, exited_rx) = watch::channel(false);
    tokio::spawn(async move {
        let _cwd = cwd;
        let outcome = tokio::select! {
            biased;
            _ = cancel_rx => {
                let _ = child.start_kill();
                let _ = timeout(Duration::from_secs(2), child.wait()).await;
                Err(anyhow::anyhow!("登录已取消"))
            }
            res = child.wait() => {
                match res {
                    Ok(status) if status.success() => Ok(()),
                    Ok(status) => Err(anyhow::anyhow!(
                        "Google 登录失败（agy login 退出码 {:?}），请检查授权码或重试",
                        status.code()
                    )),
                    Err(err) => Err(err).context(INSTALL),
                }
            }
        };
        stdout_task.abort();
        stderr_task.abort();
        let _ = exited_tx.send(true);
        let _ = done_tx.send(outcome);
    });

    Ok(LoginStart::Pending(PendingCliLogin {
        url: url.unwrap_or_default(),
        needs_code,
        stdin: Arc::new(Mutex::new(stdin)),
        cancel_tx: StdMutex::new(Some(cancel_tx)),
        done_rx: Mutex::new(Some(done_rx)),
        exited: exited_rx,
    }))
}

pub async fn verify(expected: &str, config: &Config) -> Result<()> {
    let email = identity(config).await?.context(LOGIN)?;
    ensure!(
        email == expected,
        "本机 agy 已切换 Google 账号，请切回原账号或删除旧连接后再连接"
    );
    Ok(())
}

pub async fn usage(config: &Config) -> Result<Value> {
    let cwd = private_dir()?;
    let output = match timeout(
        config.usage,
        command()?
            .current_dir(cwd.path())
            .args(["usage", "--json"])
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => bail!(INSTALL),
        Err(_) => return Err(TransientFailure::timeout("读取 Antigravity 用量超时").into()),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if looks_like_network_error(&stderr) {
            return Err(TransientFailure::connection(
                "查询 Antigravity 额度时网络异常，请检查网络连接",
            )
            .into());
        }
        bail!("无法查询额度，请在服务端检查 agy usage --json");
    }
    quota(&serde_json::from_slice(&output.stdout)?)
}

fn group_models(group: &Value) -> Vec<String> {
    if let Some(items) = group.get("models").and_then(Value::as_array) {
        let parsed: Vec<String> = items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    let Some(description) = group.get("description").and_then(Value::as_str) else {
        return Vec::new();
    };
    let Some(list) = description.trim().strip_prefix("Models within this group:") else {
        return Vec::new();
    };
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn quota(reply: &Value) -> Result<Value> {
    let groups = reply
        .pointer("/command/data/groups")
        .and_then(Value::as_array)
        .context("Antigravity 未返回订阅额度")?;
    let mut result = Vec::new();
    for group in groups {
        let Some(buckets) = group["buckets"].as_array() else {
            continue;
        };
        let name = match group["name"].as_str() {
            Some("Gemini Models") => "Gemini",
            Some("Claude and GPT models") => "Claude 和 GPT",
            Some(other) => other,
            None => continue,
        };
        let mut keyed_entries: Vec<(u8, Value)> = buckets
            .iter()
            .filter_map(|bucket| {
                let (priority, title) = match bucket["window"].as_str() {
                    Some("5h") => (0, "5 小时"),
                    Some("weekly") => (1, "每周"),
                    _ => (2, bucket["name"].as_str()?),
                };
                let fraction = bucket["remaining_fraction"]
                    .as_f64()
                    .filter(|v| (0.0..=1.0).contains(v));
                Some((
                    priority,
                    json!({
                        "name": title,
                        "remaining_fraction": fraction,
                        "reset_time": bucket["reset_time"].as_str(),
                    }),
                ))
            })
            .collect();
        keyed_entries.sort_by_key(|(priority, _)| *priority);
        let entries: Vec<Value> = keyed_entries.into_iter().map(|(_, entry)| entry).collect();
        if !entries.is_empty() {
            let models = group_models(group);
            let mut item = json!({"name": name, "buckets": entries});
            if !models.is_empty() {
                item["models"] = json!(models);
            }
            result.push(item);
        }
    }
    ensure!(!result.is_empty(), "Antigravity 暂无可用的额度信息");
    Ok(Value::Array(result))
}

const ROLE: &str = r#"---
name: polaris-agent
description: Follow the assigned Polaris role and output format
tools:
  - manage_task
mainAgent: true
subagent: false
model: inherit
commandExecutionPolicy: off
---
Polaris owns permissions and the workspace. The agy directory is private.

"#;

/// A separate CLI process and empty workspace per role. When `profile_dir` is
/// supplied, agy stores and resumes its own native state directly in that
/// plugin-managed directory; otherwise a disposable temporary profile is used.
pub fn acp(instructions: &str, profile_dir: Option<&Path>) -> Result<(Command, TempDir)> {
    let dir = private_dir()?;
    let root = dir.path().canonicalize()?;
    let work = root.join("work");
    let agents = work.join(".agents/agents");
    fs::create_dir_all(&agents)?;
    fs::write(
        agents.join("polaris-agent.md"),
        format!("{ROLE}{instructions}\n"),
    )?;
    let profile = match profile_dir {
        Some(existing) => {
            crate::store::write_strict_settings(existing)?;
            existing.canonicalize()?
        }
        None => {
            let temp_profile = root.join("profile");
            crate::store::write_strict_settings(&temp_profile)?;
            temp_profile
        }
    };
    let mut cmd = command()?;
    cmd.current_dir(work)
        .args([
            "acp",
            "--agent",
            "polaris-agent",
            "--sandbox",
            "--disable-telemetry",
            "--include-default-customizations=false",
            "--gemini-dir",
        ])
        .arg(profile)
        .stdin(Stdio::piped());
    Ok((cmd, dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_a_google_subscription_login() {
        assert_eq!(
            google_email("Signed in as user@example.com (Google OAuth).\n").unwrap(),
            "user@example.com"
        );
        assert!(google_email("Signed in as user@example.com (API Key).").is_err());
        assert!(google_email("Signed in as hidden\n@example.com (Google OAuth).").is_err());
    }

    #[test]
    fn returns_only_the_public_quota_fields() {
        let value = quota(&json!({"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[
            {"id":"hidden","window":"5h","remaining_fraction":0.41,"reset_time":"2026-12-16T02:11:53Z"},
            {"name":"Periodic","remaining_fraction":1.2}
        ]}]}}})).unwrap();
        assert_eq!(
            value,
            json!([{"name":"Gemini","buckets":[
                {"name":"5 小时","remaining_fraction":0.41,"reset_time":"2026-12-16T02:11:53Z"},
                {"name":"Periodic","remaining_fraction":null,"reset_time":null}
            ]}])
        );
        assert!(quota(&json!({})).is_err());
    }

    #[test]
    fn parses_models_from_description_and_orders_5h_before_weekly() {
        let value = quota(&json!({
            "command": {
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "description": "Models within this group: Gemini 3 Pro, Gemini 3 Flash",
                            "buckets": [
                                {"name": "Burst", "remaining_fraction": 0.8},
                                {"window": "weekly", "remaining_fraction": 0.9, "reset_time": "2026-12-23T00:00:00Z"},
                                {"name": "Monthly", "remaining_fraction": 0.6},
                                {"window": "5h", "remaining_fraction": 0.5, "reset_time": "2026-12-16T07:00:00Z"}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "models": ["Claude Sonnet 4", "GPT-5"],
                            "buckets": [
                                {"window": "weekly", "remaining_fraction": 0.75},
                                {"window": "5h", "remaining_fraction": 0.25}
                            ]
                        }
                    ]
                }
            }
        }))
        .unwrap();
        assert_eq!(
            value,
            json!([
                {
                    "name": "Gemini",
                    "models": ["Gemini 3 Pro", "Gemini 3 Flash"],
                    "buckets": [
                        {"name": "5 小时", "remaining_fraction": 0.5, "reset_time": "2026-12-16T07:00:00Z"},
                        {"name": "每周", "remaining_fraction": 0.9, "reset_time": "2026-12-23T00:00:00Z"},
                        {"name": "Burst", "remaining_fraction": 0.8, "reset_time": null},
                        {"name": "Monthly", "remaining_fraction": 0.6, "reset_time": null}
                    ]
                },
                {
                    "name": "Claude 和 GPT",
                    "models": ["Claude Sonnet 4", "GPT-5"],
                    "buckets": [
                        {"name": "5 小时", "remaining_fraction": 0.25, "reset_time": null},
                        {"name": "每周", "remaining_fraction": 0.75, "reset_time": null}
                    ]
                }
            ])
        );
    }

    #[test]
    fn extracts_oauth_url_and_validates_authorization_code() {
        let output = "Open this URL:\nhttps://accounts.google.com/o/oauth2/auth?client_id=abc&state=123\nPaste the authorization code (or full callback URL) and press Enter: ";
        assert_eq!(
            extract_https_url(output, false).as_deref(),
            Some("https://accounts.google.com/o/oauth2/auth?client_id=abc&state=123")
        );
        assert_eq!(
            extract_https_url("https://accounts.google.com/o/oauth2/auth?a=1", false),
            None
        );
        assert_eq!(
            extract_https_url("https://accounts.google.com/o/oauth2/auth?a=1", true).as_deref(),
            Some("https://accounts.google.com/o/oauth2/auth?a=1")
        );
        assert_eq!(validate_login_code("  valid-code  ").unwrap(), "valid-code");
        assert!(validate_login_code("   \t  ").is_err());
        assert!(validate_login_code("line1\nline2").is_err());
        assert!(validate_login_code("line1\rline2").is_err());
    }
}
