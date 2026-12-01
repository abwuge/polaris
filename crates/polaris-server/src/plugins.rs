//! Installed packages are independent processes. Only their manifests enter the host.
use std::{
    collections::BTreeMap,
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use polaris_protocol::{PluginInfo, PluginKind, PluginManifest};
use polaris_runtime::{
    llm::models::{ModelProvider, Models},
    memory::embedding::Embeddings,
    plugin_io::{Worker, VERSION},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use crate::model_plugin::AccountPlugin;

const MANIFEST: &str = "plugin.json";
const SETTINGS: &str = "settings.json";
const WEB: &str = "transport.js";

fn worker_name() -> &'static str {
    if cfg!(windows) {
        "worker.exe"
    } else {
        "worker"
    }
}

#[derive(Deserialize, Serialize)]
struct Settings {
    enabled: bool,
    endpoint: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            endpoint: String::new(),
        }
    }
}

struct Entry {
    manifest: PluginManifest,
    settings: Settings,
    worker: Option<Arc<Worker>>,
    error: Option<String>,
}

pub struct Plugins {
    root: PathBuf,
    home: PathBuf,
    endpoint: SocketAddr,
    token: String,
    entries: Mutex<BTreeMap<String, Entry>>,
    base: Vec<Arc<dyn ModelProvider>>,
    models: Arc<Models>,
    embeddings: Embeddings,
}

