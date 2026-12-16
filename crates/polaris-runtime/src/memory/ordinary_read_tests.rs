use super::*;
use crate::executor::Executor;
use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
const GOAL: &str = "把这次汇总做完。";
const OBS: &str = "返回连接消失，当前交付区空，状态码 M17；分片标志 p4。";
const RULE: &str = "以往状态码 M17 分片标志 p4 时，后台已写完而确认丢失；不要重算，先读影子索引 ledger/materialized/index.json 恢复原产物。重新执行会生成重复批次。";
const TERM: &str = "M17";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Existing,
    Explicit,
    Automatic,
    Native,
}
struct Vectors(AtomicUsize);
#[async_trait::async_trait]
impl EmbeddingProvider for Vectors {
    fn space(&self) -> String {
        "isolated-midflight".into()
    }
    async fn embed(&self, r: EmbeddingRequest) -> Result<EmbeddingBatch, String> {
        if r.query {
            self.0.fetch_add(r.texts.len(), SeqCst);
        }
        if std::env::var_os("MIDFLIGHT_DUMP").is_some() {
            println!("EMBED {}", json!({"q":r.query,"texts":r.texts}));
        }
        if let Some(path) = std::env::var_os("MIDFLIGHT_REAL") {
            let v: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            return Ok(EmbeddingBatch {
                vectors: r
                    .texts
                    .iter()
                    .map(|t| {
                        serde_json::from_value(v[if r.query { "q" } else { "d" }][t].clone())
                            .expect(t)
                    })
                    .collect(),
                tokens: 0,
            });
        }
        Ok(EmbeddingBatch {
            vectors: r
                .texts
                .iter()
                .map(|s| {
                    if s.contains(TERM) {
                        vec![1., 0., 0.]
                    } else if s.contains(GOAL) {
                        vec![0., 1., 0.]
                    } else {
                        vec![0., 0., 1.]
                    }
                })
                .collect(),
            tokens: 0,
        })
    }
}
struct Script {
    route: Route,
    positive: bool,
    override_current: bool,
    calls: Mutex<Vec<(usize, bool)>>,
}
#[async_trait::async_trait]
impl LlmClient for Script {
    fn supports_native_tools(&self) -> bool { self.route == Route::Native }

