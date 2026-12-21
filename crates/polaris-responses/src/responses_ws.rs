//! A Responses connection belongs to one executor and uses store=false.
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::{timeout, timeout_at, Instant},
};
use tokio_tungstenite::{
    client_async_tls, connect_async,
    tungstenite::{
        client::IntoClientRequest,
        http::{header::AUTHORIZATION, HeaderValue},
        Error as WsError, Message,
    },
    MaybeTlsStream, WebSocketStream,
};

use polaris_plugin_sdk::llm::ReplayHistory;

use crate::{
    is_loopback_endpoint,
    responses::{self, ResponseStream},
    LlmError, LlmRequest, LlmResponse, TransientKind, Transport,
};

const WS_COOLDOWN_BASE: Duration = Duration::from_secs(30);
const WS_COOLDOWN_MAX: Duration = Duration::from_secs(600);
const MAX_PROXY_RESPONSE_BYTES: usize = 16 * 1024;

#[derive(Default)]
pub struct Session {
    connection: Option<IdleConnection>,
    ws_failures: u32,
    ws_cooldown_until: Option<Instant>,
}

struct IdleConnection {
    resume: oneshot::Sender<()>,
    task: JoinHandle<Option<Connection>>,
}

impl IdleConnection {
    fn new(mut connection: Connection) -> Self {
        let (resume, mut resumed) = oneshot::channel();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    result = &mut resumed => return result.ok().map(|()| connection),
                    frame = connection.socket.next() => match frame {
                        Some(Ok(Message::Ping(_))) => {
                            // Tungstenite queues the pong on read.
                            if !matches!(timeout(connection.connect, connection.socket.flush()).await, Ok(Ok(()))) {
                                return None;
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                        Some(Ok(_)) => {}
                    },
                }
            }
        });
        Self { resume, task }
    }

    async fn take(self) -> Option<Connection> {
        self.resume.send(()).ok()?;
        self.task.await.ok()?
    }
}

struct Connection {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    identity: ConnectionIdentity,
    connect: Duration,
    idle: Duration,
    turn_state: Option<String>,
    previous_id: Option<String>,
    committed: Option<ReplayHistory>,
}

#[derive(Clone, PartialEq, Eq)]
struct ConnectionIdentity {
    url: reqwest::Url,
    bearer: Option<String>,
    cache_key: String,
}

enum ExchangeError {
    PreviousResponseNotFound,
    Inference(LlmError),
}

#[allow(clippy::large_enum_variant)]
enum OpenOutcome {
    Connected(Box<Connection>),
    Failed { permanent_hint: bool },
    UnsupportedProxy,
}

impl Session {
    fn in_http_cooldown(&self, now: Instant) -> bool {
        self.ws_cooldown_until.is_some_and(|until| now < until)
    }

    fn record_ws_success(&mut self) {
        self.ws_failures = 0;
        self.ws_cooldown_until = None;
    }

    fn record_ws_failure(&mut self, now: Instant, permanent_hint: bool) {
        self.ws_failures = self.ws_failures.saturating_add(1);
        let cooldown = if permanent_hint {
            WS_COOLDOWN_MAX
        } else {
            let shift = self.ws_failures.saturating_sub(1).min(5);
            WS_COOLDOWN_BASE
                .checked_mul(1u32 << shift)
                .unwrap_or(WS_COOLDOWN_MAX)
                .min(WS_COOLDOWN_MAX)
        };
        self.ws_cooldown_until = Some(now + cooldown);
    }

