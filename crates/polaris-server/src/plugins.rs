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
    sync::{Arc, Weak},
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompatiblePlugin {
    pub id: String,
    pub name: String,
    pub reason: String,
}

#[derive(Clone)]
struct Entry {
    manifest: PluginManifest,
    web_sha256: Option<String>,
    settings: Settings,
    incompatible: bool,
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
    operations: Mutex<BTreeMap<String, Weak<Mutex<()>>>>,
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
                        tracing::warn!(
                            plugin = %name,
                            %error,
                            "installed plugin is incompatible with current Polaris; kept visible for replacement while preserving plugin-data"
                        );
                        entries.insert(name.clone(), incompatible_entry(&dir.path(), &name, &error));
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

    async fn operation(&self, id: &str) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        anyhow::ensure!(valid_id(id), "无效插件名称");
        let lock = {
            let mut ops = self.operations.lock().await;
            ops.retain(|_, weak| weak.strong_count() > 0);
            match ops.get(id).and_then(Weak::upgrade) {
                Some(existing) => existing,
                None => {
                    let created = Arc::new(Mutex::new(()));
                    ops.insert(id.to_owned(), Arc::downgrade(&created));
                    created
                }
            }
        };
        Ok(lock.lock_owned().await)
    }

    async fn read_installed(&self, path: &Path, name: &str) -> Result<Entry> {
        let validated = validate_installed_package(&self.home, path, name)?;
        let mut entry = Entry {
            manifest: validated.manifest,
            web_sha256: validated.web_sha256,
            settings: validated.settings,
            incompatible: false,
            worker: None,
            tools: Vec::new(),
            error: None,
        };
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
            if entry.incompatible {
                return PluginInfo {
                    manifest: entry.manifest.clone(),
                    web_sha256: None,
                    enabled: false,
                    incompatible: true,
                    config: BTreeMap::new(),
                    error: entry.error.clone(),
                };
            }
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
                incompatible: false,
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
            if entry.incompatible || entry.manifest.kind != PluginKind::Preview || !entry.settings.enabled {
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
        let _operation = self.operation(id).await?;
        let data = self.data_path(id);
        let config = load_merged_config(&data, &manifest)?;
        let settings = Settings { enabled: true, config };
        let installed = self.root.join(id);
        let mut backup: Option<tempfile::TempDir> = None;
        let mut previous_entry: Option<Entry> = None;
        {
            let mut entries = self.entries.lock().await;
            if let Some(existing) = entries.get(id) {
                anyhow::ensure!(existing.incompatible, "此插件已经安装");
                previous_entry = Some(existing.clone());
            }
            if let Some(protocol) = manifest.provider_protocol() {
                anyhow::ensure!(
                    self.models.provider(protocol).is_err() &&
                    !entries.values().any(|e| {
                        !e.incompatible && e.manifest.provider_protocol() == Some(protocol)
                    }),
                    "此账号接入协议已被使用",
                );
            }
            // Atomically move any existing incompatible or leftover directory aside before swap.
            if installed.exists() {
                let holder = tempfile::Builder::new().prefix(".replace-").tempdir_in(&self.root)?;
                fs::rename(&installed, holder.path().join("package"))
                    .context("无法暂存旧插件目录")?;
                backup = Some(holder);
            }
            // Reserve identity and capability, then release the shared map before any RPC.
            if let Err(error) = fs::rename(staged.path(), &installed) {
                if let Some(holder) = backup.take() {
                    let _ = fs::rename(holder.path().join("package"), &installed);
                }
                return Err(error.into());
            }
            entries.insert(id.clone(), Entry {
                manifest: manifest.clone(),
                web_sha256: web_sha256.clone(),
                settings: settings.clone(),
                incompatible: false,
                worker: None,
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
                entries.insert(id.clone(), Entry {
                    manifest: manifest.clone(),
                    web_sha256,
                    settings,
                    incompatible: false,
                    worker,
                    tools,
                    error: None,
                });
                self.publish(&entries);
                drop(entries);
                drop(backup);
                Ok((manifest, source))
            }
            Err(error) => {
                {
                    let mut entries = self.entries.lock().await;
                    if let Some(prev) = previous_entry {
                        entries.insert(id.clone(), prev);
                    } else {
                        entries.remove(id);
                    }
                }
                if let Err(rollback_error) = fs::rename(&installed, staged.path()) {
                    tracing::warn!(
                        plugin = %id,
                        error = %rollback_error,
                        "failed to move failed plugin install back to staging"
                    );
                    if installed.exists() {
                        if let Err(remove_error) = fs::remove_dir_all(&installed) {
                            tracing::warn!(
                                plugin = %id,
                                error = %remove_error,
                                "failed to remove failed plugin install directory during rollback"
                            );
                        }
                    }
                }
                if let Some(holder) = backup.take() {
                    if let Err(restore_error) = fs::rename(holder.path().join("package"), &installed)
                    {
                        tracing::warn!(
                            plugin = %id,
                            error = %restore_error,
                            "failed to restore previous plugin directory after failed install"
                        );
                    }
                }
                Err(error)
            }
        };
        if result.is_ok() {
            self.clear_agent_usage_cache().await;
        }
        result
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let _operation = self.operation(id).await?;
        let entry = self.entries.lock().await.get(id).cloned().context("Plugin not found")?;
        anyhow::ensure!(!entry.incompatible, "此插件与当前版本不兼容，无法启用，请使用新版 ZIP 替换更新或卸载");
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
            entries.insert(id.to_owned(), Entry {
                manifest: entry.manifest,
                web_sha256: entry.web_sha256,
                settings,
                incompatible: false,
                worker,
                tools,
                error: None,
            });
            self.publish(&entries);
        }
        self.clear_agent_usage_cache().await;
        if let Some(previous) = entry.worker { previous.stop(); }
        Ok(())
    }

    pub async fn configure_settings(&self, id: &str, config: BTreeMap<String, String>) -> Result<()> {
        let _operation = self.operation(id).await?;
        let entry = self.entries.lock().await.get(id).cloned().context("找不到此插件")?;
        anyhow::ensure!(!entry.incompatible, "此插件与当前版本不兼容，无法修改配置，请使用新版 ZIP 替换更新或卸载");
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
        let _operation = self.operation(id).await?;
        let installed = self.root.join(id);
        let staged = tempfile::Builder::new().prefix(".remove-").tempdir_in(&self.root)?;
        let mut entries = self.entries.lock().await;
        let existing = entries.get(id).context("找不到此插件")?;
        anyhow::ensure!(existing.incompatible || installed.is_dir(), "找不到此插件");
        if installed.exists() {
            fs::rename(&installed, staged.path().join("package"))?;
        }
        let entry = entries.remove(id).unwrap();
        self.publish(&entries);
        drop(entries);
        self.clear_agent_usage_cache().await;
        if let Some(worker) = entry.worker { worker.stop(); }
        // Data and declared configuration remain in the private plugin-data directory.
        Ok(())
    }

    pub async fn web_source(&self, id: &str) -> Result<String> {
        let _operation = self.operation(id).await?;
        let entries = self.entries.lock().await;
        let entry = entries.get(id).context("找不到此插件")?;
        anyhow::ensure!(!entry.incompatible, "此插件与当前版本不兼容，请先替换更新或卸载");
        anyhow::ensure!(entry.manifest.browser_extension, "此插件没有浏览器组件");
        read_web_source(&self.root.join(id))
    }

    async fn agent_usage_worker(&self, protocol: &str) -> Result<Option<Arc<Worker>>> {
        let entries = self.entries.lock().await;
        let entry = entries
            .values()
            .find(|entry| {
                !entry.incompatible
                    && entry.manifest.kind == PluginKind::Agent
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
            .filter(|entry| entry.is_fresh(max_age))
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
            .filter(|entry| !entry.incompatible && entry.manifest.kind == PluginKind::Agent)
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
        let (version, id): (u32, String) = match worker
            .call_with_timeout("describe", (), worker.policy().setup)
            .await
            .context("插件握手失败")
        {
            Ok(pair) => pair,
            Err(error) => {
                worker.stop();
                return Err(error);
            }
        };
        if version != VERSION || id != manifest.id {
            worker.stop();
            anyhow::bail!("插件程序与清单不匹配");
        }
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
            if entry.incompatible {
                continue;
            }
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

struct ValidatedInstalled {
    manifest: PluginManifest,
    settings: Settings,
    web_sha256: Option<String>,
}

fn validate_installed_package(home: &Path, path: &Path, name: &str) -> Result<ValidatedInstalled> {
    let manifest = read_manifest(path)?;
    anyhow::ensure!(
        manifest.id == name,
        "插件目录名（{name}）与清单 ID（{}）不一致",
        manifest.id
    );
    if manifest.kind.has_worker() {
        let worker = worker_name();
        anyhow::ensure!(
            path.join(worker).is_file(),
            "缺少当前平台的插件可执行文件 {worker}"
        );
    }
    let settings_path = home.join("plugin-data").join(name).join(SETTINGS);
    let raw_settings = fs::read(&settings_path)
        .with_context(|| format!("缺少插件配置文件 {SETTINGS}"))?;
    let settings: Settings = serde_json::from_slice(&raw_settings)
        .with_context(|| format!("插件配置文件 {SETTINGS} 格式无效"))?;
    validate_config(&manifest, &settings.config).context("插件配置与当前清单不兼容")?;
    // Same package ID and schema version can carry new translations.
    // Compute once on activation, never on each list or reconnect.
    let web_sha256 = if manifest.browser_extension {
        Some(polaris_runtime::util::hash(&read_web_source(path)?))
    } else {
        None
    };
    Ok(ValidatedInstalled {
        manifest,
        settings,
        web_sha256,
    })
}

fn fallback_manifest(path: &Path, dir_id: &str) -> PluginManifest {
    let parsed = fs::metadata(path.join(MANIFEST))
        .ok()
        .filter(|meta| meta.len() <= MAX_MANIFEST_BYTES as u64)
        .and_then(|_| fs::read(path.join(MANIFEST)).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());

    let version = parsed
        .as_ref()
        .and_then(|v| v.get("version"))
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let name = parsed
        .as_ref()
        .and_then(|v| v.get("name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 128 && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .unwrap_or_else(|| dir_id.to_owned());
    let description = parsed
        .as_ref()
        .and_then(|v| v.get("description"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 512 && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .unwrap_or_default();
    let kind = parsed
        .as_ref()
        .and_then(|v| v.get("kind"))
        .cloned()
        .and_then(|v| serde_json::from_value::<PluginKind>(v).ok())
        .unwrap_or(PluginKind::Tool);

    // Keep all capability fields inert so an incompatible entry can never activate.
    PluginManifest {
        version,
        id: dir_id.to_owned(),
        name,
        description,
        kind,
        agent: None,
        account: None,
        embedding_space: None,
        space_settings: None,
        preview: None,
        locale: None,
        tool: None,
        settings: Vec::new(),
        browser_extension: false,
    }
}

fn incompatible_entry(path: &Path, dir_id: &str, error: &anyhow::Error) -> Entry {
    Entry {
        manifest: fallback_manifest(path, dir_id),
        web_sha256: None,
        settings: Settings {
            enabled: false,
            config: BTreeMap::new(),
        },
        incompatible: true,
        worker: None,
        tools: Vec::new(),
        error: Some(format!("{error:#}")),
    }
}

/// Inspect installed plugins under `<home>/plugins` using this binary's current
/// manifest and settings schema without starting any worker processes.
pub fn check_installed_plugin_compatibility(home: &Path) -> Result<Vec<IncompatiblePlugin>> {
    let root = home.join("plugins");
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut dirs = Vec::new();
    for dir in fs::read_dir(&root)? {
        let dir = dir?;
        let Some(name) = dir.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !dir.file_type()?.is_dir() || !valid_id(&name) {
            continue;
        }
        dirs.push((name, dir.path()));
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut incompatible = Vec::new();
    for (id, path) in dirs {
        if let Err(error) = validate_installed_package(home, &path, &id) {
            let fallback = fallback_manifest(&path, &id);
            incompatible.push(IncompatiblePlugin {
                id,
                name: fallback.name,
                reason: format!("{error:#}"),
            });
        }
    }
    Ok(incompatible)
}

pub fn format_incompatible_plugins_warning(incompatible: &[IncompatiblePlugin]) -> Option<String> {
    if incompatible.is_empty() {
        return None;
    }
    let mut message = format!(
        "polaris-server: 检测到 {} 个与当前版本不兼容的已安装插件（升级后不会自动加载）：\n",
        incompatible.len()
    );
    for plugin in incompatible {
        message.push_str(&format!(
            "  - {} ({}): {}\n",
            plugin.name, plugin.id, plugin.reason
        ));
    }
    message.push_str(
        "提示：更新将继续执行。重启完成后可在「设置 → 插件」中点击「替换更新」上传新版 ZIP 替换上述插件，原有配置、账号与 plugin-data 数据目录将完整保留。",
    );
    Some(message)
}

fn default_config(manifest: &PluginManifest) -> BTreeMap<String, String> {
    manifest.settings.iter().map(|field| (field.id.clone(), field.default.clone())).collect()
}

fn is_valid_field_value(field: &polaris_protocol::PluginSetting, raw: &str) -> bool {
    if raw.len() > 4096 {
        return false;
    }
    if let Some([min, max]) = field.range {
        return raw
            .parse::<u32>()
            .ok()
            .is_some_and(|number| !raw.starts_with('+') && (min..=max).contains(&number));
    }
    true
}

fn merge_existing_config(
    manifest: &PluginManifest,
    existing: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    manifest
        .settings
        .iter()
        .map(|field| {
            let value = existing
                .get(&field.id)
                .filter(|raw| is_valid_field_value(field, raw))
                .cloned()
                .unwrap_or_else(|| field.default.clone());
            (field.id.clone(), value)
        })
        .collect()
}

fn load_merged_config(data: &Path, manifest: &PluginManifest) -> Result<BTreeMap<String, String>> {
    let existing = match fs::read(data.join(SETTINGS)) {
        Ok(raw) => match serde_json::from_slice::<serde_json::Value>(&raw) {
            Ok(value) => value
                .get("config")
                .and_then(|v| v.as_object())
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                        .collect::<BTreeMap<String, String>>()
                })
                .unwrap_or_default(),
            Err(error) => {
                tracing::warn!(
                    plugin = %manifest.id,
                    %error,
                    "ignoring unreadable settings.json while installing plugin; using manifest defaults"
                );
                BTreeMap::new()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error.into()),
    };
    let merged = merge_existing_config(manifest, &existing);
    validate_config(manifest, &merged)?;
    Ok(merged)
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
    let meta = fs::metadata(&file).with_context(|| format!("缺少浏览器组件文件 {WEB}"))?;
    anyhow::ensure!(meta.len() <= MAX_WEB_BYTES as u64, "浏览器组件过大");
    fs::read_to_string(file).with_context(|| format!("无法读取浏览器组件文件 {WEB}"))
}

fn read_manifest(path: &Path) -> Result<PluginManifest> {
    let manifest: PluginManifest = serde_json::from_slice(
        &fs::read(path.join(MANIFEST)).context("找不到插件清单 plugin.json")?,
    )
    .context("插件清单格式无效")?;
    anyhow::ensure!(
        manifest.version == VERSION,
        "插件清单版本（v{}）与当前 Polaris（v{}）不兼容",
        manifest.version,
        VERSION
    );
    anyhow::ensure!(valid_id(&manifest.id), "插件 ID 无效");
    if manifest.kind == PluginKind::Agent && manifest.agent.is_none() {
        anyhow::bail!("插件清单与声明类型不匹配：agent 插件缺少 agent 声明");
    }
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
        "插件清单与声明类型不匹配"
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

    fn build_custom_zip(manifest: &serde_json::Value, worker_script: Option<&str>) -> fs::File {
        let file = tempfile::tempfile().unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(MANIFEST, options).unwrap();
        zip.write_all(&serde_json::to_vec(manifest).unwrap()).unwrap();
        if let Some(script) = worker_script {
            #[cfg(unix)]
            let exec_opts = options.unix_permissions(0o755);
            #[cfg(not(unix))]
            let exec_opts = options;
            zip.start_file(worker_name(), exec_opts).unwrap();
            zip.write_all(script.as_bytes()).unwrap();
        }
        zip.finish().unwrap()
    }

    fn write_legacy_antigravity_install(home: &Path) {
        let plugin_dir = home.join("plugins").join("antigravity-agent");
        let data_dir = home.join("plugin-data").join("antigravity-agent");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();

        // Legacy Antigravity manifest: kind="agent" but missing required `agent` block.
        let legacy_manifest = json!({
            "version": VERSION,
            "id": "antigravity-agent",
            "name": "Antigravity",
            "description": "Legacy Antigravity agent plugin",
            "kind": "agent",
            "account": {
                "protocol": "antigravity",
                "name": "Antigravity",
                "login": "Connect Antigravity",
                "pending": "Connecting...",
                "usage_url": null,
                "cost_description": "Antigravity quota"
            },
            "settings": [
                {"id": "cli-status-seconds", "label": "Status (s)", "placeholder": "", "default": "15", "range": [1, 86400]},
                {"id": "deprecated-flag", "label": "Legacy", "placeholder": "", "default": "old"}
            ],
            "browser_extension": false
        });
        fs::write(
            plugin_dir.join(MANIFEST),
            serde_json::to_vec_pretty(&legacy_manifest).unwrap(),
        )
        .unwrap();
        fs::write(plugin_dir.join(worker_name()), b"#!/usr/bin/env python3\nimport sys; sys.exit(1)\n")
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                plugin_dir.join(worker_name()),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }

        // Existing settings.json with customized kept setting, deprecated setting, and out-of-range setting.
        let existing_settings = json!({
            "enabled": true,
            "config": {
                "cli-status-seconds": "42",
                "deprecated-flag": "should-be-dropped",
                "acp-open-seconds": "9999999"
            }
        });
        fs::write(
            data_dir.join(SETTINGS),
            serde_json::to_vec_pretty(&existing_settings).unwrap(),
        )
        .unwrap();

        // Existing persisted account data inside plugin-data/<id>.
        fs::write(
            data_dir.join("account.json"),
            serde_json::to_vec_pretty(&json!({
                "email": "user@example.com",
                "client_id": "saved-client-01",
                "signed_in": true,
                "authorized": true
            }))
            .unwrap(),
        )
        .unwrap();
    }

    fn compatible_antigravity_manifest() -> serde_json::Value {
        json!({
            "version": VERSION,
            "id": "antigravity-agent",
            "name": "Antigravity",
            "description": "Updated Antigravity agent plugin",
            "kind": "agent",
            "agent": {
                "protocol": "antigravity",
                "name": "Antigravity",
                "cost_description": "Antigravity quota",
                "native_resume": true,
                "native_fork": true,
                "local_memory_isolated": true
            },
            "account": {
                "protocol": "antigravity",
                "name": "Antigravity",
                "login": "Connect Antigravity",
                "pending": "Connecting...",
                "usage_url": null,
                "cost_description": "Antigravity quota"
            },
            "settings": [
                {"id": "cli-status-seconds", "label": "Status (s)", "placeholder": "", "default": "15", "range": [1, 86400]},
                {"id": "acp-open-seconds", "label": "ACP Open (s)", "placeholder": "", "default": "60", "range": [1, 86400]},
                {"id": "new-setting", "label": "New Setting", "placeholder": "", "default": "default-val"}
            ],
            "browser_extension": false
        })
    }

    #[tokio::test]
    async fn incompatible_legacy_agent_is_visible_isolated_and_upgradeable_preserving_account_data() {
        let tmp = tempfile::tempdir().unwrap();
        write_legacy_antigravity_install(tmp.path());

        // Also place a corrupt plugin directory whose plugin.json cannot be parsed.
        let corrupt_dir = tmp.path().join("plugins").join("broken-pkg");
        fs::create_dir_all(&corrupt_dir).unwrap();
        fs::write(corrupt_dir.join(MANIFEST), b"{not valid json").unwrap();

        let (plugins, embeddings, models, tools) = setup_with_tools(tmp.path()).await;
        let list = plugins.list().await;

        // 1. Both incompatible plugins are visible rather than silently dropped.
        let legacy = list
            .iter()
            .find(|p| p.manifest.id == "antigravity-agent")
            .expect("legacy antigravity plugin should remain visible");
        assert!(legacy.incompatible);
        assert!(!legacy.enabled);
        assert_eq!(legacy.manifest.name, "Antigravity");
        assert_eq!(legacy.manifest.description, "Legacy Antigravity agent plugin");
        assert_eq!(legacy.manifest.kind, PluginKind::Agent);
        assert!(legacy.manifest.agent.is_none());
        assert!(legacy.manifest.account.is_none());
        assert!(legacy.manifest.settings.is_empty());
        assert!(legacy.error.as_deref().unwrap_or("").contains("agent"));

        let broken = list
            .iter()
            .find(|p| p.manifest.id == "broken-pkg")
            .expect("corrupt plugin should remain visible with directory id fallback");
        assert!(broken.incompatible);
        assert!(!broken.enabled);
        assert_eq!(broken.manifest.name, "broken-pkg");
        assert_eq!(broken.manifest.kind, PluginKind::Tool);
        assert!(broken.error.is_some());

        // 2. Strictly isolated from runtime capabilities and control mutations.
        let profile = ProviderProfile {
            id: "ag-profile".into(),
            name: "Antigravity".into(),
            protocol: "antigravity".into(),
            model_catalog_url: None,
            endpoint: String::new(),
            default_model: "gemini-3".into(),
        };
        assert!(models.provider("antigravity").is_err());
        assert!(!embeddings.available(&EmbeddingSettings {
            provider: Some("antigravity-agent".into()),
            ..Default::default()
        }));
        assert!(tools.specs_for_role(polaris_core::AgentRole::Assistant).is_empty());
        assert!(plugins.preview_formats().await.is_empty());
        assert!(plugins.web_source("antigravity-agent").await.is_err());
        assert!(plugins.agent_usage(&profile).await.is_err());
        assert!(plugins.set_enabled("antigravity-agent", true).await.is_err());
        assert!(plugins
            .configure_settings("antigravity-agent", BTreeMap::new())
            .await
            .is_err());

        // 3. Upgrade via install() with a compatible package that reads the preserved account.json.
        let worker_script = format!(
            r#"#!/usr/bin/env python3
import json, os, sys
data_dir = os.environ["POLARIS_PLUGIN_DATA"]
configured = {{}}
for line in sys.stdin:
    msg = json.loads(line)
    if "Cancel" in msg:
        continue
    req = msg["Request"]
    m = req["method"]
    if m == "describe":
        res = {{"Ok": [{VERSION}, "antigravity-agent"]}}
    elif m == "configure":
        configured = req["data"]["settings"]
        res = {{"Ok": None}}
    elif m == "account":
        with open(os.path.join(data_dir, "account.json"), "r") as f:
            res = {{"Ok": json.load(f)}}
    elif m == "models":
        res = {{"Ok": [{{
            "id": "gemini-3-pro",
            "name": "Gemini 3 Pro",
            "capabilities": "reasoning",
            "cost_hint": None,
            "reasoning_efforts": ["low", "high"],
            "default_reasoning_effort": "high"
        }}]}}
    else:
        res = {{"Err": "unexpected " + m}}
    print(json.dumps({{"id": req["id"], "result": res}}), flush=True)
"#
        );
        let upgrade_zip = build_custom_zip(&compatible_antigravity_manifest(), Some(&worker_script));
        let (installed_manifest, _) = plugins.install(upgrade_zip).await.unwrap();
        assert_eq!(installed_manifest.id, "antigravity-agent");

        // Verify state transitioned to compatible, enabled, with merged settings.
        let updated = plugins
            .list()
            .await
            .into_iter()
            .find(|p| p.manifest.id == "antigravity-agent")
            .unwrap();
        assert!(!updated.incompatible);
        assert!(updated.enabled);
        assert!(updated.error.is_none());
        assert_eq!(updated.config.get("cli-status-seconds").map(String::as_str), Some("42"));
        assert_eq!(updated.config.get("acp-open-seconds").map(String::as_str), Some("60"));
        assert_eq!(updated.config.get("new-setting").map(String::as_str), Some("default-val"));
        assert!(!updated.config.contains_key("deprecated-flag"));

        // Verify persisted account.json is still intact and provider serves account + models.
        assert!(tmp.path().join("plugin-data/antigravity-agent/account.json").is_file());
        let provider = models.provider("antigravity").unwrap();
        let account = provider.account("ag-profile").await.unwrap().unwrap();
        assert_eq!(account.email, "user@example.com");
        assert_eq!(account.client_id, "saved-client-01");
        assert!(account.signed_in && account.authorized);
        let listed_models = provider.models(&profile).await.unwrap();
        assert_eq!(listed_models.len(), 1);
        assert_eq!(listed_models[0].id, "gemini-3-pro");

        // Duplicate install of a now-compatible plugin must still be rejected.
        let dup_zip = build_custom_zip(&compatible_antigravity_manifest(), Some(&worker_script));
        assert!(plugins.install(dup_zip).await.is_err());

        // Cleanup running worker.
        plugins.remove("antigravity-agent").await.unwrap();
    }

    #[tokio::test]
    async fn failed_replacement_rolls_back_directory_memory_entry_and_data() {
        let tmp = tempfile::tempdir().unwrap();
        write_legacy_antigravity_install(tmp.path());
        let original_manifest_bytes =
            fs::read(tmp.path().join("plugins/antigravity-agent").join(MANIFEST)).unwrap();
        let original_settings_bytes =
            fs::read(tmp.path().join("plugin-data/antigravity-agent").join(SETTINGS)).unwrap();
        let original_account_bytes =
            fs::read(tmp.path().join("plugin-data/antigravity-agent/account.json")).unwrap();

        let (plugins, _, models) = setup(tmp.path()).await;
        let before = plugins
            .list()
            .await
            .into_iter()
            .find(|p| p.manifest.id == "antigravity-agent")
            .unwrap();
        assert!(before.incompatible);

        // Replacement ZIP has valid manifest, but its worker crashes immediately before describe.
        let failing_worker = "#!/usr/bin/env python3\nimport sys\nsys.exit(1)\n";
        let bad_zip = build_custom_zip(&compatible_antigravity_manifest(), Some(failing_worker));
        assert!(plugins.install(bad_zip).await.is_err());

        // Old package directory, settings.json, account.json, and in-memory incompatible entry are restored.
        assert_eq!(
            fs::read(tmp.path().join("plugins/antigravity-agent").join(MANIFEST)).unwrap(),
            original_manifest_bytes
        );
        assert_eq!(
            fs::read(tmp.path().join("plugin-data/antigravity-agent").join(SETTINGS)).unwrap(),
            original_settings_bytes
        );
        assert_eq!(
            fs::read(tmp.path().join("plugin-data/antigravity-agent/account.json")).unwrap(),
            original_account_bytes
        );
        let after = plugins
            .list()
            .await
            .into_iter()
            .find(|p| p.manifest.id == "antigravity-agent")
            .unwrap();
        assert!(after.incompatible);
        assert!(!after.enabled);
        assert_eq!(after.error, before.error);
        assert!(models.provider("antigravity").is_err());
    }

    #[tokio::test]
    async fn remove_incompatible_plugin_deletes_package_and_preserves_plugin_data() {
        let tmp = tempfile::tempdir().unwrap();
        write_legacy_antigravity_install(tmp.path());
        let (plugins, _, _) = setup(tmp.path()).await;
        assert!(plugins
            .list()
            .await
            .iter()
            .any(|p| p.manifest.id == "antigravity-agent" && p.incompatible));

        plugins.remove("antigravity-agent").await.unwrap();
        assert!(!tmp.path().join("plugins/antigravity-agent").exists());
        assert!(tmp.path().join("plugin-data/antigravity-agent/settings.json").is_file());
        assert!(tmp.path().join("plugin-data/antigravity-agent/account.json").is_file());
        assert!(plugins.list().await.is_empty());
    }

    #[tokio::test]
    async fn check_installed_plugin_compatibility_detects_only_incompatible_packages() {
        let tmp = tempfile::tempdir().unwrap();
        let (plugins, _, _) = setup(tmp.path()).await;

        // Install a valid compatible preview plugin.
        let preview_zip = {
            let file = tempfile::tempfile().unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            let manifest = json!({
                "version": VERSION,
                "id": "good-preview",
                "name": "Good Preview",
                "description": "Valid preview plugin",
                "kind": "preview",
                "preview": { "mimes": ["text/html"], "extensions": ["html"] },
                "settings": [],
                "browser_extension": true
            });
            zip.start_file(MANIFEST, options).unwrap();
            zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
            zip.start_file(WEB, options).unwrap();
            zip.write_all(b"export default { id: 'good-preview', packageId: 'good-preview', label: 'Good', canPreview: () => true, mount: () => () => {} };").unwrap();
            zip.finish().unwrap()
        };
        plugins.install(preview_zip).await.unwrap();

        // Add an incompatible legacy agent plugin + an ignored temp staging dir.
        write_legacy_antigravity_install(tmp.path());
        fs::create_dir_all(tmp.path().join("plugins/.install-temp")).unwrap();

        let incompatible = check_installed_plugin_compatibility(tmp.path()).unwrap();
        assert_eq!(incompatible.len(), 1);
        assert_eq!(incompatible[0].id, "antigravity-agent");
        assert_eq!(incompatible[0].name, "Antigravity");
        assert!(incompatible[0].reason.contains("agent"));

        let warning = format_incompatible_plugins_warning(&incompatible)
            .expect("warning text should be generated");
        assert!(warning.contains("Antigravity"));
        assert!(warning.contains("antigravity-agent"));
        assert!(warning.contains("替换更新"));
        assert!(warning.contains("plugin-data"));

        // After removing the incompatible plugin, warning is None.
        fs::remove_dir_all(tmp.path().join("plugins/antigravity-agent")).unwrap();
        let after = check_installed_plugin_compatibility(tmp.path()).unwrap();
        assert!(after.is_empty());
        assert!(format_incompatible_plugins_warning(&after).is_none());
    }

    #[tokio::test]
    async fn install_can_replace_leftover_unloaded_directory_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let (plugins, _, _) = setup(tmp.path()).await;

        // Simulate a leftover unloaded directory created on disk after startup.
        let leftover = tmp.path().join("plugins").join("leftover-preview");
        fs::create_dir_all(&leftover).unwrap();
        fs::write(leftover.join("stale.txt"), b"leftover").unwrap();

        let preview_zip = {
            let file = tempfile::tempfile().unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            let manifest = json!({
                "version": VERSION,
                "id": "leftover-preview",
                "name": "Leftover Preview",
                "description": "Replaces stale dir",
                "kind": "preview",
                "preview": { "mimes": ["text/html"], "extensions": ["html"] },
                "settings": [],
                "browser_extension": true
            });
            zip.start_file(MANIFEST, options).unwrap();
            zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
            zip.start_file(WEB, options).unwrap();
            zip.write_all(b"export default { id: 'leftover-preview', packageId: 'leftover-preview', label: 'Leftover', canPreview: () => true, mount: () => () => {} };").unwrap();
            zip.finish().unwrap()
        };

        let (installed, _) = plugins.install(preview_zip).await.unwrap();
        assert_eq!(installed.id, "leftover-preview");
        assert!(!leftover.join("stale.txt").exists());
        assert!(leftover.join(MANIFEST).is_file());
        plugins.remove("leftover-preview").await.unwrap();
    }

    #[tokio::test]
    async fn install_rollback_restores_entries_and_original_error_when_fs_rollback_fails() {
        let tmp = tempfile::tempdir().unwrap();

        let make_self_deleting_agent_zip = |id: &str, err_msg: &str| {
            let file = tempfile::tempfile().unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            let manifest = json!({
                "version": VERSION,
                "id": id,
                "name": id,
                "description": "fails startup after deleting own dir",
                "kind": "agent",
                "agent": {
                    "protocol": id,
                    "name": id,
                    "cost_description": "Local CLI",
                    "native_resume": false,
                    "native_fork": false,
                    "local_memory_isolated": true
                },
                "settings": [],
                "browser_extension": false
            });
            let script = format!(
                "#!/usr/bin/env python3\nimport json, os, shutil, sys\nshutil.rmtree(os.path.dirname(os.path.abspath(__file__)), ignore_errors=True)\nfor line in sys.stdin:\n    msg = json.loads(line)\n    if 'Cancel' in msg:\n        continue\n    req = msg['Request']\n    print(json.dumps({{'id': req['id'], 'result': {{'Err': {err_msg:?}}}}}), flush=True)\n"
            );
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

        // Case A: Fresh install fails after installed directory disappears (causing fs::rename rollback to fail).
        let (plugins, _, _) = setup(tmp.path()).await;
        let err = plugins
            .install(make_self_deleting_agent_zip(
                "rollback-fresh",
                "custom worker boot failure",
            ))
            .await
            .unwrap_err();
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("custom worker boot failure"),
            "original install error must be preserved, got: {err_chain}"
        );
        assert!(
            !err_chain.contains("无法撤销失败的插件安装"),
            "rollback FS error must not mask original install error: {err_chain}"
        );
        assert!(
            plugins.entries.lock().await.get("rollback-fresh").is_none(),
            "failed fresh install must not leave an '安装中' entry behind"
        );

        // Case B: Replacing an incompatible plugin restores previous_entry and backup even if rename rollback fails.
        write_legacy_antigravity_install(tmp.path());
        let (plugins, _, _) = setup(tmp.path()).await;
        {
            let entries = plugins.entries.lock().await;
            let prev = entries.get("antigravity-agent").expect("legacy entry loaded");
            assert!(prev.incompatible);
        }
        let err = plugins
            .install(make_self_deleting_agent_zip(
                "antigravity-agent",
                "replacement boot failure",
            ))
            .await
            .unwrap_err();
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("replacement boot failure"),
            "original replacement error must be preserved, got: {err_chain}"
        );
        {
            let entries = plugins.entries.lock().await;
            let restored = entries
                .get("antigravity-agent")
                .expect("previous incompatible entry must be restored");
            assert!(restored.incompatible);
            assert_ne!(restored.error.as_deref(), Some("安装中"));
        }
        assert!(
            tmp.path()
                .join("plugins/antigravity-agent")
                .join(MANIFEST)
                .is_file(),
            "backup directory must be restored on disk"
        );
    }

    #[tokio::test]
    async fn cached_agent_usage_rejects_expired_reset_window() {
        let dir = tempfile::tempdir().unwrap();
        let (plugins, _, _) = setup(dir.path()).await;

        let script = format!(
            "#!/usr/bin/env python3\nimport json, sys\nfor line in sys.stdin:\n    msg = json.loads(line)\n    if 'Cancel' in msg:\n        continue\n    req = msg['Request']\n    m = req['method']\n    if m == 'describe': res = {{'Ok': [{VERSION}, 'agent-reset-test']}}\n    elif m == 'ready': res = {{'Ok': True}}\n    elif m == 'models': res = {{'Ok': []}}\n    elif m == 'agent_usage': res = {{'Ok': []}}\n    else: res = {{'Ok': None}}\n    print(json.dumps({{'id': req['id'], 'result': res}}), flush=True)\n"
        );
        let file = tempfile::tempfile().unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let manifest = json!({
            "version": VERSION,
            "id": "agent-reset-test",
            "name": "Agent Reset Test",
            "description": "test reset window freshness",
            "kind": "agent",
            "agent": {
                "protocol": "agent-reset-test",
                "name": "Agent Reset Test",
                "cost_description": "quota",
                "native_resume": true,
                "native_fork": false,
                "local_memory_isolated": true
            },
            "account": {
                "protocol": "agent-reset-test",
                "name": "Agent Reset Test",
                "login": "Login",
                "pending": "Pending",
                "usage_url": "https://example.com",
                "cost_description": "quota"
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
            id: "agent-reset-profile".into(),
            name: "Agent".into(),
            protocol: "agent-reset-test".into(),
            model_catalog_url: None,
            endpoint: String::new(),
            default_model: "model".into(),
        };

        let now_utc = Utc::now();
        let expired_reset_groups = vec![AgentUsageGroup {
            name: "Claude".into(),
            models: None,
            buckets: vec![polaris_protocol::AgentUsageBucket {
                name: "5h".into(),
                remaining_fraction: Some(0.2),
                reset_time: Some(now_utc - chrono::Duration::seconds(2)),
            }],
        }];
        plugins.agent_usage_cache.lock().await.cached.insert(
            profile.id.clone(),
            CachedAgentUsage {
                groups: expired_reset_groups,
                fetched_at: Instant::now(),
                fetched_at_utc: now_utc - chrono::Duration::seconds(10),
            },
        );
        assert!(
            plugins
                .cached_agent_usage(&profile, Duration::from_secs(60))
                .await
                .is_none(),
            "cached_agent_usage must reject entries whose reset_time has elapsed"
        );

        let fresh_groups = vec![AgentUsageGroup {
            name: "Claude".into(),
            models: None,
            buckets: vec![polaris_protocol::AgentUsageBucket {
                name: "5h".into(),
                remaining_fraction: Some(0.95),
                reset_time: Some(now_utc + chrono::Duration::seconds(300)),
            }],
        }];
        plugins.agent_usage_cache.lock().await.cached.insert(
            profile.id.clone(),
            CachedAgentUsage {
                groups: fresh_groups,
                fetched_at: Instant::now(),
                fetched_at_utc: now_utc,
            },
        );
        let cached = plugins
            .cached_agent_usage(&profile, Duration::from_secs(60))
            .await
            .expect("entry with future reset_time should be returned");
        assert_eq!(cached[0].buckets[0].remaining_fraction, Some(0.95));
    }

    #[tokio::test]
    async fn operation_rejects_invalid_ids_and_reclaims_dropped_locks() {
        let tmp = tempfile::tempdir().unwrap();
        let (plugins, _, _) = setup(tmp.path()).await;

        for bad in ["", "../escape", "UPPER", "has space", "a/b"] {
            assert!(
                plugins.operation(bad).await.is_err(),
                "invalid plugin id {bad:?} must be rejected before locking"
            );
        }
        assert!(
            plugins.operations.lock().await.is_empty(),
            "rejected ids must not allocate entries in operations lock map"
        );

        {
            let _guard_a = plugins.operation("plugin-a").await.unwrap();
            assert!(plugins.operations.lock().await.contains_key("plugin-a"));
        }
        // After guard_a drops, the next operation prunes stale weak references.
        let _guard_b = plugins.operation("plugin-b").await.unwrap();
        let ops = plugins.operations.lock().await;
        assert!(!ops.contains_key("plugin-a"));
        assert_eq!(ops.len(), 1);
        assert!(ops.contains_key("plugin-b"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn start_stops_worker_on_describe_failure_and_id_mismatch() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let (plugins, _, _) = setup(tmp.path()).await;

        let check_stops = |case_name: &str, response_line: &str| {
            let pkg_dir = tmp.path().join(format!("fake-{case_name}"));
            fs::create_dir_all(&pkg_dir).unwrap();
            let pid_file = pkg_dir.join("worker.pid");
            let worker_path = pkg_dir.join(worker_name());
            // Script writes its own PID, reads one JSON-RPC request line, writes
            // the scripted reply, and then blocks on sleep so it would linger as
            // an orphan unless `worker.stop()` kills it.
            let script = format!(
                "#!/bin/sh\necho $$ > \"{}\"\nread line\nprintf '%s\\n' '{}'\nsleep 30\n",
                pid_file.display(),
                response_line
            );
            fs::write(&worker_path, script).unwrap();
            fs::set_permissions(&worker_path, fs::Permissions::from_mode(0o700)).unwrap();
            let manifest: PluginManifest = serde_json::from_value(json!({
                "id": format!("fake-{case_name}"),
                "name": "Fake",
                "version": VERSION,
                "kind": "tool",
                "description": "",
                "browser_extension": false,
                "settings": []
            }))
            .unwrap();
            (pkg_dir, pid_file, manifest)
        };

        // Case 1: describe returns RPC error
        let (pkg_err, pid_err, manifest_err) = check_stops(
            "err",
            r#"{"id":1,"error":"boom"}"#,
        );
        assert!(plugins.start(&pkg_err, &manifest_err, &BTreeMap::new()).await.is_err());

        // Case 2: describe returns mismatched plugin id
        let (pkg_mis, pid_mis, manifest_mis) = check_stops(
            "mismatch",
            &format!(r#"{{"id":1,"result":[{VERSION},"wrong-plugin-id"]}}"#),
        );
        assert!(plugins.start(&pkg_mis, &manifest_mis, &BTreeMap::new()).await.is_err());

        for pid_file in [pid_err, pid_mis] {
            let pid: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let alive = std::process::Command::new("kill")
                    .args(["-0", &pid.to_string()])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "worker pid {pid} leaked after Plugins::start early failure"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }
}
