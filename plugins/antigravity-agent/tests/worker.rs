//! Exercise the shipping worker over its actual SDK framing with no network
//! access outside the scoped HTTP connection to a local fixture.
#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, process::Stdio, time::Duration};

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
    let mut config = json!({"settings":{}, "transport":null});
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
        let agy = home.path().join("agy");
        fs::write(&agy, include_str!("fixtures/agy.py")).unwrap();
        fs::set_permissions(&agy, fs::Permissions::from_mode(0o700)).unwrap();
        let mut process = Command::new(env!("CARGO_BIN_EXE_polaris-antigravity-agent"))
            .env_clear()
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .env("POLARIS_PLUGIN_DATA", home.path().join("plugin"))
            .env("POLARIS_CREDENTIALS_DIR", "private")
            .env("GEMINI_API_KEY", "not-for-agy")
            .env("GOOGLE_API_KEY", "not-for-agy")
            .env("GOOGLE_GEMINI_BASE_URL", "not-for-agy")
            .env("PATH", format!("{}:/usr/bin:/bin", home.path().display()))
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
            profile: Value::Null,
        };
        assert_eq!(
            worker.call("describe", Value::Null).await,
            json!([polaris_plugin_sdk::plugin_io::VERSION, "antigravity-agent"])
        );
        worker.call("configure", configuration()).await;
        let begin = worker.call("begin_login", Value::Null).await;
        assert_eq!(begin[1], "");
        let login = worker.call("finish_login", begin[0].clone()).await;
        assert_eq!(login["models"].as_array().unwrap().len(), 2);
        assert_eq!(
            login["models"][0]["reasoning_efforts"],
            json!(["normal", "deep"])
        );
        assert_eq!(login["models"][1]["reasoning_efforts"], json!(["light"]));
        assert_eq!(login["profile"]["default_model"], "active");
        worker.profile = login["profile"].clone();
        worker
    }

    async fn send(&mut self, method: &str, data: Value) -> usize {
        self.seq += 1;
        let id = self.seq;
        let message = json!({"Request":{"id":id,"method":method,"data":data,"model":null}});
        self.input
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        self.input.flush().await.unwrap();
        id
    }

    async fn recv(&mut self) -> (usize, Result<Value, String>) {
        let line = timeout(Duration::from_secs(15), self.output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        let id = frame["id"].as_u64().unwrap() as usize;
        let result = serde_json::from_value(frame["result"].clone()).unwrap();
        (id, result)
    }

    async fn request(&mut self, method: &str, data: Value) -> Result<Value, String> {
        let expected = self.send(method, data).await;
        let (id, result) = self.recv().await;
        assert_eq!(id, expected);
        result
    }

    async fn call(&mut self, method: &str, data: Value) -> Value {
        self.request(method, data).await.unwrap()
    }

    async fn start(&mut self, tool: &str, goal: &str) -> Value {
        let id = json!(Uuid::new_v4());
        let tools = if goal == "tool" {
            json!([{"type":"function","name":tool,"description":"role-specific",
                "parameters":{"type":"object","properties":{"file":{"type":"string"},"intent":{"type":"string"}},
                             "required":["file","intent"],"additionalProperties":false}}])
        } else {
            json!([])
        };
        let assignment = json!({
            "model":{"model":"active","reasoning_effort":"deep"},
            "instructions":format!("role-{tool}"),
            "goal":goal, "tools":tools,
            "images":[{"mime":"png","data":"ZGF0YQ=="}]
        });
        self.call("agent_start", json!([id, self.profile, assignment]))
            .await;
        id
    }

    async fn until(&mut self, id: &Value, key: &str) -> Vec<Value> {
        let mut events = vec![];
        for _ in 0..6 {
            let batch = self.call("agent_poll", id.clone()).await;
            events.extend(batch.as_array().unwrap().iter().cloned());
            if events.iter().any(|e| e.get(key).is_some()) {
                return events;
            }
            assert!(
                events
                    .iter()
                    .all(|e| e.get("failed").is_none() && e.get("transient").is_none()),
                "{events:?}"
            );
        }
        panic!("missing {key} event")
    }

    async fn close(&mut self, id: Value) {
        self.call("agent_close", id).await;
    }
}

