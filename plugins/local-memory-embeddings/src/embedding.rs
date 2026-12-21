//! Pinned model assets and one priority encoder owned by a disposable process.
fn hash(text: &str) -> String { format!("{:x}", Sha256::digest(text.as_bytes())) }
use fastembed::{
    EmbeddingModel, InitOptionsUserDefined, Pooling, TextEmbedding, TextInitOptions, TokenizerFiles, UserDefinedEmbeddingModel,
};
use futures_util::StreamExt;
use polaris_plugin_sdk::plugin_io::PluginConfiguration;
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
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

const PLUGIN: &str = include_str!("../plugin.json");

impl Default for LocalConfig {
    fn default() -> Self {
        let settings = PluginConfiguration::defaults(PLUGIN).expect("embedded plugin manifest");
        Self::parse(&settings).expect("valid embedded plugin settings")
    }
}

impl LocalConfig {
    pub fn parse(settings: &std::collections::BTreeMap<String, String>) -> Result<Self, String> {
        PluginConfiguration::decode(PLUGIN, settings).map_err(|error| error.to_string())
    }
}
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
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
    startup_cleaned: Arc<AtomicBool>,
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
        Self {
            home,
            state: Arc::new(Mutex::new(State::default())),
            next: Arc::new(AtomicU64::new(1)),
            changed: watch::channel(()).0,
            startup_cleaned: Arc::new(AtomicBool::new(false)),
        }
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
        if !custom && dir.exists() {
            let sweep_dir = dir.clone();
            let sweep_parts = !self.startup_cleaned.swap(true, Ordering::SeqCst);
            let _ = tokio::task::spawn_blocking(move || {
                cleanup_stale_artifacts(&sweep_dir, sweep_parts);
            })
            .await;
        }
        let mut download_client: Option<(reqwest::Client, String)> = None;
        // A custom directory uses the same pinned model; do not silently accept different spaces.
        for (file, expected) in &manifest.files {
            let path = dir.join(file);
            let verify = path.clone();
            let expected2 = expected.clone();
            if tokio::task::spawn_blocking(move || verify_file(&verify, &expected2))
                .await
                .map_err(|e| e.to_string())?
            {
                if !custom {
                    let cleanup_path = path.clone();
                    let _ = tokio::task::spawn_blocking(move || cleanup_file_parts(&cleanup_path)).await;
                }
                continue;
            }
            if custom {
                return Err(format!("invalid model file: {file}"));
            }
            let expected_size = manifest
                .sizes
                .get(file)
                .copied()
                .ok_or_else(|| format!("missing expected size for {file}"))?;
            {
                let mut s = self.state.lock().unwrap();
                if s.generation != generation {
                    return Err("initialization cancelled".into());
                }
                s.status = format!("local: downloading {file}");
            }
            tokio::fs::create_dir_all(path.parent().unwrap())
                .await
                .map_err(|e| e.to_string())?;
            let (client, endpoint) = match &download_client {
                Some(pair) => pair,
                None => {
                    let endpoint = model_endpoint()?;
                    let client = build_download_client(settings)?;
                    download_client.insert((client, endpoint))
                }
            };
            let result = if expected_size > settings.large_download_threshold_mib * 1024 * 1024 {
                self.download_large(
                    client,
                    endpoint,
                    &manifest,
                    file,
                    &path,
                    expected_size,
                    expected,
                    settings.download_range_mib * 1024 * 1024,
                    settings.download_concurrency,
                    generation,
                )
                .await
            } else {
                let url = format!(
                    "{}/{}/resolve/{}/{}",
                    endpoint, manifest.repo, manifest.revision, file
                );
                download_single_stream(client, &url, &path, expected_size, expected).await
            };
            if let Err(err) = result {
                if err.contains("checksum") {
                    let sweep_dir = dir.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        cleanup_stale_artifacts(&sweep_dir, true);
                    })
                    .await;
                }
                return Err(err);
            }
        }
        Ok(dir)
    }
    #[allow(clippy::too_many_arguments)]
    async fn download_large(
        &self,
        client: &reqwest::Client,
        endpoint: &str,
        manifest: &Manifest,
        file: &str,
        path: &Path,
        total: u64,
        expected_sha256: &str,
        part_size: u64,
        concurrency: usize,
        generation: u64,
    ) -> Result<(), String> {
        let on_progress = |completed: u64| -> Result<(), String> {
            let mut state = self.state.lock().unwrap();
            if state.generation != generation {
                return Err("initialization cancelled".into());
            }
            state.status = format!("local: downloading {file} ({completed}/{total} bytes)");
            Ok(())
        };
        download_large_file(
            client,
            endpoint,
            &manifest.repo,
            &manifest.revision,
            file,
            path,
            total,
            expected_sha256,
            part_size,
            concurrency,
            on_progress,
        )
        .await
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
// FastEmbed's pinned text model has a file-backed loader for cached assets.
// Build only temporary hard links to the already verified files; don't copy
// the ONNX weights or replace the download/verification path.
fn fastembed_snapshot(dir: &Path) -> std::io::Result<tempfile::TempDir> {
    use std::fs;
    let manifest: Manifest = serde_json::from_str(include_str!("model-manifest.json"))?;
    let cache = tempfile::Builder::new().prefix(".encoder-").tempdir_in(dir)?;
    let repo = cache.path().join(format!("models--{}", manifest.repo.replace('/', "--")));
    let snapshot = repo.join("snapshots").join(&manifest.revision);
    for name in manifest.files.keys() {
        let entry = snapshot.join(name);
        fs::create_dir_all(entry.parent().expect("model assets have a parent"))?;
        fs::hard_link(dir.join(name).canonicalize()?, entry)?;
    }
    let refs = repo.join("refs");
    fs::create_dir_all(&refs)?;
    fs::write(refs.join("main"), manifest.revision)?;
    Ok(cache)
}

fn load_model(dir: &Path, settings: &LocalConfig) -> Result<TextEmbedding, String> {
    let read = |f: &str| std::fs::read(dir.join(f)).map_err(|e| e.to_string());
    let config = read("config.json")?;
    let metadata: serde_json::Value = serde_json::from_slice(&config).map_err(|e| e.to_string())?;
    let model_window = metadata["max_position_embeddings"].as_u64()
        .and_then(|n| usize::try_from(n).ok()).filter(|&n| n > 0)
        .ok_or("invalid model position window")?;
    if let Ok(cache) = fastembed_snapshot(dir) {
        // The disposable encoder pins Hub access to the local cache. All five
        // files are verified by Assets before initializing this subprocess.
        let local = TextInitOptions::new(EmbeddingModel::MultilingualE5Small)
            .with_cache_dir(cache.path().to_owned())
            .with_show_download_progress(false)
            .with_max_length(model_window)
            .with_intra_threads(settings.cpu_threads);
        if let Ok(model) = TextEmbedding::try_new(local) {
            return Ok(model);
        }
    }
    // Custom directories may be read-only or on a filesystem without links.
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

fn validate_model_endpoint(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("invalid HF_ENDPOINT URL: {e}"))?;
    if url.scheme() != "https" {
        return Err(format!(
            "HF_ENDPOINT must use https:// scheme (got {})",
            url.scheme()
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("HF_ENDPOINT must not include credentials".into());
    }
    if url.host_str().is_none() {
        return Err("HF_ENDPOINT is missing host".into());
    }
    Ok(trimmed.to_owned())
}

fn model_endpoint() -> Result<String, String> {
    let raw = std::env::var("HF_ENDPOINT").unwrap_or_else(|_| "https://huggingface.co".into());
    validate_model_endpoint(&raw)
}

fn build_download_client(settings: &LocalConfig) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(settings.connect_timeout_secs))
        .timeout(Duration::from_secs(settings.download_timeout_secs))
        .build()
        .map_err(|e| e.to_string())
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start: u64 = start.parse().ok()?;
    let end: u64 = end.parse().ok()?;
    let total: u64 = total.parse().ok()?;
    if start <= end && end < total {
        Some((start, end, total))
    } else {
        None
    }
}

fn is_part_artifact(name: &str) -> bool {
    name.contains(".part-")
}

fn is_staging_artifact(name: &str) -> bool {
    name.starts_with(".staging-") && name.ends_with(".tmp")
}

fn cleanup_file_parts(path: &Path) {
    let Some(parent) = path.parent() else { return };
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { return };
    let part_prefix = format!("{stem}.part-");
    let partial_name = format!("{stem}.partial");
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(&part_prefix) || name == partial_name {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn cleanup_stale_artifacts(dir: &Path, sweep_parts: bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if meta.is_dir() {
            if name.starts_with(".encoder-") {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                cleanup_stale_artifacts(&path, sweep_parts);
            }
        } else if meta.is_file() {
            if is_staging_artifact(&name) || (sweep_parts && is_part_artifact(&name)) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

async fn download_single_stream(
    client: &reqwest::Client,
    url: &str,
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let tmp = path.with_extension("partial");
    let partial_check = tmp.clone();
    let expected_check = expected_sha256.to_owned();
    if tokio::task::spawn_blocking(move || verify_file(&partial_check, &expected_check))
        .await
        .map_err(|e| e.to_string())?
    {
        tokio::fs::rename(&tmp, path)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let mut offset = tokio::fs::metadata(&tmp)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    // Corrupted partial at or beyond expected size can never resume cleanly; reset immediately.
    if offset >= expected_size && offset > 0 {
        let _ = tokio::fs::remove_file(&tmp).await;
        offset = 0;
    }
    for attempt in 0..2 {
        let mut request = client.get(url);
        if offset > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={offset}-"));
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        if response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE
            && offset > 0
            && attempt == 0
        {
            let _ = tokio::fs::remove_file(&tmp).await;
            offset = 0;
            continue;
        }
        if response.status().is_redirection() {
            return Err("model download redirect refused".into());
        }
        let response = response.error_for_status().map_err(|e| e.to_string())?;
        let append = if offset > 0 && response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            let valid_range = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|s| s.to_str().ok())
                .and_then(parse_content_range)
                .is_some_and(|(start, _end, total)| start == offset && total == expected_size);
            if !valid_range {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err("model server returned invalid Content-Range for resume".into());
            }
            true
        } else if response.status() == reqwest::StatusCode::OK {
            offset = 0;
            false
        } else {
            return Err(format!("unexpected model download HTTP status {}", response.status()));
        };
        if response
            .content_length()
            .is_some_and(|cl| offset.saturating_add(cl) > expected_size)
        {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(format!(
                "model download exceeds expected size ({expected_size} bytes)"
            ));
        }
        let mut stream = response.bytes_stream();
        let mut output = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&tmp)
            .await
            .map_err(|e| e.to_string())?;
        let mut written = offset;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            written = written.saturating_add(chunk.len() as u64);
            if written > expected_size {
                drop(output);
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(format!(
                    "model download exceeded expected size ({expected_size} bytes)"
                ));
            }
            output.write_all(&chunk).await.map_err(|e| e.to_string())?;
        }
        output.flush().await.map_err(|e| e.to_string())?;
        drop(output);
        let verify = tmp.clone();
        let expected2 = expected_sha256.to_owned();
        if !tokio::task::spawn_blocking(move || verify_file(&verify, &expected2))
            .await
            .map_err(|e| e.to_string())?
        {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err("model checksum mismatch".into());
        }
        tokio::fs::rename(&tmp, path)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    Err("model download failed after range reset".into())
}

#[allow(clippy::too_many_arguments)]
async fn download_large_file<F>(
    client: &reqwest::Client,
    endpoint: &str,
    repo: &str,
    revision: &str,
    file: &str,
    path: &Path,
    total: u64,
    expected_sha256: &str,
    part_size: u64,
    concurrency: usize,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(u64) -> Result<(), String>,
{
    use tokio::io::AsyncWriteExt;
    if total == 0 || part_size == 0 {
        return Err("invalid large model size or range size".into());
    }
    // Always use 0-based fixed-offset ranges so parts never drift across retries.
    let ranges: Vec<_> = (0..total)
        .step_by(part_size as usize)
        .map(|start| (start, start.saturating_add(part_size - 1).min(total - 1)))
        .collect();
    let pieces = futures_util::stream::iter(ranges.iter().copied().map(|(start, end)| {
        let part_path = path.with_extension(format!("part-{start}"));
        let client = client.clone();
        let url = format!(
            "{}/{}/resolve/{}/{}?download=true&polaris-part={start}",
            endpoint, repo, revision, file
        );
        async move {
            let length = end - start + 1;
            if let Ok(meta) = tokio::fs::metadata(&part_path).await {
                if meta.len() == length {
                    return Ok::<_, String>((start, part_path));
                }
                let _ = tokio::fs::remove_file(&part_path).await;
            }
            let response = client
                .get(url)
                .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if response.status().is_redirection() {
                return Err("model download redirect refused".into());
            }
            let response = response.error_for_status().map_err(|e| e.to_string())?;
            let expected_range = format!("bytes {start}-{end}/{total}");
            if response.status() != reqwest::StatusCode::PARTIAL_CONTENT
                || response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|s| s.to_str().ok())
                    != Some(expected_range.as_str())
            {
                return Err("model server did not honor range request".into());
            }
            if response.content_length().is_some_and(|cl| cl != length) {
                return Err("model range content-length mismatch".into());
            }
            let mut output = tokio::fs::File::create(&part_path)
                .await
                .map_err(|e| e.to_string())?;
            let mut stream = response.bytes_stream();
            let mut written = 0u64;
            while let Some(chunk) = stream.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(err) => {
                        drop(output);
                        let _ = tokio::fs::remove_file(&part_path).await;
                        return Err(err.to_string());
                    }
                };
                written = written.saturating_add(chunk.len() as u64);
                if written > length {
                    drop(output);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Err(format!("model range exceeded expected size ({length} bytes)"));
                }
                if let Err(err) = output.write_all(&chunk).await {
                    drop(output);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Err(err.to_string());
                }
            }
            output.flush().await.map_err(|e| e.to_string())?;
            drop(output);
            if written != length {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err("incomplete model range".into());
            }
            Ok((start, part_path))
        }
    }))
    .buffer_unordered(concurrency.max(1));
    tokio::pin!(pieces);
    let mut completed = 0u64;
    let mut paths = Vec::with_capacity(ranges.len());
    while let Some(piece) = pieces.next().await {
        let (start, part_path) = piece?;
        completed = completed.saturating_add(
            tokio::fs::metadata(&part_path)
                .await
                .map_err(|e| e.to_string())?
                .len(),
        );
        paths.push((start, part_path));
        on_progress(completed)?;
    }
    paths.sort_by_key(|(start, _)| *start);

    // Assemble all verified 0-based parts into an independent staging file, verify SHA-256,
    // then atomically persist over the destination path.
    let target = path.to_path_buf();
    let expected = expected_sha256.to_owned();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        use std::io::{Read, Write};
        let parent = target
            .parent()
            .ok_or_else(|| "missing target parent directory".to_owned())?;
        let mut staging = tempfile::Builder::new()
            .prefix(".staging-")
            .suffix(".tmp")
            .tempfile_in(parent)
            .map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut assembled = 0u64;
        for (_, part_path) in &paths {
            let mut input = std::fs::File::open(part_path).map_err(|e| e.to_string())?;
            loop {
                let n = input.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                assembled = assembled.saturating_add(n as u64);
                if assembled > total {
                    cleanup_file_parts(&target);
                    return Err("assembled model exceeded expected size".into());
                }
                hasher.update(&buf[..n]);
                staging.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            }
        }
        staging.flush().map_err(|e| e.to_string())?;
        let actual_hash = format!("{:x}", hasher.finalize());
        if assembled != total || actual_hash != expected {
            drop(staging);
            cleanup_file_parts(&target);
            return Err("model checksum mismatch".into());
        }
        staging
            .as_file()
            .sync_all()
            .map_err(|e| e.to_string())?;
        staging
            .persist(&target)
            .map_err(|e| e.error.to_string())?;
        cleanup_file_parts(&target);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_defaults_parse_and_invalid_resource_settings_are_rejected() {
        let settings = PluginConfiguration::defaults(PLUGIN).unwrap();
        let parsed = LocalConfig::parse(&settings).unwrap();
        assert!(parsed == LocalConfig::default());
        for key in ["cpu-threads", "query-batch-size", "background-batch-size",
            "download-concurrency", "download-range-mib", "large-download-threshold-mib",
            "connect-timeout-secs", "download-timeout-secs"] {
            let mut invalid = settings.clone();
            invalid.insert(key.into(), "0".into());
            assert!(LocalConfig::parse(&invalid).is_err(), "{key}");
        }
        for key in ["cpu-threads", "query-batch-size", "download-concurrency", "idle-unload-secs"] {
            let mut invalid = settings.clone();
            invalid.insert(key.into(), "999999999".into());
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

    fn sha256_hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn loopback_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    async fn read_http_request(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn validate_model_endpoint_requires_https_without_credentials() {
        assert_eq!(
            validate_model_endpoint("https://huggingface.co/").unwrap(),
            "https://huggingface.co"
        );
        assert_eq!(
            validate_model_endpoint("  https://hf-mirror.com  ").unwrap(),
            "https://hf-mirror.com"
        );
        for bad in [
            "http://huggingface.co",
            "http://127.0.0.1:8080",
            "file:///etc/passwd",
            "ftp://example.com",
            "https://user:pass@huggingface.co",
            "not-a-url",
        ] {
            assert!(validate_model_endpoint(bad).is_err(), "expected rejection for {bad}");
        }
    }

    #[tokio::test]
    async fn production_download_client_rejects_plain_http_and_disables_redirects() {
        let client = build_download_client(&LocalConfig::default()).unwrap();
        assert!(client.get("http://127.0.0.1:1/test").send().await.is_err());

        // Verify redirects are refused (Policy::none).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            if let Ok((mut s, _)) = listener.accept().await {
                let _ = read_http_request(&mut s).await;
                let _ = s
                    .write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("model.bin");
        let err = download_single_stream(
            &loopback_client(),
            &format!("http://{addr}/model.bin"),
            &target,
            4,
            &sha256_hex(b"test"),
        )
        .await
        .unwrap_err();
        assert!(err.contains("redirect"));
        srv.abort();
    }

    #[tokio::test]
    async fn single_stream_enforces_hard_byte_limit_and_deletes_temp_file() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            if let Ok((mut s, _)) = listener.accept().await {
                let _ = read_http_request(&mut s).await;
                // Chunked transfer without Content-Length streaming more bytes than expected (4).
                let resp = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n10\r\n0123456789abcdef\r\n0\r\n\r\n";
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("small.bin");
        let err = download_single_stream(
            &loopback_client(),
            &format!("http://{addr}/small.bin"),
            &target,
            4,
            &sha256_hex(b"0123"),
        )
        .await
        .unwrap_err();
        assert!(err.contains("exceeded expected size"));
        assert!(!target.exists());
        assert!(!target.with_extension("partial").exists());
        srv.abort();
    }

    #[tokio::test]
    async fn single_stream_validates_206_content_range_and_recovers_from_oversized_or_416() {
        use tokio::io::AsyncWriteExt;
        let payload = b"0123456789";
        let expected_hash = sha256_hex(payload);

        // Case 1: oversized corrupted .partial (>= expected_size) is deleted and redownloaded from 0.
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut s).await;
                assert!(!req.to_ascii_lowercase().contains("range:"), "must reset instead of sending Range");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    std::str::from_utf8(payload).unwrap()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("f.bin");
            std::fs::write(target.with_extension("partial"), b"corrupt-longer-than-expected").unwrap();
            download_single_stream(
                &loopback_client(),
                &format!("http://{addr}/f.bin"),
                &target,
                payload.len() as u64,
                &expected_hash,
            )
            .await
            .unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), payload);
            srv.await.unwrap();
        }

        // Case 2: HTTP 416 triggers deleting corrupt .partial and automatic redownload from 0.
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                // Request 1: returns 416
                let (mut s1, _) = listener.accept().await.unwrap();
                let req1 = read_http_request(&mut s1).await;
                assert!(req1.to_ascii_lowercase().contains("range: bytes=4-"));
                let _ = s1
                    .write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                drop(s1);
                // Request 2: fresh full download without Range
                let (mut s2, _) = listener.accept().await.unwrap();
                let req2 = read_http_request(&mut s2).await;
                assert!(!req2.to_ascii_lowercase().contains("range:"));
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    std::str::from_utf8(payload).unwrap()
                );
                let _ = s2.write_all(resp.as_bytes()).await;
            });
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("f.bin");
            std::fs::write(target.with_extension("partial"), b"bad!").unwrap();
            download_single_stream(
                &loopback_client(),
                &format!("http://{addr}/f.bin"),
                &target,
                payload.len() as u64,
                &expected_hash,
            )
            .await
            .unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), payload);
            srv.await.unwrap();
        }

        // Case 3: 206 with mismatched Content-Range start is rejected and .partial removed.
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let _ = read_http_request(&mut s).await;
                let resp = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/10\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789";
                let _ = s.write_all(resp.as_bytes()).await;
            });
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("f.bin");
            std::fs::write(target.with_extension("partial"), b"0123").unwrap();
            let err = download_single_stream(
                &loopback_client(),
                &format!("http://{addr}/f.bin"),
                &target,
                payload.len() as u64,
                &expected_hash,
            )
            .await
            .unwrap_err();
            assert!(err.contains("Content-Range"));
            assert!(!target.with_extension("partial").exists());
            srv.await.unwrap();
        }

        // Case 4: 206 with exact matching Content-Range start resumes cleanly.
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut s).await;
                assert!(req.to_ascii_lowercase().contains("range: bytes=4-"));
                let resp = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-9/10\r\nContent-Length: 6\r\nConnection: close\r\n\r\n456789";
                let _ = s.write_all(resp.as_bytes()).await;
            });
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("f.bin");
            std::fs::write(target.with_extension("partial"), b"0123").unwrap();
            download_single_stream(
                &loopback_client(),
                &format!("http://{addr}/f.bin"),
                &target,
                payload.len() as u64,
                &expected_hash,
            )
            .await
            .unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), payload);
            assert!(!target.with_extension("partial").exists());
            srv.await.unwrap();
        }
    }

    #[tokio::test]
    async fn download_large_uses_zero_based_parts_staging_atomic_replace_and_enforces_chunk_cap() {
        use tokio::io::AsyncWriteExt;
        let payload = b"abcdefghij"; // 10 bytes, part_size = 4 -> [0..=3], [4..=7], [8..=9]
        let expected_hash = sha256_hex(payload);

        // Happy path: 0-based fixed ranges assembled via independent staging file and parts cleaned.
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                for _ in 0..3 {
                    let (mut s, _) = listener.accept().await.unwrap();
                    let req = read_http_request(&mut s).await;
                    let range_line = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .unwrap();
                    let spec = range_line.split_once('=').unwrap().1.trim();
                    let (start_s, end_s) = spec.split_once('-').unwrap();
                    let start: usize = start_s.parse().unwrap();
                    let end: usize = end_s.parse().unwrap();
                    let slice = &payload[start..=end];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        slice.len(),
                        std::str::from_utf8(slice).unwrap()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            });

            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("model.onnx");
            download_large_file(
                &loopback_client(),
                &format!("http://{addr}"),
                "repo",
                "rev",
                "model.onnx",
                &target,
                payload.len() as u64,
                &expected_hash,
                4,
                2,
                |_| Ok(()),
            )
            .await
            .unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), payload);
            // No .part-* or .staging-* artifacts remain.
            let entries: Vec<_> = std::fs::read_dir(tmp.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(entries, vec!["model.onnx"]);
            srv.await.unwrap();
        }

        // Chunk hard byte limit: server streams more than range length (chunked without Content-Length).
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                if let Ok((mut s, _)) = listener.accept().await {
                    let _ = read_http_request(&mut s).await;
                    let resp = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/10\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n8\r\n12345678\r\n0\r\n\r\n";
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            });

            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("model.onnx");
            let err = download_large_file(
                &loopback_client(),
                &format!("http://{addr}"),
                "repo",
                "rev",
                "model.onnx",
                &target,
                payload.len() as u64,
                &expected_hash,
                4,
                1,
                |_| Ok(()),
            )
            .await
            .unwrap_err();
            assert!(err.contains("exceeded expected size"));
            assert!(!target.exists());
            assert!(!target.with_extension("part-0").exists());
            srv.abort();
        }
    }

    #[test]
    fn cleanup_stale_artifacts_sweeps_parts_staging_and_encoder_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let onnx_dir = tmp.path().join("onnx");
        std::fs::create_dir_all(&onnx_dir).unwrap();
        let model_file = onnx_dir.join("model.onnx");
        std::fs::write(&model_file, b"verified-model").unwrap();
        let part_file = onnx_dir.join("model.part-0");
        std::fs::write(&part_file, b"stale-part").unwrap();
        let staging_file = onnx_dir.join(".staging-abc.tmp");
        std::fs::write(&staging_file, b"stale-staging").unwrap();
        let encoder_dir = tmp.path().join(".encoder-deadbeef");
        std::fs::create_dir_all(encoder_dir.join("nested")).unwrap();
        std::fs::hard_link(&model_file, encoder_dir.join("nested/model.onnx")).unwrap();

        cleanup_stale_artifacts(tmp.path(), true);

        assert!(model_file.exists(), "verified model file must be preserved");
        assert!(!part_file.exists(), "stale .part-* must be removed");
        assert!(!staging_file.exists(), "stale .staging-*.tmp must be removed");
        assert!(!encoder_dir.exists(), "stale .encoder-* hard-link dir must be removed");
    }
}
