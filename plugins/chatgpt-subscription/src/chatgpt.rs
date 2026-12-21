//! ChatGPT plan authorization and renewable account registrations.
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};
use polaris_core::{ModelOption, ProviderAccount};
use polaris_plugin_sdk::credentials::{read_credential, write_credential, write_credential_with_secrets};
use polaris_plugin_sdk::plugin_io::PluginConfiguration;
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, RwLock, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Mutex,
    task::JoinSet,
};
use uuid::Uuid;

const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";

#[derive(Clone, Serialize, Deserialize)]
struct Registration {
    email: String,
    subject: String,
    client_id: String,
    id_token: Option<String>,
    access_token: Option<String>,
    refresh_token: Option<String>,
    scopes: Vec<String>,
    expires_at: i64,
}
impl Registration {
    fn account(&self) -> ProviderAccount {
        ProviderAccount {
            email: self.email.clone(),
            client_id: self.client_id.clone(),
            signed_in: self.access_token.is_some(),
            authorized: self.access_token.is_some()
                && self.scopes.iter().any(|s| s == PLAN_SCOPE),
        }
    }
}
#[derive(Deserialize)]
struct TokenSet {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    token_type: String,
    expires_in: i64,
    scope: Option<String>,
}
#[derive(Debug, Deserialize)]
struct Identity {
    sub: String,
    email: Option<String>,
    nonce: Option<String>,
}
#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
    revocation_endpoint: String,
}

const MANIFEST: &str = include_str!("../plugin.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct AuthLimits {
    account_timeout_secs: u64,
    login_timeout_secs: u64,
    callback_timeout_secs: u64,
    refresh_margin_secs: i64,
}

pub struct ChatGptAuth {
    limits: RwLock<AuthLimits>,
    root: PathBuf,
    http: Client,
    // One owner for rotating tokens, shared by business and reflection clients.
    registrations: Mutex<Option<HashMap<String, Registration>>>,
    account_locks: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    login: Arc<Mutex<()>>,
    #[cfg(test)]
    token_url_override: Option<String>,
    #[cfg(test)]
    discovery_url_override: Option<String>,
    #[cfg(test)]
    fail_save: std::sync::atomic::AtomicBool,
}
pub struct LoginAttempt {
    pub url: String,
    listener: TcpListener,
    redirect_uri: String,
    state: String,
    nonce: String,
    verifier: String,
    existing: Option<(String, Registration)>,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}