    pub async fn complete(
        &mut self,
        http: &Transport,
        endpoint: &str,
        token: Option<&str>,
        scope: &str,
        request: LlmRequest,
        error_mapper: responses::ErrorMapper,
    ) -> Result<LlmResponse, LlmError> {
        let now = Instant::now();
        if polaris_plugin_sdk::llm::HTTP_FALLBACK.try_with(|_| ()).is_ok() {
            self.connection = None;
            self.ws_cooldown_until = Some(now + WS_COOLDOWN_BASE);
        }
        let has_images = request.has_images();
        let in_cooldown = self.in_http_cooldown(now);
        let identity = request
            .prompt_cache_key
            .as_deref()
            .filter(|_| !in_cooldown)
            .and_then(|key| ConnectionIdentity::new(endpoint, token, key));
        let previous_sent_len = request.replay.as_ref().map(|r| r.sent_len);
        let (mut history, appended_at) = responses::prepare_replay(endpoint, scope, request)?;
        let mut fell_back_to_http = in_cooldown;
        if let Some(identity) = identity {
            let mut existing = match self.connection.take() {
                Some(connection) => connection.take().await,
                None => None,
            }
            .filter(|connection| connection.identity == identity);
            if let Some(connection) = &mut existing {
                // A socket's last response ID is only an optimization. Never
                // use it for a different or uncommitted durable prefix.
                let matches = connection.committed.as_ref().zip(appended_at).is_some_and(|(old, start)| {
                    Some(old.sent_len) == previous_sent_len && old.scope == history.scope
                        && old.parameters == history.parameters && old.input == history.input[..start]
                });
                if !matches {
                    connection.previous_id = None;
                    connection.committed = None;
                }
            }

            let mut open_failure: Option<bool> = None;
            for _ in 0..2 {
                let mut connection = match existing.take() {
                    Some(connection) => connection,
                    None => match Connection::open(&identity, endpoint, http).await {
                        OpenOutcome::Connected(connection) => *connection,
                        OpenOutcome::Failed { permanent_hint } => {
                            open_failure = Some(permanent_hint);
                            break;
                        }
                        OpenOutcome::UnsupportedProxy => {
                            open_failure = Some(true);
                            break;
                        }
                    },
                };

                match connection
                    .exchange(&history.parameters, &history.input, appended_at, error_mapper, &http.repetition)
                    .await
                {
                    Ok((mut response, id, output)) => {
                        self.record_ws_success();
                        history.input.extend(output);
                        // Interrupted calls must replay a clean prefix over a new socket.
                        if id.is_none() {
                            response.replay = Some(history);
                            return Ok(response);
                        }
                        connection.previous_id = id;
                        if let Some(prefix) = &mut connection.committed {
                            prefix.input.extend_from_slice(&history.input[prefix.input.len()..]);
                            prefix.sent_len = history.sent_len;
                        } else {
                            connection.committed = Some(history.clone());
                        }
                        response.replay = Some(history);
                        self.connection = Some(IdleConnection::new(connection));
                        return Ok(response);
                    }
                    Err(ExchangeError::PreviousResponseNotFound) if polaris_plugin_sdk::llm::SINGLE_ACCOUNTED_SEND.try_with(|_|()).is_ok() => {
                        return Err(LlmError::transient(TransientKind::Connection));
                    }
                    Err(ExchangeError::PreviousResponseNotFound) => {
                        // The generation was rejected. Only an explicit eviction
                        // can replay locally. Transport failures go to retry.rs.
                        tracing::debug!("responses websocket replaying evicted prefix");
                        continue;
                    }
                    Err(ExchangeError::Inference(error)) => return Err(error),
                }
            }
            if let Some(permanent_hint) = open_failure {
                self.record_ws_failure(Instant::now(), permanent_hint);
            }
            fell_back_to_http = true;
        }

        let response = responses::send_http(http, endpoint, token, history, has_images, error_mapper).await?;
        if fell_back_to_http && response.usage.cached_input_tokens == Some(0) {
            tracing::info!(
                input_tokens = response.usage.input_tokens,
                ws_failures = self.ws_failures,
                "responses cache miss over HTTP fallback"
            );
        }
        Ok(response)
    }
}

