//! End-to-end integration tests for `polaris-claude-code-agent` over actual
//! `plugin_io` JSON-lines framing and real local Streamable HTTP MCP.
#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, process::Stdio, time::Duration};

use polaris_plugin_sdk::{
    agent::{AGENT_SESSION_CLOSED, TOOL_CALLBACK_EXPIRED},
    credentials::write_credential,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};
use uuid::Uuid;

fn configuration() -> Value {
    let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
    let mut config = json!({"settings": {}, "transport": null});
    for field in manifest["settings"].as_array().unwrap() {
        config["settings"][field["id"].as_str().unwrap()] = field["default"].clone();
    }
    config
}

struct Worker {
    _process: Child,
    home: TempDir,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    profile: Value,
    seq: usize,
}

impl Worker {
    async fn connect() -> Self {
        let home = tempfile::tempdir().unwrap();
        let bin_dir = home.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let claude = bin_dir.join("claude");
        fs::write(&claude, include_str!("fixtures/claude.py")).unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();

        let creds = home.path().join("credentials");
        fs::create_dir_all(&creds).unwrap();
        write_credential(&creds, "claude-prof-1", "sk-ant-test-secret").unwrap();

        let policy_json =
            serde_json::to_string(&polaris_plugin_sdk::plugin_io::WorkerPolicy::default())
                .unwrap();
        let mut process = Command::new(env!("CARGO_BIN_EXE_polaris-claude-code-agent"))
            .env_clear()
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .env("CLAUDECODE", "nested-must-be-stripped")
            .env("ANTHROPIC_API_KEY", "ambient-host-secret-must-not-leak")
            .env("ANTHROPIC_BASE_URL", "https://ambient-host.invalid")
            .env("POLARIS_PLUGIN_DATA", home.path().join("plugin"))
            .env("POLARIS_CREDENTIALS_DIR", &creds)
            .env("POLARIS_PLUGIN_POLICY", policy_json)
            .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();

        let mut worker = Self {
            input: process.stdin.take().unwrap(),
            output: BufReader::new(process.stdout.take().unwrap()).lines(),
            _process: process,
            home,
            seq: 0,
            profile: json!({
                "id": "claude-prof-1",
                "name": "Claude Code",
                "protocol": "claude-code",
                "endpoint": "https://anthropic.example.test",
                "default_model": "claude-sonnet-4-6"
            }),
        };

        assert_eq!(
            worker.call("describe", Value::Null).await,
            json!([polaris_plugin_sdk::plugin_io::VERSION, "claude-code-agent"])
        );
        worker.call("configure", configuration()).await;
        assert_eq!(worker.call("ready", worker.profile.clone()).await, json!(true));
        let models = worker.call("models", worker.profile.clone()).await;
        assert!(models.as_array().unwrap().len() >= 3);
        worker
    }

    async fn send_request(&mut self, method: &str, data: Value) -> usize {
        self.seq += 1;
        let id = self.seq;
        let line = format!(
            "{}\n",
            json!({"Request": {"id": id, "method": method, "data": data}})
        );
        self.input.write_all(line.as_bytes()).await.unwrap();
        self.input.flush().await.unwrap();
        id
    }

    async fn read_response(&mut self) -> (usize, Value) {
        let reply = timeout(Duration::from_secs(10), self.output.next_line())
            .await
            .expect("worker response timeout")
            .unwrap()
            .expect("worker closed");
        let parsed: Value = serde_json::from_str(&reply).unwrap();
        (
            parsed["id"].as_u64().unwrap() as usize,
            parsed["result"].clone(),
        )
    }

    async fn call_raw(&mut self, method: &str, data: Value) -> Value {
        let id = self.send_request(method, data).await;
        let (reply_id, result) = self.read_response().await;
        assert_eq!(reply_id, id);
        result
    }

    async fn call(&mut self, method: &str, data: Value) -> Value {
        let result = self.call_raw(method, data).await;
        result
            .get("Ok")
            .cloned()
            .unwrap_or_else(|| panic!("RPC {method} failed: {result}"))
    }

    async fn poll_until_done(&mut self, id: Uuid) -> Vec<Value> {
        let mut collected = Vec::new();
        for _ in 0..30 {
            let batch = self
                .call("agent_poll", json!(id))
                .await
                .as_array()
                .unwrap()
                .clone();
            for event in batch {
                let terminal = event.get("finished").is_some()
                    || event.get("failed").is_some()
                    || event.get("transient").is_some();
                collected.push(event);
                if terminal {
                    return collected;
                }
            }
        }
        panic!("did not receive terminal event; got {collected:?}");
    }
}

