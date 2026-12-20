//! Installed packages are independent processes. Only their manifests enter the host.
use polaris_plugin_sdk::{
    embedding::{EmbeddingProvider, WorkerEmbedding},
    plugin_io::{PluginConfiguration, TransportHost, Worker, VERSION},
    tool::{ToolProvider, ToolSpec, WorkerToolProvider},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{Read, Seek, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use polaris_protocol::{AgentUsageGroup, PluginInfo, PluginKind, PluginManifest};
use polaris_runtime::{
    llm::models::{ModelProvider, Models},
    memory::embedding::Embeddings,
    tools::ToolRegistry,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex, Notify};

use crate::model_plugin::AccountPlugin;

const MANIFEST: &str = "plugin.json";
const SETTINGS: &str = "settings.json";
const WEB: &str = "client.js";
pub(crate) const MAX_PACKAGE_BYTES: usize = 128 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_WEB_BYTES: usize = 1024 * 1024;

fn worker_name() -> &'static str {
    if cfg!(windows) {
        "worker.exe"
    } else {
        "worker"
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    enabled: bool,
    config: BTreeMap<String, String>,
}

pub(crate) struct PackageUpload {
    file: fs::File,
    bytes: usize,
    written: usize,
}

impl PackageUpload {
    pub fn begin(bytes: u32) -> Result<Self> {
        let bytes = bytes as usize;
        anyhow::ensure!(
            (1..=MAX_PACKAGE_BYTES).contains(&bytes),
            "ZIP 插件包超过 128 MB 或为空"
        );
        Ok(Self {
            file: tempfile::tempfile()?,
            bytes,
            written: 0,
        })
    }

    pub fn append(&mut self, encoded: &str) -> Result<()> {
        const CHUNK_BYTES: usize = 1024 * 1024;
        anyhow::ensure!(encoded.len() <= CHUNK_BYTES.div_ceil(3) * 4, "上传分段过大");
        let chunk = STANDARD.decode(encoded).context("上传分段无效")?;
        let next = self.written + chunk.len();
        anyhow::ensure!(
            !chunk.is_empty() && chunk.len() <= CHUNK_BYTES && next <= self.bytes,
            "上传大小与选中的文件不符"
        );
        self.file.write_all(&chunk)?;
        self.written = next;
        Ok(())
    }

    pub fn finish(self) -> Result<fs::File> {
        anyhow::ensure!(
            self.written == self.bytes,
            "插件包上传未完成，请重新选择 ZIP"
        );
        Ok(self.file)
    }
}

#[derive(Clone)]
struct Entry {
    manifest: PluginManifest,
    web_sha256: Option<String>,
    settings: Settings,
    worker: Option<Arc<Worker>>,
    tools: Vec<ToolSpec>,
    error: Option<String>,
}

#[derive(Clone)]
struct CachedAgentUsage {
    groups: Vec<AgentUsageGroup>,
    fetched_at: Instant,
    fetched_at_utc: DateTime<Utc>,
}

struct InFlightAgentUsage {
    id: u64,
    tx: watch::Sender<Option<std::result::Result<Vec<AgentUsageGroup>, String>>>,
}

#[derive(Default)]
struct AgentUsageCache {
    next_id: u64,
    generation: u64,
    cached: HashMap<String, CachedAgentUsage>,
    in_flight: HashMap<String, InFlightAgentUsage>,
}

fn reset_window_elapsed(
    groups: &[AgentUsageGroup],
    fetched_at_utc: DateTime<Utc>,
    now_utc: DateTime<Utc>,
) -> bool {
    groups.iter().flat_map(|group| &group.buckets).any(|bucket| {
        bucket
            .reset_time
            .is_some_and(|reset| fetched_at_utc < reset && reset <= now_utc)
    })
}

impl CachedAgentUsage {
    fn is_fresh(&self, max_age: Duration) -> bool {
        self.fetched_at.elapsed() <= max_age
            && !reset_window_elapsed(&self.groups, self.fetched_at_utc, Utc::now())
    }
}

pub struct Plugins {
    root: PathBuf,
    home: PathBuf,
    endpoint: SocketAddr,
    token: String,
    entries: Mutex<BTreeMap<String, Entry>>,
    operations: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    agent_usage_cache: Arc<Mutex<AgentUsageCache>>,
    base: Vec<Arc<dyn ModelProvider>>,
    models: Arc<Models>,
    embeddings: Embeddings,
    tools: ToolRegistry,
    changed: Arc<Notify>,
}

impl Plugins {
    pub async fn open(
        home: PathBuf,
        local: SocketAddr,
        token: String,
        base: Vec<Arc<dyn ModelProvider>>,
        models: Arc<Models>,
        embeddings: Embeddings,
        tools: ToolRegistry,
    ) -> Result<Self> {
        let root = home.join("plugins");
        fs::create_dir_all(&root)?;
        let endpoint = if local.ip().is_unspecified() {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), local.port())
        } else {
            local
        };
        let plugins = Self {
            root,
            home,
            endpoint,
            token,
            entries: Mutex::new(BTreeMap::new()),
            operations: Default::default(),
            agent_usage_cache: Arc::new(Mutex::new(AgentUsageCache::default())),
            base,
            models,
            embeddings,
            tools,
            changed: Arc::new(Notify::new()),
        };
        {
            let mut entries = plugins.entries.lock().await;
            for dir in fs::read_dir(&plugins.root)? {
                let dir = dir?;
                let Some(name) = dir.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !dir.file_type()?.is_dir() || !valid_id(&name) {
                    continue;
                }
                match plugins.read_installed(&dir.path(), &name).await {
                    Ok(entry) => {
                        entries.insert(name, entry);
                    }
                    Err(error) => {
                        tracing::warn!(plugin = name, %error, "invalid installed package")
                    }
                }
            }
            plugins.publish(&entries);
        }
        Ok(plugins)
    }

    pub fn changed(&self) -> Arc<Notify> {
        self.changed.clone()
    }

    fn data_path(&self, id: &str) -> PathBuf {
        self.home.join("plugin-data").join(id)
    }

    async fn operation(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.operations.lock().await.entry(id.to_owned()).or_default().clone();
        lock.lock_owned().await
    }

    async fn read_installed(&self, path: &Path, name: &str) -> Result<Entry> {
        let manifest = read_manifest(path)?;
        anyhow::ensure!(manifest.id == name, "Plugin directory does not match manifest ID");
        let settings: Settings = serde_json::from_slice(&fs::read(self.data_path(name).join(SETTINGS))?)?;
        validate_config(&manifest, &settings.config)?;
        // Same package ID and schema version can carry new translations.
        // Compute once on activation, never on each list or reconnect.
        let web_sha256 = if manifest.browser_extension {
            Some(polaris_runtime::util::hash(&read_web_source(path)?))
        } else {
            None
        };
        let mut entry = Entry { manifest, web_sha256, settings, worker: None, tools: Vec::new(), error: None };
        if entry.settings.enabled && entry.manifest.kind.has_worker() {
            match self.start(path, &entry.manifest, &entry.settings.config).await {
                Ok((worker, tools)) => {
                    entry.worker = Some(worker);
                    entry.tools = tools;
                }
                Err(error) => entry.error = Some(error.to_string()),
            }
        }
        Ok(entry)
    }

    pub async fn list(&self) -> Vec<PluginInfo> {
        self.entries.lock().await.values().map(|entry| {
            let has_worker = entry.manifest.kind.has_worker();
            let enabled = if has_worker {
                entry.worker.as_ref().is_some_and(|worker| worker.is_alive())
            } else {
                entry.settings.enabled
            };
            let error = entry.error.clone().or_else(|| {
                (has_worker && entry.worker.as_ref().is_some_and(|worker| !worker.is_alive()))
                    .then(|| "Plugin worker process exited".to_owned())
            });
            PluginInfo {
                manifest: entry.manifest.clone(),
                web_sha256: entry.web_sha256.clone(),
                enabled,
                config: entry.settings.config.clone(),
                error,
            }
        }).collect()
    }

    pub async fn preview_formats(&self) -> Vec<String> {
        let entries = self.entries.lock().await;
        let mut seen = std::collections::BTreeSet::new();
        let mut ordered = Vec::new();
        let mut push = |label: &str| {
            if seen.insert(label.to_owned()) {
                ordered.push(label.to_owned());
            }
        };
        for entry in entries.values() {
            if entry.manifest.kind != PluginKind::Preview || !entry.settings.enabled {
                continue;
            }
            let Some(preview) = &entry.manifest.preview else { continue };
            for mime in &preview.mimes {
                match mime.as_str() {
                    "text/html" => push("HTML"),
                    "image/svg+xml" => push("SVG"),
                    "text/markdown" => push("Markdown"),
                    "application/json" => push("JSON"),
                    "text/csv" => push("CSV"),
                    "application/pdf" => push("PDF"),
                    "text/plain" | "text/css" | "text/javascript" | "application/xml" | "text/yaml" => push("text/code"),
                    other => push(other),
                }
            }
        }
        ordered
    }

    pub async fn install(&self, file: fs::File) -> Result<(PluginManifest, Option<String>)> {
        let staged = tempfile::Builder::new().prefix(".install-").tempdir_in(&self.root)?;
        let path = staged.path().to_owned();
        let (manifest, source) = tokio::task::spawn_blocking(move || unpack_package(file, &path)).await??;
        let web_sha256 = source.as_deref().map(polaris_runtime::util::hash);
        let id = &manifest.id;
        let _operation = self.operation(id).await;
        let data = self.data_path(id);
        let config = match fs::read(data.join(SETTINGS)) {
            Ok(raw) => serde_json::from_slice::<Settings>(&raw)?.config,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => default_config(&manifest),
            Err(error) => return Err(error.into()),
        };
        validate_config(&manifest, &config)?;
        let settings = Settings { enabled: true, config };
        let installed = self.root.join(id);
        {
            let mut entries = self.entries.lock().await;
            anyhow::ensure!(!entries.contains_key(id) && !installed.exists(), "此插件已经安装");
            if let Some(protocol) = manifest.provider_protocol() {
                anyhow::ensure!(
                    self.models.provider(protocol).is_err() &&
                    !entries.values().any(|e| e.manifest.provider_protocol() == Some(protocol)),
                    "此账号接入协议已被使用",
                );
            }
            // Reserve identity and capability, then release the shared map before any RPC.
            fs::rename(staged.path(), &installed)?;
            entries.insert(id.clone(), Entry {
                manifest: manifest.clone(), web_sha256: web_sha256.clone(), settings: settings.clone(), worker: None,
                tools: Vec::new(),
                error: Some("安装中".into()),
            });
        }
        let result = async {
            let (worker, tools) = if manifest.kind.has_worker() {
                let (worker, tools) = self.start(&installed, &manifest, &settings.config).await?;
                (Some(worker), tools)
            } else {
                (None, Vec::new())
            };
            if let Err(error) = write_settings(&data, &settings) {
                if let Some(worker) = worker { worker.stop(); }
                return Err(error);
            }
            Ok::<_, anyhow::Error>((worker, tools))
        }.await;
        let result = match result {
            Ok((worker, tools)) => {
                let mut entries = self.entries.lock().await;
                entries.insert(id.clone(), Entry { manifest: manifest.clone(), web_sha256, settings, worker, tools, error: None });
                self.publish(&entries);
                Ok((manifest, source))
            }
            Err(error) => {
                let mut entries = self.entries.lock().await;
                entries.remove(id);
                fs::rename(&installed, staged.path()).context("无法撤销失败的插件安装")?;
                Err(error)
            }
        };
        if result.is_ok() {
            self.clear_agent_usage_cache().await;
        }
        result
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let _operation = self.operation(id).await;
        let entry = self.entries.lock().await.get(id).cloned().context("Plugin not found")?;
        if entry.manifest.kind.has_worker() {
            if enabled && entry.worker.as_ref().is_some_and(|w| w.is_alive()) {
                return Ok(());
            }
        } else if entry.settings.enabled == enabled {
            return Ok(());
        }
        let (worker, tools) = if enabled && entry.manifest.kind.has_worker() {
            let (worker, tools) = self.start(&self.root.join(id), &entry.manifest, &entry.settings.config).await?;
            (Some(worker), tools)
        } else { (None, Vec::new()) };
        let settings = Settings { enabled, config: entry.settings.config };
        if let Err(error) = write_settings(&self.data_path(id), &settings) {
            if let Some(worker) = worker { worker.stop(); }
            return Err(error);
        }
        {
            let mut entries = self.entries.lock().await;
            entries.insert(id.to_owned(), Entry { manifest: entry.manifest, web_sha256: entry.web_sha256, settings, worker, tools, error: None });
            self.publish(&entries);
        }
        self.clear_agent_usage_cache().await;
        if let Some(previous) = entry.worker { previous.stop(); }
        Ok(())
    }

    pub async fn configure_settings(&self, id: &str, config: BTreeMap<String, String>) -> Result<()> {
        let _operation = self.operation(id).await;
        let entry = self.entries.lock().await.get(id).cloned().context("找不到此插件")?;
        validate_config(&entry.manifest, &config)?;
        if entry.settings.config == config { return Ok(()); }
        let settings = Settings { enabled: entry.settings.enabled, config };
        let active = entry.worker.as_ref().filter(|worker| worker.is_alive());
        let mut refreshed_tools = None;
        if let Some(worker) = active {
            self.configure(worker, &entry.manifest, &settings.config).await?;
            if entry.manifest.kind == PluginKind::Tool {
                refreshed_tools = Some(self.fetch_tool_specs(worker, &entry.manifest).await?);
            }
        }
        if let Err(error) = write_settings(&self.data_path(id), &settings) {
            if let Some(worker) = active {
                let _ = self.configure(worker, &entry.manifest, &entry.settings.config).await;
            }
            return Err(error);
        }
        {
            let mut entries = self.entries.lock().await;
            let slot = entries.get_mut(id).context("找不到此插件")?;
            slot.settings = settings;
            if let Some(tools) = refreshed_tools {
                slot.tools = tools;
            }
            self.publish(&entries);
        }
        self.clear_agent_usage_cache().await;
        Ok(())
    }

    pub async fn remove(&self, id: &str) -> Result<()> {
        let _operation = self.operation(id).await;
        anyhow::ensure!(valid_id(id), "无效插件名称");
        let installed = self.root.join(id);
        let staged = tempfile::Builder::new().prefix(".remove-").tempdir_in(&self.root)?;
        let mut entries = self.entries.lock().await;
        anyhow::ensure!(entries.contains_key(id) && installed.is_dir(), "找不到此插件");
        fs::rename(&installed, staged.path().join("package"))?;
        let entry = entries.remove(id).unwrap();
        self.publish(&entries);
        drop(entries);
        self.clear_agent_usage_cache().await;
        if let Some(worker) = entry.worker { worker.stop(); }
        // Data and declared configuration remain in the private plugin-data directory.
        Ok(())
    }

    pub async fn web_source(&self, id: &str) -> Result<String> {
        let _operation = self.operation(id).await;
        let entries = self.entries.lock().await;
        let entry = entries.get(id).context("找不到此插件")?;
        anyhow::ensure!(entry.manifest.browser_extension, "此插件没有浏览器组件");
        read_web_source(&self.root.join(id))
    }

    async fn agent_usage_worker(&self, protocol: &str) -> Result<Option<Arc<Worker>>> {
        let entries = self.entries.lock().await;
        let entry = entries
            .values()
            .find(|entry| {
                entry.manifest.kind == PluginKind::Agent
                    && entry.manifest.provider_protocol() == Some(protocol)
            })
            .context("此连接未启用代理插件")?;
        let worker = entry.worker.clone().context("此连接未启用代理插件")?;
        if entry.manifest.account.is_none() {
            return Ok(None);
        }
        Ok(Some(worker))
    }

    pub async fn clear_agent_usage_cache(&self) {
        let mut cache = self.agent_usage_cache.lock().await;
        cache.generation = cache.generation.wrapping_add(1);
        cache.cached.clear();
        cache.in_flight.clear();
    }

    pub async fn invalidate_agent_usage(&self, provider_id: &str) {
        let mut cache = self.agent_usage_cache.lock().await;
        cache.generation = cache.generation.wrapping_add(1);
        cache.cached.remove(provider_id);
        cache.in_flight.remove(provider_id);
    }

    pub async fn cached_agent_usage(
        &self,
        profile: &polaris_core::ProviderProfile,
        max_age: Duration,
    ) -> Option<Vec<AgentUsageGroup>> {
        self.agent_usage_worker(&profile.protocol).await.ok()??;
        let cache = self.agent_usage_cache.lock().await;
        cache
            .cached
            .get(&profile.id)
            .filter(|entry| entry.fetched_at.elapsed() <= max_age)
            .map(|entry| entry.groups.clone())
    }

    pub async fn agent_usage(
        &self,
        profile: &polaris_core::ProviderProfile,
    ) -> Result<Vec<AgentUsageGroup>> {
        self.fetch_agent_usage(profile, None).await
    }

    pub async fn agent_usage_cached(
        &self,
        profile: &polaris_core::ProviderProfile,
        max_age: Duration,
    ) -> Result<Vec<AgentUsageGroup>> {
        self.fetch_agent_usage(profile, Some(max_age)).await
    }

    pub fn refresh_agent_usage_background(
        self: &Arc<Self>,
        profile: polaris_core::ProviderProfile,
    ) {
        let plugins = Arc::clone(self);
        tokio::spawn(async move {
            plugins.invalidate_agent_usage(&profile.id).await;
            if let Err(error) = plugins.agent_usage(&profile).await {
                tracing::debug!(
                    provider = %profile.id,
                    %error,
                    "background agent_usage refresh skipped"
                );
            }
        });
    }

    async fn fetch_agent_usage(
        &self,
        profile: &polaris_core::ProviderProfile,
        max_age: Option<Duration>,
    ) -> Result<Vec<AgentUsageGroup>> {
        let Some(worker) = self.agent_usage_worker(&profile.protocol).await? else {
            return Ok(Vec::new());
        };
        let mut rx = {
            let mut cache = self.agent_usage_cache.lock().await;
            if let Some(max_age) = max_age {
                if let Some(entry) = cache.cached.get(&profile.id) {
                    if entry.is_fresh(max_age) {
                        return Ok(entry.groups.clone());
                    }
                }
            }
            if let Some(existing) = cache.in_flight.get(&profile.id) {
                existing.tx.subscribe()
            } else {
                cache.next_id = cache.next_id.wrapping_add(1);
                let req_id = cache.next_id;
                let start_generation = cache.generation;
                let (tx, rx) = watch::channel(None);
                cache.in_flight.insert(
                    profile.id.clone(),
                    InFlightAgentUsage {
                        id: req_id,
                        tx: tx.clone(),
                    },
                );
                let cache_ref = Arc::clone(&self.agent_usage_cache);
                let provider_id = profile.id.clone();
                tokio::spawn(async move {
                    let result = async {
                        let groups: Vec<AgentUsageGroup> = worker
                            .call_with_timeout(
                                "agent_usage",
                                &provider_id,
                                worker.policy().agent_usage,
                            )
                            .await?;
                        anyhow::ensure!(
                            groups
                                .iter()
                                .flat_map(|group| &group.buckets)
                                .filter_map(|bucket| bucket.remaining_fraction)
                                .all(|fraction| (0.0..=1.0).contains(&fraction)),
                            "插件返回的额度比例无效"
                        );
                        Ok::<_, anyhow::Error>(groups)
                    }
                    .await;
                    let shared = match result {
                        Ok(groups) => {
                            let mut guard = cache_ref.lock().await;
                            if guard
                                .in_flight
                                .get(&provider_id)
                                .is_some_and(|entry| entry.id == req_id)
                            {
                                guard.in_flight.remove(&provider_id);
                            }
                            if guard.generation == start_generation {
                                guard.cached.insert(
                                    provider_id.clone(),
                                    CachedAgentUsage {
                                        groups: groups.clone(),
                                        fetched_at: Instant::now(),
                                        fetched_at_utc: Utc::now(),
                                    },
                                );
                            }
                            Ok(groups)
                        }
                        Err(err) => {
                            let mut guard = cache_ref.lock().await;
                            if guard
                                .in_flight
                                .get(&provider_id)
                                .is_some_and(|entry| entry.id == req_id)
                            {
                                guard.in_flight.remove(&provider_id);
                            }
                            Err(err.to_string())
                        }
                    };
                    let _ = tx.send(Some(shared));
                });
                rx
            }
        };

        let outcome = rx
            .wait_for(|value| value.is_some())
            .await
            .map_err(|_| anyhow::anyhow!("代理额度查询已中断"))?;
        match outcome.as_ref().expect("wait_for guaranteed Some") {
            Ok(groups) => Ok(groups.clone()),
            Err(message) => anyhow::bail!("{message}"),
        }
    }

    pub async fn forget_agent_sessions(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        let workers: Vec<Arc<Worker>> = self
            .entries
            .lock()
            .await
            .values()
            .filter(|entry| entry.manifest.kind == PluginKind::Agent)
            .filter_map(|entry| entry.worker.clone())
            .collect();
        for worker in workers {
            for key in keys {
                if let Err(error) = worker
                    .call_with_timeout::<()>("agent_forget", key, worker.policy().agent_close)
                    .await
                {
                    tracing::warn!(%error, session_key = %key, "agent session cleanup failed");
                }
            }
        }
    }

    async fn fetch_tool_specs(
        &self,
        worker: &Worker,
        manifest: &PluginManifest,
    ) -> Result<Vec<ToolSpec>> {
        let specs: Vec<ToolSpec> = worker
            .call_with_timeout("list_tools", serde_json::json!({}), worker.policy().setup)
            .await
            .context("获取工具插件清单失败")?;
        let namespace = manifest
            .tool
            .as_ref()
            .map(|meta| meta.namespace.as_str())
            .context("工具插件缺少 tool 元数据")?;
        self.tools
            .check_conflicts(&manifest.id, namespace, &specs)
            .map_err(|error| anyhow::anyhow!("工具插件清单无效：{error}"))?;
        Ok(specs)
    }

    async fn start(
        &self, path: &Path, manifest: &PluginManifest, config: &BTreeMap<String, String>,
    ) -> Result<(Arc<Worker>, Vec<ToolSpec>)> {
        let worker = Worker::start(
            &path.join(worker_name()),
            &self.data_path(&manifest.id),
            &self.home.join("credentials"),
            self.models.tuning().into(),
        )?;
        let (version, id): (u32, String) = worker.call_with_timeout("describe", (), worker.policy().setup).await.context("插件握手失败")?;
        anyhow::ensure!(version == VERSION && id == manifest.id, "插件程序与清单不匹配");
        if manifest.browser_extension || !manifest.settings.is_empty() {
            if let Err(error) = self.configure(&worker, manifest, config).await {
                worker.stop();
                return Err(error);
            }
        }
        let tool_specs = if manifest.kind == PluginKind::Tool {
            match self.fetch_tool_specs(&worker, manifest).await {
                Ok(specs) => specs,
                Err(error) => {
                    worker.stop();
                    return Err(error);
                }
            }
        } else {
            Vec::new()
        };
        let mut closed = worker.closed();
        let changed = self.changed.clone();
        tokio::spawn(async move {
            if closed.wait_for(|&c| c).await.is_ok() {
                changed.notify_one();
            }
        });
        Ok((worker, tool_specs))
    }

    async fn configure(&self, worker: &Worker, manifest: &PluginManifest, config: &BTreeMap<String, String>) -> Result<()> {
        let transport = (manifest.kind == PluginKind::Transport).then(|| TransportHost {
            host: format!("ws://{}/ws", self.endpoint), token: self.token.clone(),
        });
        worker.call_with_timeout::<()>("configure", PluginConfiguration { settings: config.clone(), transport }, worker.policy().setup).await.context("插件配置失败")
    }

    fn publish(&self, entries: &BTreeMap<String, Entry>) {
        let mut providers = self.base.clone();
        let mut embeddings = BTreeMap::new();
        let mut tools = BTreeMap::new();
        for entry in entries.values() {
            let Some(worker) = &entry.worker else { continue; };
            if let Some(agent_meta) = &entry.manifest.agent {
                let capabilities = polaris_plugin_sdk::agent::AgentCapabilities {
                    native_resume: agent_meta.native_resume,
                    native_fork: agent_meta.native_fork,
                    account_management: entry.manifest.account.is_some(),
                    local_memory_isolated: agent_meta.local_memory_isolated,
                    mcp_tool_mode: polaris_plugin_sdk::agent::McpToolMode::Flat,
                    ..Default::default()
                };
                providers.push(Arc::new(AccountPlugin {
                    worker: worker.clone(),
                    protocols: [agent_meta.protocol.clone()],
                    cost_description: agent_meta.cost_description.clone(),
                    has_account: entry.manifest.account.is_some(),
                    agent: Some((
                        crate::model_plugin::AgentPrivacy::new(&self.home, &self.token),
                        capabilities,
                    )),
                }));
            } else if let Some(account) = &entry.manifest.account {
                providers.push(Arc::new(AccountPlugin {
                    worker: worker.clone(),
                    protocols: [account.protocol.clone()],
                    cost_description: account.cost_description.clone(),
                    has_account: true,
                    agent: None,
                }));
            }
            if let Some(space) = embedding_space(&entry.manifest, &entry.settings.config) {
                embeddings.insert(
                    entry.manifest.id.clone(),
                    Arc::new(WorkerEmbedding { worker: worker.clone(), space }) as Arc<dyn EmbeddingProvider>,
                );
            }
            if let Some(tool_meta) = &entry.manifest.tool {
                if entry.settings.enabled && worker.is_alive() {
                    tools.insert(
                        entry.manifest.id.clone(),
                        (
                            Arc::new(WorkerToolProvider {
                                plugin_id: entry.manifest.id.clone(),
                                namespace: tool_meta.namespace.clone(),
                                worker: worker.clone(),
                            }) as Arc<dyn ToolProvider>,
                            entry.tools.clone(),
                        ),
                    );
                }
            }
        }
        self.models.set_providers(providers);
        self.embeddings.set_providers(embeddings);
        self.tools.set_providers(tools);
    }
}