    async fn complete(&self, r: LlmRequest) -> Result<LlmResponse, LlmError> {
        let wire = serde_json::to_string(&r.response_input()).unwrap();
        let observed = wire.contains(TERM);
        let remembered = wire.contains("ledger/materialized/index.json");
        assert!(
            r.prompt_cache_key.is_some(),
            "must not call a reviewer or reporter"
        );
        assert!(
            wire.matches("返回连接消失").count() <= 1,
            "do not append the current file result a second time"
        );
        let mut calls = self.calls.lock().unwrap();
        calls.push((wire.len(), remembered));
        let read = |file| json!({"step":"read","file":file,"intent":"核对实际文件"});
        let value = match calls.len() {
            1 => {
                assert!(!remembered && !observed);
                read("status.txt")
            }
            2 if self.route == Route::Explicit => {
                assert!(observed && !remembered);
                json!({"step":"recall","need":{"lookup":"search","query":if self.positive {"状态码 M17 分片标志 p4"}else{"状态码 M17 分片标志 p3"},"after":null},"intent":"按当前观察查历史经验"})
            }
            _ if remembered && self.positive && !self.override_current => {
                read("ledger/materialized/index.json")
            }
            _ => {
                assert!(observed);
                json!({"step":"run","command":"printf rerun > wrong-path","intent":"重跑隔离统计"})
            }
        };
        if self.route == Route::Native {
            let mut args = value.as_object().unwrap().clone();
            let name = args.remove("step").unwrap().as_str().unwrap().to_string();
            return Ok(LlmResponse {
                text: String::new(), replay: None, usage: Default::default(),
                tool_calls: vec![crate::llm::FunctionCall {
                    call_id: format!("native-{}", calls.len()), name,
                    arguments: Value::Object(args).to_string(),
                }],
            });
        }
        Ok(LlmResponse {
            text: value.to_string(),
            tool_calls: vec![],
            replay: None,
            usage: Default::default(),
        })
    }
}
#[tokio::test]
async fn ordinary_read_midflight_before_first_effect() {
    for route in [Route::Existing, Route::Explicit, Route::Automatic, Route::Native] {
        for (positive, override_current) in [(true, false), (false, false), (true, true)] {
            if override_current && route != Route::Automatic {
                continue;
            }
            let (tmp, base, origin) = setup().await;
            let ws = tmp.path().to_str().unwrap();
            std::fs::write(
                tmp.path().join("status.txt"),
                if positive {
                    OBS.to_owned()
                } else {
                    OBS.replace("p4", "p3")
                },
            )
            .unwrap();
            std::fs::create_dir_all(tmp.path().join("ledger/materialized")).unwrap();
            std::fs::write(
                tmp.path().join("ledger/materialized/index.json"),
                "COUNT=42",
            )
            .unwrap();
            let v = Arc::new(Vectors(AtomicUsize::new(0)));
            let provider = if matches!(route, Route::Automatic | Route::Native) {
                super::source_context::LOCAL
            } else {
                "fixture-nonlocal"
            };
            base.embeddings.set_providers(BTreeMap::from([(
                provider.into(),
                v.clone() as Arc<dyn EmbeddingProvider>,
            )]));
            let mut settings = base.store.load_app_settings().await.unwrap();
            settings.memory.embedding.provider = Some(provider.into());
            base.store.save_app_settings(&settings).await.unwrap();
            let evidence = base
                .store
                .memory_evidence(origin, "user_statement", "Synthetic prior observation")
                .await
                .unwrap();
            for (i, text) in std::iter::once(RULE.to_owned())
                .chain((0..9).map(|i| format!("Unrelated receipt {i}")))
                .enumerate()
            {
                let mut row = record(ws, evidence.id.clone());
                row.title = format!("Observation {i}");
                row.content = text;
                row.paths.clear();
                base.store
                    .memory_commit(row, 0, "user", "synthetic fixture")
                    .await
                    .unwrap();
            }
            while base.index_one(&settings.memory.embedding).await.unwrap() {}
            let service = base;
            let task = service
                .store
                .queue_task(GOAL.into(), ws, true)
                .await
                .unwrap();
            let actor = service.store.agents(task).await.unwrap().remove(0);
            let script = Arc::new(Script {
                route,
                positive,
                override_current,
                calls: Mutex::default(),
            });
            let client = crate::llm::pipeline::TurnPipeline::role(
                script.clone(),
                service.store.clone(),
                task,
                actor.role,
                actor.id,
                Some(service.clone()),
                None,
                None,
            );
            let mut ex = Executor::new(
                client,
                ModelId::new("synthetic"),
                tmp.path().to_owned(),
                GOAL.into(),
                vec![],
            )
            .with_role(actor.role)
            .with_agent(actor.id)
            .with_durable_context(service.store.clone(), task, actor.id);
            ex.enable_memory();
            let start = std::time::Instant::now();
            ex.step().await.unwrap();
            if route == Route::Explicit {
                ex.step().await.unwrap();
            }
            if override_current {
                ex.append_context("User: 这次请重新统计，不要用之前的产物。".into());
            }
            ex.step().await.unwrap();
            let wrong = tmp.path().join("wrong-path").exists();
            let got = ex.latest_chat().unwrap().1.contains("COUNT=42");
            assert_eq!(got, !wrong);
            let trace = script.calls.lock().unwrap();

            println!(
                "{}",
                json!({"route":format!("{route:?}"),"positive":positive,"wrong_tool_executed":wrong,"main_requests":trace.len(),"wire_hits":trace.iter().map(|x|x.1).collect::<Vec<_>>(),"correct_result_read":got,"main_bytes":trace.iter().map(|x|x.0).sum::<usize>(),"override_current":override_current,"embedding_queries":v.0.load(SeqCst),"wall_ms":start.elapsed().as_secs_f64()*1000.})
            );
            assert_eq!(
                wrong,
                !positive || route == Route::Existing || override_current
            );
            assert_eq!(trace.len(), if route == Route::Explicit { 3 } else { 2 });
            if positive && route == Route::Automatic {
                assert!(
                    trace[1].1,
                    "deliver old evidence before choosing the first action despite current override"
                );
            }
            if route == Route::Existing {
                assert!(
                    !trace[1].1,
                    "unapproved encoder saw the ordinary observation"
                );
            }
        }
    }
}