#[tokio::test]
async fn account_follows_google_identity_and_never_serves_raw_inference() {
    let mut worker = Worker::connect().await;
    let profile = worker.profile.clone();
    let id = profile["id"].clone();
    assert_eq!(worker.call("ready", profile.clone()).await, true);
    let quota = worker.call("agent_usage", id.clone()).await;
    assert_eq!(quota[0]["buckets"][0]["remaining_fraction"], 0.7);
    for method in ["model_binding", "complete", "compact"] {
        assert!(worker.request(method, Value::Null).await.is_err());
    }
    let account = worker.home.path().join("account");
    fs::write(&account, "other@example.invalid").unwrap();
    assert_eq!(worker.call("ready", profile.clone()).await, false);
    assert!(worker.request("agent_usage", id.clone()).await.is_err());
    let stale = worker.start("", "not sent").await;
    worker.until(&stale, "failed").await;
    assert!(!worker.home.path().join("prompts").exists());
    worker.close(stale).await;
    fs::write(&account, "fixture@example.invalid").unwrap();
    assert_eq!(worker.call("sign_out", id.clone()).await, false);
    assert_eq!(worker.call("ready", profile).await, false);
    assert!(account.exists());
    let begin = worker.call("begin_login", id.clone()).await;
    let login = worker.call("finish_login", begin[0].clone()).await;
    assert_eq!(login["profile"]["id"], id);
    worker.call("forget", id.clone()).await;
    assert_eq!(worker.call("account", id).await, Value::Null);
    assert!(account.exists());
}