/// Resource limits can change without invalidating vectors. Sign only settings
/// declared to affect the model or preprocessing, in canonical key order.
fn embedding_space(manifest: &PluginManifest, config: &BTreeMap<String, String>) -> Option<String> {
    let space = manifest.embedding_space.as_ref()?;
    let signed = match manifest.space_settings.as_deref() {
        Some([]) => return Some(space.clone()),
        Some(keys) => {
            let selected: BTreeMap<_, _> = keys.iter().map(|key| (key, &config[key])).collect();
            serde_json::to_string(&selected).unwrap()
        }
        None => serde_json::to_string(config).unwrap(),
    };
    Some(format!("{space}:{}", polaris_runtime::util::hash(&signed)))
}

fn default_config(manifest: &PluginManifest) -> BTreeMap<String, String> {
    manifest.settings.iter().map(|field| (field.id.clone(), field.default.clone())).collect()
}

fn validate_config(manifest: &PluginManifest, config: &BTreeMap<String, String>) -> Result<()> {
    PluginConfiguration::validated_values(&manifest.settings, config).map(drop)
}

fn unpack_package(file: fs::File, path: &Path) -> Result<(PluginManifest, Option<String>)> {
    let mut zip = zip::ZipArchive::new(file).context("Could not open plugin ZIP archive")?;
    extract_file(&mut zip, path, MANIFEST, MAX_MANIFEST_BYTES)?;
    let manifest = read_manifest(path)?;
    if manifest.kind.has_worker() {
        let worker = worker_name();
        extract_file(&mut zip, path, worker, MAX_PACKAGE_BYTES)
            .context("Plugin package does not contain a runnable binary for this platform")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path.join(worker), fs::Permissions::from_mode(0o700))?;
        }
    }
    let source = if manifest.browser_extension {
        extract_file(&mut zip, path, WEB, MAX_WEB_BYTES)?;
        Some(fs::read_to_string(path.join(WEB))?)
    } else {
        None
    };
    Ok((manifest, source))
}

