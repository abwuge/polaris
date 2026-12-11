//! One CPU model per server; a dedicated thread gives query requests priority.
fn hash(text: &str) -> String { format!("{:x}", Sha256::digest(text.as_bytes())) }
use fastembed::{
    InitOptionsUserDefined, Pooling, TextEmbedding, TokenizerFiles, UserDefinedEmbeddingModel,
};
use futures_util::StreamExt;
#[derive(Clone, Default, PartialEq, Eq)]
pub struct LocalConfig { pub model_dir: String }
use std::sync::atomic::{AtomicU64, Ordering};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

type Encoded = Vec<Vec<f32>>;
struct Request {
    texts: Vec<String>,
    query: bool,
    answer: oneshot::Sender<Result<Encoded, String>>,
}
#[derive(Default)]
struct QueueState {
    query: VecDeque<Request>,
    background: VecDeque<Request>,
    closed: bool,
}
#[derive(Default)]
struct PriorityQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
}
impl PriorityQueue {
    fn push(&self, req: Request) -> Result<(), &'static str> {
        let mut q = self.state.lock().unwrap();
        if q.closed {
            return Err("embedding worker closed");
        }
        if req.query {
            q.query.push_back(req);
        } else {
            q.background.push_back(req);
        }
        self.ready.notify_one();
        Ok(())
    }
    fn pop_blocking(&self) -> Option<Request> {
        let mut q = self.state.lock().unwrap();
        loop {
            if let Some(req) = q.query.pop_front().or_else(|| q.background.pop_front()) {
                return Some(req);
            }
            if q.closed {
                return None;
            }
            q = self.ready.wait(q).unwrap();
        }
    }
    fn pop_query(&self) -> Option<Request> {
        self.state.lock().unwrap().query.pop_front()
    }
    fn close(&self) {
        let mut q = self.state.lock().unwrap();
        q.closed = true;
        self.ready.notify_all();
    }
}
#[derive(Default)]
struct State {
    key: String,
    status: String,
    queue: Option<Arc<PriorityQueue>>,
    generation: u64,
    init: Option<tokio::task::AbortHandle>,
}
#[derive(Clone)]
pub struct Embeddings {
    home: PathBuf,
    state: Arc<Mutex<State>>,
    next: Arc<AtomicU64>,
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
        Self { home, state: Arc::new(Mutex::new(State::default())), next: Arc::new(AtomicU64::new(1)) }
    }

    pub fn status(&self) -> String {
        self.state.lock().unwrap().status.clone()
    }
    pub fn key(settings: &LocalConfig) -> String {
        hash(&format!("e5-window-weighted-v2:{}:{}", settings.model_dir, include_str!("model-manifest.json")))
    }

    pub fn deactivate(&self) {
        let mut state = self.state.lock().unwrap();
        if let Some(init) = state.init.take() { init.abort(); }
        if let Some(queue) = state.queue.take() { queue.close(); }
        *state = State::default();
    }
    /// Initialization/download never blocks a task. Failures retry after the worker's backoff.
    pub fn ensure(&self, settings: &LocalConfig) {
        let key = Self::key(settings);
        let mut s = self.state.lock().unwrap();
        if s.key == key {
            return;
        }
        if let Some(init) = s.init.take() { init.abort(); }
        if let Some(queue) = s.queue.take() { queue.close(); }
        let generation = self.next.fetch_add(1, Ordering::Relaxed);
        *s = State {
            key: key.clone(),
            generation,
            status: "initializing".into(),
            ..State::default()
        };
        let this = self.clone();
        let settings = settings.clone();
        drop(s);
        let init = tokio::spawn(async move {
            let result = this.local_dir(&settings, generation).await;
            match result {
                Ok(dir) => {
                    let this2 = this.clone();
                    std::thread::Builder::new()
                        .name("polaris-embedding".into())
                        .spawn(move || match load_model(&dir) {
                            Ok(mut model) => {
                                let queue = Arc::new(PriorityQueue::default());
                                {
                                    let mut s = this2.state.lock().unwrap();
                                    if s.generation != generation {
                                        return;
                                    }
                                    s.queue = Some(queue.clone());
                                    s.status =
                                        "local: ready (384 dimensions, CPU threads=2)".into();
                                }
                                while let Some(req) = queue.pop_blocking() {
                                    if req.answer.is_closed() {
                                        continue;
                                    }
                                    let res = encode(
                                        &mut model,
                                        req.texts,
                                        req.query,
                                        if req.query { None } else { Some(&queue) },
                                    );
                                    let _ = req.answer.send(res);
                                }
                            }
                            Err(_) => this2.failed(generation, "model initialization failed"),
                        })
                        .expect("embedding worker thread");
                }
                Err(error) => this.failed(generation,if error.contains("range") {"model range download failed; completed ranges retained"}else if error.contains("checksum") {"model checksum verification failed"}else {"model download failed; partial download retained, keyword recall remains available"}),
            }
        });
        let mut state = self.state.lock().unwrap();
        if state.generation == generation { state.init = Some(init.abort_handle()); }
        else { init.abort(); }
    }
    fn failed(&self, generation: u64, msg: &str) {
        let mut s = self.state.lock().unwrap();
        if s.generation == generation {
            s.status = msg.into();
            if let Some(queue) = s.queue.take() { queue.close(); }
        }
    }
    pub fn retry(&self, settings: &LocalConfig) {
        let key = Self::key(settings);
        let mut s = self.state.lock().unwrap();
        if s.key == key && s.queue.is_none() && s.status.contains("failed") {
            s.key.clear();
        }
        drop(s);
        self.ensure(settings);
    }
    async fn local_dir(&self, settings: &LocalConfig, generation: u64) -> Result<PathBuf, String> {
        let manifest: Manifest =
            serde_json::from_str(include_str!("model-manifest.json")).map_err(|e| e.to_string())?;
        let custom = !settings.model_dir.is_empty();
        let dir = if custom {
            PathBuf::from(&settings.model_dir)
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
                if s.generation != generation { return Err("initialization cancelled".into()); }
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
                self.download_large(&manifest, file, &tmp, offset, *total, generation)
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
        generation: u64,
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
            let mut state = self.state.lock().unwrap();
            if state.generation != generation { return Err("initialization cancelled".into()); }
            state.status = format!("local: downloading {file} ({completed}/{total} bytes)");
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
        settings: &LocalConfig,
        texts: Vec<String>,
        query: bool,
    ) -> Result<Encoded, String> {
        self.ensure(settings);
        let (generation, queue) = {
            let state = self.state.lock().unwrap();
            (state.generation, state.queue.clone().ok_or("local model not ready")?)
        };
        let (tx, rx) = oneshot::channel();
        let req = Request {
            texts,
            query,
            answer: tx,
        };
        queue.push(req)?;
        let res = rx.await.map_err(|_| "embedding request cancelled")??;
        if self.state.lock().unwrap().generation != generation {
            return Err("embedding model changed during request".into());
        }
        Ok(res)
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
    let config = read("config.json")?;
    let metadata: serde_json::Value = serde_json::from_slice(&config).map_err(|e| e.to_string())?;
    let model_window = metadata["max_position_embeddings"].as_u64()
        .and_then(|n| usize::try_from(n).ok()).filter(|&n| n > 0)
        .ok_or("invalid model position window")?;
    let model = UserDefinedEmbeddingModel::new(
        read("onnx/model.onnx")?,
        TokenizerFiles {
            tokenizer_file: read("tokenizer.json")?,
            config_file: config,
            special_tokens_map_file: read("special_tokens_map.json")?,
            tokenizer_config_file: read("tokenizer_config.json")?,
        },
    )
    .with_pooling(Pooling::Mean);
    TextEmbedding::try_new_from_user_defined(
        model,
        InitOptionsUserDefined::new()
            .with_max_length(model_window)
            .with_intra_threads(2),
    )
    .map_err(|e| e.to_string())
}
fn encode(
    model: &mut TextEmbedding,
    texts: Vec<String>,
    query: bool,
    priority: Option<&PriorityQueue>,
) -> Result<Encoded, String> {
    let mut tokenizer = model.tokenizer.clone();
    // Fastembed has already intersected the tokenizer's declared maximum
    // length with the position-embedding window of this verified model.
    let window = tokenizer.get_truncation().ok_or("model has no token window")?.max_length;
    tokenizer.with_truncation(None).map_err(|e| e.to_string())?;
    tokenizer.with_padding(None);
    let prefix = if query { "query: " } else { "passage: " };
    let overhead = tokenizer.encode(prefix, true).map_err(|e| e.to_string())?.len();
    let capacity = window.checked_sub(overhead).filter(|&n| n > 0)
        .ok_or("embedding prefix exceeds model window")?;

    let mut chunks = Vec::new();
    let mut groups = Vec::with_capacity(texts.len());
    for text in texts {
        let first = chunks.len();
        let encoded = tokenizer.encode(text, false).map_err(|e| e.to_string())?;
        let mut ids = encoded.get_ids();
        if ids.is_empty() {
            chunks.push((prefix.to_owned(), 0));
        }
        while !ids.is_empty() {
            let mut take = ids.len().min(capacity);
            // Keep the original decode/encode normalization for short inputs.
            // Re-encoding a slice can expand it, especially next to a boundary.
            // Check exactly what ONNX receives, including its special tokens.
            loop {
                let decoded = tokenizer.decode(&ids[..take], true).map_err(|e| e.to_string())?;
                let input = format!("{prefix}{decoded}");
                let actual = tokenizer.encode(input.as_str(), true).map_err(|e| e.to_string())?.len();
                if actual <= window {
                    chunks.push((input, actual.saturating_sub(overhead)));
                    break;
                }
                if take == 1 { return Err("one encoded token cannot fit the model window".into()); }
                take = take.saturating_sub(actual - window).max(1);
            }
            ids = &ids[take..];
        }
        groups.push(first..chunks.len());
    }
    let mut vectors = Vec::with_capacity(chunks.len());
    for batch in chunks.chunks(if query { 4 } else { 1 }) {
        if let Some(priority) = priority {
            while let Some(request) = priority.pop_query() {
                if !request.answer.is_closed() {
                    let result = encode(model, request.texts, true, None);
                    let _ = request.answer.send(result);
                }
            }
        }
        let inputs: Vec<_> = batch.iter().map(|(text, _)| text.as_str()).collect();
        let output = model.embed(inputs, Some(4)).map_err(|e| e.to_string())?;
        if output.len() != batch.len() { return Err("embedding model returned the wrong batch length".into()); }
        vectors.extend(output);
    }
    if !query { return Ok(vectors); }
    let mut iter = vectors.into_iter();
    let mut result = Vec::with_capacity(groups.len());
    for group in groups {
        let weights = chunks[group].iter().map(|(_, tokens)| *tokens);
        result.push(query_vector(&mut iter, weights)?);
    }
    Ok(result)
}

/// Produce exactly one vector per logical query even when the model itself
/// requires several calls. Padding, special tokens and repeated prefixes
/// do not give a short tail the same vote as a full window.
fn query_vector(
    vectors: &mut impl Iterator<Item = Vec<f32>>,
    mut weights: impl ExactSizeIterator<Item = usize>,
) -> Result<Vec<f32>, String> {
    let first = vectors.next().ok_or("missing query embedding")?;
    let weight = weights.next().ok_or("missing query segment")?;
    if weights.len() == 0 { return Ok(first); }
    let mut sum: Vec<_> = first.iter().map(|v| *v * weight as f32).collect();
    let mut has_content = weight != 0;
    for weight in weights {
        let next = vectors.next().ok_or("missing query embedding")?;
        if next.len() != sum.len() { return Err("inconsistent embedding dimensions".into()); }
        for (total, value) in sum.iter_mut().zip(next) { *total += weight as f32 * value; }
        has_content |= weight != 0;
    }
    if !has_content { return Ok(first); }
    polaris_plugin_sdk::embedding::normalize(sum)
}

fn model_endpoint() -> String {
    std::env::var("HF_ENDPOINT")
        .unwrap_or_else(|_| "https://huggingface.co".into())
        .trim_end_matches('/')
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn logical_queries_weight_the_tail_and_preserve_batch_alignment() {
        let mut vectors = vec![vec![1.,0.],vec![0.,1.],vec![0.12345,0.87654]].into_iter();
        let merged = query_vector(&mut vectors, [3,4].into_iter()).unwrap();
        assert!((merged[0] - 0.6).abs() < 1e-6 && (merged[1] - 0.8).abs() < 1e-6);
        assert_eq!(query_vector(&mut vectors,[1].into_iter()).unwrap(), [0.12345,0.87654]);
        assert!(vectors.next().is_none());
        let mut empty = vec![vec![1.,0.],vec![1.,0.]].into_iter();
        assert_eq!(query_vector(&mut empty,[0,0].into_iter()).unwrap(),[1.,0.]);
    }
}