fn assignment(goal: &str, tools: Vec<Value>, key: Option<&str>, resume: bool, fork_from: Option<&str>) -> Value {
    json!({
        "model": {"model": "claude-sonnet-4-6", "reasoning_effort": "high"},
        "instructions": "You are a Polaris test role.",
        "goal": goal,
        "images": [],
        "tools": tools,
        "session_key": key,
        "resume": resume,
        "fork_from": fork_from
    })
}

#[tokio::test]
async fn hardened_flags_isolation_credentials_and_usage_accounting() {
    let mut w = Worker::connect().await;
    let id = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([id, w.profile, assignment("AUDIT_FLAGS", vec![json!({"name":"read","parameters":{"type":"object"}})], Some("audit-key"), false, None)]),
    )
    .await;

    let events = w.poll_until_done(id).await;
    let text = events
        .iter()
        .find_map(|e| e.get("text").and_then(Value::as_str))
        .expect("audit text");
    let audit: Value = serde_json::from_str(text).unwrap();
    assert_eq!(audit["auto_memory"], false);
    assert_eq!(audit["disable_auto_memory"], "1");
    assert_eq!(audit["include_partial_messages"], true);
    assert_eq!(audit["mcp_config_in_config_dir"], false);
    assert_eq!(audit["mcp_files_in_config_dir"], json!([]));
    assert_eq!(audit["strict_mcp"], true);
    assert_eq!(audit["permission_mode"], "dontAsk");
    assert_eq!(audit["setting_sources"], "user");
    assert_eq!(audit["allowed"], "mcp__polaris__*");
    assert!(audit["disallowed"].as_str().unwrap().contains("Bash"));
    assert!(audit["disallowed"].as_str().unwrap().contains("Edit"));
    assert!(audit["disallowed"].as_str().unwrap().contains("Read"));
    assert_eq!(audit["effort"], "high");
    assert_eq!(audit["api_key"], "sk-ant-test-secret");
    assert_eq!(audit["base_url"], "https://anthropic.example.test");
    assert!(audit["claudecode_env"].is_null());
    assert!(audit["polaris_creds_env"].is_null());
    assert!(audit["polaris_data_env"].is_null());
    assert!(audit["polaris_policy_env"].is_null());
    assert!(audit["cwd"].as_str().unwrap().ends_with("scratch"));
    assert!(audit["config_dir"].as_str().unwrap().starts_with(w.home.path().to_str().unwrap()));

    let usage = events
        .iter()
        .find_map(|e| e.get("finished").and_then(|f| f.get("usage")))
        .expect("usage");
    assert_eq!(usage["input_tokens"], 140);
    assert_eq!(usage["cached_input_tokens"], 40);
    assert_eq!(usage["output_tokens"], 25);

    w.call("agent_close", json!(id)).await;
    w.call("agent_forget", json!("audit-key")).await;

    // A profile with no stored Polaris API key or endpoint must NOT inherit
    // ambient ANTHROPIC_API_KEY / ANTHROPIC_BASE_URL or POLARIS_* variables.
    let local_profile = json!({
        "id": "claude-local-only",
        "name": "Claude Local",
        "protocol": "claude-code",
        "endpoint": "",
        "default_model": "claude-sonnet-4-6"
    });
    let id2 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([id2, local_profile, assignment("AUDIT_FLAGS", vec![], None, false, None)]),
    )
    .await;
    let events2 = w.poll_until_done(id2).await;
    let audit2: Value = serde_json::from_str(
        events2
            .iter()
            .find_map(|e| e.get("text").and_then(Value::as_str))
            .unwrap(),
    )
    .unwrap();
    assert!(audit2["api_key"].is_null());
    assert!(audit2["base_url"].is_null());
    assert!(audit2["polaris_creds_env"].is_null());
    assert!(audit2["polaris_data_env"].is_null());
    assert!(audit2["polaris_policy_env"].is_null());
    assert!(audit2["claudecode_env"].is_null());
    w.call("agent_close", json!(id2)).await;
}

