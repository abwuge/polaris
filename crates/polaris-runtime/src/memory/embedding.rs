//! Provider-independent vector indexing and a built-in remote API provider.
use crate::util::hash;
use polaris_core::{EmbeddingSettings, RemoteEmbeddingSettings, RuntimeTuning};
use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};
pub use polaris_plugin_sdk::embedding::{cosine, normalize};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

pub const REMOTE_PROVIDER: &str = "remote";
const MAX_REMOTE_EMBEDDING_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const REMOTE_EMBEDDING_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
type Encoded = Vec<Vec<f32>>;

#[derive(Clone)]
struct Selection {
    key: String,
    generation: u64,
    provider: Option<Arc<dyn EmbeddingProvider>>,
}

impl Selection {
    fn same(&self, other: &Self) -> bool {
        self.key == other.key && self.generation == other.generation
    }
}

#[derive(Default)]
struct State {
    selection: Option<Selection>,
    status: String,
    dimensions: Option<usize>,
    zero_token_cost: Arc<tokio::sync::OnceCell<bool>>,
    query_vectors: HashMap<String, Vec<f32>>,
    query_order: VecDeque<String>,
}

impl State {
    fn touch_query(&mut self, digest: &str) {
        if let Some(pos) = self.query_order.iter().position(|id| id == digest) {
            self.query_order.remove(pos);
        }
        self.query_order.push_back(digest.to_owned());
    }

