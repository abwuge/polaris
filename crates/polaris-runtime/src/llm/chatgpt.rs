//! ChatGPT plan authorization and renewable account registrations.
use crate::settings::{read_credential, write_credential};
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};
use polaris_core::{ChatGptAccount, ModelOption};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Mutex,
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
    fn account(&self) -> ChatGptAccount {
        ChatGptAccount {
            email: self.email.clone(),
            client_id: self.client_id.clone(),
            signed_in: self.access_token.is_some(),
            plan_enabled: self.access_token.is_some()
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

pub struct ChatGptAuth {
    root: PathBuf,
    http: Client,
    // One owner for rotating tokens, shared by business and reflection clients.
    registrations: Mutex<Option<HashMap<String, Registration>>>,
    login: Arc<Mutex<()>>,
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
    pub fn new(home: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            root: home.join("credentials"),
            http: Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .expect("HTTP client"),
            registrations: Mutex::new(None),
            login: Arc::new(Mutex::new(())),
        })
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
        write_credential(
            &self.root,
            "chatgpt-accounts",
            &serde_json::to_string(records)?,
        )
        .map_err(anyhow::Error::msg)
    }
    pub async fn account(&self, id: &str) -> Result<Option<ChatGptAccount>> {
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
    pub async fn finish(&self, attempt: LoginAttempt) -> Result<(String, ChatGptAccount)> {
        tokio::time::timeout(Duration::from_secs(300), self.receive_callback(attempt))
            .await
            .context("ChatGPT 登录超时，请重新登录")?
    }
    async fn receive_callback(&self, attempt: LoginAttempt) -> Result<(String, ChatGptAccount)> {
        loop {
            let (mut socket, _) = attempt.listener.accept().await?;
            let mut request = Vec::new();
            let read = tokio::time::timeout(Duration::from_secs(5), async {
                while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                    let byte = socket.read_u8().await?;
                    request.push(byte);
                }
                Ok::<_, std::io::Error>(())
            })
            .await;
            if !matches!(read, Ok(Ok(()))) {
                continue;
            }
            let line = String::from_utf8(request)?
                .lines()
                .next()
                .unwrap_or("")
                .to_owned();
            let target = line
                .strip_prefix("GET ")
                .and_then(|v| v.strip_suffix(" HTTP/1.1"))
                .unwrap_or("");
            let url = Url::parse(&format!("http://127.0.0.1{target}"))?;
            let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
            if url.path() != "/auth/callback" || params.get("state") != Some(&attempt.state) {
                reply(&mut socket, 400, "登录请求不匹配，请返回 Polaris。", false).await?;
                continue;
            }
            let result = self.exchange(&attempt, &params).await;
            let message = if result.is_ok() {
                "登录完成，可以返回 Polaris。"
            } else {
                "登录未完成，请返回 Polaris 查看原因。"
            };
            reply(
                &mut socket,
                if result.is_ok() { 200 } else { 400 },
                message,
                result.is_ok(),
            )
            .await?;
            return result;
        }
    }
    async fn exchange(
        &self,
        attempt: &LoginAttempt,
        params: &HashMap<String, String>,
    ) -> Result<(String, ChatGptAccount)> {
        if let Some(error) = params.get("error") {
            bail!("ChatGPT 授权未完成：{error}");
        }
        let client_id = callback_client_id(
            attempt.existing.as_ref().map(|(_, r)| r.client_id.as_str()),
            params.get("client_id").map(String::as_str),
        )?;
        let code = params.get("code").context("授权码缺失")?;
        let tokens: TokenSet = self
            .http
            .post(TOKEN_URL)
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
        records.insert(id.clone(), registration);
        self.save(records)?;
        Ok((id, account))
    }
    async fn discovery(&self) -> Result<Discovery> {
        let discovery: Discovery = self
            .http
            .get(format!("{ISSUER}/.well-known/openid-configuration"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if discovery.issuer != ISSUER {
            bail!("OpenAI issuer 不匹配");
        }
        Ok(discovery)
    }
    async fn verify_identity(&self, token: &str, client_id: &str, nonce: &str) -> Result<Identity> {
        let discovery = self.discovery().await?;
        let jwks: JwkSet = self
            .http
            .get(discovery.jwks_uri)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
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
    pub async fn access_token(&self, id: &str) -> Result<String> {
        let mut records = self.registrations.lock().await;
        self.load(&mut records)?;
        let records = records.as_mut().unwrap();
        let registration = records.get_mut(id).context("请登录 ChatGPT")?;
        if !registration.account().plan_enabled {
            bail!("请授权 Polaris 使用 ChatGPT 订阅");
        }
        if registration.expires_at <= Utc::now().timestamp() + 60 {
            let refresh = registration
                .refresh_token
                .as_deref()
                .context("ChatGPT 登录已过期，请重新登录")?;
            let response = self
                .http
                .post(TOKEN_URL)
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", registration.client_id.as_str()),
                    ("refresh_token", refresh),
                    ("resource", RESOURCE),
                ])
                .send()
                .await?;
            if response.status() == reqwest::StatusCode::BAD_REQUEST
                || response.status() == reqwest::StatusCode::UNAUTHORIZED
            {
                registration.access_token = None;
                registration.refresh_token = None;
                self.save(records)?;
                bail!("ChatGPT 登录已过期，请重新登录");
            }
            let tokens: TokenSet = response.error_for_status()?.json().await?;
            if !tokens.token_type.eq_ignore_ascii_case("bearer") {
                bail!("不支持的 OAuth 令牌类型");
            }
            registration.access_token = Some(tokens.access_token);
            registration.expires_at = Utc::now().timestamp() + tokens.expires_in;
            if let Some(refresh) = tokens.refresh_token {
                registration.refresh_token = Some(refresh);
            }
            if let Some(scope) = tokens.scope {
                registration.scopes = scope.split_whitespace().map(str::to_owned).collect();
            }
            self.save(records)?;
        }
        let registration = &records[id];
        if !registration.account().plan_enabled {
            bail!("ChatGPT 订阅权限已变更，请重新授权");
        }
        Ok(registration
            .access_token
            .clone()
            .context("请登录 ChatGPT")?)
    }
    pub async fn models(&self, id: &str) -> Result<Vec<ModelOption>> {
        #[derive(Deserialize)]
        struct Catalog {
            models: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            slug: String,
            display_name: String,
            visibility: String,
        }
        let token = self.access_token(id).await?;
        let catalog: Catalog = self
            .http
            .get(format!("{RESOURCE}/models"))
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
                id: m.slug,
                name: m.display_name,
            })
            .collect())
    }
    pub async fn sign_out(&self, id: &str) -> Result<bool> {
        let mut records = self.registrations.lock().await;
        self.load(&mut records)?;
        let records = records.as_mut().unwrap();
        let registration = records.get_mut(id).context("ChatGPT 账号不存在")?;
        let confirmed = if let Some(token) = &registration.refresh_token {
            match self.discovery().await {
                Ok(d) => self
                    .http
                    .post(d.revocation_endpoint)
                    .form(&[
                        ("token", token.as_str()),
                        ("token_type_hint", "refresh_token"),
                        ("client_id", registration.client_id.as_str()),
                    ])
                    .send()
                    .await
                    .is_ok_and(|r| r.status() == reqwest::StatusCode::OK),
                Err(_) => false,
            }
        } else {
            true
        };
        registration.access_token = None;
        registration.refresh_token = None;
        registration.id_token = None;
        registration.scopes.clear();
        self.save(records)?;
        Ok(confirmed)
    }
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
    success: bool,
) -> Result<()> {
    let body = format!("<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Polaris · ChatGPT</title><body style=\"font:16px system-ui;max-width:480px;margin:15vh auto;padding:24px\"><h1>Polaris</h1><p>{message}</p>{}</body></html>", if success {"<p>可以关闭此页面。</p>"} else {""});
    let head = format!("HTTP/1.1 {status} {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nConnection: close\r\n\r\n", if status == 200 {"OK"} else {"Bad Request"}, body.len());
    socket.write_all(head.as_bytes()).await?;
    socket.write_all(body.as_bytes()).await?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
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
        let auth = ChatGptAuth::new(dir.path().into());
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
}
