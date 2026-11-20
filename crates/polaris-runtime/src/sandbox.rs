//! Workspace command execution. The host supplies optional execution backends.

use std::path::{Path, PathBuf};
use std::{process::Stdio, sync::Arc};

use tokio::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("command failed (exit {code}): {stderr}")]
    Command { code: i32, stderr: String },
}

pub type Result<T> = std::result::Result<T, SandboxError>;

#[async_trait::async_trait]
pub trait CommandRunner: Send + Sync {
    async fn run(&self, workspace: &Path, cmd: &str) -> Result<ExecOutput>;
}

#[derive(Clone)]
pub struct SandboxConfig {
    pub workspace: PathBuf,
    runner: Arc<dyn CommandRunner>,
}

impl SandboxConfig {
    pub fn new(workspace: PathBuf, runner: Arc<dyn CommandRunner>) -> Self {
        Self { workspace, runner }
    }

    pub fn local(workspace: impl Into<PathBuf>) -> Self {
        Self::new(workspace.into(), Arc::new(LocalShell))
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
        self.config.runner.run(&self.config.workspace, cmd).await
    }
}

struct LocalShell;

#[async_trait::async_trait]
impl CommandRunner for LocalShell {
    async fn run(&self, workspace: &Path, cmd: &str) -> Result<ExecOutput> {
        let out = Command::new("sh")
            .kill_on_drop(true)
            .arg("-c")
            .arg(cmd)
            .current_dir(workspace)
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