#[tokio::test]
async fn concurrent_roles_only_accept_their_own_exactly_once_tool_results() {
    let mut worker = Worker::connect().await;
    let first = worker.start("read", "tool").await;
    let second = worker.start("inspect", "tool").await;
    for (role, other, name) in [(&first, &second, "read"), (&second, &first, "inspect")] {
        let calls = worker.until(role, "tool").await;
        assert_eq!(calls.len(), 1); // no thoughts, bogus notifications or foreign events
        assert_eq!(calls[0]["tool"]["name"], name);
        let args: Value =
            serde_json::from_str(calls[0]["tool"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args, json!({"file":"project.txt","intent":"check"}));
        let reply = json!({"tool_result":{
            "call_id":calls[0]["tool"]["call_id"], "content":format!("answer-{name}"),
            "is_error":name == "inspect"
        }});
        assert!(worker
            .request("agent_input", json!([other, reply]))
            .await
            .is_err());
        worker.call("agent_input", json!([role, reply])).await;
        assert!(worker
            .request("agent_input", json!([role, reply]))
            .await
            .is_err());
        let events = worker.until(role, "finished").await;
        assert_eq!(events[0]["text"], "received-tool");
        assert_eq!(
            events[1]["finished"]["usage"],
            json!({
                "input_tokens":120,"output_tokens":22,"cached_input_tokens":33,"embedding_tokens":0
            })
        );
    }
    worker.close(first).await;
    worker.close(second).await;
}

#[tokio::test]
async fn configuration_is_atomic_and_only_new_sessions_adopt_a_smaller_page() {
    let mut worker = Worker::connect().await;
    let before = worker.start("inline", "tool").await;
    let mut config = configuration();
    config["settings"]["mcp-inline-bytes"] = json!("512");
    worker.call("configure", config.clone()).await;
    config["settings"]["mcp-inline-bytes"] = json!("10241");
    let error = worker.request("configure", config).await.unwrap_err();
    assert!(error.contains("mcp-inline-bytes"));
    let after = worker.start("small-page", "tool").await;
    for id in [before, after] {
        let calls = worker.until(&id, "tool").await;
        let reply = json!({"tool_result":{
            "call_id":calls[0]["tool"]["call_id"],
            "content":format!("{}\nlast-marker", "审".repeat(300)),
            "is_error":false
        }});
        worker.call("agent_input", json!([id, reply])).await;
        let events = worker.until(&id, "finished").await;
        assert_eq!(events[0]["text"], "received-tool");
        assert!(events.iter().all(|event| event.get("tool").is_none()));
        worker.close(id).await;
    }
}

#[tokio::test]
async fn idle_deadline_uses_the_configured_value_and_reports_it() {
    let mut worker = Worker::connect().await;
    let mut config = configuration();
    config["settings"]["acp-idle-seconds"] = json!("1");
    worker.call("configure", config).await;
    let id = worker.start("", "hold").await;
    let events = worker.until(&id, "transient").await;
    assert_eq!(events[0]["text"], "ready");
    assert_eq!(events[1]["transient"]["kind"], "Timeout");
    assert!(events[1]["transient"]["message"]
        .as_str()
        .unwrap()
        .contains("1 秒"));
    worker.close(id).await;
}

#[tokio::test]
async fn large_result_search_only_reads_the_issued_receipt() {
    let mut worker = Worker::connect().await;
    let role = worker.start("large", "tool").await;
    let calls = worker.until(&role, "tool").await;
    let id = &calls[0]["tool"]["call_id"];
    let content = format!("{}\nlast-marker", "普通内容".repeat(3000));
    let reply = json!({"tool_result":{"call_id":id, "content":content, "is_error":false}});
    worker.call("agent_input", json!([role, reply])).await;
    let events = worker.until(&role, "finished").await;
    assert!(events.iter().all(|event| event.get("tool").is_none()));
    assert_eq!(events[0]["text"], "received-tool");
    worker.close(role).await;
}

#[tokio::test]
async fn steering_suppresses_early_end_turn_and_disconnect_cancels_work() {
    let mut worker = Worker::connect().await;
    let id = worker.start("", "hold").await;
    assert_eq!(worker.until(&id, "text").await[0]["text"], "ready");
    for (text, total) in [("steer", 240), ("follow-up", 120)] {
        worker
            .call(
                "agent_input",
                json!([id,{"message":{"text":text,"images":[]}}]),
            )
            .await;
        let events = worker.until(&id, "finished").await;
        assert_eq!(events[0]["text"], format!("received-{text}"));
        assert_eq!(events[1]["finished"]["usage"]["input_tokens"], total);
    }
    worker.close(id.clone()).await;
    worker.close(id).await;
    let active = worker.start("", "hold").await;
    worker.until(&active, "text").await;
    worker.call("sign_out", worker.profile["id"].clone()).await;
    assert!(worker.home.path().join("cancelled").exists());
    assert!(worker.request("agent_poll", active).await.is_err());
}

#[tokio::test]
async fn set_only_changed_options_and_abort_if_the_selection_drifts() {
    let mut worker = Worker::connect().await;
    // The fixture rejects every redundant model or thought-level setter.
    for role in ["already-bound", "switch-model", "change-effort"] {
        let session = worker.start(role, "ready").await;
        let events = worker.until(&session, "finished").await;
        assert_eq!(events[0]["text"], "received-ready");
        worker.close(session).await;
    }
    for (goal, reason) in [
        ("drift", "思考强度与选择不符"),
        ("reject-input", "本轮输入"),
    ] {
        let session = worker.start("", goal).await;
        let events = worker.until(&session, "failed").await;
        assert_eq!(events.len(), 1);
        let failure = events[0]["failed"].as_str().unwrap();
        assert!(failure.contains(reason), "{failure}");
        assert!(!failure.contains("private-diagnostic"));
        worker.close(session).await;
    }
    assert_eq!(
        fs::read_to_string(worker.home.path().join("prompts")).unwrap(),
        "ready\nready\nready\ndrift\nreject-input\n"
    );
}

#[tokio::test]
async fn an_unverified_selection_never_sends_the_prompt() {
    let mut worker = Worker::connect().await;
    for (role, reason) in [
        ("missing-model", "未提供所选模型"),
        ("missing-effort", "未提供所选思考强度"),
        ("refuse-model", "未确认所选模型"),
        ("refuse-effort", "未确认所选思考强度"),
        ("reject-config", "拒绝了配置请求"),
        ("wrong-mode", "默认权限模式"),
    ] {
        let session = worker.start(role, "not sent").await;
        let events = worker.until(&session, "failed").await;
        let failure = events[0]["failed"].as_str().unwrap();
        assert!(failure.contains(reason), "{role}: {failure}");
        assert!(!failure.contains("private-diagnostic"));
        assert!(!worker.home.path().join("prompts").exists());
        worker.close(session).await;
    }
}

#[tokio::test]
async fn a_cli_warning_cannot_succeed() {
    let mut worker = Worker::connect().await;
    let session = worker.start("", "warning").await;
    let events = worker.until(&session, "transient").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["transient"]["kind"], json!({"Http": 429}));
    let message = events[0]["transient"]["message"].as_str().unwrap();
    assert!(message.contains("限流"));
    assert!(!message.contains("private-diagnostic"));
    worker.close(session).await;

    let session = worker.start("", "config").await;
    let events = worker.until(&session, "failed").await;
    assert_eq!(events.len(), 1);
    assert!(!events[0].to_string().contains("private-diagnostic"));
    worker.close(session).await;

    let session = worker.start("", "caution").await;
    let events = worker.until(&session, "finished").await;
    let text: String = events
        .iter()
        .filter_map(|event| event["text"].as_str())
        .collect();
    assert_eq!(text, "⚠ Note for the user");
    worker.close(session).await;
}

