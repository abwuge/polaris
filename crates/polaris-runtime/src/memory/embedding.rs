//! One CPU model per server; a dedicated thread gives query requests priority.
use super::hash;
use fastembed::{
    InitOptionsUserDefined, Pooling, TextEmbedding, TokenizerFiles, UserDefinedEmbeddingModel,
};
use futures_util::StreamExt;
use polaris_core::EmbeddingSettings;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

type Encoded = Vec<Vec<f32>>;
struct Request {
    texts: Vec<String>,
    query: bool,
    answer: oneshot::Sender<Result<Encoded, String>>,
}
#[derive(Clone)]
struct Channels {
    query: mpsc::Sender<Request>,
    background: mpsc::Sender<Request>,
}
#[derive(Default)]
struct State {
    key: String,
    status: String,
    channels: Option<Channels>,
    cache: HashMap<String, Vec<f32>>,
    dimensions: Option<usize>,
}
#[derive(Clone)]
pub struct Embeddings {
    home: PathBuf,
    state: Arc<Mutex<State>>,
    http: reqwest::Client,
}
#[derive(Deserialize)]
struct Manifest {
    repo: String,
    revision: String,
    files: HashMap<String, String>,
    sizes: HashMap<String, u64>,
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
            http,
        }
    }
    pub fn status(&self) -> String {
        self.state.lock().unwrap().status.clone()
    }
    pub fn key(settings: &EmbeddingSettings) -> String {
        hash(&format!(
            "e5-480-v1:{}:{}:{}:{}:{}:{}",
            settings.backend,
            settings.local_model_dir,
            settings.provider_id,
            settings.endpoint,
            settings.model,
            include_str!("model-manifest.json")
        ))
    }
    /// Initialization/download never blocks a task. Failures retry after the worker's backoff.
    pub fn ensure(&self, settings: &EmbeddingSettings) {
        let key = Self::key(settings);
        let mut s = self.state.lock().unwrap();
        if s.key == key {
            return;
        }
        *s = State {
            key: key.clone(),
            status: format!("{}: initializing", settings.backend),
            ..State::default()
        };
        if settings.backend != "local" {
            s.status = settings.backend.clone();
            return;
        }
        let this = self.clone();
        let settings = settings.clone();
        drop(s);
        tokio::spawn(async move {
            let result = this.local_dir(&settings).await;
            match result {
                Ok(dir) => {
                    let this2 = this.clone();
                    std::thread::Builder::new()
                        .name("polaris-embedding".into())
                        .spawn(move || match load_model(&dir) {
                            Ok(mut model) => {
                                let (qtx, qrx) = mpsc::channel();
                                let (btx, brx) = mpsc::channel();
                                {
                                    let mut s = this2.state.lock().unwrap();
                                    if s.key != key {
                                        return;
                                    }
                                    s.channels = Some(Channels {
                                        query: qtx,
                                        background: btx,
                                    });
                                    s.status =
                                        "local: ready (384 dimensions, CPU threads=2)".into();
                                }
                                loop {
                                    let req = match qrx.recv_timeout(Duration::from_millis(5)) {
                                        Ok(r) => r,
                                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                                        Err(_) => match brx.try_recv() {
                                            Ok(r) => r,
                                            Err(_) => continue,
                                        },
                                    };
                                    if req.answer.is_closed() {
                                        continue;
                                    }
                                    let res = encode(
                                        &mut model,
                                        req.texts,
                                        req.query,
                                        if req.query { None } else { Some(&qrx) },
                                    );
                                    let _ = req.answer.send(res);
                                }
                            }
                            Err(_) => this2.failed(&key, "model initialization failed"),
                        })
                        .expect("embedding worker thread");
                }
                Err(error) => this.failed(&key,if error.contains("range") {"model range download failed; completed ranges retained"}else if error.contains("checksum") {"model checksum verification failed"}else {"model download failed; partial download retained, keyword recall remains available"}),
            }
        });
    }
    fn failed(&self, key: &str, msg: &str) {
        let mut s = self.state.lock().unwrap();
        if s.key == key {
            s.status = msg.into();
            s.channels = None;
        }
    }
    pub fn retry(&self, settings: &EmbeddingSettings) {
        let key = Self::key(settings);
        let mut s = self.state.lock().unwrap();
        if s.key == key && s.channels.is_none() && s.status.contains("failed") {
            s.key.clear();
        }
        drop(s);
        self.ensure(settings);
    }
    async fn local_dir(&self, settings: &EmbeddingSettings) -> Result<PathBuf, String> {
        let manifest: Manifest =
            serde_json::from_str(include_str!("model-manifest.json")).map_err(|e| e.to_string())?;
        let custom = !settings.local_model_dir.is_empty();
        let dir = if custom {
            PathBuf::from(&settings.local_model_dir)
        } else {
            self.home
                .join("models/multilingual-e5-small")
                .join(&manifest.revision)
        };
        // A custom directory uses the same pinned model; do not silently accept different spaces.
        for (file, expected) in &manifest.files {
            let path = dir.join(file);
            let verify = path.clone();
            let expected2 = expected.clone();
            if tokio::task::spawn_blocking(move || verify_file(&verify, &expected2))
                .await
                .map_err(|e| e.to_string())?
            {
                continue;
            }
            if custom {
                return Err(format!("invalid model file: {file}"));
            }
            {
                let mut s = self.state.lock().unwrap();
                s.status = format!("local: downloading {file}");
            }
            tokio::fs::create_dir_all(path.parent().unwrap())
                .await
                .map_err(|e| e.to_string())?;
            let tmp = path.with_extension("partial");
            let partial_check = tmp.clone();
            let expected_check = expected.clone();
            if tokio::task::spawn_blocking(move || verify_file(&partial_check, &expected_check))
                .await
                .map_err(|e| e.to_string())?
            {
                tokio::fs::rename(&tmp, &path)
                    .await
                    .map_err(|e| e.to_string())?;
                continue;
            }
            let offset = tokio::fs::metadata(&tmp)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            if let Some(total) = manifest
                .sizes
                .get(file)
                .filter(|size| **size > 64 * 1024 * 1024)
            {
                self.download_large(&manifest, file, &tmp, offset, *total)
                    .await?;
                let verify = tmp.clone();
                let checksum = expected.clone();
                if !tokio::task::spawn_blocking(move || verify_file(&verify, &checksum))
                    .await
                    .map_err(|e| e.to_string())?
                {
                    let _ = tokio::fs::remove_file(&tmp).await;
                    return Err("model checksum mismatch".into());
                }
                tokio::fs::rename(&tmp, &path)
                    .await
                    .map_err(|e| e.to_string())?;
                continue;
            }
            let download = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .timeout(Duration::from_secs(600))
                .build()
                .map_err(|e| e.to_string())?;
            let mut request = download.get(format!(
                "{}/{}/resolve/{}/{}",
                model_endpoint(),
                manifest.repo,
                manifest.revision,
                file
            ));
            if offset > 0 {
                request = request.header(reqwest::header::RANGE, format!("bytes={offset}-"));
            }
            let response = request
                .send()
                .await
                .map_err(|e| e.to_string())?
                .error_for_status()
                .map_err(|e| e.to_string())?;
            let append = offset > 0 && response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
            use tokio::io::AsyncWriteExt;
            let mut stream = response.bytes_stream();
            let mut output = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(&tmp)
                .await
                .map_err(|e| e.to_string())?;
            while let Some(chunk) = stream.next().await {
                output
                    .write_all(&chunk.map_err(|e| e.to_string())?)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            output.flush().await.map_err(|e| e.to_string())?;
            drop(output);
            let verify = tmp.clone();
            let expected2 = expected.clone();
            if !tokio::task::spawn_blocking(move || verify_file(&verify, &expected2))
                .await
                .map_err(|e| e.to_string())?
            {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err("model checksum mismatch".into());
            }
            tokio::fs::rename(tmp, path)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(dir)
    }
    async fn download_large(
        &self,
        manifest: &Manifest,
        file: &str,
        tmp: &Path,
        offset: u64,
        total: u64,
    ) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        if offset > total {
            tokio::fs::remove_file(tmp)
                .await
                .map_err(|e| e.to_string())?;
            return Err("invalid partial model".into());
        }
        const PART: u64 = 8 * 1024 * 1024;
        let ranges: Vec<_> = (offset..total)
            .step_by(PART as usize)
            .map(|start| (start, (start + PART - 1).min(total - 1)))
            .collect();
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| e.to_string())?;
        let pieces = futures_util::stream::iter(ranges.iter().copied().map(|(start, end)| {
            let path = tmp.with_extension(format!("part-{start}"));
            let client = client.clone();
            let url = format!(
                "{}/{}/resolve/{}/{}?download=true&polaris-part={start}",
                model_endpoint(),
                manifest.repo,
                manifest.revision,
                file
            );
            async move {
                let length = end - start + 1;
                if tokio::fs::metadata(&path)
                    .await
                    .is_ok_and(|m| m.len() == length)
                {
                    return Ok::<_, String>((start, path));
                }
                let response = client
                    .get(url)
                    .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?
                    .error_for_status()
                    .map_err(|e| e.to_string())?;
                let range = format!("bytes {start}-{end}/{total}");
                if response.status() != reqwest::StatusCode::PARTIAL_CONTENT
                    || response
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|s| s.to_str().ok())
                        != Some(range.as_str())
                {
                    return Err("model server did not honor range request".into());
                }
                let mut output = tokio::fs::File::create(&path)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut stream = response.bytes_stream();
                let mut written = 0;
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| e.to_string())?;
                    written += chunk.len() as u64;
                    output.write_all(&chunk).await.map_err(|e| e.to_string())?;
                }
                output.flush().await.map_err(|e| e.to_string())?;
                if written != length {
                    return Err("incomplete model range".into());
                }
                Ok((start, path))
            }
        }))
        .buffer_unordered(4);
        tokio::pin!(pieces);
        let mut completed = offset;
        let mut paths = Vec::new();
        while let Some(piece) = pieces.next().await {
            let (start, path) = piece?;
            completed += tokio::fs::metadata(&path)
                .await
                .map_err(|e| e.to_string())?
                .len();
            paths.push((start, path));
            self.state.lock().unwrap().status =
                format!("local: downloading {file} ({completed}/{total} bytes)");
        }
        paths.sort_by_key(|(start, _)| *start);
        let mut output = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(tmp)
            .await
            .map_err(|e| e.to_string())?;
        for (_, path) in paths {
            let mut input = tokio::fs::File::open(&path)
                .await
                .map_err(|e| e.to_string())?;
            tokio::io::copy(&mut input, &mut output)
                .await
                .map_err(|e| e.to_string())?;
            output.flush().await.map_err(|e| e.to_string())?;
            tokio::fs::remove_file(path)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    pub async fn embed(
        &self,
        settings: &EmbeddingSettings,
        texts: Vec<String>,
        query: bool,
    ) -> Result<Encoded, String> {
        self.ensure(settings);
        if settings.backend == "remote" {
            return self.remote(settings, texts).await.map(|(v, _)| v);
        }
        let key = hash(&texts.join("\0"));
        if query {
            if let Some(v) = self.state.lock().unwrap().cache.get(&key) {
                return Ok(vec![v.clone()]);
            }
        }
        let channels = self
            .state
            .lock()
            .unwrap()
            .channels
            .clone()
            .ok_or("local model not ready")?;
        let (tx, rx) = oneshot::channel();
        let req = Request {
            texts,
            query,
            answer: tx,
        };
        (if query {
            channels.query
        } else {
            channels.background
        })
        .send(req)
        .map_err(|_| "embedding worker closed")?;
        let res = rx.await.map_err(|_| "embedding request cancelled")??;
        if self.state.lock().unwrap().key != Self::key(settings) {
            return Err("embedding backend changed during request".into());
        }
        if query && res.len() == 1 {
            let mut s = self.state.lock().unwrap();
            if s.cache.len() >= 256 {
                s.cache.clear();
            }
            s.cache.insert(key, res[0].clone());
        }
        Ok(res)
    }
    pub async fn embed_billed(
        &self,
        settings: &EmbeddingSettings,
        texts: Vec<String>,
        query: bool,
    ) -> Result<(Encoded, u32), String> {
        if settings.backend == "remote" {
            self.ensure(settings);
            self.remote(settings, texts).await
        } else {
            self.embed(settings, texts, query).await.map(|v| (v, 0))
        }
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
        let mut state = self.state.lock().unwrap();
        if state.key != Self::key(s) {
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
fn verify_file(path: &Path, expected: &str) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut digest = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => digest.update(&buf[..n]),
            Err(_) => return false,
        }
    }
    format!("{:x}", digest.finalize()) == expected
}
fn load_model(dir: &Path) -> Result<TextEmbedding, String> {
    let read = |f: &str| std::fs::read(dir.join(f)).map_err(|e| e.to_string());
    let model = UserDefinedEmbeddingModel::new(
        read("onnx/model.onnx")?,
        TokenizerFiles {
            tokenizer_file: read("tokenizer.json")?,
            config_file: read("config.json")?,
            special_tokens_map_file: read("special_tokens_map.json")?,
            tokenizer_config_file: read("tokenizer_config.json")?,
        },
    )
    .with_pooling(Pooling::Mean);
    TextEmbedding::try_new_from_user_defined(
        model,
        InitOptionsUserDefined::new()
            .with_max_length(512)
            .with_intra_threads(2),
    )
    .map_err(|e| e.to_string())
}
fn encode(
    model: &mut TextEmbedding,
    texts: Vec<String>,
    query: bool,
    priority: Option<&mpsc::Receiver<Request>>,
) -> Result<Encoded, String> {
    let mut tokenizer = model.tokenizer.clone();
    tokenizer.with_truncation(None).map_err(|e| e.to_string())?;
    tokenizer.with_padding(None);
    let mut chunks = Vec::new();
    for text in texts {
        let encoded = tokenizer.encode(text, false).map_err(|e| e.to_string())?;
        let ids = encoded.get_ids();
        if ids.is_empty() {
            chunks.push(if query {
                "query: ".into()
            } else {
                "passage: ".into()
            });
            continue;
        }
        for ids in ids.chunks(480) {
            let decoded = tokenizer.decode(ids, true).map_err(|e| e.to_string())?;
            chunks.push(format!(
                "{}: {decoded}",
                if query { "query" } else { "passage" }
            ));
            if query {
                break;
            }
        }
    }
    let mut out = Vec::new();
    for batch in chunks.chunks(if query { 4 } else { 1 }) {
        if let Some(priority) = priority {
            while let Ok(request) = priority.try_recv() {
                if !request.answer.is_closed() {
                    let result = encode(model, request.texts, true, None);
                    let _ = request.answer.send(result);
                }
            }
        }
        out.extend(
            model
                .embed(batch, Some(4))
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(normalize)
                .collect::<Result<Encoded, String>>()?,
        );
    }
    Ok(out)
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

fn model_endpoint() -> String {
    std::env::var("HF_ENDPOINT")
        .unwrap_or_else(|_| "https://huggingface.co".into())
        .trim_end_matches('/')
        .into()
}