impl ChatGptAuth {
    pub fn new(root: PathBuf) -> Result<Arc<Self>> {
        let defaults = PluginConfiguration::defaults(MANIFEST)?;
        Ok(Arc::new(Self {
            root,
            limits: RwLock::new(PluginConfiguration::decode(MANIFEST, &defaults)?),
            http: Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            registrations: Mutex::new(None),
            account_locks: Mutex::new(HashMap::new()),
            login: Arc::new(Mutex::new(())),
            #[cfg(test)]
            token_url_override: None,
            #[cfg(test)]
            discovery_url_override: None,
            #[cfg(test)]
            fail_save: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    pub fn configure(&self, values: &BTreeMap<String, String>) -> Result<()> {
        let limits = PluginConfiguration::decode(MANIFEST, values)?;
        *self.limits.write().unwrap_or_else(|e| e.into_inner()) = limits;
        Ok(())
    }

    fn limits(&self) -> AuthLimits {
        *self.limits.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn login_timeout(&self) -> Duration {
        Duration::from_secs(self.limits().login_timeout_secs)
    }

    async fn account_lock(&self, id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.account_locks.lock().await;
        locks.retain(|_, weak| weak.strong_count() > 0);
        if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id.to_owned(), Arc::downgrade(&lock));
        lock
    }

    fn token_url(&self) -> &str {
        #[cfg(test)]
        if let Some(url) = self.token_url_override.as_deref() {
            return url;
        }
        TOKEN_URL
    }

    fn discovery_url(&self) -> String {
        #[cfg(test)]
        if let Some(url) = self.discovery_url_override.as_deref() {
            return url.to_owned();
        }
        format!("{ISSUER}/.well-known/openid-configuration")
    }

    fn request(&self, method: Method, url: impl reqwest::IntoUrl) -> reqwest::RequestBuilder {
        self.http.request(method, url)
            .timeout(Duration::from_secs(self.limits().account_timeout_secs))
    }

    fn load(&self, records: &mut Option<HashMap<String, Registration>>) -> Result<()> {
        if records.is_none() {
            *records = Some(
                match read_credential(&self.root, "chatgpt-accounts").map_err(anyhow::Error::msg)? {
                    Some(raw) => serde_json::from_str(&raw)?,
                    None => HashMap::new(),
                },
            );
        }
        Ok(())
    }
    fn save(&self, records: &HashMap<String, Registration>) -> Result<()> {
        #[cfg(test)]
        if self.fail_save.load(std::sync::atomic::Ordering::SeqCst) {
            bail!("injected credential persistence failure");
        }
        let secrets = records.values().flat_map(|record| {
            [&record.access_token, &record.refresh_token, &record.id_token]
                .into_iter().filter_map(|token| token.clone())
        }).collect();
        write_credential_with_secrets(
            &self.root,
            "chatgpt-accounts",
            &serde_json::to_string(records)?,
            secrets,
        )
        .map_err(anyhow::Error::msg)
    }
    pub async fn account(&self, id: &str) -> Result<Option<ProviderAccount>> {
        let mut records = self.registrations.lock().await;
        self.load(&mut records)?;
        Ok(records.as_ref().unwrap().get(id).map(Registration::account))
    }
    pub async fn begin(&self, provider_id: Option<String>) -> Result<LoginAttempt> {
        let guard = self
            .login
            .clone()
            .try_lock_owned()
            .context("ChatGPT 登录正在进行")?;
        let existing = if let Some(id) = provider_id {
            let mut records = self.registrations.lock().await;
            self.load(&mut records)?;
            Some((
                id.clone(),
                records
                    .as_ref()
                    .unwrap()
                    .get(&id)
                    .context("ChatGPT 账号不存在")?
                    .clone(),
            ))
        } else {
            None
        };
        let host = match read_credential(&self.root, "chatgpt-host").map_err(anyhow::Error::msg)? {
            Some(host) => host,
            None => {
                let host = format!("urn:uuid:{}", Uuid::new_v4());
                write_credential(&self.root, "chatgpt-host", &host).map_err(anyhow::Error::msg)?;
                host
            }
        };
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let redirect_uri = format!(
            "http://127.0.0.1:{}/auth/callback",
            listener.local_addr()?.port()
        );
        let state = random();
        let nonce = random();
        let verifier = random();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = Url::parse("https://auth.openai.com/api/accounts/authorize")?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair(
                "client_id",
                existing
                    .as_ref()
                    .map(|(_, r)| r.client_id.as_str())
                    .unwrap_or("dynamic_agent_client"),
            )
            .append_pair("ext_agent_host_id", &host)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair(
                "scope",
                "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
            )
            .append_pair("resource", RESOURCE)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge);
            if let Some((_, r)) = &existing {
                if let Some(token) = &r.id_token {
                    q.append_pair("id_token_hint", token);
                }
                q.append_pair("login_hint", &r.email)
                    .append_pair("prompt", "consent");
            } else {
                q.append_pair("agent_name_hint", "Polaris");
            }
        }
        Ok(LoginAttempt {
            url: url.to_string(),
            listener,
            redirect_uri,
            state,
            nonce,
            verifier,
            existing,
            _guard: guard,
        })
    }
    pub async fn finish(&self, attempt: LoginAttempt) -> Result<(String, ProviderAccount)> {
        tokio::time::timeout(Duration::from_secs(self.limits().login_timeout_secs), self.receive_callback(attempt))
            .await
            .context("ChatGPT 登录超时，请重新登录")?
    }
    async fn receive_callback(&self, attempt: LoginAttempt) -> Result<(String, ProviderAccount)> {
        const MAX_CALLBACK_CONNS: usize = 32;
        let read_timeout = Duration::from_secs(self.limits().callback_timeout_secs);
        let mut readers: JoinSet<CallbackConnOutcome> = JoinSet::new();
        loop {
            tokio::select! {
                accepted = attempt.listener.accept(), if readers.len() < MAX_CALLBACK_CONNS => {
                    let (socket, _) = accepted?;
                    let state = attempt.state.clone();
                    readers.spawn(async move {
                        handle_callback_connection(socket, &state, read_timeout).await
                    });
                }
                Some(joined) = readers.join_next() => {
                    if let Ok(CallbackConnOutcome::Matched { mut socket, params }) = joined {
                        readers.abort_all();
                        let result = self.exchange(&attempt, &params).await;
                        let message = if result
                            .as_ref()
                            .is_ok_and(|(_, account)| account.authorized)
                        {
                            "ChatGPT 已授权，可以返回 Polaris。"
                        } else if result.is_ok() {
                            "已登录，尚未授权使用订阅。请返回 Polaris 授权或配置 API。"
                        } else {
                            "登录未完成，请返回 Polaris 查看原因。"
                        };
                        let _ = reply(
                            &mut socket,
                            if result.is_ok() { 200 } else { 400 },
                            message,
                            result.is_ok(),
                        )
                        .await;
                        return result;
                    }
                }
            }
        }
    }
    async fn exchange(
        &self,
        attempt: &LoginAttempt,
        params: &HashMap<String, String>,
    ) -> Result<(String, ProviderAccount)> {
        if let Some(error) = params.get("error") {
            bail!("ChatGPT 授权未完成：{error}");
        }
        let client_id = callback_client_id(
            attempt.existing.as_ref().map(|(_, r)| r.client_id.as_str()),
            params.get("client_id").map(String::as_str),
        )?;
        let code = params.get("code").context("授权码缺失")?;
        let tokens: TokenSet = self
            .request(Method::POST, self.token_url())
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", client_id),
                ("code", code),
                ("code_verifier", &attempt.verifier),
                ("redirect_uri", &attempt.redirect_uri),
                ("resource", RESOURCE),
            ])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if !tokens.token_type.eq_ignore_ascii_case("bearer") {
            bail!("不支持的 OAuth 令牌类型");
        }
        let id_token = tokens.id_token.as_deref().context("ID token 缺失")?;
        let identity = self
            .verify_identity(id_token, client_id, &attempt.nonce)
            .await?;
        if let Some((_, old)) = &attempt.existing {
            if old.subject != identity.sub {
                bail!("登录账号与已保存的账号不一致");
            }
        }
        let registration = Registration {
            email: identity.email.unwrap_or_else(|| identity.sub.clone()),
            subject: identity.sub,
            client_id: client_id.into(),
            id_token: tokens.id_token,
            access_token: Some(tokens.access_token),
            refresh_token: tokens.refresh_token,
            scopes: tokens
                .scope
                .context("授权范围缺失")?
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            expires_at: Utc::now().timestamp() + tokens.expires_in,
        };
        let mut records = self.registrations.lock().await;
        self.load(&mut records)?;
        let records = records.as_mut().unwrap();
        let id = attempt
            .existing
            .as_ref()
            .map(|(id, _)| id.clone())
            .or_else(|| {
                records
                    .iter()
                    .find(|(_, r)| {
                        r.client_id == registration.client_id && r.subject == registration.subject
                    })
                    .map(|(id, _)| id.clone())
            })
            .unwrap_or_else(|| format!("chatgpt-{}", Uuid::new_v4()));
        let account = registration.account();
        let mut next = records.clone();
        next.insert(id.clone(), registration);
        self.save(&next)?;
        *records = next;
        Ok((id, account))
    }
    async fn discovery(&self) -> Result<Discovery> {
        let discovery: Discovery = self
            .request(Method::GET, self.discovery_url())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        validate_discovery(&discovery)?;
        Ok(discovery)
    }
    async fn verify_identity(&self, token: &str, client_id: &str, nonce: &str) -> Result<Identity> {
        let discovery = self.discovery().await?;
        let jwks: JwkSet = self
            .request(Method::GET, discovery.jwks_uri)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        validate_identity(token, &jwks, client_id, nonce)
    }
    pub async fn access_token(&self, id: &str) -> Result<String> {
        // Fast path: return cached fresh token without taking per-account refresh lock.
        {
            let mut records = self.registrations.lock().await;
            self.load(&mut records)?;
            let records = records.as_ref().unwrap();
            let registration = records.get(id).context("请登录 ChatGPT")?;
            if !registration.account().authorized {
                bail!("请授权 Polaris 使用 ChatGPT 订阅");
            }
            if registration.expires_at > Utc::now().timestamp() + self.limits().refresh_margin_secs
            {
                return registration.access_token.clone().context("请登录 ChatGPT");
            }
        }

        // Single-flight refresh per account; global `registrations` lock is NOT held across network I/O.
        let lock = self.account_lock(id).await;
        let _account_guard = lock.lock().await;

        let (client_id, refresh) = {
            let mut records = self.registrations.lock().await;
            self.load(&mut records)?;
            let records = records.as_ref().unwrap();
            let registration = records.get(id).context("请登录 ChatGPT")?;
            if !registration.account().authorized {
                bail!("请授权 Polaris 使用 ChatGPT 订阅");
            }
            if registration.expires_at > Utc::now().timestamp() + self.limits().refresh_margin_secs
            {
                return registration.access_token.clone().context("请登录 ChatGPT");
            }
            let refresh = registration
                .refresh_token
                .clone()
                .context("ChatGPT 登录已过期，请重新登录")?;
            (registration.client_id.clone(), refresh)
        };

        let response = self
            .request(Method::POST, self.token_url())
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", client_id.as_str()),
                ("refresh_token", refresh.as_str()),
                ("resource", RESOURCE),
            ])
            .send()
            .await?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            let error = serde_json::from_str::<serde_json::Value>(&body).unwrap_or_default();
            if error["error"].as_str() == Some("invalid_grant") {
                let mut records = self.registrations.lock().await;
                self.load(&mut records)?;
                let records = records.as_mut().unwrap();
                let mut next = records.clone();
                if let Some(registration) = next.get_mut(id) {
                    registration.access_token = None;
                    registration.refresh_token = None;
                }
                self.save(&next)?;
                *records = next;
                bail!("ChatGPT 登录已过期，请重新登录");
            }
            bail!("ChatGPT 令牌刷新失败（HTTP {status}），请稍后重试");
        }
        let tokens: TokenSet = response.error_for_status()?.json().await?;
        if !tokens.token_type.eq_ignore_ascii_case("bearer") {
            bail!("不支持的 OAuth 令牌类型");
        }

        let mut records = self.registrations.lock().await;
        self.load(&mut records)?;
        let records = records.as_mut().unwrap();
        let mut next = records.clone();
        let registration = next.get_mut(id).context("请登录 ChatGPT")?;
        registration.access_token = Some(tokens.access_token);
        registration.expires_at = Utc::now().timestamp() + tokens.expires_in;
        if let Some(refresh) = tokens.refresh_token {
            registration.refresh_token = Some(refresh);
        }
        if let Some(scope) = tokens.scope {
            registration.scopes = scope.split_whitespace().map(str::to_owned).collect();
        }
        // Persist rotated tokens BEFORE committing to memory so save failures cannot tear state.
        self.save(&next)?;
        *records = next;

        let registration = &records[id];
        if !registration.account().authorized {
            bail!("ChatGPT 订阅权限已变更，请重新授权");
        }
        registration.access_token.clone().context("请登录 ChatGPT")
    }
    pub async fn models(&self, id: &str) -> Result<Vec<ModelOption>> {
        #[derive(Deserialize)]
        struct Catalog {
            models: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            slug: String,
            context_window: Option<u32>,
            max_output_tokens: Option<u32>,
            effective_context_window_percent: Option<u32>,
            display_name: String,
            visibility: String,
            #[serde(default)]
            supported_reasoning_levels: serde_json::Value,
            default_reasoning_level: Option<String>,
            default_reasoning_effort: Option<String>,
        }
        let token = self.access_token(id).await?;
        let catalog: Catalog = self
            .request(Method::GET, format!("{RESOURCE}/models"))
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(catalog
            .models
            .into_iter()
            .filter(|m| m.visibility == "list")
            .map(|m| ModelOption {
                limits: m.context_window.map(|total| polaris_core::ModelLimits {
                    context: Some((u64::from(total) * u64::from(m.effective_context_window_percent.unwrap_or(100).min(100)) / 100) as u32),
                    input: None,
                    output: m.max_output_tokens,
                }),
                id: m.slug,
                name: m.display_name,
                capabilities: None,
                cost_hint: None,
                reasoning_efforts: polaris_responses::reasoning_efforts(&m.supported_reasoning_levels),
                default_reasoning_effort: polaris_responses::default_reasoning_effort(
                    m.default_reasoning_level.as_deref(), m.default_reasoning_effort.as_deref(),
                ),
            })
            .collect())
    }
    async fn revoke_remote(&self, client_id: &str, token: Option<(&str, &str)>) -> bool {
        if let Some((token, hint)) = token {
            match self.discovery().await {
                Ok(d) => self
                    .request(Method::POST, d.revocation_endpoint)
                    .form(&[
                        ("token", token),
                        ("token_type_hint", hint),
                        ("client_id", client_id),
                    ])
                    .send()
                    .await
                    .is_ok_and(|r| r.status() == reqwest::StatusCode::OK),
                Err(_) => false,
            }
        } else {
            true
        }
    }
    pub async fn forget(&self, id: &str) -> Result<bool> {
        let lock = self.account_lock(id).await;
        let _account_guard = lock.lock().await;

        let target = {
            let mut records = self.registrations.lock().await;
            self.load(&mut records)?;
            let records = records.as_ref().unwrap();
            let Some(registration) = records.get(id) else {
                // Idempotent success when local registration is already absent.
                return Ok(true);
            };
            let token = registration
                .refresh_token
                .clone()
                .map(|t| (t, "refresh_token"))
                .or_else(|| registration.access_token.clone().map(|t| (t, "access_token")));
            (registration.client_id.clone(), token)
        };

        let confirmed = self
            .revoke_remote(
                &target.0,
                target.1.as_ref().map(|(t, h)| (t.as_str(), *h)),
            )
            .await;

        let mut records = self.registrations.lock().await;
        self.load(&mut records)?;
        let records = records.as_mut().unwrap();
        let mut next = records.clone();
        next.remove(id);
        self.save(&next)?;
        *records = next;
        Ok(confirmed)
    }
    pub async fn sign_out(&self, id: &str) -> Result<bool> {
        let lock = self.account_lock(id).await;
        let _account_guard = lock.lock().await;

        let target = {
            let mut records = self.registrations.lock().await;
            self.load(&mut records)?;
            let records = records.as_ref().unwrap();
            let registration = records.get(id).context("ChatGPT 账号不存在")?;
            let token = registration
                .refresh_token
                .clone()
                .map(|t| (t, "refresh_token"))
                .or_else(|| registration.access_token.clone().map(|t| (t, "access_token")));
            (registration.client_id.clone(), token)
        };

        let confirmed = self
            .revoke_remote(
                &target.0,
                target.1.as_ref().map(|(t, h)| (t.as_str(), *h)),
            )
            .await;

        let mut records = self.registrations.lock().await;
        self.load(&mut records)?;
        let records = records.as_mut().unwrap();
        let mut next = records.clone();
        if let Some(registration) = next.get_mut(id) {
            registration.access_token = None;
            registration.refresh_token = None;
            registration.id_token = None;
            registration.scopes.clear();
        }
        self.save(&next)?;
        *records = next;
        Ok(confirmed)
    }
}