#[tokio::test]
async fn persisted_session_resumes_verbatim_and_rejects_hash_mismatch() {
    let mut worker = Worker::connect().await;
    let key = "role-session-1";

    // Turn 1: create native agy session stored under POLARIS_PLUGIN_DATA/sessions/<key>/profile.
    let id1 = json!(Uuid::new_v4());
    let first = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-persist",
        "goal":"remember-alpha",
        "tools":[],
        "images":[],
        "session_key":key,
        "resume":false
    });
    worker.call("agent_start", json!([id1, worker.profile, first])).await;
    let events1 = worker.until(&id1, "finished").await;
    assert_eq!(events1[0]["text"], "received-remember-alpha");
    worker.close(id1).await;

    let session_dir = worker.home.path().join("plugin/sessions").join(key);
    let meta: Value = serde_json::from_slice(&fs::read(session_dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["clean"], true);
    let sid = meta["session_id"].as_str().unwrap().to_owned();
    let tree_hash = meta["tree_sha256"].as_str().unwrap().to_owned();
    assert!(!sid.is_empty() && !tree_hash.is_empty());

    // Turn 2: resume in a fresh agy process via session/resume with model/effort rebound.
    let id2 = json!(Uuid::new_v4());
    let second = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-persist",
        "goal":"echo-history",
        "tools":[],
        "images":[],
        "session_key":key,
        "resume":true
    });
    worker.call("agent_start", json!([id2, worker.profile, second])).await;
    let events2 = worker.until(&id2, "finished").await;
    assert_eq!(events2[0]["text"], "history:remember-alpha|echo-history");
    worker.close(id2).await;

    let meta2: Value = serde_json::from_slice(&fs::read(session_dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta2["session_id"], sid);
    assert_eq!(meta2["clean"], true);
    assert_ne!(meta2["tree_sha256"].as_str().unwrap(), tree_hash);

    // Tampering with agy's persisted conversation file must fail SHA-256 verification.
    let conv = session_dir.join("profile/antigravity-cli/conversations").join(format!("{sid}.db"));
    fs::write(&conv, b"corrupted").unwrap();
    let id3 = json!(Uuid::new_v4());
    let third = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-persist",
        "goal":"echo-history",
        "tools":[],
        "images":[],
        "session_key":key,
        "resume":true
    });
    worker.call("agent_start", json!([id3, worker.profile, third])).await;
    let failed = worker.until(&id3, "failed").await;
    assert!(failed[0]["failed"].as_str().unwrap().contains("哈希不一致"));
    worker.close(id3).await;

    // Forgetting deletes the persisted native session directory.
    worker.call("agent_forget", json!(key)).await;
    assert!(!session_dir.exists());
}

