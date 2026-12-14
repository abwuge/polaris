//! Exercise the real process boundary. A second desktop may arrive before
//! the first has finished opening its database or restoring queued work.
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Result;
use fs2::FileExt;
use polaris_server::paths;

struct Launch(Child);

impl Drop for Launch {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn simultaneous_launches_publish_one_identity_and_both_receive_readiness() -> Result<()> {
    let home = tempfile::tempdir()?;
    let startup = std::fs::File::create(paths::server_start_lock_path(home.path()))?;
    FileExt::lock_exclusive(&startup)?;
    let (send, recv) = mpsc::channel();
    let mut children = Vec::new();
    for _ in 0..2 {
        let mut child = Launch(
            Command::new(env!("CARGO_BIN_EXE_polaris-server"))
                .arg("--data-dir")
                .arg(home.path())
                .arg("--print-endpoint")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let pipe = child.0.stdout.take().unwrap();
        let send = send.clone();
        std::thread::spawn(move || {
            let _ = send.send(BufReader::new(pipe).lines().next());
        });
        children.push(child);
    }
    drop(startup);
    drop(send);
    let mut notices = Vec::new();
    for _ in &children {
        let line = recv.recv_timeout(Duration::from_secs(30))?.expect("missing readiness signal")?;
        notices.push(line);
    }
    let endpoint: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths::server_json_path(home.path()))?)?;
    let owner = endpoint["pid"].as_u64().unwrap();
    assert_eq!(children.iter().filter(|child| u64::from(child.0.id()) == owner).count(), 1);
    let expected = format!(
        "POLARIS_ENDPOINT host={} port={} token={}",
        endpoint["host"].as_str().unwrap(),
        endpoint["port"],
        endpoint["token"].as_str().unwrap()
    );
    // Never print the credential-bearing line on failure.
    assert!(notices.iter().all(|line| *line == expected));
    Ok(())
}
