//! Pinned model assets and one priority encoder owned by a disposable process.
fn hash(text: &str) -> String { format!("{:x}", Sha256::digest(text.as_bytes())) }
use fastembed::{
    InitOptionsUserDefined, Pooling, TextEmbedding, TokenizerFiles, UserDefinedEmbeddingModel,
};
use futures_util::StreamExt;
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LocalConfig {
    pub model_dir: String,
    pub cpu_threads: usize,
    pub query_batch_size: usize,
    pub background_batch_size: usize,
    pub idle_unload_secs: u64,
    pub download_concurrency: usize,
    pub download_range_mib: u64,
    pub large_download_threshold_mib: u64,
    pub connect_timeout_secs: u64,
    pub download_timeout_secs: u64,
}

impl Default for LocalConfig {
    fn default() -> Self {
        // The manifest is also the settings editor's source of defaults.
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        let settings = manifest["settings"].as_array().unwrap().iter()
            .map(|field| (
                field["id"].as_str().unwrap().to_owned(),
                field["default"].as_str().unwrap().to_owned(),
            ))
            .collect();
        Self::parse(&settings).expect("valid embedded plugin settings")
    }
}

impl LocalConfig {
    pub fn parse(settings: &std::collections::BTreeMap<String, String>) -> Result<Self, String> {
        let text = |key: &str| settings.get(key).ok_or_else(|| format!("missing {key} setting"));
        let number = |key: &str| text(key)?.parse::<u64>().map_err(|_| format!("{key} must be an integer"));
        let positive = |key: &str| {
            let n = number(key)?;
            if n == 0 { Err(format!("{key} must be positive")) } else { Ok(n) }
        };
        let size = |key: &str| usize::try_from(positive(key)?).map_err(|_| format!("{key} is too large"));
        let config = Self {
            model_dir: text("model-dir")?.clone(),
            cpu_threads: size("cpu-threads")?,
            query_batch_size: size("query-batch-size")?,
            background_batch_size: size("background-batch-size")?,
            idle_unload_secs: number("idle-unload-secs")?,
            download_concurrency: size("download-concurrency")?,
            download_range_mib: positive("download-range-mib")?,
            large_download_threshold_mib: positive("large-download-threshold-mib")?,
            connect_timeout_secs: positive("connect-timeout-secs")?,
            download_timeout_secs: positive("download-timeout-secs")?,
        };
        for (key, mib) in [
            ("download-range-mib", config.download_range_mib),
            ("large-download-threshold-mib", config.large_download_threshold_mib),
        ] {
            usize::try_from(mib.checked_mul(1024 * 1024).ok_or_else(|| format!("{key} is too large"))?)
                .map_err(|_| format!("{key} is too large"))?;
        }
        for (key, seconds) in [
            ("idle-unload-secs", config.idle_unload_secs),
            ("connect-timeout-secs", config.connect_timeout_secs),
            ("download-timeout-secs", config.download_timeout_secs),
        ] {
            if Instant::now().checked_add(Duration::from_secs(seconds)).is_none() {
                return Err(format!("{key} is too large"));
            }
        }
        Ok(config)
    }
}
use std::sync::atomic::{AtomicU64, Ordering};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};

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
            if q.closed { return None; }
            if let Some(req) = q.query.pop_front().or_else(|| q.background.pop_front()) {
                return Some(req);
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
        q.query.clear();
        q.background.clear();
        self.ready.notify_all();
    }
}
#[derive(PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}
impl FileStamp {
    fn read(path: &Path) -> Result<Self, String> {
        let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: metadata.len(), modified: metadata.modified().ok(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
        })
    }
}
struct VerifiedDir {
    path: PathBuf,
    files: Vec<(PathBuf, FileStamp)>,
}
impl VerifiedDir {
    fn new(path: PathBuf) -> Result<Self, String> {
        let manifest: Manifest = serde_json::from_str(include_str!("model-manifest.json")).map_err(|error| error.to_string())?;
        let files = manifest.files.keys().map(|file| {
            let file = path.join(file);
            FileStamp::read(&file).map(|stamp| (file, stamp))
        }).collect::<Result<_, _>>()?;
        Ok(Self { path, files })
    }
    fn unchanged(&self) -> bool {
        self.files.iter().all(|(path, old)| FileStamp::read(path).is_ok_and(|new| &new == old))
    }
}

