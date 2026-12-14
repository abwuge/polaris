//! Run with POLARIS_MEMORY_BENCH_HOME to keep the pinned model cache between runs.
use polaris_core::*;
use polaris_runtime::{
    memory::{embedding::cosine, MemoryService},
    Store,
};
use sqlx::Row;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let home = PathBuf::from(
        std::env::var("POLARIS_MEMORY_BENCH_HOME").unwrap_or_else(|_| "target/memory-bench".into()),
    );
    std::fs::create_dir_all(&home)?;
    let db = home.join("bench.db");
    let store = Arc::new(Store::open(&db).await?);
    let memory = MemoryService::new(store.clone(), home.clone());
    let executable = PathBuf::from(std::env::var("POLARIS_MEMORY_PLUGIN")?);
    let plugin = polaris_plugin_sdk::plugin_io::Worker::start(&executable, &home, &home.join("credentials"), store.tuning().into())?;
    let space = std::env::var("POLARIS_MEMORY_SPACE")?;
    let config: std::collections::BTreeMap<String, String> = serde_json::from_str(&std::env::var("POLARIS_MEMORY_PLUGIN_CONFIG")?)?;
    plugin.call::<()>("configure", polaris_plugin_sdk::plugin_io::PluginConfiguration { settings: config, transport: None }).await?;
    memory.embeddings.set_providers(std::collections::BTreeMap::from([("bench".into(), Arc::new(polaris_plugin_sdk::embedding::WorkerEmbedding { worker: plugin, space }) as Arc<dyn polaris_plugin_sdk::embedding::EmbeddingProvider>)]));
    let settings = EmbeddingSettings { provider: Some("bench".into()), ..EmbeddingSettings::default() };
    let start = Instant::now();
    loop {
        memory.embeddings.prepare(&settings, true).await;
        let status = memory.embeddings.status();
        if status.contains("ready") {
            break;
        }
        if start.elapsed() > Duration::from_secs(1800) {
            anyhow::bail!("model initialization timeout: {status}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    println!("model_ready_ms={}", start.elapsed().as_millis());
    let start = Instant::now();
    let passage = memory
        .embeddings
        .embed(
            &settings,
            vec![
                "情境：Rust 项目验收。先执行 cargo test，再核对目标；通过编译不能代替测试。".into(),
            ],
            false,
        )
        .await
        .map_err(anyhow::Error::msg)?;
    println!("first_passage_ms={}", start.elapsed().as_millis());
    let mut warm = Vec::new();
    let mut query = vec![];
    for i in 0..30 {
        let start = Instant::now();
        query = memory
            .embeddings
            .embed(
                &settings,
                vec![format!("Rust 项目如何检查与验收？第 {i} 次查询")],
                true,
            )
            .await
            .map_err(anyhow::Error::msg)?;
        warm.push(start.elapsed().as_millis());
    }
    warm.sort();
    println!("warm_query_p50_ms={} p95_ms={}", warm[15], warm[28]);
    println!(
        "chinese_similarity={:.4}",
        cosine(&query[0], &passage[0]).unwrap()
    );
    // Real local indexing + the complete composer, not just isolated vector math.
    let mut app = AppSettings::default();
    app.memory.embedding = settings.clone();
    store.save_app_settings(&app).await?;
    let goal = Goal {
        id: GoalId::new(),
        text: "检查 Rust 项目".into(),
    };
    store.put_goal(&goal).await?;
    let task = TaskId::new();
    store
        .put_task(
            &TaskState {
                id: task,
                goal_id: goal.id,
                status: TaskStatus::Running,
            },
            home.to_str().unwrap(),
        )
        .await?;
    let source = store
        .memory_evidence(task, "tool_observation", "cargo test: all tests passed")
        .await?;
    let record = MemoryRecord {
        purpose: Some(polaris_core::MemoryPurpose::CausalLesson), source_locator: None,
        id: uuid::Uuid::new_v4().to_string(), version: 0,
        scope: home.to_string_lossy().into_owned(),
        title: "Rust 验收经验".into(), content: "情境：Rust 项目验收。做法：运行 cargo test。结果：实际测试通过。限制：只通过编译不能代替测试。".into(),
        status: "active".into(), confidence: 0.95, source_ids: vec![source.id],
        inference: false, scope_reason: "本工作区的实际测试结果".into(),
        valid_from: None, valid_until: None, supersedes: vec![], roles: vec![], locked: false,
        created_at: String::new(), updated_at: String::new(), paths: vec![], related_ids: vec![],
    };
    let record = store
        .memory_commit(record, 0, "user", "本地模型验证夹具")
        .await?
        .after;
    assert!(memory.index_one(&settings).await?);
    let mut full = Vec::new();
    for i in 0..30 {
        let start = Instant::now();
        let usage = memory
            .compose(
                task,
                AgentRole::Executor,
                &format!("如何确认 Rust 程序可靠？场景 {i}"),
            )
            .await?;
        assert!(usage
            .packet
            .items
            .iter()
            .any(|r| r.memory_id == record.id && r.reason.contains("语义=")));
        full.push(start.elapsed().as_millis());
    }
    full.sort();
    println!("full_compose_small_p50_ms={} p95_ms={}", full[15], full[28]);
    let mut corrected = record.clone();
    corrected.content = "用户纠正：本项目必须执行 cargo test --workspace。".into();
    let corrected = store
        .memory_commit(corrected, record.version, "user", "纠正本地验证夹具")
        .await?
        .after;
    assert!(memory.index_one(&settings).await?);
    let usage = memory
        .compose(task, AgentRole::Executor, "本项目 Rust 如何验收？")
        .await?;
    assert!(usage.packet.items.iter().any(|r| r.memory_id == record.id
        && r.version == corrected.version
        && r.content.contains("--workspace")));
    let mut deleted = corrected.clone();
    deleted.status = "deleted".into();
    store
        .memory_commit(deleted, corrected.version, "user", "清理本地验证夹具")
        .await?;
    let usage = memory
        .compose(task, AgentRole::Executor, "本项目 Rust 如何验收？")
        .await?;
    assert!(!usage.packet.items.iter().any(|r| r.memory_id == record.id));
    println!("local_index_recall_correction_delete=passed");
    let start = Instant::now();
    let v = memory
        .embeddings
        .embed(
            &settings,
            (0..32)
                .map(|i| {
                    format!("第 {i} 条经验：任务验收依据实际执行结果，不使用旧任务的完成声明。")
                })
                .collect(),
            false,
        )
        .await
        .map_err(anyhow::Error::msg)?;
    println!(
        "batch_32_ms={} vectors={}",
        start.elapsed().as_millis(),
        v.len()
    );
    let start = Instant::now();
    let long = memory
        .embeddings
        .embed(
            &settings,
            vec!["长期经验与事实来源；保持可追溯的验证记录。".repeat(300)],
            false,
        )
        .await
        .map_err(anyhow::Error::msg)?;
    println!(
        "long_memory_chunks={} ms={}",
        long.len(),
        start.elapsed().as_millis()
    );
    assert!(long.len() > 1);
    let bytes: Vec<u8> = passage[0].iter().flat_map(|x| x.to_le_bytes()).collect();
    for count in [10000, 100000] {
        sqlx::query("DELETE FROM memory_vectors")
            .execute(&store_pool(&db).await?)
            .await?;
        let pool = store_pool(&db).await?;
        let mut tx = pool.begin().await?;
        for i in 0..count {
            sqlx::query("INSERT INTO memory_vectors VALUES(?, 'bench','bench',0,?)")
                .bind(i.to_string())
                .bind(&bytes)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        let mut timings = Vec::new();
        for _ in 0..10 {
            let start = Instant::now();
            let rows = sqlx::query("SELECT vector FROM memory_vectors WHERE model_key='bench'")
                .fetch_all(&pool)
                .await?;
            let mut best = 0f32;
            for r in rows {
                let b: Vec<u8> = r.get("vector");
                let vec: Vec<f32> = b
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| f32::from_le_bytes(*bytes))
                    .collect();
                best = best.max(cosine(&query[0], &vec).unwrap());
            }
            assert!(best > 0.0);
            timings.push(start.elapsed().as_millis());
        }
        timings.sort();
        println!(
            "sqlite_exact_{count}_p50_ms={} p95_ms={}",
            timings[5], timings[9]
        );
        pool.close().await;
    }
    // Query priority while background inference is active.
    let e = memory.embeddings.clone();
    let s = settings.clone();
    let concurrent = tokio::spawn(async move {
        for i in 0..16 {
            let _ = e.embed(&s, vec![format!("后台索引 {i} 记忆")], false).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let start = Instant::now();
    memory
        .embeddings
        .embed(&settings, vec!["并行任务中新的 Rust 查询".into()], true)
        .await
        .map_err(anyhow::Error::msg)?;
    println!("query_during_background_ms={}", start.elapsed().as_millis());
    concurrent.await?;
    Ok(())
}
async fn store_pool(db: &std::path::Path) -> anyhow::Result<sqlx::SqlitePool> {
    Ok(sqlx::SqlitePool::connect(&format!("sqlite://{}", db.display())).await?)
}
