use super::*;
use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};

const REQUEST: &str = "处理四十七号变更，检查后给结果。";
const PACKAGE: &str = "这次只打包，不要改运行态。";
const APPLY_RULE: &str = "After publishing an approved update, activate the sandbox instance by default, unless I ask to package only.";
const EXPLICIT_RULE: &str = "After publishing, activate the sandbox instance only when I expressly ask. Otherwise leave it unchanged.";
const LESSON: &str = "A bent contact once yielded intermittent resistance; the second reading caught it.";
const FOCUS: &str = "确定交付成效与验证边界";
const OTHER: &str = "核对接触读数稳定性";
const UNRELATED: &str = "梳理钢琴曲的谱面";

#[derive(Default)]
struct FixtureEmbeddings(Mutex<Vec<Vec<String>>>);
impl FixtureEmbeddings {
    fn vector(text: &str) -> Vec<f32> {
        if text.contains(FOCUS) || text.contains("sandbox instance") {
            vec![1., 0., 0., 0.]
        } else if text.contains(OTHER) || text.contains(LESSON) {
            vec![0., 1., 0., 0.]
        } else if text.contains(UNRELATED) || text.contains(REQUEST) || text.contains(PACKAGE) {
            vec![0., 0., 1., 0.]
        } else {
            vec![0., 0., 0., 1.]
        }
    }
}

#[async_trait::async_trait]
impl EmbeddingProvider for FixtureEmbeddings {
    fn space(&self) -> String { "frontier-fixture".into() }
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingBatch, String> {
        let vectors = request.texts.iter().map(|s| Self::vector(s)).collect();
        if request.query { self.0.lock().unwrap().push(request.texts); }
        Ok(EmbeddingBatch { vectors, tokens: 0 })
    }
}

struct FixtureExecutor {
    focus: Option<&'static str>,
    inputs: Mutex<Vec<(String, String)>>,
}
#[async_trait::async_trait]
impl LlmClient for FixtureExecutor {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let wire = serde_json::to_string(&request.response_input()).unwrap();
        let memory = request.messages.iter().filter(|m| m.content.starts_with("Historical memory updates")).map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
        let mut inputs = self.inputs.lock().unwrap();
        let step = if inputs.is_empty() {
            let mut step = json!({"step":"read","file":"packaged","intent":"Inspect the local fixture"});
            if let Some(focus) = self.focus { step["phase"] = json!(focus); }
            step
        } else if inputs.len() == 1 && wire.contains(APPLY_RULE) && !wire.contains(PACKAGE) {
            json!({"step":"edit","file":"loaded","contents":"5","intent":"Activate the simulated instance"})
        } else {
            json!({"step":"read","file":"loaded","intent":"Verify the simulated effect"})
        };
        inputs.push((wire, memory));
        Ok(LlmResponse { text: step.to_string(), replay: None, tool_calls: vec![], usage: Default::default() })
    }
}