impl Plugins {
    pub async fn open(
        home: PathBuf,
        local: SocketAddr,
        token: String,
        base: Vec<Arc<dyn ModelProvider>>,
        models: Arc<Models>,
        embeddings: Embeddings,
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
            base,
            models,
            embeddings,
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

    async fn read_installed(&self, path: &Path, name: &str) -> Result<Entry> {
        let manifest = read_manifest(path)?;
        anyhow::ensure!(manifest.id == name, "插件目录名与声明不匹配");
        let settings = serde_json::from_slice(&fs::read(path.join(SETTINGS))?)?;
        let mut entry = Entry {
            manifest,
            settings,
            worker: None,
            error: None,
        };
        if entry.settings.enabled {
            match self
                .start(path, &entry.manifest, &entry.settings.endpoint)
                .await
            {
                Ok(worker) => entry.worker = Some(worker),
                Err(error) => entry.error = Some(error.to_string()),
            }
        }
        Ok(entry)
    }

    pub async fn list(&self) -> Vec<PluginInfo> {
        self.entries
            .lock()
            .await
            .values()
            .map(|entry| PluginInfo {
                manifest: entry.manifest.clone(),
                enabled: entry
                    .worker
                    .as_ref()
                    .is_some_and(|worker| worker.is_alive()),
                endpoint: entry.settings.endpoint.clone(),
                error: entry.error.clone().or_else(|| {
                    entry
                        .worker
                        .as_ref()
                        .is_some_and(|worker| !worker.is_alive())
                        .then(|| "插件进程已退出".to_owned())
                }),
            })
            .collect()
    }

    pub async fn install(&self, input: &Path) -> Result<()> {
        anyhow::ensure!(input.is_absolute(), "请输入服务所在电脑上的绝对路径");
        let source = if input.file_name().is_some_and(|name| name == MANIFEST) && input.is_file() {
            input.parent().context("找不到插件包目录")?
        } else {
            input
        };
        anyhow::ensure!(
            source.join(MANIFEST).is_file(),
            "请选中具体插件包里的 plugin.json，或填写包含它的插件包目录",
        );
        anyhow::ensure!(
            source.join(worker_name()).is_file(),
            "插件包缺少可执行文件。请选择已构建的插件包",
        );
        let manifest = read_manifest(source)?;
        let mut entries = self.entries.lock().await;
        anyhow::ensure!(!entries.contains_key(&manifest.id), "此插件已经安装");
        match manifest.kind {
            PluginKind::Account => {
                let protocol = &manifest.account.as_ref().unwrap().protocol;
                anyhow::ensure!(
                    self.models.provider(protocol).is_err()
                        && !entries.values().any(|entry| {
                            entry
                                .manifest
                                .account
                                .as_ref()
                                .is_some_and(|ui| &ui.protocol == protocol)
                        }),
                    "此账号接入协议已被使用",
                );
            }
            PluginKind::Embedding => anyhow::ensure!(
                entries
                    .values()
                    .all(|entry| entry.manifest.kind != PluginKind::Embedding),
                "请先卸载当前本地向量插件",
            ),
            PluginKind::Transport => {}
        }

        let staged = tempfile::Builder::new()
            .prefix(".install-")
            .tempdir_in(&self.root)?;
        fs::copy(source.join(MANIFEST), staged.path().join(MANIFEST))?;
        fs::copy(
            source.join(worker_name()),
            staged.path().join(worker_name()),
        )?;
        if manifest.kind == PluginKind::Transport {
            fs::copy(source.join(WEB), staged.path().join(WEB)).context("缺少浏览器传输组件")?;
        }
        let settings = Settings::default();
        write_settings(staged.path(), &settings)?;
        let installed = self.root.join(&manifest.id);
        anyhow::ensure!(!installed.exists(), "插件目录已存在");
        fs::rename(staged.path(), &installed)?;
        let worker = match self.start(&installed, &manifest, "").await {
            Ok(worker) => worker,
            Err(error) => {
                fs::rename(&installed, staged.path()).context("无法撤销失败的插件安装")?;
                return Err(error);
            }
        };
        let entry = Entry {
            manifest: manifest.clone(),
            settings,
            worker: Some(worker),
            error: None,
        };
        entries.insert(manifest.id, entry);
        self.publish(&entries);
        Ok(())
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let mut entries = self.entries.lock().await;
        let entry = entries.get_mut(id).context("找不到此插件")?;
        if enabled
            && entry
                .worker
                .as_ref()
                .is_some_and(|worker| worker.is_alive())
        {
            return Ok(());
        }
        let path = self.root.join(id);
        let worker = if enabled {
            Some(
                self.start(&path, &entry.manifest, &entry.settings.endpoint)
                    .await?,
            )
        } else {
            None
        };
        let settings = Settings {
            enabled,
            endpoint: entry.settings.endpoint.clone(),
        };
        write_settings(&path, &settings)?;
        if let Some(previous) = entry.worker.take() {
            previous.stop();
        }
        entry.settings = settings;
        entry.worker = worker;
        entry.error = None;
        self.publish(&entries);
        Ok(())
    }

    pub async fn configure_endpoint(&self, id: &str, endpoint: String) -> Result<()> {
        let mut entries = self.entries.lock().await;
        let entry = entries.get_mut(id).context("找不到此插件")?;
        anyhow::ensure!(
            entry.manifest.kind == PluginKind::Transport,
            "此插件无需配置连接地址"
        );
        let path = self.root.join(id);
        let endpoint = endpoint.trim().to_owned();
        let settings = Settings {
            enabled: entry.settings.enabled,
            endpoint,
        };
        if let Some(worker) = &entry.worker {
            self.configure(worker, &settings.endpoint).await?;
        }
        if let Err(error) = write_settings(&path, &settings) {
            if let Some(worker) = &entry.worker {
                let _ = self.configure(worker, &entry.settings.endpoint).await;
            }
            return Err(error);
        }
        entry.settings = settings;
        Ok(())
    }

    pub async fn remove(&self, id: &str) -> Result<()> {
        let mut entries = self.entries.lock().await;
        let entry = entries.get_mut(id).context("找不到此插件")?;
        let installed = self.root.join(id);
        let staged = tempfile::Builder::new()
            .prefix(".remove-")
            .tempdir_in(&self.root)?;
        fs::rename(&installed, staged.path().join("package"))?;
        if let Some(worker) = entry.worker.take() {
            worker.stop();
        }
        entries.remove(id);
        self.publish(&entries);
        Ok(())
    }

    pub async fn web_source(&self, id: &str) -> Result<String> {
        let entries = self.entries.lock().await;
        let entry = entries.get(id).context("找不到此插件")?;
        anyhow::ensure!(
            entry.manifest.kind == PluginKind::Transport,
            "此插件没有浏览器组件"
        );
        let file = self.root.join(id).join(WEB);
        anyhow::ensure!(fs::metadata(&file)?.len() <= 256 * 1024, "浏览器组件过大");
        Ok(fs::read_to_string(file)?)
    }

    async fn start(
        &self,
        path: &Path,
        manifest: &PluginManifest,
        endpoint: &str,
    ) -> Result<Arc<Worker>> {
        let worker = Worker::start(&path.join(worker_name()), &self.home)?;
        let (version, id): (u32, String) =
            tokio::time::timeout(Duration::from_secs(5), worker.call("describe", ()))
                .await
                .context("插件握手超时")??;
        anyhow::ensure!(
            version == VERSION && id == manifest.id,
            "插件程序与清单不匹配"
        );
        if manifest.kind == PluginKind::Transport {
            self.configure(&worker, endpoint).await?;
        }
        Ok(worker)
    }

    async fn configure(&self, worker: &Worker, endpoint: &str) -> Result<()> {
        tokio::time::timeout(
            Duration::from_secs(5),
            worker.call::<()>(
                "configure",
                json!({
                    "endpoint": endpoint,
                    "host": format!("ws://{}/ws", self.endpoint),
                    "token": self.token,
                }),
            ),
        )
        .await
        .context("插件配置超时")??;
        Ok(())
    }

    fn publish(&self, entries: &BTreeMap<String, Entry>) {
        let mut providers = self.base.clone();
        let mut local = None;
        for entry in entries.values() {
            let Some(worker) = &entry.worker else {
                continue;
            };
            if let Some(account) = &entry.manifest.account {
                providers.push(Arc::new(AccountPlugin {
                    worker: worker.clone(),
                    protocols: [account.protocol.clone()],
                }));
            }
            if let Some(space) = &entry.manifest.embedding_space {
                local = Some((worker.clone(), space.clone()));
            }
        }
        self.models.set_providers(providers);
        self.embeddings.set_local_plugin(local);
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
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
        manifest.account.is_some() == (manifest.kind == PluginKind::Account)
            && manifest.embedding_space.is_some() == (manifest.kind == PluginKind::Embedding),
        "插件清单与功能类型不匹配"
    );
    if let Some(account) = &manifest.account {
        anyhow::ensure!(valid_id(&account.protocol), "账号接入协议无效");
        let url = url::Url::parse(&account.usage_url)?;
        anyhow::ensure!(url.scheme() == "https", "用量页面必须使用 HTTPS");
    }
    Ok(manifest)
}

fn write_settings(path: &Path, settings: &Settings) -> Result<()> {
    use std::io::Write;
    let mut staged = tempfile::NamedTempFile::new_in(path)?;
    staged.write_all(&serde_json::to_vec(settings)?)?;
    staged
        .persist(path.join(SETTINGS))
        .map_err(|error| error.error)?;
    Ok(())
}
