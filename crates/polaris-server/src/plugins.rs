//! Installed packages are independent processes. Only their manifests enter the host.
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Seek, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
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
pub(crate) const MAX_PACKAGE_BYTES: usize = 128 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_WEB_BYTES: usize = 256 * 1024;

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

    pub async fn install(&self, file: fs::File) -> Result<(PluginManifest, Option<String>)> {
        let staged = tempfile::Builder::new()
            .prefix(".install-")
            .tempdir_in(&self.root)?;
        let path = staged.path().to_owned();
        let (manifest, source) =
            tokio::task::spawn_blocking(move || unpack_package(file, &path)).await??;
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
        entries.insert(manifest.id.clone(), entry);
        self.publish(&entries);
        Ok((manifest, source))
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
        anyhow::ensure!(
            fs::metadata(&file)?.len() <= MAX_WEB_BYTES as u64,
            "浏览器组件过大"
        );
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

fn unpack_package(file: fs::File, path: &Path) -> Result<(PluginManifest, Option<String>)> {
    let mut zip = zip::ZipArchive::new(file).context("无法打开 ZIP 插件包")?;
    extract_file(&mut zip, path, MANIFEST, MAX_MANIFEST_BYTES)?;
    let manifest = read_manifest(path)?;
    let worker = worker_name();
    extract_file(&mut zip, path, worker, MAX_PACKAGE_BYTES)
        .context("插件包里没有可在这台电脑上运行的文件")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path.join(worker), fs::Permissions::from_mode(0o700))?;
    }
    let source = if manifest.kind == PluginKind::Transport {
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