#[tokio::test]
async fn flat_mcp_tool_call_enforces_bearer_auth_and_paginates_oversized_results() {
    let mut w = Worker::connect().await;
    let id = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([id, w.profile, assignment("TOOL_AND_PAGE", vec![json!({"name":"read","parameters":{"type":"object"}})], Some("mcp-key"), false, None)]),
    )
    .await;

    let mut tool_call_id = None;
    for _ in 0..20 {
        let events = w.call("agent_poll", json!(id)).await;
        for event in events.as_array().unwrap() {
            if let Some(tool) = event.get("tool") {
                assert_eq!(tool["name"], "read");
                tool_call_id = Some(tool["call_id"].as_str().unwrap().to_owned());
                break;
            }
        }
        if tool_call_id.is_some() {
            break;
        }
    }
    let call_id = tool_call_id.expect("tool call received");
    let big_reply = format!("{}TAIL_MARKER", "A".repeat(12_000));
    w.call(
        "agent_input",
        json!([id, {"tool_result": {"call_id": call_id, "content": big_reply, "is_error": false}}]),
    )
    .await;

    let events = w.poll_until_done(id).await;
    let text = events
        .iter()
        .find_map(|e| e.get("text").and_then(Value::as_str))
        .expect("result summary");
    let summary: Value = serde_json::from_str(text).unwrap();
    assert_eq!(summary["unauth_status"], 401);
    assert!(summary["tools"].as_array().unwrap().contains(&json!("read")));
    assert!(summary["tools"].as_array().unwrap().contains(&json!("read_tool_result")));
    assert!(summary["first_len"].as_u64().unwrap() <= 10 * 1024);
    assert_eq!(summary["has_second"], true);
    assert_eq!(summary["second_contains_tail"], true);

    w.call("agent_close", json!(id)).await;
}

#[tokio::test]
async fn native_resume_and_shared_fork_session_work_end_to_end() {
    let mut w = Worker::connect().await;

    // 1. Fresh session + follow-up + close + verbatim resume.
    let s1 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s1, w.profile, assignment("first turn", vec![], Some("resumable-key"), false, None)]),
    )
    .await;
    let e1 = w.poll_until_done(s1).await;
    assert!(e1.iter().any(|e| e["text"].as_str().is_some_and(|t| t.contains("turn=1"))));

    w.call(
        "agent_input",
        json!([s1, {"message": {"text": "second turn", "images": []}}]),
    )
    .await;
    let e2 = w.poll_until_done(s1).await;
    assert!(e2.iter().any(|e| e["text"].as_str().is_some_and(|t| t.contains("turn=2"))));
    w.call("agent_close", json!(s1)).await;

    // Resume on a new session handle with the same session_key.
    let s2 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s2, w.profile, assignment("third turn", vec![], Some("resumable-key"), true, None)]),
    )
    .await;
    let e3 = w.poll_until_done(s2).await;
    assert!(e3
        .iter()
        .any(|e| e["text"].as_str().is_some_and(|t| t.contains("turn=3;prior=2"))));
    w.call("agent_close", json!(s2)).await;

    // 2. Shared discovery + independent forked sibling.
    let shared_id = Uuid::new_v4();
    w.call(
        "agent_start_shared",
        json!([shared_id, w.profile, assignment("shared read", vec![], None, false, None)]),
    )
    .await;
    let shared_events = w.poll_until_done(shared_id).await;
    assert!(shared_events.iter().any(|e| e.get("finished").is_some()));

    let branch_id = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([branch_id, w.profile, assignment("AUDIT_FLAGS", vec![], Some("branch-key"), false, Some(&shared_id.to_string()))]),
    )
    .await;
    let branch_events = w.poll_until_done(branch_id).await;
    let audit: Value = serde_json::from_str(
        branch_events
            .iter()
            .find_map(|e| e.get("text").and_then(Value::as_str))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(audit["fork"], true);
    assert_eq!(audit["resume"], "claude-sess-fresh-1");
    assert_eq!(audit["prior_turns"], 1);

    w.call("agent_close", json!(branch_id)).await;
    w.call("agent_close", json!(shared_id)).await;
}

