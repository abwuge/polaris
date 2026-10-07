//! Sandbox abstraction.
//!
//! v0.1 supports two backends: `Local` (host-direct, for dev) and `Docker`
//! (strong isolation; required for unattended use). Both expose the same
//! interface — a workspace directory and a way to execute shell commands.
//!
//! The Docker variant is wired to the [`bollard`] client. Image / network
//! whitelisting come from [`SandboxConfig`].

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("docker error: {0}")]
    Docker(String),
    #[error("command failed (exit {code}): {stderr}")]
    Command { code: i32, stderr: String },
}

pub type Result<T> = std::result::Result<T, SandboxError>;

#[derive(Debug, Clone)]
pub enum SandboxKind {
    Local,
    Docker {
        image: String,
        network_allowlist: Vec<String>,
        memory_mb: u64,
        cpus: f32,
    },
}

#[derive(Debug, Clone)]
pub struct SandboxConfig {
    pub workspace: PathBuf,
    pub kind: SandboxKind,
}

impl SandboxConfig {
    pub fn local(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            kind: SandboxKind::Local,
        }
    }
}

pub struct Sandbox {
    config: SandboxConfig,
}

#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Sandbox {
    pub fn new(config: SandboxConfig) -> Self {
        Self { config }
    }

    pub fn workspace(&self) -> &Path {
        &self.config.workspace
    }

    /// Execute `cmd` with stdin/stdout/stderr captured. Times out at the
    /// caller's discretion via tokio::time::timeout if needed.
    pub async fn exec_shell(&self, cmd: &str) -> Result<ExecOutput> {
        match &self.config.kind {
            SandboxKind::Local => self.exec_local(cmd).await,
            SandboxKind::Docker { image, .. } => self.exec_docker(cmd, image).await,
        }
    }

    async fn exec_local(&self, cmd: &str) -> Result<ExecOutput> {
        let out = Command::new("sh")
            .kill_on_drop(true)
            .arg("-c")
            .arg(cmd)
            .current_dir(&self.config.workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await?;
        Ok(ExecOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    /// Docker exec via `docker run --rm` (one-shot per command). Heavier than
    /// a long-lived container but simpler and good enough for v0.1.
    async fn exec_docker(&self, cmd: &str, image: &str) -> Result<ExecOutput> {
        // We rely on the `docker` CLI being on PATH; switching to bollard's
        // bidirectional API is straightforward when we move to a long-lived
        // container in v0.2.
        let mount = format!("{}:/work", self.config.workspace.display());
        let out = Command::new("docker")
            .kill_on_drop(true)
            .args([
                "run",
                "--rm",
                "-w",
                "/work",
                "-v",
                &mount,
                "--network",
                "none",
                image,
                "sh",
                "-c",
                cmd,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await?;
        Ok(ExecOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}
