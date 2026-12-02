//! Remote embedding API and the connection to an installed local embedding plugin.
use super::hash;
use crate::plugin_io::Worker;
use polaris_core::EmbeddingSettings;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

type Encoded = Vec<Vec<f32>>;
type LocalPlugin = (Arc<Worker>, String);

#[derive(Default)]
struct State {
    key: String,
    status: String,
    dimensions: Option<usize>,
    query_vectors: VecDeque<(String, Vec<f32>)>,
}

#[derive(Clone)]
pub struct Embeddings {
    home: PathBuf,
    state: Arc<Mutex<State>>,
    local: Arc<RwLock<Option<LocalPlugin>>>,
    http: reqwest::Client,
}

impl Embeddings {
    pub fn new(home: PathBuf) -> Self {
        Self::with_http_client(
            home,
            reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap(),
        )
    }

    pub fn with_http_client(home: PathBuf, http: reqwest::Client) -> Self {
        Self {
            home,
            state: Arc::new(Mutex::new(State::default())),
            local: Arc::new(RwLock::new(None)),
            http,
        }
    }

    pub fn set_local_plugin(&self, plugin: Option<LocalPlugin>) {
        *self.local.write().unwrap() = plugin;
        *self.state.lock().unwrap() = State::default();
    }

    pub fn status(&self) -> String {
        self.state.lock().unwrap().status.clone()
    }

    pub fn key(&self, settings: &EmbeddingSettings) -> String {
        let local = self.local.read().unwrap();
        hash(&format!(
            "embedding-v1:{}:{}:{}:{}:{}:{}",
            settings.backend,
            settings.local_model_dir,
            settings.provider_id,
            settings.endpoint,
            settings.model,
            local
                .as_ref()
                .filter(|_| settings.backend == "local")
                .map_or("", |(_, space)| space),
        ))
    }

    pub fn available(&self, settings: &EmbeddingSettings) -> bool {
        match settings.backend.as_str() {
            "local" => self.local.read().unwrap().is_some(),
            "remote" => true,
            _ => false,
        }
    }

    pub async fn prepare(&self, settings: &EmbeddingSettings, retry: bool) {
        let local = self
            .local
            .read()
            .unwrap()
            .as_ref()
            .map(|(worker, _)| worker.clone());
        let status = match (settings.backend.as_str(), local) {
            ("local", Some(worker)) => {
                match tokio::time::timeout(
                    Duration::from_secs(2),
                    worker.call::<String>(
                        "prepare",
                        serde_json::json!({ "settings": settings, "retry": retry }),
                    ),
                )
                .await
                {
                    Ok(Ok(status)) => status,
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "本地向量插件响应超时".into(),
                }
            }
            ("local", None) => "本地记忆向量插件未启用".into(),
            (backend, _) => backend.to_owned(),
        };
        let key = self.key(settings);
        let mut state = self.state.lock().unwrap();
        if state.key != key {
            *state = State {
                key,
                ..State::default()
            };
        }
        state.status = status;
    }

    pub async fn embed(
        &self,
        settings: &EmbeddingSettings,
        texts: Vec<String>,
        query: bool,
    ) -> Result<Encoded, String> {
        self.embed_billed(settings, texts, query)
            .await
            .map(|(vectors, _)| vectors)
    }

    pub async fn embed_billed(
        &self,
        settings: &EmbeddingSettings,
        texts: Vec<String>,
        query: bool,
    ) -> Result<(Encoded, u32), String> {
        if query && matches!(settings.backend.as_str(), "local" | "remote") {
            self.embed_queries(settings, texts).await
        } else {
            self.embed_uncached(settings, texts, query).await
        }
    }

