#![cfg(unix)]
use polaris_plugin_sdk::plugin_io::Worker;
use std::{os::unix::fs::PermissionsExt, time::Duration};

#[tokio::test]
async fn simultaneous_large_requests_and_responses_do_not_deadlock() {
    let tmp = tempfile::tempdir().unwrap();
    let executable = tmp.path().join("worker");
    std::fs::write(&executable, r#"#!/usr/bin/env python3
import os,sys,json,time
open(os.path.join(os.environ["POLARIS_PLUGIN_DATA"],"ready"),"w").close()
first=json.loads(sys.stdin.readline())["Request"]
open(os.path.join(os.environ["POLARIS_PLUGIN_DATA"],"received"),"w").close()
time.sleep(.3)
sys.stdout.write(json.dumps({"id":first["id"],"result":{"Ok":"x"*(2*1024*1024)}})+"\n")
sys.stdout.flush()
second=json.loads(sys.stdin.readline())["Request"]
sys.stdout.write(json.dumps({"id":second["id"],"result":{"Ok":"ok"}})+"\n")
sys.stdout.flush()
"#).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let worker = Worker::start(&executable, tmp.path(), tmp.path()).unwrap();
    // Interpreter/process startup is not part of the transport deadline.
    // Wait for readiness before exercising the bounded concurrent exchange.
    tokio::time::timeout(Duration::from_secs(20), async {
        while !tmp.path().join("ready").exists() {
            assert!(worker.is_alive(), "fixture exited during startup");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("fixture startup timed out");
    let first = worker.clone();
    let a = tokio::spawn(async move { first.call_with_timeout::<String>("first", (), Duration::from_secs(5)).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !tmp.path().join("received").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    let b = worker.call_with_timeout::<String>("second", "y".repeat(2*1024*1024), Duration::from_secs(5)).await;
    let a = a.await.unwrap();
    worker.stop();
    assert_eq!(a.unwrap().len(), 2*1024*1024);
    assert_eq!(b.unwrap(), "ok");
}
