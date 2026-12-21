//! Compare the actual serialized executor requests for identical file windows.
//! Only the provider decisions are scripted. No quota is used by these tests.
use super::*;

struct Reader {
    name: &'static str,
    commands: Mutex<VecDeque<Value>>,
    requests: Mutex<Vec<LlmRequest>>,
}

#[async_trait]
impl LlmClient for Reader {
    fn supports_native_tools(&self) -> bool {
        true
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let mut input = request.replay.as_ref().map(|p| p.input.clone()).unwrap_or_default();
        input.extend(request.response_input());
        let sent_len = input.len();
        let mut output = response(Value::Null);
        if let Some(args) = self.commands.lock().unwrap().pop_front() {
            let id = format!("{}-{sent_len}", self.name);
            let text = args.to_string();
            input.push(json!({"type":"function_call","name":self.name,"call_id":id,"arguments":text}));
            output.tool_calls.push(FunctionCall { name: self.name.into(), call_id: id, arguments: text });
            output.text.clear();
        } else {
            output.text = "Checked the available project settings.".into();
            input.push(json!({"type":"message","role":"assistant","content":output.text}));
        }
        output.replay = Some(ReplayHistory {
            scope: "test-reader".into(),
            parameters: json!({"model":request.model.id,"tools":request.tools}),
            input, sent_len,
        });
        self.requests.lock().unwrap().push(request);
        Ok(output)
    }
}

async fn consult(commands: Vec<Value>, expected: &[&str]) -> Vec<LlmRequest> {
    lookups("read", commands, &expected.iter().copied().map(Some).collect::<Vec<_>>()).await
}

async fn lookups(
    name: &'static str, mut commands: Vec<Value>, expected: &[Option<&str>],
) -> Vec<LlmRequest> {
    let planned = commands.iter().flat_map(|args| {
        let count = 1 + args["also"].as_array().map_or(0, Vec::len);
        (0..count).map(move |index| (index as i64, count as i64))
    }).take(expected.len()).collect::<Vec<_>>();
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    for file in ["one", "two", "three", "four"] {
        std::fs::write(work.path().join(file), format!("config-{file}-value")).unwrap();
    }
    let tool = if name == "autonomous_probe_workspace" {
        for args in &mut commands {
            args["workspace"] = json!(work.path());
        }
        "conversation"
    } else { name };
    let root = Arc::new(Reader {
        name,
        commands: Mutex::new(commands.into()),
        requests: Mutex::new(Vec::new()),
    });
    let unused = Script::new(vec![]);
    let (runner, store) = setup(
        &work, &db, root.clone(), unused.clone(), unused.clone(), unused.clone(),
    ).await;
    let report = if name == "autonomous_probe_workspace" {
        let target_ws = work.path().canonicalize().unwrap();
        store
            .set_autonomous_workspace_policy(
                &target_ws.to_string_lossy(),
                polaris_runtime::autonomous::AutonomousWorkspaceStatus::Active,
                "",
                "user",
            )
            .await
            .unwrap();
        let hub = store.ensure_autonomous_hub_dir().await.unwrap();
        let patrol_id = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-read-ranges-patrol",
                "[AUTONOMOUS_CYCLE]\nCompare the current settings in the project files.".into(),
                &hub.to_string_lossy(),
                false,
                false,
                TaskStatus::Pending,
                polaris_runtime::store::InitialImages::Pasted(&[]),
                None,
                polaris_runtime::autonomous::AutonomousTaskOptions::global_patrol(None),
            )
            .await
            .unwrap();
        runner.run_prepared(patrol_id).await.unwrap()
    } else {
        runner.run("Compare the current settings in the project files.".into()).await.unwrap()
    };
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(unused.calls.lock().unwrap().is_empty());
    let events = store.recent_events(report.task_id, 100).await.unwrap();
    let reads = events.iter().filter_map(|event| match &event.kind {
        EventKind::ToolCall(t) if t.tool == tool => Some(t.file.as_deref()),
        _ => None,
    }).collect::<Vec<_>>();
    assert_eq!(reads, expected);
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(db.path().join("test.db")).read_only(true),
    ).await.unwrap();
    let recorded: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT json_extract(e.value,'$.read_plan.index'),
                json_extract(e.value,'$.read_plan.requested')
         FROM context_batches b, json_each(b.body, '$[0]') e
         WHERE b.task_id=? AND b.stream='executor' AND json_extract(e.value,'$.step.step')=?
         ORDER BY b.seq, e.key"
    ).bind(report.task_id.to_string()).bind(tool).fetch_all(&pool).await.unwrap();
    assert_eq!(recorded, planned);
    let profiles: Vec<String> = sqlx::query_scalar(
        "SELECT json_extract(e.value,'$.decision_profile')
         FROM context_batches b, json_each(b.body, '$[0]') e
         WHERE b.task_id=? AND b.stream='executor' AND json_type(e.value,'$.decision_profile')='object'
         ORDER BY b.seq, e.key"
    ).bind(report.task_id.to_string()).fetch_all(&pool).await.unwrap();
    assert_eq!(profiles.len(), 1, "the same profile must not repeat on each range");
    let selected: Value = serde_json::from_str(&profiles[0]).unwrap();
    assert_eq!(selected["transport"], "functions");
    let requests = std::mem::take(&mut *root.requests.lock().unwrap());
    assert_eq!(selected["model"], requests[0].model.id);
    assert_eq!(selected["reasoning_effort"], json!(requests[0].model.effort));
    assert!(!serde_json::to_string(&requests).unwrap().contains("decision_profile"));
    for r in requests.iter().skip(1) {
        assert!(!serde_json::to_string(r).unwrap().contains("read_plan"));
        let prior = r.replay.as_ref().unwrap().input.last().unwrap();
        assert_eq!(r.context_items[0]["type"], "function_call_output");
        assert_eq!(r.context_items[0]["call_id"], prior["call_id"]);
    }
    requests
}