#[derive(Default)]
struct State {
    key: String,
    status: String,
    dir: Option<VerifiedDir>,
    generation: u64,
    init: Option<tokio::task::AbortHandle>,
}
#[derive(Clone)]
pub struct Assets {
    home: PathBuf,
    state: Arc<Mutex<State>>,
    next: Arc<AtomicU64>,
    changed: watch::Sender<()>,
}
#[derive(Deserialize)]
struct Manifest {
    repo: String,
    revision: String,
    files: HashMap<String, String>,
    sizes: HashMap<String, u64>,
}
impl Assets {
    pub fn new(home: PathBuf) -> Self {
        Self { home, state: Arc::new(Mutex::new(State::default())), next: Arc::new(AtomicU64::new(1)), changed: watch::channel(()).0 }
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
        *state = State::default();
        self.changed.send_replace(());
    }
    /// Initialization/download never blocks a task. Failures retry after the worker's backoff.
    pub fn ensure(&self, settings: &LocalConfig) {
        let key = Self::key(settings);
        let mut s = self.state.lock().unwrap();
        if s.key == key {
            return;
        }
        if let Some(init) = s.init.take() { init.abort(); }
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
            let result = this.local_dir(&settings, generation).await.and_then(VerifiedDir::new);
            match result {
                Ok(dir) => {
                    let mut state = this.state.lock().unwrap();
                    if state.generation == generation {
                        state.dir = Some(dir);
                        state.status = "local: idle (model unloaded)".into();
                        this.changed.send_replace(());
                    }
                }
                Err(error) => this.failed(generation,
                    if !settings.model_dir.is_empty() {
                        "custom model directory is incomplete or checksum verification failed; keyword recall remains available"
                    } else if error.contains("range") {
                        "model range download failed; completed ranges retained"
                    } else if error.contains("checksum") {
                        "model checksum verification failed"
                    } else {
                        "model download failed; partial download retained, keyword recall remains available"
                    }),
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
            s.dir = None;
            self.changed.send_replace(());
        }
    }
    pub fn retry(&self, settings: &LocalConfig) {
        let key = Self::key(settings);
        let mut s = self.state.lock().unwrap();
        if s.key == key && s.dir.is_none() && s.status.contains("failed") {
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
                .filter(|size| **size > settings.large_download_threshold_mib * 1024 * 1024)
            {
                self.download_large(&manifest, file, &tmp, offset, *total, generation, settings)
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
                .connect_timeout(Duration::from_secs(settings.connect_timeout_secs))
                .timeout(Duration::from_secs(settings.download_timeout_secs))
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
    #[allow(clippy::too_many_arguments)]
    async fn download_large(
        &self,
        manifest: &Manifest,
        file: &str,
        tmp: &Path,
        offset: u64,
        total: u64,
        generation: u64,
        settings: &LocalConfig,
    ) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        if offset > total {
            tokio::fs::remove_file(tmp)
                .await
                .map_err(|e| e.to_string())?;
            return Err("invalid partial model".into());
        }
        let part = settings.download_range_mib * 1024 * 1024;
        let ranges: Vec<_> = (offset..total)
            .step_by(part as usize)
            .map(|start| (start, start.saturating_add(part - 1).min(total - 1)))
            .collect();
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(settings.connect_timeout_secs))
            .timeout(Duration::from_secs(settings.download_timeout_secs))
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
        .buffer_unordered(settings.download_concurrency);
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
    /// Wait for this exact asset generation. Cancellation/config changes wake
    /// waiters; normal maintenance observes status without loading ONNX.
    pub async fn ready(&self, settings: &LocalConfig) -> Result<PathBuf, String> {
        let mut changed = self.changed.subscribe();
        self.ensure(settings);
        let key = Self::key(settings);
        loop {
            let reverify = {
                let mut state = self.state.lock().unwrap();
                if state.key != key { return Err("embedding configuration changed".into()); }
                if let Some(dir) = &state.dir {
                    if dir.unchanged() { return Ok(dir.path.clone()); }
                    state.key.clear();
                    true
                } else {
                    if state.status.contains("failed") { return Err(state.status.clone()); }
                    false
                }
            };
            if reverify { self.ensure(settings); continue; }
            changed.changed().await.map_err(|_| "embedding initialization cancelled")?;
        }
    }
}

/// The parent terminates the owning process on idle. Dropping only TextEmbedding
/// does not reliably release ONNX allocator arenas on macOS.
pub struct Encoder {
    queue: Arc<PriorityQueue>,
}
impl Encoder {
    pub async fn new(dir: PathBuf, settings: LocalConfig) -> Result<Self, String> {
        let queue = Arc::new(PriorityQueue::default());
        let pending = queue.clone();
        let (initialized, ready) = oneshot::channel();
        std::thread::Builder::new().name("polaris-embedding".into()).spawn(move || {
            struct CloseQueue(Arc<PriorityQueue>);
            impl Drop for CloseQueue { fn drop(&mut self) { self.0.close(); } }
            let _close = CloseQueue(pending.clone());
            let mut model = match load_model(&dir, &settings) {
                Ok(model) => model,
                Err(error) => { let _ = initialized.send(Err(error)); return; }
            };
            if initialized.send(Ok(())).is_err() { return; }
            while let Some(req) = pending.pop_blocking() {
                if req.answer.is_closed() { continue; }
                let result = encode(
                    &mut model, req.texts, req.query,
                    if req.query { None } else { Some(&pending) }, &settings, &|| req.answer.is_closed(),
                );
                let _ = req.answer.send(result);
            }
        }).map_err(|error| error.to_string())?;
        ready.await.map_err(|_| "embedding initialization cancelled")??;
        Ok(Self { queue })
    }
    pub async fn embed(&self, texts: Vec<String>, query: bool) -> Result<Encoded, String> {
        let (answer, response) = oneshot::channel();
        self.queue.push(Request { texts, query, answer })?;
        response.await.map_err(|_| "embedding request cancelled")?
    }
}
impl Drop for Encoder {
    fn drop(&mut self) { self.queue.close(); }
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
fn load_model(dir: &Path, settings: &LocalConfig) -> Result<TextEmbedding, String> {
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
            .with_intra_threads(settings.cpu_threads),
    )
    .map_err(|e| e.to_string())
}
fn encode(
    model: &mut TextEmbedding,
    texts: Vec<String>,
    query: bool,
    priority: Option<&PriorityQueue>,
    settings: &LocalConfig,
    cancelled: &dyn Fn() -> bool,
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
        if cancelled() { return Err("embedding request cancelled".into()); }
        let first = chunks.len();
        let encoded = tokenizer.encode(text, false).map_err(|e| e.to_string())?;
        let mut ids = encoded.get_ids();
        if ids.is_empty() {
            chunks.push((prefix.to_owned(), 0));
        }
        while !ids.is_empty() {
            if cancelled() { return Err("embedding request cancelled".into()); }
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
    let batch_size = if query { settings.query_batch_size } else { settings.background_batch_size };
    for batch in chunks.chunks(batch_size) {
        if cancelled() { return Err("embedding request cancelled".into()); }
        if let Some(priority) = priority {
            while let Some(request) = priority.pop_query() {
                if !request.answer.is_closed() {
                    let result = encode(model, request.texts, true, None, settings, &|| request.answer.is_closed());
                    let _ = request.answer.send(result);
                }
            }
        }
        let inputs: Vec<_> = batch.iter().map(|(text, _)| text.as_str()).collect();
        let output = model.embed(inputs, Some(batch_size)).map_err(|e| e.to_string())?;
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
    fn manifest_defaults_parse_and_invalid_resource_settings_are_rejected() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        let settings: std::collections::BTreeMap<String, String> = manifest["settings"]
            .as_array().unwrap().iter()
            .map(|field| (field["id"].as_str().unwrap().to_owned(), field["default"].as_str().unwrap().to_owned()))
            .collect();
        let parsed = LocalConfig::parse(&settings).unwrap();
        assert!(parsed == LocalConfig::default());
        for key in ["cpu-threads", "query-batch-size", "background-batch-size",
            "download-concurrency", "download-range-mib", "large-download-threshold-mib",
            "connect-timeout-secs", "download-timeout-secs"] {
            let mut invalid = settings.clone();
            invalid.insert(key.into(), "0".into());
            assert!(LocalConfig::parse(&invalid).is_err(), "{key}");
        }
        let mut unlimited_idle = settings.clone();
        unlimited_idle.insert("idle-unload-secs".into(), "0".into());
        assert_eq!(LocalConfig::parse(&unlimited_idle).unwrap().idle_unload_secs, 0);
        let mut overflow = settings;
        overflow.insert("download-range-mib".into(), u64::MAX.to_string());
        assert!(LocalConfig::parse(&overflow).is_err());
    }

    fn request(query: bool) -> (Request, oneshot::Receiver<Result<Encoded, String>>) {
        let (answer, receiver) = oneshot::channel();
        (Request { texts: vec![], query, answer }, receiver)
    }

    #[test]
    fn queued_queries_preempt_background_requests() {
        let queue = PriorityQueue::default();
        let (background, _background_reply) = request(false);
        let (query, _query_reply) = request(true);
        queue.push(background).unwrap();
        queue.push(query).unwrap();
        assert!(queue.pop_blocking().unwrap().query);
        assert!(!queue.pop_blocking().unwrap().query);
    }

    #[test]
    fn closing_releases_pending_requests_instead_of_draining_obsolete_work() {
        let queue = PriorityQueue::default();
        let (first, mut first_reply) = request(false);
        let (second, mut second_reply) = request(true);
        queue.push(first).unwrap();
        queue.push(second).unwrap();
        queue.close();
        assert!(matches!(first_reply.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
        assert!(matches!(second_reply.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
        assert!(queue.pop_blocking().is_none());
        assert!(queue.push(request(true).0).is_err());
    }

    #[test]
    fn waiting_queue_wakes_for_requests_without_a_polling_timer() {
        let queue = Arc::new(PriorityQueue::default());
        let waiting = queue.clone();
        let thread = std::thread::spawn(move || waiting.pop_blocking());
        let (next, _reply) = request(true);
        queue.push(next).unwrap();
        assert!(thread.join().unwrap().unwrap().query);
    }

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
