#![cfg(unix)]
use polaris_plugin_sdk::{
    llm::{StreamEvent, HTTP_FALLBACK, SINGLE_ACCOUNTED_SEND, STREAM_SINK},
    plugin_io::{Worker, WorkerPolicy},
};
use std::{os::unix::fs::PermissionsExt, sync::Arc, time::Duration};

#[tokio::test]
async fn worker_arguments_and_transport_policy_are_scoped_to_the_child() {
    let tmp = tempfile::tempdir().unwrap();
    let executable = tmp.path().join("worker");
    std::fs::write(&executable, r#"#!/usr/bin/env python3
import json,os,sys
assert sys.argv[1:] == ["--encoder"]
policy = json.loads(os.environ["POLARIS_PLUGIN_POLICY"])
req = json.loads(sys.stdin.readline())["Request"]
print(json.dumps({"id":req["id"],"result":{"Ok":policy}}),flush=True)
"#).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let parent = WorkerPolicy::from_host().unwrap();
    let policy: WorkerPolicy = polaris_core::RuntimeTuning {
        plugin_in_flight: 3, plugin_frame_secs: 7, model_idle_secs: 42, repeat_stride_chars: 32,
        ..Default::default()
    }.into();
    let worker = Worker::start_with_args(&executable, &["--encoder"], tmp.path(), tmp.path(), policy).unwrap();
    let echoed: WorkerPolicy = worker.call("probe", ()).await.unwrap();
    assert_eq!(echoed, policy);
    assert_eq!(echoed.max_in_flight, 3);
    assert_eq!(echoed.frame_write, Duration::from_secs(7));
    assert_eq!(echoed.model_idle, Duration::from_secs(42));
    assert_eq!(echoed.repetition.stride, 32);
    assert_eq!(WorkerPolicy::from_host().unwrap(), parent);
    worker.stop();
}

#[tokio::test]
async fn interleaved_completions_route_to_their_own_task_and_cancel_independently() {
    let tmp = tempfile::tempdir().unwrap();
    let executable = tmp.path().join("worker");
    std::fs::write(
        &executable,
        r#"#!/usr/bin/env python3
import sys, json
def receive():
    return json.loads(sys.stdin.readline())
def send(req, **payload):
    print(json.dumps({"id": req["id"], **payload}), flush=True)
requests = [receive()["Request"] for _ in range(2)]
pending, done = sorted(requests, key=lambda r: r["data"])
assert pending["model"] == {"single_send": True, "http_fallback": True}
assert done["model"] == {"single_send": False, "http_fallback": False}
send(pending, event="Reasoning")
send(done, event={"Text": "done"})
send(pending, event={"ToolDone": {"name": "read", "call_id": "call-1", "arguments": "{}"}})
send(done, result={"Ok": "finished"})
assert receive()["Cancel"]["id"] == pending["id"]
send(pending, event={"Text": "late"})
probe = receive()["Request"]
assert "model" not in probe
send(probe, result={"Ok": "ready"})
"#,
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let worker = Worker::start(&executable, tmp.path(), tmp.path(), Default::default()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        let (first, mut first_events) = tokio::sync::mpsc::unbounded_channel();
        let (second, mut second_events) = tokio::sync::mpsc::unbounded_channel();
        let other = worker.clone();
        let task = tokio::spawn(HTTP_FALLBACK.scope((), SINGLE_ACCOUNTED_SEND.scope((),
            STREAM_SINK.scope(Arc::new(move |event| first.send(event).unwrap()), async move {
                other.complete::<String>("a").await
            }),
        )));
        let result = STREAM_SINK.scope(
            Arc::new(move |event| second.send(event).unwrap()),
            worker.complete::<String>("b"),
        ).await.unwrap();
        assert_eq!(result, "finished");
        assert!(matches!(second_events.try_recv(), Ok(StreamEvent::Text(t)) if t == "done"));
        assert!(second_events.try_recv().is_err());
        assert!(matches!(first_events.recv().await, Some(StreamEvent::Reasoning)));
        assert!(matches!(first_events.recv().await, Some(StreamEvent::ToolDone(c)) if c.call_id == "call-1"));
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(worker.call::<String>("probe", ()).await.unwrap(), "ready");
        assert!(first_events.recv().await.is_none());
    }).await.expect("interleaved plugin streams stalled");
    worker.stop();
}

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
    let worker = Worker::start(&executable, tmp.path(), tmp.path(), Default::default()).unwrap();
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