enum CallbackConnOutcome {
    Ignored,
    Matched {
        socket: TcpStream,
        params: HashMap<String, String>,
    },
}

const MAX_REQUEST_LINE_BYTES: usize = 8192;

async fn read_request_line(socket: &mut TcpStream, read_timeout: Duration) -> Option<String> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    let res = tokio::time::timeout(read_timeout, async {
        loop {
            if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
                return Ok::<Option<Vec<u8>>, std::io::Error>(Some(buf[..pos].to_vec()));
            }
            if buf.len() >= MAX_REQUEST_LINE_BYTES {
                return Ok(None);
            }
            let n = socket.read(&mut chunk).await?;
            if n == 0 {
                return Ok(None);
            }
            let remaining = MAX_REQUEST_LINE_BYTES - buf.len();
            let take = n.min(remaining);
            buf.extend_from_slice(&chunk[..take]);
        }
    })
    .await;
    match res {
        Ok(Ok(Some(line))) => String::from_utf8(line).ok(),
        _ => None,
    }
}

async fn handle_callback_connection(
    mut socket: TcpStream,
    expected_state: &str,
    read_timeout: Duration,
) -> CallbackConnOutcome {
    let Some(line) = read_request_line(&mut socket, read_timeout).await else {
        return CallbackConnOutcome::Ignored;
    };
    let mut parts = line.split_whitespace();
    let (Some("GET"), Some(target), Some(proto)) = (parts.next(), parts.next(), parts.next())
    else {
        let _ = reply(&mut socket, 400, "登录请求不匹配，请返回 Polaris。", false).await;
        return CallbackConnOutcome::Ignored;
    };
    if !proto.starts_with("HTTP/1.") {
        let _ = reply(&mut socket, 400, "登录请求不匹配，请返回 Polaris。", false).await;
        return CallbackConnOutcome::Ignored;
    }
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        let _ = reply(&mut socket, 400, "登录请求不匹配，请返回 Polaris。", false).await;
        return CallbackConnOutcome::Ignored;
    };
    let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
    if url.path() != "/auth/callback" || params.get("state").map(String::as_str) != Some(expected_state) {
        let _ = reply(&mut socket, 400, "登录请求不匹配，请返回 Polaris。", false).await;
        return CallbackConnOutcome::Ignored;
    }
    CallbackConnOutcome::Matched { socket, params }
}

