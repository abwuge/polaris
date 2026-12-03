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

use crate::{
    responses::{self, ResponseStream},
    LlmError, LlmRequest, LlmResponse, TransientKind,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
// Time to finish a WS response, independent of the runtime retry window.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct Session {
    connection: Option<IdleConnection>,
    replay: Option<ReplayHistory>,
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
    previous_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
struct ConnectionIdentity {
    url: reqwest::Url,
    bearer: Option<String>,
    cache_key: String,
}

struct ReplayHistory {
    identity: ConnectionIdentity,
    parameters: Value,
    logical_input: Vec<Value>,
    // Full input as seen by the provider, followed by its completed output items.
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
        error_mapper: responses::ErrorMapper,
    ) -> Result<LlmResponse, LlmError> {
        if let Some(identity) = request
            .prompt_cache_key
            .as_deref()
            .filter(|_| !self.http_only)
            .and_then(|key| ConnectionIdentity::new(endpoint, token, key))
        {
            let deadline = Instant::now() + ATTEMPT_TIMEOUT;
            let mut parameters = responses::parameters(&request);
            parameters["include"] = json!(["reasoning.encrypted_content"]);
            let logical_input = request.response_input();
            // Only a completed response can put the socket and replay history back.
            let previous = self.replay.take();
            let mut existing = match self.connection.take() {
                Some(connection) => timeout_at(deadline, connection.take())
                    .await
                    .map_err(|_| attempt_timed_out())?,
                None => None,
            }
            .filter(|connection| connection.identity == identity);
            let (mut input, appended_at) = previous
                .filter(|previous| {
                    previous.identity == identity && previous.parameters == parameters
                })
                .and_then(|mut previous| {
                    let suffix = logical_input.strip_prefix(previous.logical_input.as_slice())?;
                    if suffix.is_empty() {
                        return None;
                    }
                    let appended_at = previous.input.len();
                    previous.input.extend_from_slice(suffix);
                    Some((previous.input, Some(appended_at)))
                })
                .unwrap_or_else(|| (logical_input.clone(), None));

            for _ in 0..2 {
                let mut connection = match existing.take() {
                    Some(connection) => connection,
                    None => match timeout_at(deadline, Connection::open(&identity))
                        .await
                        .map_err(|_| attempt_timed_out())?
                    {
                        Some(connection) => connection,
                        None => break,
                    },
                };

                match connection
                    .exchange(deadline, &parameters, &input, appended_at, error_mapper)
                    .await
                {
                    Ok((response, id, output)) => {
                        connection.previous_id = id;
                        input.extend(output);
                        self.replay = Some(ReplayHistory {
                            identity,
                            parameters,
                            logical_input,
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
            if Instant::now() >= deadline {
                return Err(attempt_timed_out());
            }
            self.http_only = true;
        }

        let response = responses::complete(http, endpoint, token, request, error_mapper).await?;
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
            previous_id: None,
        })
    }

    async fn exchange(
        &mut self,
        deadline: Instant,
        parameters: &Value,
        input: &[Value],
        appended_at: Option<usize>,
        error_mapper: responses::ErrorMapper,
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
        if Instant::now() >= deadline {
            return Err(ExchangeError::Inference(attempt_timed_out()));
        }
        timeout_at(deadline, self.socket.send(frame))
            .await
            .map_err(|_| ExchangeError::Inference(attempt_timed_out()))?
            .map_err(|_| ExchangeError::Reconnect)?;

        let mut stream = ResponseStream::new(error_mapper);
        let mut output = Vec::new();
        let mut output_started = false;
        loop {
            let frame = timeout_at(deadline, self.socket.next()).await;
            // Buffered frames can still be ready at the deadline.
            if Instant::now() >= deadline {
                return Err(ExchangeError::Inference(attempt_timed_out()));
            }
            let frame = match frame {
                Ok(Some(Ok(frame))) => frame,
                Err(_) => return Err(ExchangeError::Inference(attempt_timed_out())),
                _ => return Err(disconnected(output_started)),
            };
            let mut event: Value = match frame {
                Message::Text(text) => serde_json::from_str(&text),
                Message::Binary(bytes) => serde_json::from_slice(&bytes),
                Message::Ping(_) => {
                    if !matches!(
                        timeout_at(
                            deadline.min(Instant::now() + CONNECT_TIMEOUT),
                            self.socket.flush()
                        )
                        .await,
                        Ok(Ok(()))
                    ) {
                        if Instant::now() >= deadline {
                            return Err(ExchangeError::Inference(attempt_timed_out()));
                        }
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
            if kind == "response.output_item.done" {
                if let Some(item) = event["item"].as_object_mut() {
                    let replayable = item.get("type").and_then(Value::as_str) == Some("message")
                        || item.get("encrypted_content").is_some_and(Value::is_string);
                    if replayable {
                        // Unstored provider item IDs cannot be dereferenced after reconnecting.
                        item.remove("id");
                        output.push(event["item"].take());
                    }
                }
            } else if kind == "response.completed" {
                let response = stream.finish().map_err(ExchangeError::Inference)?;
                let id = event["response"]["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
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
                return Ok((response, id, output));
            }
        }
    }
}

fn attempt_timed_out() -> LlmError {
    LlmError::transient(TransientKind::Timeout)
}

fn disconnected(output_started: bool) -> ExchangeError {
    if output_started {
        // Output stays inside exchange until completion. The caller can repeat
        // the logical input, but this attempt's socket and replay state are gone.
        ExchangeError::Inference(LlmError::transient(TransientKind::InterruptedStream))
    } else {
        ExchangeError::Reconnect
    }
}