#[tokio::test]
async fn rate_limit_surfaces_as_transient_and_dropped_callback_returns_expired() {
    let mut w = Worker::connect().await;

    // Transient rate limit classification.
    let s1 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s1, w.profile, assignment("RATE_LIMIT_TEST", vec![], None, false, None)]),
    )
    .await;
    let events = w.poll_until_done(s1).await;
    assert!(events.iter().any(|e| {
        e.get("transient")
            .and_then(|t| t.get("kind"))
            .is_some_and(|k| *k == json!({"Http": 429}))
    }));
    w.call("agent_close", json!(s1)).await;

    // Closed session input returns standardized AGENT_SESSION_CLOSED.
    let closed = w
        .call_raw("agent_input", json!([s1, {"message": {"text": "late", "images": []}}]))
        .await;
    assert_eq!(closed["Err"], AGENT_SESSION_CLOSED);

    // Mid-flight HTTP callback drop returns TOOL_CALLBACK_EXPIRED.
    let s2 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s2, w.profile, assignment("DROP_CALLBACK", vec![json!({"name":"read","parameters":{"type":"object"}})], None, false, None)]),
    )
    .await;
    let mut call_id = None;
    for _ in 0..20 {
        let batch = w.call("agent_poll", json!(s2)).await;
        for event in batch.as_array().unwrap() {
            if let Some(tool) = event.get("tool") {
                call_id = Some(tool["call_id"].as_str().unwrap().to_owned());
                break;
            }
        }
        if call_id.is_some() {
            break;
        }
    }
    let call_id = call_id.expect("tool call received");
    // Wait briefly for the fake CLI's 150ms HTTP client timeout to disconnect.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let expired = w
        .call_raw(
            "agent_input",
            json!([s2, {"tool_result": {"call_id": call_id, "content": "too late", "is_error": false}}]),
        )
        .await;
    assert_eq!(expired["Err"], TOOL_CALLBACK_EXPIRED);
    w.call("agent_close", json!(s2)).await;
}

#[tokio::test]
async fn heavy_stderr_does_not_deadlock_and_stderr_exit_is_classified() {
    let mut w = Worker::connect().await;

    // 1. 128 KiB of verbose stderr output must drain smoothly without blocking stdout.
    let s1 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s1, w.profile, assignment("HEAVY_STDERR", vec![], None, false, None)]),
    )
    .await;
    let events = w.poll_until_done(s1).await;
    assert!(events
        .iter()
        .any(|e| e.get("text").and_then(Value::as_str) == Some("heavy-stderr-ok")));
    assert!(events.iter().any(|e| e.get("finished").is_some()));
    w.call("agent_close", json!(s1)).await;

    // 2. Non-zero exit with transient 529 message on stderr must classify as Transient::Http(529).
    let s2 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s2, w.profile, assignment("STDERR_TRANSIENT_CRASH", vec![], None, false, None)]),
    )
    .await;
    let events = w.poll_until_done(s2).await;
    assert!(
        events.iter().any(|e| {
            e.get("transient")
                .and_then(|t| t.get("kind"))
                .is_some_and(|k| *k == json!({"Http": 529}))
        }),
        "expected transient Http(529) from stderr, got {events:?}"
    );
    w.call("agent_close", json!(s2)).await;

    // 3. Non-zero exit with non-transient fatal stderr must surface stderr diagnostic text.
    let s3 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s3, w.profile, assignment("STDERR_FATAL_CRASH", vec![], None, false, None)]),
    )
    .await;
    let events = w.poll_until_done(s3).await;
    assert!(
        events.iter().any(|e| {
            e.get("failed")
                .and_then(Value::as_str)
                .is_some_and(|msg| msg.contains("invalid authentication token"))
        }),
        "expected failed diagnostic containing stderr text, got {events:?}"
    );
    w.call("agent_close", json!(s3)).await;
}