#[tokio::test]
async fn expired_tool_callback_seals_session_and_signals_recovery() {
    let mut worker = Worker::connect().await;
    let key = "role-session-timeout";
    let tools = json!([{
        "type":"function",
        "name":"run",
        "description":"role-specific",
        "parameters":{
            "type":"object",
            "properties":{"file":{"type":"string"},"intent":{"type":"string"}},
            "required":["file","intent"],
            "additionalProperties":false
        }
    }]);

    let id1 = json!(Uuid::new_v4());
    let first = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-run",
        "goal":"tool-timeout",
        "tools":tools,
        "images":[],
        "session_key":key,
        "resume":false
    });
    worker
        .call("agent_start", json!([id1, worker.profile, first]))
        .await;
    let calls = worker.until(&id1, "tool").await;
    let call_id = calls[0]["tool"]["call_id"].as_str().unwrap().to_owned();

    // Simulate a host tool still running after agy times out and drops its MCP HTTP request.
    let session_dir = worker.home.path().join("plugin/sessions").join(key);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let sealed = fs::read(session_dir.join("meta.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .is_some_and(|meta| meta["clean"] == true);
        if worker.home.path().join("cancelled").exists() && sealed {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for cancelled={} meta={:?}",
            worker.home.path().join("cancelled").exists(),
            fs::read_to_string(session_dir.join("meta.json"))
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Replying after the host tool completes must report the recoverable expiry error.
    let reply = json!({"tool_result":{"call_id":call_id, "content":"build ok", "is_error":false}});
    let err = worker
        .request("agent_input", json!([id1, reply]))
        .await
        .unwrap_err();
    assert_eq!(err, polaris_plugin_sdk::agent::TOOL_CALLBACK_EXPIRED);

    // Resuming the same session_key loads the cleanly sealed native session verbatim.
    let id2 = json!(Uuid::new_v4());
    let second = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-run",
        "goal":"echo-history",
        "tools":tools,
        "images":[],
        "session_key":key,
        "resume":true
    });
    worker
        .call("agent_start", json!([id2, worker.profile, second]))
        .await;
    let events2 = worker.until(&id2, "finished").await;
    assert_eq!(events2[0]["text"], "history:tool-timeout|echo-history");
    worker.close(id2).await;
    worker.close(id1).await;
}

#[tokio::test]
async fn native_forks_diverge_and_resume_independently_after_seed_is_gone() {
    let mut worker = Worker::connect().await;
    let source = json!(Uuid::new_v4());
    let base = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-persist", "goal":"shared", "tools":[], "images":[]
    });
    worker.call("agent_start_shared", json!([source, worker.profile, base])).await;
    worker.until(&source, "finished").await;
    let checkpoint = fs::read_dir(worker.home.path()).unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|dir| dir.join("sessions/shared/meta.json").is_file())
        .expect("sealed shared profile");
    let mut branches = vec![];
    for name in ["alice", "bob"] {
        let id = json!(Uuid::new_v4());
        let mut branch = base.clone();
        branch["fork_from"] = source.clone();
        branch["goal"] = json!(name);
        branch["session_key"] = json!(name);
        worker.call("agent_start", json!([id, worker.profile, branch])).await;
        worker.until(&id, "finished").await;
        branches.push((name, id));
    }
    worker.close(source.clone()).await;
    assert!(!checkpoint.exists(), "active branches retained the disposable checkpoint");
    let mut ids = vec![];
    for (name, id) in branches {
        worker.close(id).await;
        let meta = worker.home.path().join(format!("plugin/sessions/{name}/meta.json"));
        let meta: Value = serde_json::from_slice(&fs::read(meta).unwrap()).unwrap();
        ids.push(meta["session_id"].clone());
    }
    assert_ne!(ids[0], ids[1]);
    let mut expired = base.clone();
    expired["fork_from"] = source;
    expired["session_key"] = json!("expired");
    assert!(worker.request("agent_start", json!([Uuid::new_v4(), worker.profile, expired])).await.is_err());
    for name in ["alice", "bob"] {
        let id = json!(Uuid::new_v4());
        let mut resume = base.clone();
        resume["goal"] = json!("echo-history");
        resume["session_key"] = json!(name);
        resume["resume"] = json!(true);
        worker.call("agent_start", json!([id, worker.profile, resume])).await;
        let reply = worker.until(&id,"finished").await;
        assert_eq!(reply[0]["text"],format!("history:shared|{name}|echo-history"));
        worker.close(id).await;
    }
}

#[tokio::test]
async fn discovery_requires_provider_support_and_read_only_tools_before_prompt() {
    let mut worker = Worker::connect().await;
    let id = json!(Uuid::new_v4());
    let mut start = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-no-fork", "goal":"hidden", "tools":[{"name":"edit"}], "images":[]
    });
    assert!(worker.request("agent_start_shared", json!([id, worker.profile, start])).await.is_err());
    start["tools"] = json!([]);
    worker.call("agent_start_shared", json!([id, worker.profile, start])).await;
    let failed = worker.until(&id, "failed").await;
    assert!(failed[0]["failed"].as_str().unwrap().contains("ACP"));
    assert!(!worker.home.path().join("prompts").exists());
    worker.close(id).await;
}