fn validate_openai_https_url(raw: &str, field: &str) -> Result<Url> {
    let url = Url::parse(raw).with_context(|| format!("OpenAI discovery {field} URL 无效"))?;
    if url.scheme() != "https" {
        bail!("OpenAI discovery {field} 必须使用 HTTPS");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("OpenAI discovery {field} 不得包含凭据信息");
    }
    let Some(domain) = url.host_str() else {
        bail!("OpenAI discovery {field} 域名不受信任");
    };
    let lower = domain.to_ascii_lowercase();
    if lower != "openai.com" && !lower.ends_with(".openai.com") {
        bail!("OpenAI discovery {field} 域名不受信任：{domain}");
    }
    Ok(url)
}

fn validate_discovery(discovery: &Discovery) -> Result<()> {
    if discovery.issuer != ISSUER {
        bail!("OpenAI issuer 不匹配");
    }
    validate_openai_https_url(&discovery.jwks_uri, "jwks_uri")?;
    validate_openai_https_url(&discovery.revocation_endpoint, "revocation_endpoint")?;
    Ok(())
}
fn validate_identity(token: &str, jwks: &JwkSet, client_id: &str, nonce: &str) -> Result<Identity> {
    let header = decode_header(token)?;
    if header.alg != Algorithm::RS256 {
        bail!("ID token 签名算法不支持");
    }
    let key = jwks
        .find(header.kid.as_deref().context("ID token key ID 缺失")?)
        .context("ID token 签名密钥缺失")?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[ISSUER]);
    validation.set_audience(&[client_id]);
    validation.leeway = 5;
    validation.set_required_spec_claims(&["sub", "exp", "iat", "iss", "aud"]);
    let identity = decode::<Identity>(token, &DecodingKey::from_jwk(key)?, &validation)?.claims;
    if identity.sub.is_empty() || identity.nonce.as_deref() != Some(nonce) {
        bail!("ID token 身份或 nonce 不匹配");
    }
    Ok(identity)
}
fn random() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}
fn callback_client_id<'a>(existing: Option<&'a str>, issued: Option<&'a str>) -> Result<&'a str> {
    match (existing, issued) {
        (Some(saved), Some(returned)) if saved != returned => bail!("ChatGPT client ID 不匹配"),
        (Some(saved), _) => Ok(saved),
        (None, Some(id)) if !id.is_empty() && id != "dynamic_agent_client" => Ok(id),
        _ => bail!("ChatGPT 客户端注册未完成"),
    }
}
async fn reply(
    socket: &mut tokio::net::TcpStream,
    status: u16,
    message: &str,
    _success: bool,
) -> Result<()> {
    let body = format!("<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Polaris · ChatGPT</title><body style=\"font:16px system-ui;max-width:480px;margin:15vh auto;padding:24px\"><h1>Polaris</h1><p>{message}</p></body></html>");
    let head = format!("HTTP/1.1 {status} {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nConnection: close\r\n\r\n", if status == 200 {"OK"} else {"Bad Request"}, body.len());
    socket.write_all(head.as_bytes()).await?;
    socket.write_all(body.as_bytes()).await?;
    let _ = socket.shutdown().await;
    // Drain residual unread request bytes briefly so Windows TCP closes with FIN instead of RST.
    let mut drain = [0u8; 2048];
    let _ = tokio::time::timeout(Duration::from_millis(100), async {
        let mut drained = 0usize;
        while drained < 65_536 {
            match socket.read(&mut drain).await {
                Ok(0) | Err(_) => break,
                Ok(n) => drained += n,
            }
        }
    })
    .await;
    Ok(())
}
use polaris_core::ProviderProfile;
use polaris_plugin_sdk::llm::{
    models::{AccountLogin, ConnectedAccount, ModelProvider},
    LlmClient,
};