#[tokio::test]
async fn four_ranges_take_one_read_decision_with_four_distinct_receipts() {
    let files = ["one", "two", "three", "four"];
    let single = consult(files.iter().map(|file| {
        json!({"file":file, "intent":"compare settings"})
    }).collect(), &files).await;
    let grouped = consult(vec![json!({
        "file":"one", "intent":"compare settings",
        "also":[{"file":"two"},{"file":"three"},{"file":"four"}]
    })], &files).await;
    assert_eq!((single.len(), grouped.len()), (5, 2));
    let receipt = grouped[1].context_items[0]["output"].as_str().unwrap();
    let input = serde_json::to_string(&grouped[1].response_input()).unwrap();
    for file in files {
        let content = format!("config-{file}-value");
        assert_eq!(receipt.matches(&content).count(), 1);
        assert_eq!(input.matches(&content).count(), 1);
    }
    let bytes = |rs: &[LlmRequest]| rs.iter().map(|r| serde_json::to_vec(r).unwrap().len()).sum::<usize>();
    let (before, after) = (bytes(&single), bytes(&grouped));
    eprintln!("four-file request bytes: {before} -> {after}");
    assert!(after < before / 2);
}

#[tokio::test]
async fn a_failed_range_returns_its_prefix_and_never_executes_the_suffix() {
    let requests = consult(vec![json!({
        "file":"one","also":[{"file":"../outside"},{"file":"three"}],"intent":"inspect project"
    })], &["one", "../outside"]).await;
    assert_eq!(requests.len(), 2);
    let receipt = requests[1].context_items[0]["output"].as_str().unwrap();
    assert!(receipt.contains("config-one-value"));
    assert!(receipt.contains("../outside"));
    assert!(!receipt.contains("config-three-value"));
    assert!(requests[1].messages.iter().any(|m| m.content.contains("remaining operations were not executed")));
}

#[tokio::test]
async fn directory_searches_have_one_callback_and_an_independent_result_per_pattern() {
    let first = json!({"path":".","pattern":"config-one","intent":"compare literal hits"});
    let paths = [Some("."); 3];
    let single = lookups("inspect", vec![
        first.clone(),
        json!({"path":".","pattern":"config-two","intent":"compare literal hits"}),
        json!({"path":".","pattern":"config-three","intent":"compare literal hits"}),
    ], &paths).await;
    let mut group = first;
    group["also"] = json!([{"path":".","pattern":"config-two"},{"path":".","pattern":"config-three"}]);
    let grouped = lookups("inspect", vec![group], &paths).await;
    assert_eq!((single.len(), grouped.len()), (4, 2));
    let bytes = |rs: &[LlmRequest]| rs.iter().map(|r| serde_json::to_vec(r).unwrap().len()).sum::<usize>();
    eprintln!("three-search request bytes: {} -> {}", bytes(&single), bytes(&grouped));
    assert!(bytes(&grouped) * 3 < bytes(&single) * 2);
    let input = serde_json::to_string(&grouped[1].response_input()).unwrap();
    for file in ["one", "two", "three"] {
        assert_eq!(input.matches(&format!("config-{file}-value")).count(), 1);
    }
}

#[tokio::test]
async fn one_probe_groups_known_lookups_and_never_follows_an_escaping_path() {
    let name = "autonomous_probe_workspace";
    let requests = lookups(name, vec![json!({
        "mode":"list", "intent":"contrast files", "also":[
            {"mode":"search","pattern":"config-three"},
            {"mode":"read","path":"one","offset":7,"max_bytes":3}
        ]
    })], &[None; 3]).await;
    assert_eq!(requests.len(), 2);
    let output = requests[1].context_items[0]["output"].as_str().unwrap();
    assert!(output.contains("four"), "{output}");
    assert_eq!(output.matches("config-three-value").count(), 1);
    assert!(output.contains("next_offset") && !output.contains("config-one-value"), "{output}");
    let requests = lookups(name, vec![json!({
        "mode":"read", "path":"two", "intent":"check paths", "also":[
            {"mode":"read","path":"../outside"},
            {"mode":"read","path":"one"}
        ]
    })], &[None; 2]).await;
    assert_eq!(requests.len(), 2);
    let output = requests[1].context_items[0]["output"].as_str().unwrap();
    assert_eq!(output.matches("config-two-value").count(), 1);
    assert!(output.contains("../outside") && output.contains("error"));
    assert!(!output.contains("config-one-value"));
    assert!(requests[1].messages.iter().any(|m| m.content.contains("remaining operations were not executed")));
}