#[tokio::test]
async fn no_browser_login_switches_account_with_authorization_code_and_rejects_bad_code() {
    let mut worker = Worker::connect().await;
    let original_id = worker.profile["id"].clone();
    assert_eq!(
        worker.call("account", original_id.clone()).await["email"],
        "fixture@example.invalid"
    );

    // Re-running begin_login without an explicit mode reuses the detected local login.
    let reused = worker.call("begin_login", Value::Null).await;
    assert_eq!(reused[1], "");
    assert_eq!(reused[2], false);
    assert_eq!(reused[3], "fixture@example.invalid");
    worker.call("cancel_login", reused[0].clone()).await;

    // Explicit --no-browser login returns the OAuth URL + needs_code=true and rejects bad codes.
    let bad_begin = worker
        .call("begin_login_mode", json!([null, "code"]))
        .await;
    assert!(bad_begin[1]
        .as_str()
        .unwrap()
        .starts_with("https://accounts.google.com/o/oauth2/auth?"));
    assert_eq!(bad_begin[2], true);
    assert_eq!(bad_begin[3], Value::Null);

    let finish_bad_req = worker.send("finish_login", bad_begin[0].clone()).await;
    let submit_bad_req = worker
        .send("submit_login_code", json!([bad_begin[0], "bad"]))
        .await;
    let mut bad_replies = std::collections::HashMap::new();
    for _ in 0..2 {
        let (id, res) = worker.recv().await;
        bad_replies.insert(id, res);
    }
    assert_eq!(bad_replies[&submit_bad_req].as_ref().unwrap(), &Value::Null);
    assert!(bad_replies[&finish_bad_req].is_err());
    assert_eq!(
        worker.call("account", original_id.clone()).await["email"],
        "fixture@example.invalid"
    );

    // Submitting a valid authorization code switches the account while keeping the provider profile ID.
    let switch_begin = worker
        .call("begin_login_mode", json!([null, "code"]))
        .await;
    assert!(switch_begin[1]
        .as_str()
        .unwrap()
        .starts_with("https://accounts.google.com/o/oauth2/auth?"));
    assert_eq!(switch_begin[2], true);
    assert_eq!(switch_begin[3], Value::Null);

    // Invalid control characters are rejected before consuming stdin.
    assert!(worker
        .request("submit_login_code", json!([switch_begin[0], "bad\ncode"]))
        .await
        .is_err());

    let finish_ok_req = worker.send("finish_login", switch_begin[0].clone()).await;
    let submit_ok_req = worker
        .send(
            "submit_login_code",
            json!([switch_begin[0], "  valid-auth-code  "]),
        )
        .await;
    let mut ok_replies = std::collections::HashMap::new();
    for _ in 0..2 {
        let (id, res) = worker.recv().await;
        ok_replies.insert(id, res);
    }
    assert_eq!(ok_replies[&submit_ok_req].as_ref().unwrap(), &Value::Null);
    let connected = ok_replies[&finish_ok_req].as_ref().unwrap();
    assert_eq!(connected["profile"]["id"], original_id);
    let account = worker.call("account", original_id).await;
    assert_eq!(account["email"], "switched@example.invalid");
    assert_eq!(account["authorized"], true);
}

#[tokio::test]
async fn cancel_login_aborts_pending_cli_login_immediately() {
    let mut worker = Worker::connect().await;
    let begin = worker
        .call("begin_login_mode", json!([null, "code"]))
        .await;
    assert_eq!(begin[2], true);

    let finish_req = worker.send("finish_login", begin[0].clone()).await;
    let cancel_req = worker.send("cancel_login", begin[0].clone()).await;
    let mut replies = std::collections::HashMap::new();
    for _ in 0..2 {
        let (id, res) = timeout(Duration::from_secs(5), worker.recv()).await.unwrap();
        replies.insert(id, res);
    }
    assert_eq!(replies[&cancel_req].as_ref().unwrap(), &Value::Null);
    let finish_err = replies[&finish_req].as_ref().unwrap_err();
    assert!(
        finish_err.contains("取消") || finish_err.contains("失效"),
        "{finish_err}"
    );
    assert!(worker
        .request("submit_login_code", json!([begin[0], "late-code"]))
        .await
        .is_err());
}

