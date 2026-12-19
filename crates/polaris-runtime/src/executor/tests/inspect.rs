use super::*;
use polaris_plugin_sdk::{agent::AgentInput, llm::FunctionCall};
use serde_json::{json, Value};

// Exercise advertised tool validation, execution and the receipt sent to the model.
async fn call(executor: &mut Executor, name: &str, mut args: Value) -> String {
    let tools = executor.discovery_request("find context").tools;
    args["intent"] = json!("find context");
    let call = FunctionCall {
        name: name.into(),
        call_id: executor.history.len().to_string(),
        arguments: args.to_string(),
    };
    let (_, reply) = executor.discovery_tool(call, &tools).await.unwrap();
    let AgentInput::ToolResult {
        content, is_error, ..
    } = reply
    else {
        panic!("expected a tool result");
    };
    assert!(!is_error, "{content}");
    content
}

#[tokio::test]
async fn seek_from_a_late_hit_matches_sequential_read_without_the_prefix() {
    let work = tempfile::tempdir().unwrap();
    let prefix = "    前置🦀\r\n".repeat(8192);
    let tail = format!("目标🙂\r\n后续\r\n{}", "界".repeat(2000));
    std::fs::write(work.path().join("长.rs"), format!("{prefix}{tail}")).unwrap();
    let mut direct = executor(Scripted::new(vec![]), work.path());
    let hits = call(&mut direct, "inspect", json!({"path":".","pattern":"目标"})).await;
    let offset: usize = hits
        .split_once('@')
        .unwrap()
        .1
        .split_once(' ')
        .unwrap()
        .0
        .parse()
        .unwrap();
    assert_eq!(offset, prefix.len());
    assert!(hits.ends_with("长.rs:8193:目标🙂\n"));
    let page = |offset: usize| json!({"file":"长.rs","offset":offset,"max_bytes":4096});
    let receipt = call(&mut direct, "read", page(offset)).await;
    let (evidence, partial) = direct.latest_evidence().unwrap();
    let evidence: Value = serde_json::from_str(&evidence).unwrap();
    assert!(partial);
    assert_eq!(evidence["step"]["offset"], offset);
    let context = evidence["observation"].as_str().unwrap();
    assert_eq!(context, truncate(&tail, 4096));
    assert!(receipt.ends_with(context));
    assert!(receipt.contains(&format!("next_offset={}]", offset + context.len())));

    // Same page budget, following the original byte cursor from the start.
    let mut sequential = executor(Scripted::new(vec![]), work.path());
    let mut cursor = 0;
    let mut pages = 0;
    loop {
        let result = call(&mut sequential, "read", page(cursor)).await;
        pages += 1;
        if result.contains("目标") {
            assert!(result.ends_with(context));
            break;
        }
        let next = result
            .split_once("next_offset=")
            .unwrap()
            .1
            .split_once(']')
            .unwrap()
            .0;
        let next = next.parse().unwrap();
        assert!(next > cursor);
        cursor = next;
    }
    assert_eq!((pages, cursor, context.len()), (33, 131072, 4094));
}

#[tokio::test]
async fn match_cursor_counts_paths_and_lines_and_restores_the_file_on_each_page() {
    let work = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("hit.txt"), "hit甲\r\n\n🙂hit\n无\r\nhit末").unwrap();
    std::fs::write(work.path().join("z.txt"), "hit").unwrap();
    let mut ex = executor(Scripted::new(vec![]), work.path());
    let search =
        |offset, limit| json!({"path":".","pattern":"hit","offset":offset,"max_bytes":limit});
    let first = "path: hit.txt\n@0 hit.txt:1:hit甲\n@9 :3:🙂hit\n";
    let result = call(&mut ex, "inspect", search(0, first.len())).await;
    assert!(result.contains(first));
    assert!(result.contains("repeat inspect with offset 3;"));
    let tiny = call(&mut ex, "inspect", search(3, 2)).await;
    assert!(!tiny.contains('@'));
    assert!(tiny.contains("repeat inspect with offset 3; increase max_bytes"));
    let second = call(&mut ex, "inspect", search(3, 128)).await;
    assert!(second.ends_with("@22 hit.txt:5:hit末\n@0 z.txt:1:hit\n"));
    let clipped = call(&mut ex, "inspect", search(3, "@22 hit.txt:5:hit".len() + 1)).await;
    assert!(
        clipped.contains("@22 hit.txt:5:hit\n[Additional results: repeat inspect with offset 4;")
    );
    let full = call(
        &mut ex,
        "read",
        json!({"file":"hit.txt","offset":22,"max_bytes":8}),
    )
    .await;
    assert!(full.ends_with("next_offset=end]: hit末"));
}

#[tokio::test]
async fn dense_results_keep_every_hit_without_repeating_a_long_path() {
    let work = tempfile::tempdir().unwrap();
    let name =
        ["crates", "polaris-runtime", "src", "executor.rs"].join(std::path::MAIN_SEPARATOR_STR);
    let name = name.as_str();
    let file = work.path().join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let line = "let value = lookup();\n";
    std::fs::write(file, line.repeat(1000)).unwrap();
    let mut ex = executor(Scripted::new(vec![]), work.path());
    let result = call(&mut ex, "inspect", json!({"path":name,"pattern":"lookup"})).await;
    let (evidence, partial) = ex.latest_evidence().unwrap();
    assert!(!partial);
    let evidence: Value = serde_json::from_str(&evidence).unwrap();
    let hits = evidence["observation"].as_str().unwrap();
    assert!(result.ends_with(hits));
    let mut old_bytes = 0;
    let mut rows = hits.lines();
    for n in 1..=1000 {
        let byte = (n - 1) * line.len();
        let label = if n == 1 { name } else { "" };
        assert_eq!(
            rows.next().unwrap(),
            format!("@{byte} {label}:{n}:{}", line.trim_end())
        );
        old_bytes += format!("{name}:{n}:{line}").len();
    }
    assert_eq!(rows.next(), None);
    assert!(hits.len() < old_bytes);
    eprintln!("1000 hits: {old_bytes} -> {} bytes", hits.len());
}