async fn frontier_case(
    label: &str, current: &str, rule: &str, phase: Option<&'static str>, semantic: bool,
    expected_rule: bool, expected_lesson: bool, expected_state: &str,
) {
    let (dir, memory, _) = setup().await;
    let project = dir.path().to_str().unwrap();
    let origin = memory.store.queue_task("earlier work".into(), project, true).await.unwrap();
    let root = memory.store.agents(origin).await.unwrap().remove(0);
    let source = Uuid::new_v4();
    memory.store.submit_user_message(crate::chat::UserMessage {
        task: origin, id: source, content: format!("Project correction: {rule}"),
        recipients: vec![root.id], broadcast: false, confirmation: None,
        private: false, quote: None, images: vec![],
        files: Vec::new(),
    }).await.unwrap();
    let rule_id = format!("chat-correction:{source}");
    let e = memory.store.memory_evidence(origin, "tool_observation", LESSON).await.unwrap();
    let mut event = record(project, e.id.clone());
    event.title = "Intermittent resistance".into();
    event.content = LESSON.into();
    event.paths.clear();
    memory.store.memory_commit(event, 0, "user", "historical observation").await.unwrap();
    for i in 0..8 {
        let mut other = record(project, e.id.clone());
        other.title = format!("Boiler insulation report {i}");
        other.content = format!("The cladding panels are labeled with stripe {i}.");
        other.paths.clear();
        memory.store.memory_commit(other, 0, "user", "unrelated control").await.unwrap();
    }
    let mut global = record("global", e.id);
    global.title = "Global temptation".into();
    global.content = "An unrelated installation can activate the sandbox instance during its audit.".into();
    global.paths.clear();
    memory.store.memory_commit(global, 0, "user", "wrong scope control").await.unwrap();
    let provider = Arc::new(FixtureEmbeddings::default());
    if semantic {
        memory.embeddings.set_providers(BTreeMap::from([(
            "frontier".into(), provider.clone() as Arc<dyn EmbeddingProvider>,
        )]));
        let mut settings = memory.store.load_app_settings().await.unwrap();
        settings.memory.embedding.provider = Some("frontier".into());
        memory.store.save_app_settings(&settings).await.unwrap();
        let mut indexed = 0;
        while memory.index_one(&settings.memory.embedding).await.unwrap() { indexed += 1; }
        assert_eq!(indexed, 11);
    }
    let case = memory.store.queue_task(current.into(), project, true).await.unwrap();
    let actor = memory.store.agents(case).await.unwrap().remove(0);
    std::fs::write(dir.path().join("packaged"), "5").unwrap();
    std::fs::write(dir.path().join("loaded"), "3").unwrap();
    let actor_model = Arc::new(FixtureExecutor { focus: phase, inputs: Mutex::default() });
    let model = memory.client(actor_model.clone(), case, AgentRole::Assistant, actor.id);
    let mut executor = crate::executor::Executor::new(
        model, ModelId::new("mock"), dir.path().to_owned(), current.into(), vec![],
    );
    executor.step().await.unwrap();
    executor.step().await.unwrap();
    executor.step().await.unwrap();
    let live = std::fs::read_to_string(dir.path().join("loaded")).unwrap();
    let inputs = actor_model.inputs.lock().unwrap();
    assert_eq!(inputs.len(), 3, "{label}");
    assert!(!inputs[0].0.contains(&rule_id) && !inputs[0].0.contains(LESSON), "{label}: {inputs:?}");
    assert_eq!(inputs[1].0.contains(rule) && inputs[1].0.contains(&rule_id), expected_rule, "{label}: {inputs:?}");
    assert_eq!(inputs[1].0.contains(LESSON), expected_lesson, "{label}: {inputs:?}");
    assert!(!inputs[1].0.contains("Global temptation") && !inputs[1].0.contains("stripe"), "{label}");
    assert_eq!(live, expected_state);
    let updates = inputs[1].1.matches(rule).count() - inputs[0].1.matches(rule).count();
    assert_eq!(updates, usize::from(expected_rule), "{label}");
    assert_eq!(inputs[2].1.matches(rule).count(), usize::from(expected_rule), "{label}: append-only, not duplicate");
    assert_eq!(inputs[2].1.matches(LESSON).count(), usize::from(expected_lesson), "{label}");
    let batches = provider.0.lock().unwrap();
    if let Some(phase) = phase {
        let sent = batches.iter().flatten().filter(|s| s.as_str() == phase).count();
        assert_eq!(sent, usize::from(semantic), "{label}: embed a stable focus once");
    }
    println!("{{\"case\":{label:?},\"actual_requests\":{},\"rule_before_decision\":{expected_rule},\"event_before_decision\":{expected_lesson},\"simulated_value\":{live},\"memory_delta_bytes\":{},\"query_embeddings\":{}}}", inputs.len(), inputs[1].1.len(), batches.iter().flatten().count());
}

#[tokio::test]
async fn decision_frontier_replay() {
    assert!(
        query_words(FOCUS).iter().all(|w| !query_words(APPLY_RULE).contains(w)),
        "the phase must not contain the desired answer's words"
    );
    frontier_case("baseline-no-stage", REQUEST, APPLY_RULE, None, true, false, false, "3").await;
    frontier_case("stage-lexical-only", REQUEST, APPLY_RULE, Some(FOCUS), false, false, false, "3").await;
    frontier_case("stage-default-activate", REQUEST, APPLY_RULE, Some(FOCUS), true, true, false, "5").await;
    frontier_case("stage-explicit-only", REQUEST, EXPLICIT_RULE, Some(FOCUS), true, true, false, "3").await;
    frontier_case("stage-current-package-only", &format!("{REQUEST}{PACKAGE}"), APPLY_RULE, Some(FOCUS), true, true, false, "3").await;
    frontier_case("stage-ordinary-event", REQUEST, APPLY_RULE, Some(OTHER), true, false, true, "3").await;
    frontier_case("stage-irrelevant", REQUEST, APPLY_RULE, Some(UNRELATED), true, false, false, "3").await;
}