#[tokio::test]
async fn agent_usage_parses_models_and_orders_5h_before_weekly() {
    let mut worker = Worker::connect().await;
    let quota = worker
        .call("agent_usage", worker.profile["id"].clone())
        .await;
    assert_eq!(quota[0]["name"], "Gemini");
    assert_eq!(
        quota[0]["models"],
        json!(["Gemini 3 Pro", "Gemini 3 Flash"])
    );
    assert_eq!(quota[0]["buckets"][0]["name"], "5 小时");
    assert_eq!(quota[0]["buckets"][0]["remaining_fraction"], 0.7);
    assert_eq!(quota[0]["buckets"][1]["name"], "每周");
    assert_eq!(quota[0]["buckets"][1]["remaining_fraction"], 0.9);
}

#[tokio::test]
async fn login_status_timeout_emits_transient_coalesces_probes_and_keeps_account_ready() {
    let mut worker = Worker::connect().await;
    let mut config = configuration();
    config["settings"]["cli-status-seconds"] = json!("1");
    worker.call("configure", config).await;

    let calls_file = worker.home.path().join("status_calls");
    let delay_file = worker.home.path().join("status_delay");
    let net_err_file = worker.home.path().join("status_network_error");
    let _ = fs::remove_file(&calls_file);

    // 1. Concurrent probes during a slow network coalesce into a single CLI invocation.
    fs::write(&delay_file, "0.4").unwrap();
    let req_ready = worker.send("ready", worker.profile.clone()).await;
    let req_account = worker.send("account", worker.profile["id"].clone()).await;
    let mut replies = std::collections::HashMap::new();
    for _ in 0..2 {
        let (id, res) = worker.recv().await;
        replies.insert(id, res.unwrap());
    }
    assert_eq!(replies[&req_ready], json!(true));
    assert_eq!(replies[&req_account]["authorized"], json!(true));
    let probe_count = fs::read_to_string(&calls_file).unwrap().lines().count();
    assert_eq!(
        probe_count, 1,
        "concurrent ready + account should share one in-flight agy login --status probe"
    );

    // 2. When status check times out, sessions emit Transient (not Failed) and
    //    the already-connected account stays ready/authorized instead of flipping logged out.
    fs::write(&delay_file, "2.5").unwrap();
    let id = worker.start("", "should-retry").await;
    let events = worker.until(&id, "transient").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["transient"]["kind"], "Timeout");
    assert_eq!(
        events[0]["transient"]["message"],
        "检查 Antigravity 登录状态超时"
    );
    worker.close(id).await;
    assert_eq!(worker.call("ready", worker.profile.clone()).await, true);

    // 3. Network error stderr from `agy login --status` also classifies as Transient::Connection.
    fs::remove_file(&delay_file).unwrap();
    fs::write(&net_err_file, "Error: fetch failed: ECONNRESET").unwrap();
    let id = worker.start("", "should-retry").await;
    let events = worker.until(&id, "transient").await;
    assert_eq!(events[0]["transient"]["kind"], "Connection");
    worker.close(id).await;
    assert_eq!(worker.call("ready", worker.profile.clone()).await, true);

    // 4. Mid-turn disconnect emits InterruptedStream transient event.
    fs::remove_file(&net_err_file).unwrap();
    let id = worker.start("", "disconnect").await;
    let events = worker.until(&id, "transient").await;
    assert_eq!(events[0]["transient"]["kind"], "InterruptedStream");
    worker.close(id).await;

    // 5. Go net/http DNS & EOF errors in `agy login --status` also classify as Connection.
    for msg in [
        "Error: could not verify saved credentials: Post \"https://oauth2.googleapis.com\": dial tcp: lookup oauth2.googleapis.com: no such host",
        "Error: could not verify saved credentials: Post \"https://oauth2.googleapis.com\": EOF",
    ] {
        fs::write(&net_err_file, msg).unwrap();
        let id = worker.start("", "should-retry").await;
        let events = worker.until(&id, "transient").await;
        assert_eq!(events[0]["transient"]["kind"], "Connection", "{msg}");
        worker.close(id).await;
        assert_eq!(worker.call("ready", worker.profile.clone()).await, true);
    }
    fs::remove_file(&net_err_file).unwrap();

    // 6. Network warning during prompt classifies as Connection without leaking diagnostics.
    let id = worker.start("", "net-warning").await;
    let events = worker.until(&id, "transient").await;
    assert_eq!(events[0]["transient"]["kind"], "Connection");
    assert!(!events[0].to_string().contains("private-diagnostic"));
    worker.close(id).await;

    // 7. `agent_usage` surfaces a clear network error instead of a generic CLI failure.
    let usage_err = worker.home.path().join("usage_network_error");
    fs::write(
        &usage_err,
        "Error: proxyconnect tcp: dial tcp 127.0.0.1:1: connect: connection refused",
    )
    .unwrap();
    let err = worker
        .request("agent_usage", worker.profile["id"].clone())
        .await
        .unwrap_err();
    assert!(err.contains("网络异常"), "{err}");
    fs::remove_file(&usage_err).unwrap();
}

