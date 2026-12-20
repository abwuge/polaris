//! A Responses connection belongs to one executor and uses store=false.
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::{timeout, timeout_at, Instant},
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

use polaris_plugin_sdk::llm::ReplayHistory;

use crate::{
    responses::{self, ResponseStream},
    LlmError, LlmRequest, LlmResponse, TransientKind, Transport,
};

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

impl Session {
    pub async fn complete(
        &mut self,
        http: &Transport,
        endpoint: &str,
        token: Option<&str>,
        scope: &str,
        request: LlmRequest,
        error_mapper: responses::ErrorMapper,
    ) -> Result<LlmResponse, LlmError> {
        if polaris_plugin_sdk::llm::HTTP_FALLBACK.try_with(|_| ()).is_ok() {
            self.http_only = true;
            self.connection = None;
        }
        let has_images = request.has_images();
        let identity = request
            .prompt_cache_key
            .as_deref()
            .filter(|_| !self.http_only)
            .and_then(|key| ConnectionIdentity::new(endpoint, token, key));
        let previous_sent_len = request.replay.as_ref().map(|r| r.sent_len);
        let (mut history, appended_at) = responses::prepare_replay(endpoint, scope, request)?;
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

            for _ in 0..2 {
                let mut connection = match existing.take() {
                    Some(connection) => connection,
                    None => match Connection::open(&identity, http).await {
                        Some(connection) => connection,
                        None => break,
                    },
                };

                match connection
                    .exchange(&history.parameters, &history.input, appended_at, error_mapper, &http.repetition)
                    .await
                {
                    Ok((mut response, id, output)) => {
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
            self.http_only = true;
        }

        let response = responses::send_http(http, endpoint, token, history, has_images, error_mapper).await?;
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
    async fn open(identity: &ConnectionIdentity, transport: &Transport) -> Option<Self> {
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

        let (socket, handshake) = timeout(transport.connect, connect_async(request))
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
            connect: transport.connect,
            idle: transport.idle,
            turn_state,
            previous_id: None,
            committed: None,
        })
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