#[tokio::test]
async fn streaming_multi_tool_result_fallback_and_errors_array_work_end_to_end() {
    let mut w = Worker::connect().await;

    // 1. Multi-tool turn: streamed deltas are emitted once, duplicate assistant block is skipped,
    //    and a subsequent assistant block after tool boundary is NOT swallowed.
    let s1 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s1, w.profile, assignment("STREAM_MULTI_TOOL", vec![], None, false, None)]),
    )
    .await;
    let events = w.poll_until_done(s1).await;
    let combined: String = events
        .iter()
        .filter_map(|e| e.get("text").and_then(Value::as_str))
        .collect();
    assert_eq!(combined, "alpha-beta;gamma");
    assert!(events.iter().any(|e| e.get("finished").is_some()));
    w.call("agent_close", json!(s1)).await;

    // 2. Successful result frame with non-empty `result` falls back to emitting text when
    //    no delta or assistant text was emitted during the turn.
    let s2 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s2, w.profile, assignment("RESULT_FALLBACK_ONLY", vec![], None, false, None)]),
    )
    .await;
    let events = w.poll_until_done(s2).await;
    let texts: Vec<&str> = events
        .iter()
        .filter_map(|e| e.get("text").and_then(Value::as_str))
        .collect();
    assert_eq!(texts, vec!["fallback-only-answer"]);
    assert!(events.iter().any(|e| e.get("finished").is_some()));
    w.call("agent_close", json!(s2)).await;

    // 3. Error result carrying `errors` array classifies transient HTTP 503 properly.
    let s3 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s3, w.profile, assignment("RESULT_ERRORS_ARRAY_TRANSIENT", vec![], None, false, None)]),
    )
    .await;
    let events = w.poll_until_done(s3).await;
    assert!(
        events.iter().any(|e| {
            e.get("transient")
                .and_then(|t| t.get("kind"))
                .is_some_and(|k| *k == json!({"Http": 503}))
        }),
        "expected transient Http(503) from result.errors, got {events:?}"
    );
    w.call("agent_close", json!(s3)).await;

    // 4. Error result carrying non-transient `errors` array preserves diagnostic details.
    let s4 = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([s4, w.profile, assignment("RESULT_ERRORS_ARRAY_FATAL", vec![], None, false, None)]),
    )
    .await;
    let events = w.poll_until_done(s4).await;
    assert!(
        events.iter().any(|e| {
            e.get("failed")
                .and_then(Value::as_str)
                .is_some_and(|msg| msg.contains("custom fatal diagnostic") && msg.contains("bad schema"))
        }),
        "expected fatal diagnostic from result.errors, got {events:?}"
    );
    w.call("agent_close", json!(s4)).await;
}

#[tokio::test]
async fn shared_publish_waits_for_scout_exit_and_concurrent_same_key_start_never_deadlocks() {
    let mut w = Worker::connect().await;

    // 1. Shared discovery flushes state only after stdin EOF (process.close()); fork must observe
    //    the flushed file and zero polaris-mcp-*.json files in its isolated config dir.
    let shared_id = Uuid::new_v4();
    w.call(
        "agent_start_shared",
        json!([shared_id, w.profile, assignment("SHARED_FLUSH_ON_EXIT", vec![], None, false, None)]),
    )
    .await;
    let shared_events = w.poll_until_done(shared_id).await;
    assert!(shared_events.iter().any(|e| e.get("finished").is_some()));

    let branch_id = Uuid::new_v4();
    w.call(
        "agent_start",
        json!([branch_id, w.profile, assignment("AUDIT_FLAGS", vec![], Some("flushed-branch-key"), false, Some(&shared_id.to_string()))]),
    )
    .await;
    let branch_events = w.poll_until_done(branch_id).await;
    let audit: Value = serde_json::from_str(
        branch_events
            .iter()
            .find_map(|e| e.get("text").and_then(Value::as_str))
            .expect("branch audit"),
    )
    .unwrap();
    assert_eq!(audit["has_flushed_on_exit"], true);
    assert_eq!(audit["mcp_config_in_config_dir"], false);
    assert_eq!(audit["mcp_files_in_config_dir"], json!([]));
    w.call("agent_close", json!(branch_id)).await;
    w.call("agent_close", json!(shared_id)).await;

    // 2. Concurrent agent_start requests on the same session_key must serialize without deadlocking.
    let c1 = Uuid::new_v4();
    let c2 = Uuid::new_v4();
    let req1 = w
        .send_request(
            "agent_start",
            json!([c1, w.profile, assignment("first concurrent", vec![], Some("race-key"), false, None)]),
        )
        .await;
    let req2 = w
        .send_request(
            "agent_start",
            json!([c2, w.profile, assignment("second concurrent", vec![], Some("race-key"), false, None)]),
        )
        .await;
    let (r1_id, r1_res) = w.read_response().await;
    let (r2_id, r2_res) = w.read_response().await;
    assert!((r1_id == req1 && r2_id == req2) || (r1_id == req2 && r2_id == req1));
    assert!(r1_res.get("Ok").is_some(), "req {r1_id} failed: {r1_res}");
    assert!(r2_res.get("Ok").is_some(), "req {r2_id} failed: {r2_res}");

    w.call("agent_forget", json!("race-key")).await;
}