pub struct ChatGptProvider {
    pub auth: Arc<ChatGptAuth>,
    pub transport: polaris_responses::Transport,
}

#[async_trait::async_trait]
impl ModelProvider for ChatGptProvider {
    fn protocols(&self) -> Vec<&str> {
        vec!["chatgpt"]
    }

    async fn client(&self, profile: &ProviderProfile) -> Result<Arc<dyn LlmClient>> {
        let account = self.auth.account(&profile.id).await?
            .filter(|account| account.authorized)
            .context("请登录 ChatGPT 并授权使用订阅")?;
        Ok(Arc::new(super::chatgpt_client::ChatGptClient::new(
            self.auth.clone(),
            profile.id.clone(),
            &account.email,
            self.transport.clone(),
        )))
    }

    async fn ready(&self, profile: &ProviderProfile) -> Result<bool> {
        Ok(self
            .auth
            .account(&profile.id)
            .await?
            .is_some_and(|a| a.authorized))
    }

    async fn account(&self, id: &str) -> Result<Option<ProviderAccount>> {
        self.auth.account(id).await
    }

    async fn models(&self, profile: &ProviderProfile) -> Result<Vec<ModelOption>> {
        self.auth.models(&profile.id).await
    }

    async fn begin(&self, id: Option<String>) -> Result<AccountLogin> {
        let attempt = self.auth.begin(id).await?;
        let url = attempt.url.clone();
        let auth = self.auth.clone();
        let finish = Box::pin(async move {
            let (id, account) = auth.finish(attempt).await?;
            let models = if account.authorized {
                auth.models(&id).await.ok()
            } else {
                Some(Vec::new())
            };
            let default_model = models
                .as_ref()
                .and_then(|models| models.first())
                .map(|model| model.id.clone())
                .unwrap_or_default();
            let suffix: String = account
                .client_id
                .chars()
                .skip(account.client_id.chars().count().saturating_sub(6))
                .collect();
            Ok(ConnectedAccount {
                profile: ProviderProfile {
                    id,
                    name: format!("ChatGPT · {} · {suffix}", account.email),
                    protocol: "chatgpt".into(),
                    model_catalog_url: None, endpoint: RESOURCE.into(),
                    default_model,
                },
                models,
            })
        });
        Ok(AccountLogin {
            url,
            needs_code: false,
            detected_email: None,
            attempt_id: None,
            finish,
        })
    }

