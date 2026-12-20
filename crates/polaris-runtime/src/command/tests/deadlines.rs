use super::*;

#[tokio::test]
async fn program_exit_124_is_not_a_host_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let command = if cfg!(windows) {
        "echo failed 1>&2 & exit /b 124"
    } else {
        "printf failed >&2; exit 124"
    };
    let output = run(dir.path(), command).await.unwrap();
    assert_eq!(output.exit_code, 124);
    assert_eq!(output.timeout, None);
    assert_eq!(output.stderr.trim(), "failed");
    assert!(!output.truncated);
}

#[tokio::test]
async fn timed_out_command_keeps_bounded_output_and_does_not_repeat_effects() {
    let dir = tempfile::tempdir().unwrap();
    for stream in ["out", "err"] {
        let data = format!("start-{stream}{}end-{stream}", "x".repeat(256 * 1024));
        std::fs::write(dir.path().join(stream), data).unwrap();
    }
    let command = if cfg!(windows) {
        "echo once>>effect & type out & type err 1>&2 & ping -n 5 127.0.0.1 >nul"
    } else {
        "echo once >>effect; cat out; cat err >&2; sleep 4"
    };
    let tuning = RuntimeTuning {
        command_timeout_secs: 2,
        command_output_kib: 2,
        command_preview_kib: 1,
        ..RuntimeTuning::default()
    };
    let output = run_with_progress(dir.path(), command, &tuning, None)
        .await
        .unwrap();
    assert_eq!(output.exit_code, HOST_TIMEOUT_EXIT_CODE);
    assert!(output.truncated);
    assert!(output
        .timeout_notice()
        .starts_with("[Polaris] command timed out after 2s"));
    for (stream, data) in [("out", output.stdout), ("err", output.stderr)] {
        assert!(data.contains(&format!("start-{stream}")));
        assert!(data.contains("(output truncated)"));
        assert!(data.trim_end().ends_with(&format!("end-{stream}")));
        assert!(data.len() <= 2048 + 200);
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("effect"))
            .unwrap()
            .trim(),
        "once"
    );
}

#[tokio::test]
async fn cancellation_stops_descendants_and_releases_the_preview() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    let started = Arc::new(tokio::sync::Notify::new());
    let notify = started.clone();
    let preview: ProgressCallback = Arc::new(move |out, _| {
        if out.contains("ready") {
            notify.notify_one();
        }
    });
    let weak_preview = Arc::downgrade(&preview);
    let command = if cfg!(windows) {
        "echo ready & ping -n 3 127.0.0.1 >nul & echo escaped>escaped"
    } else {
        "(sleep 1; echo escaped >escaped) & echo ready; wait"
    };
    let handle = tokio::spawn(async move {
        run_with_progress(&path, command, &RuntimeTuning::default(), Some(preview)).await
    });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    handle.abort();
    assert!(matches!(handle.await, Err(error) if error.is_cancelled()));
    assert!(weak_preview.upgrade().is_none());
    tokio::time::sleep(Duration::from_millis(if cfg!(windows) {
        2400
    } else {
        1300
    }))
    .await;
    assert!(!dir.path().join("escaped").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn shell_exit_with_open_pipes_is_incomplete_and_does_not_stop_other_commands() {
    let dir = tempfile::tempdir().unwrap();
    let tuning = RuntimeTuning {
        command_timeout_secs: 1,
        ..RuntimeTuning::default()
    };
    let (blocked, peer) = tokio::join!(
        run_with_progress(
            dir.path(),
            "(sleep 2; echo escaped >escaped) & printf started; exit 0",
            &tuning,
            None
        ),
        run(dir.path(), "sleep 2; printf peer"),
    );
    let blocked = blocked.unwrap();
    assert_eq!(blocked.exit_code, HOST_TIMEOUT_EXIT_CODE);
    assert_eq!(blocked.stdout, "started");
    assert_eq!(blocked.timeout.unwrap().shell_exit, Some(0));
    assert!(blocked.timeout_notice().contains("waiting for output pipes (shell exit=0)"));
    let peer = peer.unwrap();
    assert_eq!(peer.exit_code, 0);
    assert_eq!(peer.stdout, "peer");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!dir.path().join("escaped").exists());
}