#[tokio::test]
async fn offline_model_catalog_emits_connection_transient_and_recovers_on_resume() {
    let mut worker = Worker::connect().await;

    // 1. Fresh session where agy omits `model` or returns an empty `model.options`
    //    because it could not reach the backend emits Transient::Connection, not
    //    a permanent "未提供所选模型" failure, and never sends the prompt.
    for role in ["offline-catalog", "empty-catalog"] {
        let _ = fs::remove_file(worker.home.path().join("closed"));
        let id = worker.start(role, "not sent").await;
        let events = worker.until(&id, "transient").await;
        assert_eq!(events.len(), 1, "{role}: {events:?}");
        assert_eq!(events[0]["transient"]["kind"], "Connection", "{role}");
        assert!(
            events[0]["transient"]["message"]
                .as_str()
                .unwrap()
                .contains("无法获取 Antigravity 模型列表"),
            "{role}: {events:?}"
        );
        assert!(
            worker.home.path().join("closed").exists(),
            "{role}: failed bind should close agy cleanly"
        );
        assert!(!worker.home.path().join("prompts").exists());
        worker.close(id).await;
    }

    // 2. `models` refresh during offline catalog reports a network error instead of ACP version mismatch.
    let offline_flag = worker.home.path().join("offline_catalog");
    fs::write(&offline_flag, "1").unwrap();
    let err = worker
        .request("models", worker.profile.clone())
        .await
        .unwrap_err();
    assert!(err.contains("无法获取 Antigravity 模型列表"), "{err}");
    fs::remove_file(&offline_flag).unwrap();

    // 3. A persisted session interrupted by an offline resume attempt emits
    //    Transient::Connection, closes agy cleanly, and resumes verbatim once
    //    connectivity returns.
    let key = "role-session-offline-resume";
    let id1 = json!(Uuid::new_v4());
    let first = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-persist",
        "goal":"step-79-context",
        "tools":[],
        "images":[],
        "session_key":key,
        "resume":false
    });
    worker
        .call("agent_start", json!([id1, worker.profile, first]))
        .await;
    let events1 = worker.until(&id1, "finished").await;
    assert_eq!(events1[0]["text"], "received-step-79-context");
    worker.close(id1).await;

    fs::write(&offline_flag, "1").unwrap();
    let _ = fs::remove_file(worker.home.path().join("closed"));
    let id2 = json!(Uuid::new_v4());
    let resume_offline = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-persist",
        "goal":"echo-history",
        "tools":[],
        "images":[],
        "session_key":key,
        "resume":true
    });
    worker
        .call("agent_start", json!([id2, worker.profile, resume_offline]))
        .await;
    let events2 = worker.until(&id2, "transient").await;
    assert_eq!(events2[0]["transient"]["kind"], "Connection");
    assert!(worker.home.path().join("closed").exists());
    worker.close(id2).await;

    // Network recovers -> resuming the same persisted session succeeds verbatim.
    fs::remove_file(&offline_flag).unwrap();
    let id3 = json!(Uuid::new_v4());
    let resume_recovered = json!({
        "model":{"model":"active","reasoning_effort":"deep"},
        "instructions":"role-persist",
        "goal":"echo-history",
        "tools":[],
        "images":[],
        "session_key":key,
        "resume":true
    });
    worker
        .call("agent_start", json!([id3, worker.profile, resume_recovered]))
        .await;
    let events3 = worker.until(&id3, "finished").await;
    assert_eq!(events3[0]["text"], "history:step-79-context|echo-history");
    worker.close(id3).await;
}