fn extract_file(
    zip: &mut zip::ZipArchive<impl Read + Seek>,
    path: &Path,
    name: &str,
    limit: usize,
) -> Result<()> {
    let mut entry = zip
        .by_name(name)
        .with_context(|| format!("插件包缺少 {name}"))?;
    let length = entry.size();
    anyhow::ensure!(
        entry.is_file() && length > 0 && length <= limit as u64,
        "插件包内的 {name} 无效"
    );
    let mut file = fs::File::create(path.join(name))?;
    let written = std::io::copy(&mut (&mut entry).take(limit as u64 + 1), &mut file)?;
    anyhow::ensure!(written == length, "插件包内的 {name} 不完整");
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_locale_tag(tag: &str) -> bool {
    if tag.is_empty() || tag.len() > 32 {
        return false;
    }
    let mut parts = tag.split('-');
    let Some(primary) = parts.next() else {
        return false;
    };
    if !(2..=8).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    parts.all(|part| {
        (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn read_web_source(path: &Path) -> Result<String> {
    let file = path.join(WEB);
    anyhow::ensure!(fs::metadata(&file)?.len() <= MAX_WEB_BYTES as u64, "浏览器组件过大");
    Ok(fs::read_to_string(file)?)
}

fn read_manifest(path: &Path) -> Result<PluginManifest> {
    let manifest: PluginManifest = serde_json::from_slice(
        &fs::read(path.join(MANIFEST)).context("找不到插件清单 plugin.json")?,
    )
    .context("插件清单格式无效")?;
    anyhow::ensure!(
        manifest.version == VERSION && valid_id(&manifest.id),
        "不支持此插件清单"
    );
    anyhow::ensure!(
        manifest.agent.is_some() == (manifest.kind == PluginKind::Agent)
            && match manifest.kind {
                PluginKind::Account => manifest.account.is_some(),
                PluginKind::Agent => true,
                _ => manifest.account.is_none(),
            }
            && manifest.embedding_space.is_some() == (manifest.kind == PluginKind::Embedding)
            && manifest.preview.is_some() == (manifest.kind == PluginKind::Preview)
            && manifest.locale.is_some() == (manifest.kind == PluginKind::Locale)
            && manifest.tool.is_some() == (manifest.kind == PluginKind::Tool)
            && manifest.browser_extension == manifest.kind.is_browser_extension(),
        "Plugin manifest does not match its declared kind"
    );
    if let Some(tool) = &manifest.tool {
        anyhow::ensure!(
            polaris_runtime::tools::is_valid_tool_namespace(&tool.namespace)
                && tool.capabilities.len() <= 32
                && tool.capabilities.iter().all(|c| {
                    let trimmed = c.trim();
                    !trimmed.is_empty()
                        && trimmed.len() <= 64
                        && trimmed.is_ascii()
                        && !trimmed.chars().any(char::is_control)
                }),
            "Invalid tool plugin metadata"
        );
    }
    if let Some(locale) = &manifest.locale {
        anyhow::ensure!(
            valid_locale_tag(&locale.locale)
                && !locale.locale.eq_ignore_ascii_case("en")
                && !locale.native_name.trim().is_empty()
                && locale.native_name.chars().count() <= 64
                && !locale.native_name.chars().any(char::is_control),
            "Invalid locale plugin metadata"
        );
    }
    if let Some(preview) = &manifest.preview {
        anyhow::ensure!(
            (!preview.mimes.is_empty() || !preview.extensions.is_empty())
                && preview.mimes.len() <= 64
                && preview.extensions.len() <= 64
                && preview.mimes.iter().all(|m| !m.is_empty() && m.len() <= 128 && m.is_ascii() && !m.chars().any(char::is_control))
                && preview.extensions.iter().all(|e| !e.is_empty() && e.len() <= 32 && e.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')),
            "Invalid preview plugin metadata"
        );
    }
    anyhow::ensure!(manifest.kind != PluginKind::Embedding || manifest.id != polaris_runtime::memory::embedding::REMOTE_PROVIDER, "插件 ID 与内置 Provider 冲突");
    anyhow::ensure!(manifest.settings.len() <= 32 && manifest.settings.iter().all(|field| valid_id(&field.id)), "插件设置定义无效");
    let defaults = default_config(&manifest);
    validate_config(&manifest, &defaults)?;
    if let Some(space) = &manifest.embedding_space {
        anyhow::ensure!(!space.trim().is_empty(), "Missing embedding space");
    }
    if let Some(keys) = &manifest.space_settings {
        anyhow::ensure!(
            manifest.kind == PluginKind::Embedding
                && keys.iter().all(|key| defaults.contains_key(key))
                && keys.iter().collect::<BTreeSet<_>>().len() == keys.len(),
            "Invalid embedding space settings"
        );
    }
    if let Some(agent) = &manifest.agent {
        anyhow::ensure!(
            valid_id(&agent.protocol) && !agent.name.trim().is_empty(),
            "代理插件协议或名称无效"
        );
        if let Some(account) = &manifest.account {
            anyhow::ensure!(
                agent.protocol == account.protocol,
                "代理插件协议与账号协议不一致"
            );
        }
    }
    if let Some(account) = &manifest.account {
        anyhow::ensure!(valid_id(&account.protocol), "账号接入协议无效");
        if let Some(usage_url) = &account.usage_url {
            let url = url::Url::parse(usage_url)?;
            anyhow::ensure!(url.scheme() == "https", "用量页面必须使用 HTTPS");
        }
    }
    Ok(manifest)
}

fn write_settings(path: &Path, settings: &Settings) -> Result<()> {
    use std::io::Write;
    fs::create_dir_all(path)?;
    let mut staged = tempfile::NamedTempFile::new_in(path)?;
    staged.write_all(&serde_json::to_vec(settings)?)?;
    staged
        .persist(path.join(SETTINGS))
        .map_err(|error| error.error)?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;
    use polaris_core::{EmbeddingSettings, ProviderProfile};
    use polaris_plugin_sdk::llm::{LlmRequest, ModelId};
    use serde_json::json;

    fn package(id: &str, kind: &str, version: u32) -> fs::File {
        let file = tempfile::tempfile().unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let mut manifest = json!({
            "version": version, "id": id, "name": id, "description": "test",
            "kind": kind, "settings": [{"id":"path","label":"Path","placeholder":"","default":""}],
            "browser_extension": false
        });
        if kind == "embedding" {
            manifest["embedding_space"] = json!("test-space");
        } else if kind == "agent" {
            manifest["agent"] = json!({
                "protocol": id,
                "name": id,
                "cost_description": "test quota",
                "native_resume": true,
                "native_fork": true,
                "local_memory_isolated": true
            });
            manifest["account"] = json!({"protocol":id,"name":id,"login":"Login",
                "pending":"Pending","usage_url":"https://example.com","cost_description":"test quota"});
        } else {
            manifest["account"] = json!({"protocol":id,"name":id,"login":"Login",
                "pending":"Pending","usage_url":"https://example.com","cost_description":"test quota"});
        }
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(MANIFEST, options).unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        zip.start_file(worker_name(), options).unwrap();
        zip.write_all(include_bytes!("../tests/fixtures/plugin-worker.py")).unwrap();
        zip.finish().unwrap()
    }

    #[test]
    fn only_semantic_settings_invalidate_embedding_vectors() {
        let dir = tempfile::tempdir().unwrap();
        let mut metadata = json!({
            "version": VERSION, "id":"encoder", "name":"Encoder", "description":"",
            "kind":"embedding", "embedding_space":"fixed-model", "browser_extension":false,
            "settings":[
                {"id":"model-dir","label":"","placeholder":"","default":""},
                {"id":"cpu-threads","label":"","placeholder":"","default":"2","range":[1,8]},
                {"id":"format","label":"","placeholder":"","default":"standard"}
            ]
        });
        let read = |metadata: &serde_json::Value| {
            fs::write(dir.path().join(MANIFEST), serde_json::to_vec(metadata).unwrap()).unwrap();
            read_manifest(dir.path())
        };
        let all = read(&metadata).unwrap();
        let original = default_config(&all);
        let mut edited = original.clone();
        edited.insert("cpu-threads".into(), "9".into());
        assert!(validate_config(&all, &edited).is_err());
        edited.insert("cpu-threads".into(), "4".into());
        validate_config(&all, &edited).unwrap();
        metadata["settings"][1]["range"] = json!([3, 8]);
        assert!(read(&metadata).is_err());
        metadata["settings"][1]["range"] = json!([1, 8]);
        assert_ne!(embedding_space(&all, &original), embedding_space(&all, &edited));

        metadata["space_settings"] = json!([]);
        let fixed = read(&metadata).unwrap();
        assert_eq!(embedding_space(&fixed, &original).as_deref(), Some("fixed-model"));
        assert_eq!(embedding_space(&fixed, &original), embedding_space(&fixed, &edited));

        metadata["space_settings"] = json!(["model-dir", "format"]);
        let subset = read(&metadata).unwrap();
        assert_eq!(embedding_space(&subset, &original), embedding_space(&subset, &edited));
        edited.insert("model-dir".into(), "/new".into());
        assert_ne!(embedding_space(&subset, &original), embedding_space(&subset, &edited));
        assert_eq!(embedding_space(&fixed, &original), embedding_space(&fixed, &edited));
        metadata["space_settings"] = json!(["format", "model-dir"]);
        assert_eq!(embedding_space(&subset, &edited), embedding_space(&read(&metadata).unwrap(), &edited));

        for invalid in [json!(["missing"]), json!(["format", "format"])] {
            metadata["space_settings"] = invalid;
            assert!(read(&metadata).is_err());
        }
        metadata["space_settings"] = json!([]);
        metadata["embedding_space"] = json!(" ");
        assert!(read(&metadata).is_err());
        metadata["kind"] = json!("transport");
        metadata["embedding_space"] = json!(null);
        metadata["browser_extension"] = json!(true);
        assert!(read(&metadata).is_err());
    }

    async fn setup_with_tools(home: &Path) -> (Plugins, Embeddings, Arc<Models>, ToolRegistry) {
        let store = Arc::new(polaris_runtime::Store::open(home.join("test.db")).await.unwrap());
        let models = Arc::new(Models::new(store, vec![]));
        let embeddings = Embeddings::new(home.into());
        let tools = ToolRegistry::new();
        let plugins = Plugins::open(home.into(), "127.0.0.1:9988".parse().unwrap(),
            "test-token".into(), vec![], models.clone(), embeddings.clone(), tools.clone()).await.unwrap();
        (plugins, embeddings, models, tools)
    }

    async fn setup(home: &Path) -> (Plugins, Embeddings, Arc<Models>) {
        let (plugins, embeddings, models, _) = setup_with_tools(home).await;
        (plugins, embeddings, models)
    }

    #[tokio::test]
    async fn independent_embedding_packages_and_lifecycle() {
        let tmp = tempfile::tempdir().unwrap();
        let (plugins, embeddings, _) = setup(tmp.path()).await;
        assert!(plugins.install(package("old", "embedding", VERSION - 1)).await.is_err());
        assert!(!tmp.path().join("plugins/old").exists());
        plugins.install(package("first", "embedding", VERSION)).await.unwrap();
        let settings = EmbeddingSettings { provider: Some("first".into()), ..Default::default() };
        let (vectors, tokens) = embeddings.embed_billed(&settings, vec!["q".into()], true).await.unwrap();
        assert_eq!(vectors, vec![vec![0.6, 0.8]]);
        assert_eq!(tokens, 1);
        let key = embeddings.key(&settings);

        plugins.install(package("second", "embedding", VERSION)).await.unwrap();
        plugins.set_enabled("second", false).await.unwrap();
        assert_eq!(embeddings.key(&settings), key);
        assert_eq!(embeddings.embed_billed(&settings, vec!["q".into()], true).await.unwrap().1, 0);
        assert!(plugins.configure_settings("first", BTreeMap::new()).await.is_err());
        plugins.configure_settings("first", BTreeMap::from([("path".into(), "new".into())])).await.unwrap();
        assert_ne!(embeddings.key(&settings), key);
        assert_ne!(embeddings.embed_billed(&settings, vec!["q".into()], true).await.unwrap().1, 0);
        plugins.set_enabled("first", false).await.unwrap();
        assert!(!embeddings.available(&settings));
        assert!(embeddings.embed(&settings, vec!["q".into()], true).await.is_err());
        plugins.set_enabled("first", true).await.unwrap();
        assert!(embeddings.available(&settings));

        let worker = plugins.entries.lock().await["first"].worker.clone().unwrap();
        assert!(worker.call::<()>("die", ()).await.is_err());
        assert!(!embeddings.available(&settings));
        assert!(plugins.list().await.iter().find(|p| p.manifest.id == "first").unwrap().error.is_some());

        plugins.remove("first").await.unwrap();
        assert!(!tmp.path().join("plugins/first").exists());
        assert!(tmp.path().join("plugin-data/first/settings.json").exists());
        plugins.install(package("first", "embedding", VERSION)).await.unwrap();
        assert_eq!(plugins.list().await.iter().find(|p| p.manifest.id == "first").unwrap().config["path"], "new");
        plugins.remove("first").await.unwrap();
        plugins.remove("second").await.unwrap();
    }

    #[tokio::test]
    async fn agent_packages_publish_scoped_agents_and_live_quota() {
        let tmp = tempfile::tempdir().unwrap();
        let (plugins, _, models) = setup(tmp.path()).await;
        let profile = ProviderProfile {
            id: "agent-profile".into(), name: "Agent".into(), protocol: "agent-test".into(),
            model_catalog_url: None, endpoint: String::new(), default_model: "model".into(),
        };
        plugins.install(package("agent-test", "agent", VERSION)).await.unwrap();
        let provider = models.provider(&profile.protocol).unwrap();
        let client = provider.client(&profile).await.unwrap();
        assert!(client.agent().is_some());
        assert!(!client.supports_single_dispatch());
        let groups = plugins.agent_usage(&profile).await.unwrap();
        assert_eq!(groups[0].buckets[0].remaining_fraction, Some(0.0));
        assert!(groups[0].buckets[0].reset_time.is_some());
        assert_eq!(groups[0].buckets[1].remaining_fraction, None);
        plugins.set_enabled("agent-test", false).await.unwrap();
        assert!(models.provider(&profile.protocol).is_err());
        assert!(plugins.agent_usage(&profile).await.is_err());
        plugins.set_enabled("agent-test", true).await.unwrap();
        assert!(plugins.agent_usage(&profile).await.is_ok());
        plugins.remove("agent-test").await.unwrap();
        assert!(plugins.agent_usage(&profile).await.is_err());
    }

    #[tokio::test]
    async fn account_proxy_preserves_isolated_execution_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let (plugins, _, models) = setup(tmp.path()).await;
        plugins.install(package("account-test", "account", VERSION)).await.unwrap();
        let profile = ProviderProfile {
            id: "test-profile".into(), name: "Test".into(), protocol: "account-test".into(),
            model_catalog_url: None, endpoint: String::new(), default_model: "model".into(),
        };
        let provider = models.provider(&profile.protocol).unwrap();
        assert_eq!(provider.cost_description(&profile), "test quota");
        let client = provider.client(&profile).await.unwrap();
        assert!(client.agent().is_none());
        assert!(plugins.agent_usage(&profile).await.is_err());
        assert_eq!(client.execution_identity(), Some(42));
        let first = client.execution_session().unwrap();
        let second = client.execution_session().unwrap();
        let request = LlmRequest { tools: vec![], replay: None,
            model: ModelId::from("model"), system: None, messages: vec![], temperature: None,
            max_tokens: None, context_items: vec![], prompt_cache_key: None,
        };
        let a = first.complete(request.clone()).await.unwrap().text;
        assert_eq!(first.complete(request.clone()).await.unwrap().text, a);
        let b = second.complete(request).await.unwrap().text;
        assert_ne!(a, b);
        drop(first);
        drop(second);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let closed = fs::read_to_string(tmp.path().join("plugin-data/account-test/closed")).unwrap_or_default();
                if closed.contains(&a) && closed.contains(&b) { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        plugins.set_enabled("account-test", false).await.unwrap();
        assert!(models.provider("account-test").is_err());
        plugins.remove("account-test").await.unwrap();
    }

    #[tokio::test]
    async fn workerless_preview_plugin_lifecycle_and_formats() {
        let tmp = tempfile::tempdir().unwrap();
        let (plugins, _, _) = setup(tmp.path()).await;
        let file = tempfile::tempfile().unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let manifest = json!({
            "version": VERSION,
            "id": "preview-test",
            "name": "Preview Test",
            "description": "Browser-only preview plugin",
            "kind": "preview",
            "preview": {
                "mimes": ["text/html", "image/svg+xml", "application/pdf"],
                "extensions": ["html", "svg", "pdf"]
            },
            "settings": [{"id": "default-mode", "label": "Mode", "placeholder": "modal", "default": "modal"}],
            "browser_extension": true
        });
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(MANIFEST, options).unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        zip.start_file(WEB, options).unwrap();
        zip.write_all(b"export default { id: 'preview-test', packageId: 'preview-test', label: 'Preview', canPreview: () => true, mount: () => () => {} };").unwrap();
        let archive = zip.finish().unwrap();

        let (installed, source) = plugins.install(archive).await.unwrap();
        assert_eq!(installed.kind, PluginKind::Preview);
        assert!(source.as_deref().unwrap().contains("preview-test"));
        assert_eq!(plugins.preview_formats().await, vec!["HTML", "SVG", "PDF"]);
        let list = plugins.list().await;
        let info = list.iter().find(|p| p.manifest.id == "preview-test").unwrap();
        assert!(info.enabled);
        assert!(info.error.is_none());
        assert!(plugins.web_source("preview-test").await.unwrap().contains("canPreview"));

        plugins.configure_settings("preview-test", BTreeMap::from([("default-mode".into(), "inline".into())])).await.unwrap();
        assert_eq!(plugins.list().await.iter().find(|p| p.manifest.id == "preview-test").unwrap().config["default-mode"], "inline");

        plugins.set_enabled("preview-test", false).await.unwrap();
        assert!(!plugins.list().await.iter().find(|p| p.manifest.id == "preview-test").unwrap().enabled);
        assert!(plugins.preview_formats().await.is_empty());

        plugins.set_enabled("preview-test", true).await.unwrap();
        assert_eq!(plugins.preview_formats().await, vec!["HTML", "SVG", "PDF"]);

        // Reopen from disk to verify persistence without a worker binary.
        let (reopened, _, _) = setup(tmp.path()).await;
        assert_eq!(reopened.preview_formats().await, vec!["HTML", "SVG", "PDF"]);
        reopened.remove("preview-test").await.unwrap();
        assert!(reopened.list().await.is_empty());
    }

    #[tokio::test]
    async fn workerless_locale_plugin_lifecycle_and_validation() {
        let tmp = tempfile::tempdir().unwrap();
        let (plugins, _, _) = setup(tmp.path()).await;

        let build_locale_zip = |id: &str, locale: &str, native_name: &str| {
            let file = tempfile::tempfile().unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let manifest = json!({
                "version": VERSION,
                "id": id,
                "name": "Simplified Chinese",
                "description": "Chinese UI translation",
                "kind": "locale",
                "locale": {
                    "locale": locale,
                    "native_name": native_name
                },
                "settings": [],
                "browser_extension": true
            });
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(MANIFEST, options).unwrap();
            zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
            zip.start_file(WEB, options).unwrap();
            zip.write_all(b"export default { id: 'locale-zh-cn', locale: 'zh-CN', nativeName: '\\u7b80\\u4f53\\u4e2d\\u6587', messages: { 'common.save': '\\u4fdd\\u5b58' } };").unwrap();
            zip.finish().unwrap()
        };

        // Built-in English cannot be overridden as a locale plugin.
        assert!(plugins.install(build_locale_zip("locale-en", "en", "English")).await.is_err());
        assert!(plugins.install(build_locale_zip("locale-bad", "zh_CN", "Bad")).await.is_err());

        let (installed, source) = plugins
            .install(build_locale_zip("locale-zh-cn", "zh-CN", "简体中文"))
            .await
            .unwrap();
        assert_eq!(installed.kind, PluginKind::Locale);
        assert_eq!(installed.locale.as_ref().unwrap().locale, "zh-CN");
        assert!(source.as_deref().unwrap().contains("locale-zh-cn"));
        assert!(plugins.web_source("locale-zh-cn").await.unwrap().contains("messages"));

        let original = source.unwrap();
        let digest = polaris_runtime::util::hash(&original);
        assert_eq!(plugins.list().await[0].web_sha256.as_ref(), Some(&digest));
        plugins.set_enabled("locale-zh-cn", false).await.unwrap();
        assert!(!plugins.list().await.iter().find(|p| p.manifest.id == "locale-zh-cn").unwrap().enabled);

        plugins.set_enabled("locale-zh-cn", true).await.unwrap();
        assert_eq!(plugins.list().await[0].web_sha256.as_ref(), Some(&digest));
        let updated = format!("{original}\n// revised translations");
        fs::write(plugins.root.join("locale-zh-cn").join(WEB), &updated).unwrap();
        let (reopened, _, _) = setup(tmp.path()).await;
        let info = reopened.list().await.into_iter().find(|p| p.manifest.id == "locale-zh-cn").unwrap();
        assert!(info.enabled);
        assert_eq!(info.manifest.kind, PluginKind::Locale);
        assert_eq!(info.web_sha256, Some(polaris_runtime::util::hash(&updated)));
        reopened.remove("locale-zh-cn").await.unwrap();
        assert!(reopened.list().await.is_empty());
    }

    #[test]
    fn reset_window_elapsed_triggers_only_when_crossing_reset_after_fetch() {
        let fetched = DateTime::parse_from_rfc3339("2026-12-18T01:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let groups = vec![AgentUsageGroup {
            name: "Gemini".into(),
            models: None,
            buckets: vec![polaris_protocol::AgentUsageBucket {
                name: "5h".into(),
                remaining_fraction: Some(0.5),
                reset_time: Some(
                    DateTime::parse_from_rfc3339("2026-12-18T02:00:00Z")
                        .unwrap()
                        .with_timezone(&Utc),
                ),
            }],
        }];
        let before_reset = DateTime::parse_from_rfc3339("2026-12-18T01:59:59Z")
            .unwrap()
            .with_timezone(&Utc);
        let at_reset = DateTime::parse_from_rfc3339("2026-12-18T02:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(!reset_window_elapsed(&groups, fetched, before_reset));
        assert!(reset_window_elapsed(&groups, fetched, at_reset));
        // If reset_time was already in the past when fetched, do not loop-invalidate.
        let fetched_after = DateTime::parse_from_rfc3339("2026-12-18T02:01:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let later = DateTime::parse_from_rfc3339("2026-12-18T02:02:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(!reset_window_elapsed(&groups, fetched_after, later));
    }

    #[tokio::test]
    async fn agent_usage_singleflight_and_cache_invalidation() {
        let tmp = tempfile::tempdir().unwrap();
        let (plugins, _, _) = setup(tmp.path()).await;
        let counter_file = tmp.path().join("usage-calls.txt");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, sys, time
counter = {counter:?}
calls = 0
for line in sys.stdin:
    msg = json.loads(line)
    if "Cancel" in msg:
        continue
    req = msg["Request"]
    method = req["method"]
    if method == "describe":
        val = [3, os.path.basename(os.environ["POLARIS_PLUGIN_DATA"])]
    elif method == "configure":
        val = None
    elif method == "agent_usage":
        calls += 1
        time.sleep(0.15)
        with open(counter, "w") as f:
            f.write(str(calls))
        val = [{{"name": "Gemini", "buckets": [{{"name": "5h", "remaining_fraction": round(1.0 - 0.1 * calls, 2), "reset_time": "2026-12-23T00:00:00Z"}}]}}]
    else:
        val = None
    print(json.dumps({{"id": req["id"], "result": {{"Ok": val}}}}), flush=True)
"#,
            counter = counter_file.to_string_lossy()
        );
        let file = tempfile::tempfile().unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let manifest = json!({
            "version": VERSION,
            "id": "agent-cache-test",
            "name": "Agent Cache Test",
            "description": "test",
            "kind": "agent",
            "agent": {
                "protocol": "agent-cache-test",
                "name": "Agent Cache Test",
                "cost_description": "test quota",
                "native_resume": true,
                "native_fork": true,
                "local_memory_isolated": true
            },
            "account": {
                "protocol": "agent-cache-test",
                "name": "Agent Cache Test",
                "login": "Login",
                "pending": "Pending",
                "usage_url": null,
                "cost_description": "test quota"
            },
            "settings": [],
            "browser_extension": false
        });
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(MANIFEST, options).unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        #[cfg(unix)]
        let exec_opts = options.unix_permissions(0o755);
        #[cfg(not(unix))]
        let exec_opts = options;
        zip.start_file(worker_name(), exec_opts).unwrap();
        zip.write_all(script.as_bytes()).unwrap();
        let pkg = zip.finish().unwrap();

        plugins.install(pkg).await.unwrap();
        let profile = ProviderProfile {
            id: "agent-profile".into(),
            name: "Agent".into(),
            protocol: "agent-cache-test".into(),
            model_catalog_url: None,
            endpoint: String::new(),
            default_model: "model".into(),
        };

        // Concurrent calls coalesce into a single worker RPC.
        let (a, b) = tokio::join!(
            plugins.agent_usage(&profile),
            plugins.agent_usage(&profile),
        );
        let a = a.unwrap();
        let b = b.unwrap();
        assert_eq!(a[0].buckets[0].remaining_fraction, Some(0.9));
        assert_eq!(b[0].buckets[0].remaining_fraction, Some(0.9));
        assert_eq!(fs::read_to_string(&counter_file).unwrap(), "1");

        // Cached read within TTL returns immediately without calling the worker again.
        let cached = plugins
            .agent_usage_cached(&profile, Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(cached[0].buckets[0].remaining_fraction, Some(0.9));
        assert_eq!(fs::read_to_string(&counter_file).unwrap(), "1");
        assert!(plugins
            .cached_agent_usage(&profile, Duration::from_secs(60))
            .await
            .is_some());

        // Invalidation clears cache so the next cached read fetches fresh quota.
        plugins.invalidate_agent_usage(&profile.id).await;
        assert!(plugins
            .cached_agent_usage(&profile, Duration::from_secs(60))
            .await
            .is_none());
        let refreshed = plugins
            .agent_usage_cached(&profile, Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(refreshed[0].buckets[0].remaining_fraction, Some(0.8));
        assert_eq!(fs::read_to_string(&counter_file).unwrap(), "2");
    }

    #[tokio::test]
    async fn agent_plugin_without_account_installs_and_exposes_capabilities() {
        let dir = tempfile::tempdir().unwrap();
        let (plugins, _, models) = setup(dir.path()).await;

        let script = format!(
            "#!/usr/bin/env python3\nimport json, sys\nfor line in sys.stdin:\n    msg = json.loads(line)\n    if 'Cancel' in msg:\n        continue\n    req = msg['Request']\n    m = req['method']\n    if m == 'describe': res = {{'Ok': [{VERSION}, 'cli-agent-test']}}\n    elif m == 'ready': res = {{'Ok': True}}\n    elif m == 'models': res = {{'Ok': []}}\n    elif m == 'agent_usage': res = {{'Err': 'agent_usage must not be called for accountless agent'}}\n    else: res = {{'Ok': None}}\n    print(json.dumps({{'id': req['id'], 'result': res}}), flush=True)\n"
        );
        let file = tempfile::tempfile().unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let manifest = json!({
            "version": VERSION,
            "id": "cli-agent-test",
            "name": "CLI Agent Test",
            "description": "accountless agent",
            "kind": "agent",
            "agent": {
                "protocol": "cli-agent-test",
                "name": "CLI Agent Test",
                "cost_description": "Local CLI",
                "native_resume": true,
                "native_fork": false,
                "local_memory_isolated": true
            },
            "settings": [],
            "browser_extension": false
        });
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(MANIFEST, options).unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        #[cfg(unix)]
        let exec_opts = options.unix_permissions(0o755);
        #[cfg(not(unix))]
        let exec_opts = options;
        zip.start_file(worker_name(), exec_opts).unwrap();
        zip.write_all(script.as_bytes()).unwrap();
        let pkg = zip.finish().unwrap();

        let (installed, _) = plugins.install(pkg).await.unwrap();
        assert!(installed.account.is_none());
        assert_eq!(installed.provider_protocol(), Some("cli-agent-test"));

        let provider = models.provider("cli-agent-test").unwrap();
        assert!(provider.agent_only());
        assert!(provider.account("p1").await.unwrap().is_none());
        assert_eq!(provider.forget("p1").await.unwrap(), None);
        assert!(!provider.sign_out("p1").await.unwrap());
        assert!(provider.begin(None).await.is_err());

        let profile = ProviderProfile {
            id: "p1".into(),
            name: "CLI Agent".into(),
            protocol: "cli-agent-test".into(),
            model_catalog_url: None,
            endpoint: String::new(),
            default_model: "sonnet".into(),
        };
        assert!(provider.ready(&profile).await.unwrap());
        // Accountless agent plugins do not implement quota RPCs; usage queries
        // must succeed with an empty list without invoking the worker.
        assert!(plugins.agent_usage(&profile).await.unwrap().is_empty());
        assert!(plugins
            .agent_usage_cached(&profile, Duration::from_secs(60))
            .await
            .unwrap()
            .is_empty());
        assert!(plugins
            .cached_agent_usage(&profile, Duration::from_secs(60))
            .await
            .is_none());
        let client = provider.client(&profile).await.unwrap();
        let agent = client.agent().expect("agent client");
        let caps = agent.capabilities();
        assert!(caps.native_resume);
        assert!(!caps.native_fork);
        assert!(!caps.account_management);
        assert!(caps.local_memory_isolated);
        // Without native_fork, start_shared returns Ok(None) directly without RPC failure.
        let shared = agent
            .start_shared(polaris_plugin_sdk::agent::AgentAssignment {
                model: ModelId::new("sonnet"),
                instructions: String::new(),
                goal: "discover".into(),
                images: vec![],
                tools: vec![],
                session_key: None,
                resume: false,
                fork_from: None,
            })
            .await
            .unwrap();
        assert!(shared.is_none());
    }

    #[test]
    fn tool_plugin_manifest_validation() {
        let dir = tempfile::tempdir().unwrap();
        let read = |metadata: &serde_json::Value| {
            fs::write(
                dir.path().join(MANIFEST),
                serde_json::to_vec(metadata).unwrap(),
            )
            .unwrap();
            read_manifest(dir.path())
        };

        let valid = json!({
            "version": VERSION,
            "id": "desktop-tool",
            "name": "Desktop Tool",
            "description": "Generic tool plugin",
            "kind": "tool",
            "tool": {
                "namespace": "desktop_ctl",
                "capabilities": ["screenshot", "input"]
            },
            "settings": [],
            "browser_extension": false
        });
        assert_eq!(read(&valid).unwrap().kind, PluginKind::Tool);

        // Missing `tool` metadata for kind=tool.
        let mut missing = valid.clone();
        missing["tool"] = json!(null);
        assert!(read(&missing).is_err());

        // Unexpected `tool` metadata on non-tool kind.
        let mut wrong_kind = valid.clone();
        wrong_kind["kind"] = json!("locale");
        wrong_kind["locale"] = json!({"locale": "fr", "native_name": "Français"});
        wrong_kind["browser_extension"] = json!(true);
        assert!(read(&wrong_kind).is_err());

        // Reserved or invalid namespaces.
        for bad_ns in ["conversation", "autonomous", "BadCase", "bad-dash", "1bad", ""] {
            let mut m = valid.clone();
            m["tool"]["namespace"] = json!(bad_ns);
            assert!(read(&m).is_err(), "expected invalid namespace `{bad_ns}`");
        }

        // Capabilities count > 32 or empty/control entry.
        let mut too_many = valid.clone();
        too_many["tool"]["capabilities"] = json!((0..33).map(|i| format!("cap{i}")).collect::<Vec<_>>());
        assert!(read(&too_many).is_err());

        let mut empty_cap = valid.clone();
        empty_cap["tool"]["capabilities"] = json!([""]);
        assert!(read(&empty_cap).is_err());
    }

    #[tokio::test]
    async fn tool_plugin_install_lifecycle_and_registry_publication() {
        let dir = tempfile::tempdir().unwrap();
        let (plugins, _, _, tools) = setup_with_tools(dir.path()).await;

        let build_tool_pkg = |id: &str, namespace: &str, tool_name: &str| {
            let script = format!(
                "#!/usr/bin/env python3\nimport json, sys\nresets = 0\nfor line in sys.stdin:\n    msg = json.loads(line)\n    if 'Cancel' in msg:\n        continue\n    req = msg['Request']\n    m = req['method']\n    if m == 'describe': res = {{'Ok': [{VERSION}, '{id}']}}\n    elif m == 'configure': res = {{'Ok': None}}\n    elif m == 'list_tools': res = {{'Ok': [{{'name': '{tool_name}', 'description': 'Ping desktop', 'parameters': {{'type': 'object', 'properties': {{'msg': {{'type': 'string'}}}}, 'required': ['msg']}}, 'risk': 'read_only', 'supports_multimodal': False, 'allowed_roles': []}}]}}\n    elif m == 'invoke_tool':\n        data = req['data']\n        res = {{'Ok': {{'output': 'echo:' + data['arguments'].get('msg', '') + ':confirmed=' + str(data.get('confirmed', False)), 'is_error': False}}}}\n    elif m == 'reset_emergency_stop':\n        resets += 1\n        res = {{'Ok': None}}\n    else: res = {{'Err': 'unexpected ' + m}}\n    print(json.dumps({{'id': req['id'], 'result': res}}), flush=True)\n"
            );
            let file = tempfile::tempfile().unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let manifest = json!({
                "version": VERSION,
                "id": id,
                "name": id,
                "description": "test tool plugin",
                "kind": "tool",
                "tool": {
                    "namespace": namespace,
                    "capabilities": ["ping"]
                },
                "settings": [{"id": "mode", "label": "Mode", "placeholder": "", "default": "safe"}],
                "browser_extension": false
            });
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(MANIFEST, options).unwrap();
            zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
            #[cfg(unix)]
            let exec_opts = options.unix_permissions(0o755);
            #[cfg(not(unix))]
            let exec_opts = options;
            zip.start_file(worker_name(), exec_opts).unwrap();
            zip.write_all(script.as_bytes()).unwrap();
            zip.finish().unwrap()
        };

        let (installed, _) = plugins
            .install(build_tool_pkg("demo-tool", "demo_desk", "ping"))
            .await
            .unwrap();
        assert_eq!(installed.kind, PluginKind::Tool);

        // Exposed in ToolRegistry for execution roles, hidden from QualityGate.
        let specs = tools.specs_for_role(polaris_core::AgentRole::Assistant);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].exposed_name, "demo_desk_ping");
        assert!(tools
            .specs_for_role(polaris_core::AgentRole::QualityGate)
            .is_empty());

        // Invoking via ToolRegistry reaches the worker process.
        let resp = tools
            .invoke(
                "demo_desk_ping",
                polaris_plugin_sdk::tool::ToolInvokeRequest {
                    tool: "demo_desk_ping".into(),
                    arguments: json!({"msg": "hello"}),
                    intent: "ping".into(),
                    task_id: None,
                    workspace: None,
                    confirmed: false,
                },
            )
            .await
            .unwrap();
        assert_eq!(resp.output, "echo:hello:confirmed=False");

        // Cross-plugin exposed tool collision is rejected at install time.
        assert!(plugins
            .install(build_tool_pkg("demo-tool-dup", "demo_desk", "ping"))
            .await
            .is_err());

        // Disabling removes from ToolRegistry; re-enabling restores it.
        plugins.set_enabled("demo-tool", false).await.unwrap();
        assert!(tools.resolve("demo_desk_ping").is_none());

        plugins.set_enabled("demo-tool", true).await.unwrap();
        assert!(tools.resolve("demo_desk_ping").is_some());

        // Removing unpublishes from ToolRegistry.
        plugins.remove("demo-tool").await.unwrap();
        assert!(tools.resolve("demo_desk_ping").is_none());
    }
}