    async fn embed_uncached(
        &self,
        settings: &EmbeddingSettings,
        texts: Vec<String>,
        query: bool,
    ) -> Result<(Encoded, u32), String> {
        match settings.backend.as_str() {
            "remote" => {
                let key = self.key(settings);
                {
                    let mut state = self.state.lock().unwrap();
                    if state.key != key {
                        *state = State {
                            key,
                            status: "remote".into(),
                            ..State::default()
                        };
                    }
                }
                self.remote(settings, texts).await
            }
            "local" => {
                let worker = self
                    .local
                    .read()
                    .unwrap()
                    .as_ref()
                    .map(|(worker, _)| worker.clone())
                    .ok_or("本地记忆向量插件未启用")?;
                worker
                    .call::<Encoded>(
                        "embed",
                        serde_json::json!({
                            "settings": settings, "texts": texts, "query": query,
                        }),
                    )
                    .await
                    .map(|vectors| (vectors, 0))
                    .map_err(|e| e.to_string())
            }
            _ => Err("向量检索已关闭".into()),
        }
    }
    async fn embed_queries(
        &self,
        settings: &EmbeddingSettings,
        texts: Vec<String>,
    ) -> Result<(Encoded, u32), String> {
        const MAX_QUERY_VECTORS: usize = 128;

        let key = self.key(settings);
        let mut vectors = vec![Vec::new(); texts.len()];
        let mut missing = Vec::new();
        let mut requests = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            if state.key != key {
                *state = State {
                    key: key.clone(),
                    status: settings.backend.clone(),
                    ..State::default()
                };
            }
            for (index, text) in texts.into_iter().enumerate() {
                let digest = hash(&text);
                if let Some(position) = state.query_vectors.iter().position(|(id, _)| id == &digest)
                {
                    let hit = state.query_vectors.remove(position).unwrap();
                    vectors[index] = hit.1.clone();
                    state.query_vectors.push_back(hit);
                } else {
                    missing.push((index, digest));
                    requests.push(text);
                }
            }
        }
        if requests.is_empty() {
            return Ok((vectors, 0));
        }

        let (encoded, tokens) = self.embed_uncached(settings, requests, true).await?;
        if encoded.len() != missing.len() {
            return Err("embedding response count does not match input".into());
        }
        let mut state = self.state.lock().unwrap();
        if state.key != key {
            return Err("embedding backend changed during request".into());
        }
        for ((index, digest), vector) in missing.into_iter().zip(encoded) {
            vectors[index] = vector.clone();
            state.query_vectors.retain(|(id, _)| id != &digest);
            if state.query_vectors.len() == MAX_QUERY_VECTORS {
                state.query_vectors.pop_front();
            }
            state.query_vectors.push_back((digest, vector));
        }
        Ok((vectors, tokens))
    }

    async fn remote(
        &self,
        s: &EmbeddingSettings,
        texts: Vec<String>,
    ) -> Result<(Encoded, u32), String> {
        if s.endpoint.is_empty() || s.model.is_empty() {
            return Err("remote endpoint/model required".into());
        }
        let mut req = self
            .http
            .post(format!("{}/embeddings", s.endpoint.trim_end_matches('/')))
            .json(&serde_json::json!({"model":s.model,"input":texts,"encoding_format":"float"}));
        if !s.provider_id.is_empty() {
            if let Some(key) =
                crate::settings::read_credential(&self.home.join("credentials"), &s.provider_id)?
            {
                req = req.bearer_auth(key);
            }
        }
        let result: serde_json::Value = req
            .send()
            .await
            .map_err(|_| "remote embedding request failed")?
            .error_for_status()
            .map_err(|_| "remote embedding HTTP error")?
            .json()
            .await
            .map_err(|_| "invalid embedding response")?;
        let data = result["data"].as_array().ok_or("missing embedding data")?;
        let mut out = vec![None; texts.len()];
        let mut dims = 0;
        for item in data {
            let index = item["index"].as_u64().ok_or("invalid embedding index")? as usize;
            let vector: Vec<f32> = serde_json::from_value(item["embedding"].clone())
                .map_err(|_| "invalid float embedding")?;
            if index >= out.len()
                || out[index].is_some()
                || vector.is_empty()
                || vector.iter().any(|v| !v.is_finite())
                || (dims != 0 && dims != vector.len())
            {
                return Err("inconsistent embeddings".into());
            }
            dims = vector.len();
            out[index] = Some(normalize(vector)?);
        }
        let out = out
            .into_iter()
            .map(|v| v.ok_or("missing embedding index".into()))
            .collect::<Result<Encoded, String>>()?;
        let key = self.key(s);
        let mut state = self.state.lock().unwrap();
        if state.key != key {
            return Err("embedding backend changed during request".into());
        }
        if state.dimensions.is_some_and(|d| d != dims) {
            return Err("embedding dimensions changed; select a new model version".into());
        }
        state.dimensions = Some(dims);
        let tokens = result["usage"]["total_tokens"]
            .as_u64()
            .unwrap_or_else(|| texts.iter().map(|s| s.len() as u64).sum())
            .min(u32::MAX as u64) as u32;
        Ok((out, tokens))
    }
}
pub fn normalize(mut vector: Vec<f32>) -> Result<Vec<f32>, String> {
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return Err("invalid vector norm".into());
    }
    for x in &mut vector {
        *x /= norm;
    }
    Ok(vector)
}
pub fn cosine(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.len() != b.len() {
        None
    } else {
        Some(a.iter().zip(b).map(|(a, b)| a * b).sum())
    }
}
