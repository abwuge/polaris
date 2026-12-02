//! A Responses connection belongs to one executor and uses store=false.
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::{interval_at, timeout, Instant},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        client::IntoClientRequest,
        http::{header::AUTHORIZATION, HeaderValue},
        Message,
    },
    MaybeTlsStream, WebSocketStream,
};

use crate::{
    responses::{self, ResponseStream},
    LlmError, LlmRequest, LlmResponse,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct Session {
    connection: Option<IdleConnection>,
    http_only: bool,
}

struct IdleConnection {
    resume: oneshot::Sender<()>,
    task: JoinHandle<Option<Connection>>,
}

impl IdleConnection {
    fn new(mut connection: Connection) -> Self {
        let (resume, mut resumed) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut keepalive =
                interval_at(Instant::now() + KEEPALIVE_INTERVAL, KEEPALIVE_INTERVAL);
            loop {
                tokio::select! {
                    result = &mut resumed => return result.ok().map(|()| connection),
                    _ = keepalive.tick() => {
                        if !matches!(timeout(CONNECT_TIMEOUT, connection.socket.send(Message::Ping(vec![]))).await, Ok(Ok(()))) {
                            return None;
                        }
                    }
                    frame = connection.socket.next() => match frame {
                        Some(Ok(Message::Ping(_))) => {
                            // Tungstenite queues the pong on read.
                            if !matches!(timeout(CONNECT_TIMEOUT, connection.socket.flush()).await, Ok(Ok(()))) {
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
    turn_state: Option<String>,
    previous: Option<PreviousResponse>,
}

#[derive(Clone, PartialEq, Eq)]
struct ConnectionIdentity {
    url: reqwest::Url,
    bearer: Option<String>,
    cache_key: String,
}

struct PreviousResponse {
    id: String,
    parameters: Value,
    input: Vec<Value>,
}

enum ExchangeError {
    Reconnect,
    Inference(LlmError),
}

impl Session {
    pub async fn complete(
        &mut self,
        http: &reqwest::Client,
        endpoint: &str,
        token: Option<&str>,
        request: LlmRequest,
    ) -> Result<LlmResponse, LlmError> {
        if let Some(identity) = request
            .prompt_cache_key
            .as_deref()
            .filter(|_| !self.http_only)
            .and_then(|key| ConnectionIdentity::new(endpoint, token, key))
        {
            let parameters = responses::parameters(&request);
            let input = request.response_input();
            // Cancellation while sending or receiving drops this socket.
            let mut existing = match self.connection.take() {
                Some(connection) => connection.take().await,
                None => None,
            }
            .filter(|connection| connection.identity == identity);

            for _ in 0..2 {
                let mut connection = match existing.take() {
                    Some(connection) => connection,
                    None => match Connection::open(&identity).await {
                        Some(connection) => connection,
                        None => break,
                    },
                };

                match connection.exchange(&parameters, &input).await {
                    Ok((response, id)) => {
                        connection.previous = id.map(|id| PreviousResponse {
                            id,
                            parameters,
                            input,
                        });
                        self.connection = Some(IdleConnection::new(connection));
                        return Ok(response);
                    }
                    Err(ExchangeError::Reconnect) => {
                        tracing::debug!(
                            "responses websocket reopening after transport interruption"
                        );
                        continue;
                    }
                    Err(ExchangeError::Inference(error)) => return Err(error),
                }
            }
            self.http_only = true;
        }

        let response = responses::complete(http, endpoint, token, request).await?;
        if self.http_only && response.usage.cached_input_tokens == Some(0) {
            tracing::info!(
                input_tokens = response.usage.input_tokens,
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
            bearer: token.map(str::to_owned),
            cache_key: cache_key.to_owned(),
        })
    }
}

impl Connection {
    async fn open(identity: &ConnectionIdentity) -> Option<Self> {
        let mut request = identity.url.as_str().into_client_request().ok()?;
        let headers = request.headers_mut();
        if let Some(token) = &identity.bearer {
            let mut value = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        headers.insert(
            "openai-beta",
            HeaderValue::from_static("responses_websockets=2026-02-06"),
        );
        headers.insert(
            "session_id",
            HeaderValue::from_str(&identity.cache_key).ok()?,
        );

        let (socket, handshake) = timeout(CONNECT_TIMEOUT, connect_async(request))
            .await
            .ok()?
            .ok()?;
        let turn_state = handshake
            .headers()
            .get("x-codex-turn-state")
            .and_then(|state| state.to_str().ok())
            .map(str::to_owned);
        Some(Self {
            socket,
            identity: identity.clone(),
            turn_state,
            previous: None,
        })
    }

    async fn exchange(
        &mut self,
        parameters: &Value,
        input: &[Value],
    ) -> Result<(LlmResponse, Option<String>), ExchangeError> {
        let continuation = self.previous.as_ref().and_then(|previous| {
            if &previous.parameters != parameters {
                return None;
            }
            let suffix = input.strip_prefix(previous.input.as_slice())?;
            (!suffix.is_empty()).then_some((previous.id.as_str(), suffix))
        });

        let request_shape = if continuation.is_some() {
            "continuation"
        } else if let Some(previous) = &self.previous {
            if &previous.parameters != parameters {
                "parameters_changed"
            } else if previous.input == input {
                "same_input"
            } else {
                "prefix_changed"
            }
        } else {
            "no_previous_response"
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

        timeout(
            IO_TIMEOUT,
            self.socket.send(Message::Text(body.to_string())),
        )
        .await
        .map_err(|_| ExchangeError::Reconnect)?
        .map_err(|_| ExchangeError::Reconnect)?;

        let mut stream = ResponseStream::default();
        let mut output_started = false;
        loop {
            let frame = match timeout(IO_TIMEOUT, self.socket.next()).await {
                Ok(Some(Ok(frame))) => frame,
                _ => return Err(disconnected(output_started)),
            };
            let event: Value = match frame {
                Message::Text(text) => serde_json::from_str(&text),
                Message::Binary(bytes) => serde_json::from_slice(&bytes),
                Message::Ping(_) => {
                    if !matches!(
                        timeout(CONNECT_TIMEOUT, self.socket.flush()).await,
                        Ok(Ok(()))
                    ) {
                        return Err(disconnected(output_started));
                    }
                    continue;
                }
                Message::Close(_) => return Err(disconnected(output_started)),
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
                return Err(ExchangeError::Reconnect);
            }
            output_started |=
                kind.starts_with("response.output_") || kind.starts_with("response.reasoning");
            stream.event(&event).map_err(ExchangeError::Inference)?;
            if kind == "response.completed" {
                let response = stream.finish().map_err(ExchangeError::Inference)?;
                let id = event["response"]["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                if response.usage.cached_input_tokens == Some(0) {
                    let previous_items = self.previous.as_ref().map_or(0, |p| p.input.len());
                    let shared_items = self.previous.as_ref().map_or(0, |p| {
                        p.input
                            .iter()
                            .zip(input)
                            .take_while(|(a, b)| a == b)
                            .count()
                    });
                    let sent_items = continuation.map_or(input.len(), |(_, suffix)| suffix.len());
                    tracing::info!(
                        request_shape,
                        previous_items,
                        shared_items,
                        sent_items,
                        input_tokens = response.usage.input_tokens,
                        "responses websocket cache miss"
                    );
                }
                return Ok((response, id));
            }
        }
    }
}

fn disconnected(output_started: bool) -> ExchangeError {
    if output_started {
        ExchangeError::Inference(LlmError::Parse(
            "模型 WebSocket 在生成期间中断，请重试".into(),
        ))
    } else {
        ExchangeError::Reconnect
    }
}