    async fn sign_out(&self, id: &str) -> Result<bool> {
        self.auth.sign_out(id).await
    }

    async fn forget(&self, id: &str) -> Result<Option<bool>> {
        self.auth.forget(id).await.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_limits_are_validated_before_replacing_the_active_settings() {
        let dir = tempfile::tempdir().unwrap();
        let auth = ChatGptAuth::new(dir.path().join("credentials")).unwrap();
        let mut settings = PluginConfiguration::defaults(MANIFEST).unwrap();
        settings.insert("account-timeout-secs".into(), "11".into());
        settings.insert("refresh-margin-secs".into(), "0".into());
        auth.configure(&settings).unwrap();
        let active = auth.limits();
        assert_eq!(active.refresh_margin_secs, 0);
        let request = auth.request(Method::GET, ISSUER).build().unwrap();
        assert_eq!(request.timeout(), Some(&Duration::from_secs(11)));
        settings.insert("login-timeout-secs".into(), "0".into());
        assert!(auth.configure(&settings).is_err());
        assert_eq!(auth.limits(), active);
        settings.remove("login-timeout-secs");
        assert!(auth.configure(&settings).is_err());
        assert_eq!(auth.limits(), active);
    }

    #[test]
    fn registration_ids_are_bound_to_the_pending_account() {
        assert!(callback_client_id(None, None).is_err());
        assert!(callback_client_id(None, Some("dynamic_agent_client")).is_err());
        assert!(callback_client_id(Some("saved"), Some("other")).is_err());
        assert_eq!(callback_client_id(Some("saved"), None).unwrap(), "saved");
        assert_eq!(callback_client_id(None, Some("issued")).unwrap(), "issued");
    }
    #[tokio::test]
    async fn login_uses_pkce_loopback_and_releases_pending_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let auth = ChatGptAuth::new(dir.path().join("credentials")).unwrap();
        let first = auth.begin(None).await.unwrap();
        let url = Url::parse(&first.url).unwrap();
        let q: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "dynamic_agent_client");
        assert_eq!(q["agent_name_hint"], "Polaris");
        assert_eq!(
            q["code_challenge"],
            URL_SAFE_NO_PAD.encode(Sha256::digest(first.verifier.as_bytes()))
        );
        assert!(q["redirect_uri"].starts_with("http://127.0.0.1:"));
        assert!(auth.begin(None).await.is_err());
        let host = q["ext_agent_host_id"].clone();
        drop(first);
        let second = auth.begin(None).await.unwrap();
        let url = Url::parse(&second.url).unwrap();
        assert!(url
            .query_pairs()
            .any(|(k, v)| k == "ext_agent_host_id" && v == host));
        assert_ne!(second.state, q["state"]);
    }
    #[test]
    fn identity_requires_signature_issuer_audience_expiry_and_nonce() {
        use jsonwebtoken::{encode, EncodingKey, Header};
        let jwks: JwkSet =
            serde_json::from_str(include_str!("../tests/fixtures/oauth-test-jwks.json")).unwrap();
        let key =
            EncodingKey::from_rsa_pem(include_bytes!("../tests/fixtures/oauth-test-private.pem"))
                .unwrap();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test".into());
        let claims = serde_json::json!({"iss":ISSUER,"aud":"issued","sub":"subject","nonce":"nonce","iat":Utc::now().timestamp(),"exp":Utc::now().timestamp()+3600});
        let token = encode(&header, &claims, &key).unwrap();
        assert_eq!(
            validate_identity(&token, &jwks, "issued", "nonce")
                .unwrap()
                .sub,
            "subject"
        );
        assert!(validate_identity(&token, &jwks, "other", "nonce").is_err());
        assert!(validate_identity(&token, &jwks, "issued", "other").is_err());
        for (field, value) in [
            ("iss", serde_json::json!("https://other.test")),
            ("exp", serde_json::json!(0)),
        ] {
            let mut invalid = claims.clone();
            invalid[field] = value;
            assert!(validate_identity(
                &encode(&header, &invalid, &key).unwrap(),
                &jwks,
                "issued",
                "nonce"
            )
            .is_err());
        }
        let mut parts: Vec<String> = token.split('.').map(str::to_owned).collect();
        let replacement = if parts[2].starts_with('A') { "B" } else { "A" };
        parts[2].replace_range(0..1, replacement);
        assert!(validate_identity(&parts.join("."), &jwks, "issued", "nonce").is_err());
        let forged = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(b"fixture"),
        )
        .unwrap();
        assert!(validate_identity(&forged, &jwks, "issued", "nonce").is_err());
    }
    #[tokio::test]
    async fn callback_rejects_wrong_state_then_consumes_declined_consent() {
        let dir = tempfile::tempdir().unwrap();
        let auth = ChatGptAuth::new(dir.path().join("credentials")).unwrap();
        let attempt = auth.begin(None).await.unwrap();
        let callback = attempt.redirect_uri.clone();
        let state = attempt.state.clone();
        let owner = auth.clone();
        let finish = tokio::spawn(async move { owner.finish(attempt).await });
        let response = Client::new()
            .get(&callback)
            .query(&[("state", "wrong"), ("error", "access_denied")])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 400);
        assert!(!finish.is_finished());
        let response = Client::new()
            .get(callback)
            .query(&[("state", state.as_str()), ("error", "access_denied")])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 400);
        assert!(finish
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("access_denied"));
        assert!(auth.begin(None).await.is_ok());
        assert!(read_credential(&auth.root, "chatgpt-accounts")
            .unwrap()
            .is_none());
    }

    #[test]
    fn validate_discovery_requires_https_and_trusted_openai_domain() {
        let valid = Discovery {
            issuer: ISSUER.into(),
            jwks_uri: "https://auth.openai.com/.well-known/jwks.json".into(),
            revocation_endpoint: "https://auth.openai.com/oauth/revoke".into(),
        };
        assert!(validate_discovery(&valid).is_ok());

        for bad_url in [
            "http://auth.openai.com/.well-known/jwks.json",
            "https://evil-openai.com/jwks.json",
            "https://openai.com.evil.com/jwks.json",
            "https://user:pass@auth.openai.com/jwks.json",
            "https://127.0.0.1/jwks.json",
        ] {
            let bad_jwks = Discovery {
                issuer: ISSUER.into(),
                jwks_uri: bad_url.into(),
                revocation_endpoint: valid.revocation_endpoint.clone(),
            };
            assert!(validate_discovery(&bad_jwks).is_err(), "expected jwks rejection for {bad_url}");

            let bad_revoke = Discovery {
                issuer: ISSUER.into(),
                jwks_uri: valid.jwks_uri.clone(),
                revocation_endpoint: bad_url.into(),
            };
            assert!(
                validate_discovery(&bad_revoke).is_err(),
                "expected revocation rejection for {bad_url}"
            );
        }

        let wrong_issuer = Discovery {
            issuer: "https://evil.example".into(),
            jwks_uri: valid.jwks_uri.clone(),
            revocation_endpoint: valid.revocation_endpoint.clone(),
        };
        assert!(validate_discovery(&wrong_issuer).is_err());
    }

    #[tokio::test]
    async fn auth_http_client_rejects_plain_http() {
        let dir = tempfile::tempdir().unwrap();
        let auth = ChatGptAuth::new(dir.path().join("credentials")).unwrap();
        let err = auth
            .request(Method::GET, "http://127.0.0.1:1/never")
            .send()
            .await
            .unwrap_err();
        assert!(
            err.to_string().to_ascii_lowercase().contains("https")
                || err.is_builder()
                || err.is_request(),
            "unexpected error for plain http: {err}"
        );
    }

    #[tokio::test]
    async fn forget_is_idempotent_when_local_record_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let auth = ChatGptAuth::new(dir.path().join("credentials")).unwrap();
        assert!(auth.forget("nonexistent-account").await.unwrap());
    }

    #[tokio::test]
    async fn receive_callback_handles_idle_preconnect_and_long_multibyte_cookie() {
        let dir = tempfile::tempdir().unwrap();
        let auth = ChatGptAuth::new(dir.path().join("credentials")).unwrap();
        let attempt = auth.begin(None).await.unwrap();
        let callback_url = Url::parse(&attempt.redirect_uri).unwrap();
        let port = callback_url.port().unwrap();
        let state = attempt.state.clone();

        let owner = auth.clone();
        let finish = tokio::spawn(async move { owner.finish(attempt).await });

        // Open an idle preconnect socket first and send nothing on it.
        let _idle_preconnect = TcpStream::connect(("127.0.0.1", port)).await.unwrap();

        // Send a real callback with a >10 KiB multi-byte UTF-8 Cookie header that
        // would previously slice inside a multi-byte character at the 8192-byte cap.
        let mut real = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let long_cookie = "中".repeat(4000);
        let raw_request = format!(
            "GET /auth/callback?state={state}&error=access_denied HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: pad={long_cookie}\r\n\r\n"
        );
        real.write_all(raw_request.as_bytes()).await.unwrap();
        let mut resp = vec![0u8; 256];
        let n = tokio::time::timeout(Duration::from_secs(2), real.read(&mut resp))
            .await
            .expect("callback must not block on idle preconnect")
            .unwrap();
        assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 400"));

        let err = tokio::time::timeout(Duration::from_secs(2), finish)
            .await
            .expect("finish must complete promptly despite idle preconnect")
            .unwrap()
            .unwrap_err();
        assert!(err.to_string().contains("access_denied"));
    }

    fn make_test_registration(token: &str, refresh: &str, expires_at: i64) -> Registration {
        Registration {
            email: "user@example.com".into(),
            subject: "sub-1".into(),
            client_id: "cid-1".into(),
            id_token: None,
            access_token: Some(token.into()),
            refresh_token: Some(refresh.into()),
            scopes: vec![PLAN_SCOPE.into()],
            expires_at,
        }
    }

    fn test_auth_with_endpoints(
        root: PathBuf,
        token_url: Option<String>,
        discovery_url: Option<String>,
    ) -> Arc<ChatGptAuth> {
        let defaults = PluginConfiguration::defaults(MANIFEST).unwrap();
        Arc::new(ChatGptAuth {
            root,
            limits: RwLock::new(PluginConfiguration::decode(MANIFEST, &defaults).unwrap()),
            http: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            registrations: Mutex::new(None),
            account_locks: Mutex::new(HashMap::new()),
            login: Arc::new(Mutex::new(())),
            token_url_override: token_url,
            discovery_url_override: discovery_url,
            fail_save: std::sync::atomic::AtomicBool::new(false),
        })
    }

    #[tokio::test]
    async fn access_token_single_flight_refresh_releases_global_lock_and_persists_before_commit() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let n = calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = socket.read(&mut buf).await;
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    let body = serde_json::json!({
                        "access_token": format!("rotated-access-{n}"),
                        "refresh_token": format!("rotated-refresh-{n}"),
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "scope": PLAN_SCOPE,
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let auth = test_auth_with_endpoints(
            dir.path().join("credentials"),
            Some(format!("http://{addr}/token")),
            None,
        );
        {
            let mut records = auth.registrations.lock().await;
            let mut map = HashMap::new();
            map.insert(
                "acct-expired".into(),
                make_test_registration("old-access", "old-refresh", Utc::now().timestamp() - 60),
            );
            map.insert(
                "acct-fresh".into(),
                make_test_registration("fresh-access", "fresh-refresh", Utc::now().timestamp() + 3600),
            );
            auth.save(&map).unwrap();
            *records = Some(map);
        }

        let a1 = auth.clone();
        let a2 = auth.clone();
        let t1 = tokio::spawn(async move { a1.access_token("acct-expired").await });
        let t2 = tokio::spawn(async move { a2.access_token("acct-expired").await });

        // Give the refresh task a moment to enter network I/O; another account must not block.
        tokio::time::sleep(Duration::from_millis(15)).await;
        let fresh = tokio::time::timeout(Duration::from_millis(50), auth.access_token("acct-fresh"))
            .await
            .expect("other account must not block on global registrations lock during refresh")
            .unwrap();
        assert_eq!(fresh, "fresh-access");

        let r1 = t1.await.unwrap().unwrap();
        let r2 = t2.await.unwrap().unwrap();
        assert_eq!(r1, "rotated-access-1");
        assert_eq!(r2, "rotated-access-1");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "single-flight refresh must issue only one HTTP request");

        // Now force expiration and inject persistence failure: in-memory token must NOT be torn.
        {
            let mut records = auth.registrations.lock().await;
            records.as_mut().unwrap().get_mut("acct-expired").unwrap().expires_at =
                Utc::now().timestamp() - 60;
        }
        auth.fail_save.store(true, Ordering::SeqCst);
        assert!(auth.access_token("acct-expired").await.is_err());
        {
            let records = auth.registrations.lock().await;
            let reg = &records.as_ref().unwrap()["acct-expired"];
            assert_eq!(reg.access_token.as_deref(), Some("rotated-access-1"));
            assert_eq!(reg.refresh_token.as_deref(), Some("rotated-refresh-1"));
        }

        server.abort();
    }

    #[tokio::test]
    async fn sign_out_releases_registrations_lock_before_network_io() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let _ = entered_tx.send(());
            let _ = release_rx.await;
            let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(resp.as_bytes()).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let auth = test_auth_with_endpoints(
            dir.path().join("credentials"),
            None,
            Some(format!("http://{addr}/discovery")),
        );
        {
            let mut records = auth.registrations.lock().await;
            let mut map = HashMap::new();
            map.insert(
                "acct-1".into(),
                make_test_registration("tok-1", "ref-1", Utc::now().timestamp() + 3600),
            );
            map.insert(
                "acct-2".into(),
                make_test_registration("tok-2", "ref-2", Utc::now().timestamp() + 3600),
            );
            auth.save(&map).unwrap();
            *records = Some(map);
        }

        let auth_sign_out = auth.clone();
        let task = tokio::spawn(async move { auth_sign_out.sign_out("acct-1").await });
        entered_rx.await.unwrap();

        // While sign_out is waiting on discovery/revocation network I/O,
        // global registrations lock must be free for other accounts.
        let other = tokio::time::timeout(Duration::from_millis(100), auth.account("acct-2"))
            .await
            .expect("sign_out must release global registrations lock before network I/O")
            .unwrap()
            .unwrap();
        assert!(other.authorized);

        let _ = release_tx.send(());
        let confirmed = task.await.unwrap().unwrap();
        assert!(!confirmed);
        let signed_out = auth.account("acct-1").await.unwrap().unwrap();
        assert!(!signed_out.signed_in);
        server.abort();
    }
}