impl ConnectionIdentity {
    fn new(endpoint: &str, token: Option<&str>, cache_key: &str) -> Option<Self> {
        let mut url =
            reqwest::Url::parse(&format!("{}/responses", endpoint.trim_end_matches('/'))).ok()?;
        let scheme = match url.scheme() {
            "https" => "wss",
            "http" => "ws",
            _ => return None,
        };
        url.set_scheme(scheme).ok()?;
        Some(Self {
            url,
            bearer: token.filter(|t| !t.is_empty()).map(str::to_owned),
            cache_key: cache_key.to_owned(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProxyTarget {
    Direct,
    HttpConnect(reqwest::Url),
    Unsupported,
}

fn proxy_target_for(endpoint: &str, get_env: impl Fn(&str) -> Option<String>) -> ProxyTarget {
    // Match `Transport::local_client()`: loopback endpoints always bypass any proxy.
    if is_loopback_endpoint(endpoint) {
        return ProxyTarget::Direct;
    }
    let Ok(target_url) = reqwest::Url::parse(endpoint) else {
        return ProxyTarget::Direct;
    };
    let Some(target_host) = target_url.host_str() else {
        return ProxyTarget::Direct;
    };
    let target_port = target_url.port_or_known_default();
    if let Some(no_proxy) = get_env("NO_PROXY").or_else(|| get_env("no_proxy")) {
        if matches_no_proxy(target_host, target_port, &no_proxy) {
            return ProxyTarget::Direct;
        }
    }
    let raw_proxy = match target_url.scheme() {
        "https" | "wss" => get_env("HTTPS_PROXY")
            .or_else(|| get_env("https_proxy"))
            .or_else(|| get_env("ALL_PROXY"))
            .or_else(|| get_env("all_proxy")),
        "http" | "ws" => get_env("HTTP_PROXY")
            .or_else(|| get_env("http_proxy"))
            .or_else(|| get_env("ALL_PROXY"))
            .or_else(|| get_env("all_proxy")),
        _ => None,
    };
    let Some(raw_proxy) = raw_proxy.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) else {
        return ProxyTarget::Direct;
    };
    let candidate = if raw_proxy.contains("://") {
        raw_proxy
    } else {
        format!("http://{raw_proxy}")
    };
    let Ok(proxy_url) = reqwest::Url::parse(&candidate) else {
        return ProxyTarget::Unsupported;
    };
    if proxy_url.scheme() == "http" && proxy_url.host_str().is_some() {
        ProxyTarget::HttpConnect(proxy_url)
    } else {
        ProxyTarget::Unsupported
    }
}

fn matches_no_proxy(host: &str, port: Option<u16>, no_proxy: &str) -> bool {
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    for raw in no_proxy.split(',') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        let (rule_host, rule_port) = split_host_port(entry);
        if let Some(expected_port) = rule_port {
            if port != Some(expected_port) {
                continue;
            }
        }
        let rule_host = rule_host.trim_matches(['[', ']']).to_ascii_lowercase();
        if rule_host.is_empty() {
            continue;
        }
        if let Some(suffix) = rule_host.strip_prefix('.') {
            if host == suffix || host.ends_with(&format!(".{suffix}")) {
                return true;
            }
        } else if host == rule_host || host.ends_with(&format!(".{rule_host}")) {
            return true;
        }
    }
    false
}

fn split_host_port(entry: &str) -> (&str, Option<u16>) {
    if let Some(rest) = entry.strip_prefix('[') {
        if let Some((host, after)) = rest.split_once(']') {
            let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return (host, port);
        }
    }
    if let Some((host, port_str)) = entry.rsplit_once(':') {
        if !host.contains(':') {
            if let Ok(port) = port_str.parse::<u16>() {
                return (host, Some(port));
            }
        }
    }
    (entry, None)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

async fn establish_http_connect_tunnel(
    proxy_url: &reqwest::Url,
    target_url: &reqwest::Url,
) -> Option<TcpStream> {
    let proxy_host = proxy_url.host_str()?;
    let proxy_port = proxy_url.port_or_known_default().unwrap_or(80);
    let target_host = target_url.host_str()?;
    let target_port = target_url.port_or_known_default()?;
    let mut tcp = TcpStream::connect((proxy_host, proxy_port)).await.ok()?;
    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if !proxy_url.username().is_empty() || proxy_url.password().is_some() {
        let creds = format!(
            "{}:{}",
            proxy_url.username(),
            proxy_url.password().unwrap_or_default()
        );
        req.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            encode_base64(creds.as_bytes())
        ));
    }
    req.push_str("\r\n");
    tcp.write_all(req.as_bytes()).await.ok()?;

    let mut resp = Vec::new();
    let mut byte = [0u8; 1];
    while !resp.ends_with(b"\r\n\r\n") {
        if resp.len() >= MAX_PROXY_RESPONSE_BYTES {
            return None;
        }
        let n = tcp.read(&mut byte).await.ok()?;
        if n == 0 {
            return None;
        }
        resp.push(byte[0]);
    }
    let status_line = std::str::from_utf8(&resp).ok()?.lines().next()?;
    let status_code = status_line.split_whitespace().nth(1)?.parse::<u16>().ok()?;
    if status_code != 200 {
        return None;
    }
    Some(tcp)
}

fn is_permanent_ws_rejection(err: &WsError) -> bool {
    matches!(
        err,
        WsError::Http(resp) if matches!(resp.status().as_u16(), 404 | 405 | 426 | 501)
    )
}

impl Connection {
    async fn open(
        identity: &ConnectionIdentity,
        endpoint: &str,
        transport: &Transport,
    ) -> OpenOutcome {
        let proxy = proxy_target_for(endpoint, |key| std::env::var(key).ok());
        Self::open_with_proxy(identity, transport, proxy).await
    }

    async fn open_with_proxy(
        identity: &ConnectionIdentity,
        transport: &Transport,
        proxy: ProxyTarget,
    ) -> OpenOutcome {
        let Ok(mut request) = identity.url.as_str().into_client_request() else {
            return OpenOutcome::Failed { permanent_hint: true };
        };
        let headers = request.headers_mut();
        if let Some(token) = &identity.bearer {
            let Ok(mut value) = HeaderValue::from_str(&format!("Bearer {token}")) else {
                return OpenOutcome::Failed { permanent_hint: true };
            };
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        headers.insert(
            "openai-beta",
            HeaderValue::from_static("responses_websockets=2026-02-06"),
        );
        let Ok(session_id) = HeaderValue::from_str(&identity.cache_key) else {
            return OpenOutcome::Failed { permanent_hint: true };
        };
        headers.insert("session_id", session_id);

        let connect_result = match proxy {
            ProxyTarget::Direct => timeout(transport.connect, connect_async(request)).await,
            ProxyTarget::HttpConnect(proxy_url) => {
                timeout(transport.connect, async move {
                    let Some(tcp) = establish_http_connect_tunnel(&proxy_url, &identity.url).await
                    else {
                        return Err(WsError::Io(std::io::Error::new(
                            std::io::ErrorKind::ConnectionRefused,
                            "proxy CONNECT tunnel failed",
                        )));
                    };
                    client_async_tls(request, tcp).await
                })
                .await
            }
            ProxyTarget::Unsupported => return OpenOutcome::UnsupportedProxy,
        };

        let (socket, handshake) = match connect_result {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => {
                return OpenOutcome::Failed {
                    permanent_hint: is_permanent_ws_rejection(&err),
                };
            }
            Err(_) => {
                return OpenOutcome::Failed {
                    permanent_hint: false,
                };
            }
        };
        let turn_state = handshake
            .headers()
            .get("x-codex-turn-state")
            .and_then(|state| state.to_str().ok())
            .map(str::to_owned);
        OpenOutcome::Connected(Box::new(Self {
            socket,
            identity: identity.clone(),
            connect: transport.connect,
            idle: transport.idle,
            turn_state,
            previous_id: None,
            committed: None,
        }))
    }

    async fn exchange(
        &mut self,
        parameters: &Value,
        input: &[Value],
        appended_at: Option<usize>,
        error_mapper: responses::ErrorMapper,
        repetition: &crate::RepetitionPolicy,
    ) -> Result<(LlmResponse, Option<String>, Vec<Value>), ExchangeError> {
        let continuation = self
            .previous_id
            .as_deref()
            .zip(appended_at.map(|start| &input[start..]));
        let request_shape = match (continuation.is_some(), appended_at) {
            (true, _) => "continuation",
            (false, Some(_)) => "replay",
            (false, None) => "new_prefix",
        };
        let mut body = parameters.clone();
        body["type"] = "response.create".into();
        if let Some((id, suffix)) = continuation {
            body["previous_response_id"] = id.into();
            body["input"] = json!(suffix);
        } else {
            body["input"] = json!(input);
        }
        if let Some(turn_state) = &self.turn_state {
            body["client_metadata"] = json!({"x-codex-turn-state": turn_state});
        }

        let frame = Message::Text(body.to_string());
        timeout(self.idle, self.socket.send(frame))
            .await
            .map_err(|_| ExchangeError::Inference(LlmError::transient(TransientKind::Timeout)))?
            .map_err(|_| ExchangeError::Inference(LlmError::transient(TransientKind::Connection)))?;

        let mut stream = ResponseStream::new(error_mapper, parameters, input, *repetition);
        let mut output_started = false;
        let mut deadline = Instant::now() + self.idle;
        let id = loop {
            // As in SSE, only application events count as model activity.
            // Keepalive pings still get a pong while waiting for progress.
            let frame = match timeout_at(deadline, self.socket.next()).await {
                Ok(Some(Ok(frame))) => frame,
                Err(_) => {
                    stream.disconnected(LlmError::transient(TransientKind::Timeout))
                        .map_err(ExchangeError::Inference)?;
                    break None;
                }
                _ => break None,
            };
            let event: Value = match frame {
                Message::Text(text) => serde_json::from_str(&text),
                Message::Binary(bytes) => serde_json::from_slice(&bytes),
                Message::Ping(_) => {
                    if !matches!(
                        timeout_at(deadline.min(Instant::now() + self.connect), self.socket.flush())
                        .await,
                        Ok(Ok(()))
                    ) {
                        break None;
                    }
                    continue;
                }
                Message::Close(_) => break None,
                _ => continue,
            }
            .map_err(|_| {
                ExchangeError::Inference(LlmError::Parse("模型 WebSocket 响应格式错误".into()))
            })?;

            let kind = event["type"].as_str().unwrap_or_default();
            if continuation.is_some()
                && !output_started
                && (event["error"]["code"] == "previous_response_not_found"
                    || event["response"]["error"]["code"] == "previous_response_not_found")
            {
                return Err(ExchangeError::PreviousResponseNotFound);
            }
            output_started |= kind.starts_with("response.output_")
                || kind.starts_with("response.refusal.")
                || kind.starts_with("response.content_part.")
                || kind.starts_with("response.function_call_")
                || kind.starts_with("response.reasoning");
            stream.event(&event).map_err(ExchangeError::Inference)?;
            deadline = Instant::now() + self.idle;
            if stream.completed() {
                break event["response"]["id"]
                    .as_str()
                    .filter(|id| !stream.salvaged() && !id.is_empty())
                    .map(str::to_owned);
            }
        };
        if !stream.completed() {
            let kind = if output_started {
                TransientKind::InterruptedStream
            } else {
                TransientKind::Connection
            };
            stream.disconnected(LlmError::transient(kind))
                .map_err(ExchangeError::Inference)?;
        }
        let output = stream.take_output();
        let response = stream.finish().map_err(ExchangeError::Inference)?;
        if response.usage.cached_input_tokens == Some(0) {
            let sent_items = continuation.map_or(input.len(), |(_, suffix)| suffix.len());
            tracing::info!(
                request_shape,
                sent_items,
                replay_prefix_items = appended_at.unwrap_or_default(),
                input_tokens = response.usage.input_tokens,
                "responses websocket cache miss"
            );
        }
        Ok((response, id, output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_policy_aligns_with_transport_loopback_and_env_rules() {
        let env = |key: &str| match key {
            "HTTPS_PROXY" => Some("http://proxy.corp:8080".into()),
            "HTTP_PROXY" => Some("http://proxy.corp:8080".into()),
            "NO_PROXY" => Some(".internal.local,10.0.0.1:9000".into()),
            _ => None,
        };
        assert_eq!(proxy_target_for("http://127.0.0.1:8080/v1", env), ProxyTarget::Direct);
        assert_eq!(proxy_target_for("https://localhost:443/v1", env), ProxyTarget::Direct);
        assert_eq!(proxy_target_for("http://[::1]:11434/v1", env), ProxyTarget::Direct);
        assert_eq!(
            proxy_target_for("https://svc.internal.local/v1", env),
            ProxyTarget::Direct
        );
        assert_eq!(
            proxy_target_for("http://10.0.0.1:9000/v1", env),
            ProxyTarget::Direct
        );
        assert_eq!(
            proxy_target_for("https://api.openai.com/v1", env),
            ProxyTarget::HttpConnect(reqwest::Url::parse("http://proxy.corp:8080").unwrap())
        );

        let socks_env = |key: &str| match key {
            "ALL_PROXY" => Some("socks5://127.0.0.1:1080".into()),
            _ => None,
        };
        assert_eq!(
            proxy_target_for("https://api.openai.com/v1", socks_env),
            ProxyTarget::Unsupported
        );
        // Loopback still bypasses even when ALL_PROXY is set.
        assert_eq!(
            proxy_target_for("http://127.0.0.1:11434/v1", socks_env),
            ProxyTarget::Direct
        );
    }

    #[test]
    fn cooldown_escalates_on_consecutive_failures_and_resets_on_success() {
        let mut session = Session::default();
        let t0 = Instant::now();
        assert!(!session.in_http_cooldown(t0));

        session.record_ws_failure(t0, false);
        assert_eq!(session.ws_failures, 1);
        assert!(session.in_http_cooldown(t0 + Duration::from_secs(29)));
        assert!(!session.in_http_cooldown(t0 + WS_COOLDOWN_BASE));

        let t1 = t0 + WS_COOLDOWN_BASE;
        session.record_ws_failure(t1, false);
        assert_eq!(session.ws_failures, 2);
        assert!(session.in_http_cooldown(t1 + Duration::from_secs(59)));
        assert!(!session.in_http_cooldown(t1 + WS_COOLDOWN_BASE * 2));

        session.record_ws_success();
        assert_eq!(session.ws_failures, 0);
        assert!(!session.in_http_cooldown(t1));
    }

    #[tokio::test]
    async fn ws_downgrade_recovers_after_cooldown_expires() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let http = Transport::default();
        let mut session = Session::default();

        let server = tokio::spawn(async move {
            // 1. First WS upgrade transiently fails (503).
            let (mut socket, _) = listener.accept().await.unwrap();
            {
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("GET /v1/responses "));
                while line != "\r\n" {
                    line.clear();
                    reader.read_line(&mut line).await.unwrap();
                }
            }
            socket
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let _ = socket.shutdown().await;

            // 2. Two HTTP fallback calls (one for turn 1 fallback, one for turn 2 during cooldown).
            for label in ["http-1", "http-2"] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("POST /v1/responses "));
                let mut len = 0usize;
                loop {
                    line.clear();
                    reader.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; len]).await.unwrap();
                let sse = format!(
                    "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"{label}\"}}\n\ndata: {{\"type\":\"response.completed\",\"response\":{{}}}}\n\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }

            // 3. After cooldown expires, turn 3 retries WebSocket and succeeds.
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
            let frame = ws.next().await.unwrap().unwrap();
            assert!(matches!(frame, Message::Text(_)));
            ws.send(Message::Text(
                json!({"type":"response.output_text.delta","delta":"ws-recovered"}).to_string(),
            ))
            .await
            .unwrap();
            ws.send(Message::Text(
                json!({"type":"response.completed","response":{"id":"resp_ws_1"}}).to_string(),
            ))
            .await
            .unwrap();
            let _ = ws.close(None).await;
        });

        let make_req = || LlmRequest {
            tools: vec![],
            replay: None,
            model: "gpt-test".into(),
            system: None,
            messages: vec![],
            temperature: None,
            max_tokens: None,
            context_items: vec![],
            prompt_cache_key: Some("recover-ws".into()),
        };

        let r1 = session
            .complete(&http, &endpoint, None, "scope", make_req(), None)
            .await
            .unwrap();
        assert_eq!(r1.text, "http-1");
        assert_eq!(session.ws_failures, 1);

        // During cooldown, turn 2 skips WS and goes straight to HTTP.
        let r2 = session
            .complete(&http, &endpoint, None, "scope", make_req(), None)
            .await
            .unwrap();
        assert_eq!(r2.text, "http-2");

        // Simulate cooldown expiry; turn 3 probes WS again and resets failure count.
        session.ws_cooldown_until = Some(Instant::now() - Duration::from_secs(1));
        let r3 = session
            .complete(&http, &endpoint, None, "scope", make_req(), None)
            .await
            .unwrap();
        assert_eq!(r3.text, "ws-recovered");
        assert_eq!(session.ws_failures, 0);
        assert!(session.ws_cooldown_until.is_none());

        server.await.unwrap();
    }

    #[tokio::test]
    async fn ws_connects_through_http_connect_proxy_tunnel() {
        use tokio::{
            io::{AsyncBufReadExt, BufReader},
            net::TcpListener,
        };

        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();

        let target_task = tokio::spawn(async move {
            let (socket, _) = target_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
            let _ = ws.close(None).await;
        });

        let proxy_task = tokio::spawn(async move {
            let (client_sock, _) = proxy_listener.accept().await.unwrap();
            let mut reader = BufReader::new(client_sock);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(
                line.starts_with(&format!("CONNECT {target_addr} HTTP/1.1")),
                "unexpected connect line: {line}"
            );
            let mut has_proxy_auth = false;
            loop {
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" {
                    break;
                }
                if line.starts_with("Proxy-Authorization: Basic ") {
                    has_proxy_auth = true;
                }
            }
            assert!(has_proxy_auth);
            let mut client_sock = reader.into_inner();
            client_sock
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut upstream = TcpStream::connect(target_addr).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client_sock, &mut upstream).await;
        });

        let endpoint = format!("http://{target_addr}/v1");
        let identity = ConnectionIdentity::new(&endpoint, Some("tok"), "cache-1").unwrap();
        let proxy_url = reqwest::Url::parse(&format!("http://user:pass@{proxy_addr}")).unwrap();
        let transport = Transport::default();
        let outcome =
            Connection::open_with_proxy(&identity, &transport, ProxyTarget::HttpConnect(proxy_url))
                .await;
        assert!(matches!(outcome, OpenOutcome::Connected(_)));
        drop(outcome);
        let _ = tokio::join!(target_task, proxy_task);
    }
}
