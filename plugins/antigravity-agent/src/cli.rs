//! Only agy handles Google sign-in. No OAuth material crosses this boundary.
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{process::Command, time::timeout};

const INSTALL: &str = "请在运行 Polaris 服务的电脑上安装或更新 Antigravity CLI（agy）";
const LOGIN: &str = "请在运行 Polaris 服务的电脑上通过 agy 登录 Google 账号后重新连接";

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

pub async fn identity() -> Result<Option<String>> {
    let cwd = private_dir()?;
    let output = timeout(
        Duration::from_secs(4),
        command()?
            .current_dir(cwd.path())
            .args(["login", "--status"])
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .context("检查 Antigravity 登录状态超时")?
    .context(INSTALL)?;
    if output.status.code() == Some(1)
        && String::from_utf8_lossy(&output.stderr).contains("not signed in")
    {
        return Ok(None);
    }
    ensure!(
        output.status.success(),
        "无法检查 Google 登录状态，请在服务端运行 agy login --status"
    );
    google_email(&String::from_utf8_lossy(&output.stdout)).map(Some)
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

pub async fn login() -> Result<String> {
    if let Some(email) = identity().await? {
        return Ok(email);
    }
    let cwd = private_dir()?;
    let status = timeout(
        Duration::from_secs(270),
        command()?
            .current_dir(cwd.path())
            .arg("login")
            .stdout(Stdio::null())
            .status(),
    )
    .await
    .context("Google 登录超时，请重新连接")?
    .context(INSTALL)?;
    ensure!(status.success(), LOGIN);
    identity().await?.context(LOGIN)
}

pub async fn verify(expected: &str) -> Result<()> {
    let email = identity().await?.context(LOGIN)?;
    ensure!(
        email == expected,
        "本机 agy 已切换 Google 账号，请切回原账号或删除旧连接后再连接"
    );
    Ok(())
}

pub async fn usage() -> Result<Value> {
    let cwd = private_dir()?;
    let output = timeout(
        Duration::from_secs(20),
        command()?
            .current_dir(cwd.path())
            .args(["usage", "--json"])
            .output(),
    )
    .await
    .context("读取 Antigravity 用量超时")?
    .context(INSTALL)?;
    ensure!(
        output.status.success(),
        "无法查询额度，请在服务端检查 agy usage --json"
    );
    quota(&serde_json::from_slice(&output.stdout)?)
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
        let entries: Vec<_> = buckets.iter().filter_map(|bucket| {
            let title = match bucket["window"].as_str() {
                Some("weekly") => "每周",
                Some("5h") => "5 小时",
                _ => bucket["name"].as_str()?,
            };
            let fraction = bucket["remaining_fraction"].as_f64().filter(|v| (0.0..=1.0).contains(v));
            Some(json!({"name":title, "remaining_fraction":fraction, "reset_time":bucket["reset_time"].as_str()}))
        }).collect();
        if !entries.is_empty() {
            result.push(json!({"name":name, "buckets":entries}));
        }
    }
    ensure!(!result.is_empty(), "Antigravity 暂无可用的额度信息");
    Ok(Value::Array(result))
}

const ROLE: &str = r#"---
name: polaris-agent
description: Complete a delegated Polaris assignment using its scoped tools
tools:
  - manage_task
mainAgent: true
subagent: false
model: inherit
commandExecutionPolicy: off
---
Polaris owns the task workspace, permissions and team. The local directory only contains the agent definition. When the assignment offers tools, use the 'polaris' MCP server for workspace operations, memory, delegation and submissions. Use call_mcp_tool with ServerName 'polaris', the exact ToolName, and an Arguments object. A tool request in text does not run. Only report actions confirmed by tool results.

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
}