    fn trim_queries(&mut self, limit: usize) {
        while self.query_vectors.len() > limit {
            if let Some(oldest) = self.query_order.pop_front() {
                self.query_vectors.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

#[derive(Clone)]
pub struct Embeddings {
    home: PathBuf,
    state: Arc<Mutex<State>>,
    activation: Arc<tokio::sync::Mutex<()>>,
    providers: Arc<RwLock<BTreeMap<String, Arc<dyn EmbeddingProvider>>>>,
    http: reqwest::Client,
    tuning: tokio::sync::watch::Receiver<RuntimeTuning>,
    status_changed: Arc<tokio::sync::Notify>,
}

fn default_http_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(REMOTE_EMBEDDING_CONNECT_TIMEOUT)
}

impl Embeddings {
    pub fn new(home: PathBuf) -> Self {
        let http = default_http_client_builder()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self::with_http_client(home, http)
    }

    pub fn with_http_client(home: PathBuf, http: reqwest::Client) -> Self {
        Self {
            home,
            state: Arc::new(Mutex::new(State::default())),
            activation: Default::default(),
            providers: Default::default(),
            http,
            tuning: tokio::sync::watch::channel(RuntimeTuning::default()).1,
            status_changed: Arc::new(tokio::sync::Notify::new()),
        }
    }

    pub(super) fn with_tuning(mut self, tuning: tokio::sync::watch::Receiver<RuntimeTuning>) -> Self {
        self.tuning = tuning;
        self
    }

    pub fn status_changed(&self) -> Arc<tokio::sync::Notify> {
        self.status_changed.clone()
    }

    /// Replace capability registrations, without disturbing an unchanged provider.
    pub fn set_providers(&self, providers: BTreeMap<String, Arc<dyn EmbeddingProvider>>) {
        *self.providers.write().unwrap() = providers;
        self.status_changed.notify_waiters();
    }

    fn selection(&self, settings: &EmbeddingSettings) -> Selection {
        let provider: Option<Arc<dyn EmbeddingProvider>> = match settings.provider.as_deref() {
            Some(REMOTE_PROVIDER) => Some(Arc::new(RemoteProvider {
                config: settings.remote.clone(),
                http: self.http.clone(),
                timeout: Duration::from_secs(self.tuning.borrow().embedding_timeout_secs.into()),
                home: self.home.clone(),
            })),
            Some(id) => self.providers.read().unwrap().get(id).filter(|p| p.available()).cloned(),
            None => None,
        };
        let space = provider.as_ref().map(|p| p.space());
        let generation = provider.as_ref().map_or(0, |p| p.generation());
        let key = hash(&serde_json::to_string(&(&settings.provider, space)).unwrap());
        Selection { key, generation, provider }
    }

    pub fn key(&self, settings: &EmbeddingSettings) -> String {
        self.selection(settings).key
    }

    pub fn available(&self, settings: &EmbeddingSettings) -> bool {
        self.selection(settings).provider.is_some()
    }

    pub fn status(&self) -> String {
        self.state.lock().unwrap().status.clone()
    }

    async fn activate(&self, selection: &Selection) {
        let _activation = self.activation.lock().await;
        let previous = {
            let mut state = self.state.lock().unwrap();
            if state.selection.as_ref().is_some_and(|s| s.same(selection)) { return; }
            let previous = state.selection.take();
            let next_status = if selection.provider.is_some() { "initializing" } else { "disabled or unavailable" };
            let changed = state.status != next_status;
            *state = State {
                selection: Some(selection.clone()),
                status: next_status.into(),
                ..State::default()
            };
            if changed {
                self.status_changed.notify_waiters();
            }
            previous.and_then(|s| s.provider)
        };
        if let Some(previous) = previous {
            // Different registered worker/model, or disabled. The old provider owns its resources.
            if selection.provider.as_ref().is_none_or(|next| next.generation() != previous.generation() || next.space() != previous.space()) {
                previous.deactivate().await;
            }
        }
    }

    pub async fn prepare(&self, settings: &EmbeddingSettings, retry: bool) {
        let selection = self.selection(settings);
        self.activate(&selection).await;
        let status = match &selection.provider {
            Some(provider) => provider.prepare(retry).await.unwrap_or_else(|error| error),
            None => if settings.provider.is_some() { "向量 Provider 不可用".into() } else { "disabled".into() },
        };
        let mut state = self.state.lock().unwrap();
        if state.selection.as_ref().is_some_and(|s| s.same(&selection)) && state.status != status {
            state.status = status;
            self.status_changed.notify_waiters();
        }
    }

    pub async fn embed(
        &self,
        settings: &EmbeddingSettings,
        texts: Vec<String>,
        query: bool,
    ) -> Result<Encoded, String> {
        self.embed_billed(settings, texts, query).await.map(|(vectors, _)| vectors)
    }

    pub async fn embed_billed(
        &self,
        settings: &EmbeddingSettings,
        texts: Vec<String>,
        query: bool,
    ) -> Result<(Encoded, u32), String> {
        let selection = self.selection(settings);
        self.activate(&selection).await;
        if selection.provider.is_none() {
            return Err("向量 Provider 不可用".into());
        }
        if texts.is_empty() { return Ok((Vec::new(), 0)); }
        if query {
            self.embed_queries(settings, &selection, texts).await
        } else {
            self.embed_uncached(settings, &selection, texts, false).await
        }
    }

    async fn embed_uncached(
        &self,
        settings: &EmbeddingSettings,
        selection: &Selection,
        texts: Vec<String>,
        query: bool,
    ) -> Result<(Encoded, u32), String> {
        let provider = selection.provider.as_ref().ok_or("向量 Provider 不可用")?;
        if crate::acquisition::FRAME.try_with(|f| f.task_tokens_left.is_some()).unwrap_or(false) {
            // A finite task can still use a local zero-billing encoder. Ask once
            // per selected generation, only when an uncached batch needs it.
            let declared = {
                let state = self.state.lock().unwrap();
                if state.selection.as_ref().is_none_or(|s| !s.same(selection)) {
                    return Err("embedding provider changed during request".into());
                }
                state.zero_token_cost.clone()
            };
            if !*declared.get_or_init(|| provider.guarantees_zero_tokens()).await {
                return Err("任务额度下无法预先核算新的向量调用".into());
            }
        }
        let count = texts.len();
        let result = provider.embed(EmbeddingRequest { texts, query }).await?;
        if (query && result.vectors.len() != count) || result.vectors.len() < count {
            return Err("embedding response count does not match input".into());
        }
        let mut dimensions = 0;
        let mut vectors = Vec::with_capacity(result.vectors.len());
        for vector in result.vectors {
            if vector.is_empty() || vector.iter().any(|v| !v.is_finite())
                || (dimensions != 0 && dimensions != vector.len())
            {
                return Err("inconsistent embeddings".into());
            }
            dimensions = vector.len();
            vectors.push(normalize(vector)?);
        }
        if !self.selection(settings).same(selection) {
            return Err("embedding provider changed during request".into());
        }
        let mut state = self.state.lock().unwrap();
        if state.selection.as_ref().is_none_or(|s| !s.same(selection)) {
            return Err("embedding provider changed during request".into());
        }
        if state.dimensions.is_some_and(|d| d != dimensions) {
            return Err("embedding dimensions changed; select a new model version".into());
        }
        state.dimensions = Some(dimensions);
        Ok((vectors, result.tokens))
    }

    async fn embed_queries(
        &self,
        settings: &EmbeddingSettings,
        selection: &Selection,
        texts: Vec<String>,
    ) -> Result<(Encoded, u32), String> {
        let limit = self.tuning.borrow().query_cache_entries as usize;
        // Shrinking or disabling the cache takes effect on the next query,
        // even when every requested vector would otherwise be a cache hit.
        if limit == 0 {
            self.state.lock().unwrap().trim_queries(0);
            return self.embed_uncached(settings, selection, texts, true).await;
        }
        let mut vectors = vec![Vec::new(); texts.len()];
        let mut missing = Vec::new();
        let mut requests = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            if state.selection.as_ref().is_none_or(|s| !s.same(selection)) {
                return Err("embedding provider changed during request".into());
            }
            state.trim_queries(limit);
            for (index, text) in texts.into_iter().enumerate() {
                let digest = hash(&text);
                if let Some(hit) = state.query_vectors.get(&digest).cloned() {
                    state.touch_query(&digest);
                    vectors[index] = hit;
                } else {
                    missing.push((index, digest));
                    requests.push(text);
                }
            }
        }
        if requests.is_empty() { return Ok((vectors, 0)); }
        let (encoded, tokens) = self.embed_uncached(settings, selection, requests, true).await?;
        let mut state = self.state.lock().unwrap();
        if state.selection.as_ref().is_none_or(|s| !s.same(selection)) {
            return Err("embedding provider changed during request".into());
        }
        let limit = self.tuning.borrow().query_cache_entries as usize;
        for ((index, digest), vector) in missing.into_iter().zip(encoded) {
            if limit > 0 {
                state.touch_query(&digest);
                state.query_vectors.insert(digest, vector.clone());
            }
            vectors[index] = vector;
        }
        state.trim_queries(limit);
        Ok((vectors, tokens))
    }
}

struct RemoteProvider {
    timeout: Duration,
    config: RemoteEmbeddingSettings,
    http: reqwest::Client,
    home: PathBuf,
}

async fn read_bounded_response(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err("remote embedding response exceeds size limit".into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "remote embedding response read failed")?
    {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err("remote embedding response exceeds size limit".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[async_trait::async_trait]
impl EmbeddingProvider for RemoteProvider {
    fn space(&self) -> String {
        hash(&serde_json::to_string(&self.config).unwrap())
    }
    async fn prepare(&self, _retry: bool) -> Result<String, String> { Ok("remote".into()) }
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingBatch, String> {
        let s = &self.config;
        let texts = request.texts;
        if s.endpoint.is_empty() || s.model.is_empty() {
            return Err("remote endpoint/model required".into());
        }
        let endpoint = crate::settings::validate_remote_embedding_endpoint(&s.endpoint)
            .map_err(|e| e.to_owned())?;
        let mut req = self.http
            .post(format!("{}/embeddings", endpoint.trim_end_matches('/')))
            .timeout(self.timeout)
            .json(&serde_json::json!({"model":s.model,"input":texts,"encoding_format":"float"}));
        if !s.credential_id.is_empty() {
            if let Some(key) = polaris_plugin_sdk::credentials::read_credential(&self.home.join("credentials"), &s.credential_id)? {
                req = req.bearer_auth(key);
            }
        }
        let response = req
            .send()
            .await
            .map_err(|_| "remote embedding request failed")?
            .error_for_status()
            .map_err(|_| "remote embedding HTTP error")?;
        let body = read_bounded_response(response, MAX_REMOTE_EMBEDDING_RESPONSE_BYTES).await?;
        let result: serde_json::Value =
            serde_json::from_slice(&body).map_err(|_| "invalid embedding response")?;
        let data = result["data"].as_array().ok_or("missing embedding data")?;
        let mut out = vec![None; texts.len()];
        for item in data {
            let index = item["index"].as_u64().ok_or("invalid embedding index")? as usize;
            let vector: Vec<f32> = serde_json::from_value(item["embedding"].clone()).map_err(|_| "invalid float embedding")?;
            if index >= out.len() || out[index].is_some() { return Err("inconsistent embeddings".into()); }
            out[index] = Some(vector);
        }
        let vectors = out.into_iter().map(|v| v.ok_or("missing embedding index".into())).collect::<Result<Encoded, String>>()?;
        let tokens = result["usage"]["total_tokens"].as_u64()
            .unwrap_or_else(|| texts.iter().map(|s| s.len() as u64).sum())
            .min(u32::MAX as u64) as u32;
        Ok(EmbeddingBatch { vectors, tokens })
    }
}

#[cfg(test)]
mod declared_cost_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Meter { declarations: AtomicUsize }
    #[async_trait::async_trait]
    impl EmbeddingProvider for Meter {
        fn space(&self) -> String { "declared-zero".into() }
        async fn guarantees_zero_tokens(&self) -> bool {
            self.declarations.fetch_add(1, Ordering::SeqCst);
            true
        }
        async fn embed(&self, req: EmbeddingRequest) -> Result<EmbeddingBatch, String> {
            Ok(EmbeddingBatch { vectors: vec![vec![1.];req.texts.len()], tokens: 0 })
        }
    }

    #[tokio::test]
    async fn shrinking_or_disabling_the_vector_cache_takes_effect_on_hits() {
        let (tx, rx) = tokio::sync::watch::channel(RuntimeTuning::default());
        let subject = Embeddings::new(PathBuf::new()).with_tuning(rx);
        let meter = Arc::new(Meter { declarations: AtomicUsize::new(0) });
        let settings = EmbeddingSettings { provider: Some("fixture".into()), ..Default::default() };
        subject.set_providers(BTreeMap::from([("fixture".into(), meter as Arc<dyn EmbeddingProvider>)]));
        subject.embed(&settings, vec!["a".into(), "b".into()], true).await.unwrap();
        assert_eq!(subject.state.lock().unwrap().query_vectors.len(), 2);
        for limit in [1, 0, 2] {
            tx.send_modify(|t| t.query_cache_entries = limit);
            subject.embed(&settings, vec!["b".into()], true).await.unwrap();
            let state = subject.state.lock().unwrap();
            let count = usize::from(limit != 0);
            assert_eq!(state.query_vectors.len(), count);
            assert_eq!(state.query_order.len(), count);
        }
    }

    #[tokio::test]
    async fn even_zero_remaining_supports_declared_free_cold_batches() {
        let subject = Embeddings::new(PathBuf::new());
        let meter = Arc::new(Meter { declarations: AtomicUsize::new(0) });
        let settings = EmbeddingSettings { provider:Some("fixture".into()),..Default::default() };
        subject.set_providers(BTreeMap::from([("fixture".into(), meter.clone() as Arc<dyn EmbeddingProvider>)]));
        let frame = crate::acquisition::Frame { task_tokens_left:Some(0), ..Default::default() };
        crate::acquisition::FRAME.scope(frame, async {
            for query in ["one","two"] {
                assert_eq!(subject.embed_billed(&settings,vec![query.into()],true).await.unwrap(),(vec![vec![1.]],0));
            }
        }).await;
        assert_eq!(meter.declarations.load(Ordering::SeqCst),1);
    }

    #[tokio::test]
    async fn remote_provider_blocks_redirects_and_limits_response_size() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // 1. Disallow non-loopback plain HTTP endpoints in defense-in-depth check.
        let insecure = RemoteProvider {
            timeout: Duration::from_secs(5),
            config: RemoteEmbeddingSettings {
                endpoint: "http://example.com/v1".into(),
                model: "text-embedding-3-small".into(),
                credential_id: String::new(),
            },
            http: default_http_client_builder().no_proxy().build().unwrap(),
            home: PathBuf::new(),
        };
        assert!(insecure
            .embed(EmbeddingRequest {
                texts: vec!["hi".into()],
                query: true,
            })
            .await
            .is_err());

        // 2. Verify redirects are NOT followed by default_http_client_builder.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let redirect_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = redirect_hits.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("POST /v1/embeddings") {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                } else if req.starts_with("GET /secret") || req.starts_with("POST /secret") {
                    hits_clone.fetch_add(1, Ordering::SeqCst);
                    let _ = socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                        .await;
                } else if req.starts_with("GET /big") {
                    let payload = vec![b'x'; 256];
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(&payload).await;
                }
            }
        });

        let client = default_http_client_builder().no_proxy().build().unwrap();
        let provider = RemoteProvider {
            timeout: Duration::from_secs(5),
            config: RemoteEmbeddingSettings {
                endpoint: format!("http://{addr}/v1"),
                model: "test-model".into(),
                credential_id: String::new(),
            },
            http: client.clone(),
            home: PathBuf::new(),
        };
        let err = provider
            .embed(EmbeddingRequest {
                texts: vec!["hello".into()],
                query: true,
            })
            .await
            .err()
            .expect("redirect must fail");
        assert!(!err.is_empty());
        assert_eq!(redirect_hits.load(Ordering::SeqCst), 0);

        // 3. Verify read_bounded_response rejects oversized responses.
        let resp = client.get(format!("http://{addr}/big")).send().await.unwrap();
        let err = read_bounded_response(resp, 64).await.unwrap_err();
        assert!(err.contains("size limit"), "unexpected error: {err}");

        server.abort();
    }
}
