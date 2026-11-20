use std::{path::Path, process::Stdio};

use polaris_core::SandboxSettings;
use polaris_runtime::sandbox::{CommandRunner, ExecOutput, Result};
use tokio::process::Command;

pub(crate) struct DockerRunner(pub SandboxSettings);

#[async_trait::async_trait]
impl CommandRunner for DockerRunner {
    async fn run(&self, workspace: &Path, cmd: &str) -> Result<ExecOutput> {
        let mount = format!("{}:/work", workspace.display());
        let mut command = Command::new("docker");
        command.kill_on_drop(true).args([
            "run",
            "--rm",
            "-w",
            "/work",
            "-v",
            &mount,
            "--network",
            "none",
        ]);
        if self.0.docker_memory_mb > 0 {
            command.args(["--memory", &format!("{}m", self.0.docker_memory_mb)]);
        }
        if self.0.docker_cpus > 0.0 {
            command.args(["--cpus", &self.0.docker_cpus.to_string()]);
        }
        let out = command
            .args([&self.0.docker_image, "sh", "-c", cmd])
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
