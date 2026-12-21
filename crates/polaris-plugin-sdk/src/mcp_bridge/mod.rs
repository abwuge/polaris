//! Disposable, role-scoped Streamable HTTP MCP bridge shared across external
//! agent plugins. Supports both flat native MCP clients (e.g. Claude Code
//! `--mcp-config`) and wrapped tool dispatchers (e.g. Antigravity
//! `call_mcp_tool(ServerName="polaris")`).
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    convert::Infallible,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN},
    server::conn::http1,
    service::service_fn,
    Method, Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot, Notify},
    task::JoinSet,
    time::timeout,
};
use uuid::Uuid;

use crate::{
    agent::{AgentEvent, McpToolMode, AGENT_SESSION_CLOSED, TOOL_CALLBACK_EXPIRED},
    llm::FunctionCall,
};

mod results;
pub use results::{PageLimits, READ_TOOL_RESULT_NAME};

/// Configuration for a disposable per-assignment MCP HTTP bridge.
#[derive(Debug, Clone)]
pub struct McpBridgeConfig {
    pub server_name: String,
    pub server_version: String,
    pub tool_mode: McpToolMode,
    pub clients: usize,
    pub header: Duration,
    pub body: Duration,
    pub body_bytes: usize,
    pub page: PageLimits,
    /// Optional JSON `_meta` key inside `tools/call` params that must equal the
    /// session ID registered via [`Server::bind`].
    pub session_meta_key: Option<String>,
    /// Optional per-session bearer token checked against `Authorization: Bearer <token>`.
    pub require_bearer: bool,
}

impl Default for McpBridgeConfig {
    fn default() -> Self {
        Self {
            server_name: "polaris".to_owned(),
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            tool_mode: McpToolMode::Flat,
            clients: 16,
            header: Duration::from_secs(10),
            body: Duration::from_secs(15),
            body_bytes: 1024 * 1024,
            page: PageLimits::default(),
            session_meta_key: None,
            require_bearer: false,
        }
    }
}

pub struct Server {
    listener: TcpListener,
    endpoint: Arc<Endpoint>,
}

struct Endpoint {
    config: McpBridgeConfig,
    host: String,
    path: String,
    bearer_token: Option<String>,
    tools: BTreeMap<String, Value>,
    session: OnceLock<String>,
    events: mpsc::Sender<AgentEvent>,
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    expired: Arc<Mutex<HashSet<String>>>,
    closing: AtomicBool,
    expired_flag: AtomicBool,
    callback_expired: Notify,
    results: results::Pages,
}

impl Server {
    pub async fn open(
        functions: Vec<Value>,
        events: mpsc::Sender<AgentEvent>,
        config: McpBridgeConfig,
    ) -> Result<Self> {
        let mut tools = BTreeMap::new();
        for function in functions {
            let name = function["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .context("工具名缺失")?;
            ensure!(
                function["parameters"].is_object(),
                "工具 {name} 缺少参数说明"
            );
            let tool = json!({
                "name": name,
                "description": function["description"].as_str().unwrap_or_default(),
                "inputSchema": function["parameters"],
            });
            ensure!(tools.insert(name.to_owned(), tool).is_none(), "工具名重复");
        }
        if !tools.is_empty() {
            ensure!(
                tools
                    .insert(READ_TOOL_RESULT_NAME.to_owned(), results::tool())
                    .is_none(),
                "工具名与代理结果读取工具冲突"
            );
        }
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let bearer_token = config.require_bearer.then(|| Uuid::new_v4().to_string());
        let results = results::Pages::new(config.page);
        let endpoint = Arc::new(Endpoint {
            config,
            host: listener.local_addr()?.to_string(),
            path: format!("/mcp/{}", Uuid::new_v4()),
            bearer_token,
            tools,
            session: OnceLock::new(),
            events,
            pending: Mutex::default(),
            expired: Arc::default(),
            closing: AtomicBool::new(false),
            expired_flag: AtomicBool::new(false),
            callback_expired: Notify::new(),
            results,
        });
        Ok(Self { listener, endpoint })
    }

    pub fn config(&self) -> &McpBridgeConfig {
        &self.endpoint.config
    }

    pub fn has_tools(&self) -> bool {
        !self.endpoint.tools.is_empty()
    }

    pub fn url(&self) -> String {
        format!("http://{}{}", self.endpoint.host, self.endpoint.path)
    }

    pub fn bearer_token(&self) -> Option<&str> {
        self.endpoint.bearer_token.as_deref()
    }

    pub fn expired(&self) -> Arc<Mutex<HashSet<String>>> {
        self.endpoint.expired.clone()
    }

    pub async fn callback_expired(&self) {
        loop {
            let notified = self.endpoint.callback_expired.notified();
            if self.endpoint.expired_flag.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    /// ACP `mcpServers` array format used by ACP-based external agents.
    pub fn acp_servers_json(&self) -> Value {
        if self.endpoint.tools.is_empty() {
            return json!([]);
        }
        let headers = match &self.endpoint.bearer_token {
            Some(token) => json!([{"name": "Authorization", "value": format!("Bearer {token}")}]),
            None => json!([]),
        };
        json!([{
            "type": "http",
            "name": self.endpoint.config.server_name,
            "url": self.url(),
            "headers": headers,
        }])
    }

    /// Standard MCP client JSON configuration (`--mcp-config`) used by Claude
    /// Code and native Streamable HTTP MCP clients.
    pub fn mcp_config_json(&self) -> Value {
        if self.endpoint.tools.is_empty() {
            return json!({"mcpServers": {}});
        }
        let mut server = json!({
            "type": "http",
            "url": self.url(),
        });
        if let Some(token) = &self.endpoint.bearer_token {
            server["headers"] = json!({"Authorization": format!("Bearer {token}")});
        }
        json!({
            "mcpServers": {
                self.endpoint.config.server_name.as_str(): server
            }
        })
    }

    /// Append deterministic, tool-mode-appropriate Polaris MCP guidance to the
    /// assignment's system instructions.
    pub fn append_reference(&self, instructions: &mut String) {
        let tools = &self.endpoint.tools;
        if tools.is_empty() {
            instructions.push_str("\nUse only the supplied context. No tools are assigned.\n");
            return;
        }
        let name = &self.endpoint.config.server_name;
        match self.endpoint.config.tool_mode {
            McpToolMode::WrappedCallMcpTool => {
                instructions.push_str(&format!(
                    concat!(
                        "\n\n## Polaris MCP tools\n",
                        "Use call_mcp_tool with ServerName `{name}`, the exact ToolName below and an Arguments object. ",
                        "Match inputSchema, including nested required fields. Omit unused options. ",
                        "Resolve #/$defs within this catalog. Text cannot invoke a tool.\n",
                        "For a [Polaris result_id=…] header, use {read_tool} with that result_id and ",
                        "a literal pattern or the header's next_offset as offset. This cursor belongs only ",
                        "to that receipt. Never repeat an operation to recover its output.\n"
                    ),
                    name = name,
                    read_tool = READ_TOOL_RESULT_NAME,
                ));
                if tools.contains_key("read") {
                    instructions.push_str(
                        "Use Polaris workspace paths. Resume a file read only with the file's own next_offset.\n",
                    );
                }
                instructions.push_str(&reference(tools).to_string());
                instructions.push('\n');
            }
            McpToolMode::Flat => {
                let names = tools.keys().cloned().collect::<Vec<_>>().join(", ");
                instructions.push_str(&format!(
                    concat!(
                        "\n\n## Polaris MCP tools\n",
                        "Invoke the assigned tools from the `{name}` MCP server directly (available tools: {names}). ",
                        "Do not use built-in shell, filesystem, or local memory tools. Text cannot invoke a tool.\n",
                        "For a [Polaris result_id=…] header, use {read_tool} with that result_id and ",
                        "a literal pattern or the header's next_offset as offset. This cursor belongs only ",
                        "to that receipt. Never repeat an operation to recover its output.\n"
                    ),
                    name = name,
                    names = names,
                    read_tool = READ_TOOL_RESULT_NAME,
                ));
                if tools.contains_key("read") {
                    instructions.push_str(
                        "Use Polaris workspace paths. Resume a file read only with the file's own next_offset.\n",
                    );
                }
            }
        }
    }

    pub fn bind(&self, id: &str) -> Result<()> {
        ensure!(
            self.endpoint.session.set(id.to_owned()).is_ok(),
            "会话已绑定"
        );
        Ok(())
    }

    pub fn matches_session(&self, id: &Value) -> bool {
        self.endpoint.matches_session(id)
    }

    pub fn has_tool(&self, name: &Value) -> bool {
        self.endpoint.has_tool(name)
    }

    pub fn awaiting_host(&self) -> bool {
        !self.endpoint.pending.lock().unwrap().is_empty()
    }

    pub fn reply(
        &self,
        id: &str,
        content: String,
        images: Vec<polaris_core::ImageAttachment>,
        is_error: bool,
    ) -> Result<()> {
        let answer = match self.endpoint.pending.lock().unwrap().remove(id) {
            Some(answer) => answer,
            None => {
                if self.endpoint.take_expired(id) {
                    bail!(TOOL_CALLBACK_EXPIRED);
                }
                bail!("工具请求不存在或已结束");
            }
        };
        let content = self.endpoint.results.first(id, content)?;
        answer
            .send(results::response(content, images, is_error))
            .map_err(|_| {
                self.endpoint.results.forget(id);
                if !self.endpoint.closing.load(Ordering::Acquire) {
                    self.endpoint.notify_expired();
                    return anyhow::anyhow!(TOOL_CALLBACK_EXPIRED);
                }
                anyhow::anyhow!(AGENT_SESSION_CLOSED)
            })
    }

    pub async fn serve(&self) -> Result<()> {
        let mut clients = JoinSet::new();
        // Declared after `clients` so dropping `serve()` marks the endpoint
        // closing before aborting in-flight HTTP tasks.
        let _closing = Closing(&self.endpoint);
        loop {
            tokio::select! {
                Some(_) = clients.join_next(), if !clients.is_empty() => {}
                accepted = self.listener.accept(), if clients.len() < self.config().clients => {
                    let (stream, _) = accepted?;
                    let endpoint = self.endpoint.clone();
                    clients.spawn(async move {
                        let service = service_fn(|request| async {
                            Ok::<_, Infallible>(endpoint.handle(request).await)
                        });
                        let _ = http1::Builder::new()
                            .timer(hyper_util::rt::TokioTimer::new())
                            .header_read_timeout(endpoint.config.header)
                            .serve_connection(TokioIo::new(stream), service).await;
                    });
                }
            }
        }
    }
}

// Repeated optional metadata can dominate a large tool catalog. Keep the
// required fields inline and leave the actual MCP schemas fully expanded.
fn reference(tools: &BTreeMap<String, Value>) -> Value {
    let mut fields = BTreeMap::new();
    for tool in tools.values() {
        let schema = &tool["inputSchema"];
        for (name, field) in schema["properties"].as_object().into_iter().flatten() {
            if required(schema, name) {
                continue;
            }
            let (first, count) = fields.entry(name).or_insert((field, 0usize));
            if *first == field {
                *count += 1;
            }
        }
    }
    let mut catalog: Vec<_> = tools.values().cloned().collect();
    let mut defs = serde_json::Map::new();
    for (name, (field, count)) in fields {
        if count < 2 {
            continue;
        }
        let pointer = name.replace('~', "~0").replace('/', "~1");
        let link = json!({"$ref":format!("#/$defs/{pointer}")});
        if field.to_string().len() * (count - 1) <= link.to_string().len() * count + name.len() {
            continue;
        }
        defs.insert(name.to_owned(), field.clone());
        for tool in &mut catalog {
            let schema = &mut tool["inputSchema"];
            if !required(schema, name) && schema["properties"].get(name) == Some(field) {
                schema["properties"][name] = link.clone();
            }
        }
    }
    json!({"$defs":defs, "tools":catalog})
}

fn required(schema: &Value, key: &str) -> bool {
    schema["required"]
        .as_array()
        .is_some_and(|keys| keys.iter().any(|k| k == key))
}

type HttpResponse = Response<Full<Bytes>>;

fn status(code: StatusCode) -> HttpResponse {
    let mut res = Response::new(Full::default());
    *res.status_mut() = code;
    res
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len_diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    let mut diff: u8 = 0;
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0 && std::hint::black_box(len_diff) == 0
}

impl Endpoint {
    fn matches_session(&self, id: &Value) -> bool {
        self.session
            .get()
            .is_some_and(|session| id.as_str() == Some(session.as_str()))
    }

    fn has_tool(&self, name: &Value) -> bool {
        name.as_str().is_some_and(|n| self.tools.contains_key(n))
    }

    fn authorized(&self, request: &Request<Incoming>) -> bool {
        match &self.bearer_token {
            Some(token) => request
                .headers()
                .get(AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .is_some_and(|presented| constant_time_eq(presented.as_bytes(), token.as_bytes())),
            None => true,
        }
    }

    async fn handle(&self, request: Request<Incoming>) -> HttpResponse {
        if request.uri().path() != self.path
            || request.headers().contains_key(ORIGIN)
            || request
                .headers()
                .get(HOST)
                .is_none_or(|host| host != self.host.as_str())
        {
            return status(StatusCode::NOT_FOUND);
        }
        if !self.authorized(&request) {
            return status(StatusCode::UNAUTHORIZED);
        }
        if request.method() != Method::POST {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        let body = Limited::new(request.into_body(), self.config.body_bytes);
        let Ok(Ok(bytes)) = timeout(self.config.body, body.collect()).await else {
            return status(StatusCode::BAD_REQUEST);
        };
        let Ok(message) = serde_json::from_slice::<Value>(&bytes.to_bytes()) else {
            return status(StatusCode::BAD_REQUEST);
        };
        let Some(id) = message.get("id") else {
            return status(StatusCode::ACCEPTED);
        };
        let mut reply = json!({"jsonrpc":"2.0","id":id});
        match self.rpc(&message).await {
            Ok(data) => reply["result"] = data,
            Err((code, message)) => reply["error"] = json!({"code":code,"message":message}),
        }
        let mut res = Response::new(Full::new(Bytes::from(reply.to_string())));
        res.headers_mut()
            .insert(CONTENT_TYPE, "application/json".parse().unwrap());
        res
    }

    async fn rpc(&self, message: &Value) -> Result<Value, (i32, &'static str)> {
        let params = &message["params"];
        Ok(match message["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion": params.get("protocolVersion").cloned().unwrap_or_else(|| json!("2025-03-26")),
                "capabilities": {"tools": {}},
                "serverInfo": {
                    "name": self.config.server_name,
                    "version": self.config.server_version,
                }
            }),
            Some("server/discover" | "ping") => json!({}),
            Some("tools/list") => json!({"tools": self.tools.values().collect::<Vec<_>>()}),
            Some("tools/call") => self.call(params).await?,
            _ => return Err((-32601, "Method not found")),
        })
    }

    fn notify_expired(&self) {
        self.expired_flag.store(true, Ordering::Release);
        self.callback_expired.notify_waiters();
    }

    fn mark_expired(&self, id: &str) {
        self.expired.lock().unwrap().insert(id.to_owned());
        self.notify_expired();
    }

    fn take_expired(&self, id: &str) -> bool {
        self.expired.lock().unwrap().remove(id)
    }

    async fn call(&self, params: &Value) -> Result<Value, (i32, &'static str)> {
        if let Some(meta_key) = &self.config.session_meta_key {
            if !self.matches_session(&params["_meta"][meta_key]) {
                return Err((-32602, "Tool or session is outside the assignment"));
            }
        }
        if !self.has_tool(&params["name"])
            || params.get("arguments").is_some_and(|v| !v.is_object())
        {
            return Err((-32602, "Tool or session is outside the assignment"));
        }
        if params["name"] == READ_TOOL_RESULT_NAME {
            return Ok(self.results.read(&params["arguments"]));
        }
        let call_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        let closed = (-32000, "Assignment closed");
        self.pending.lock().unwrap().insert(call_id.clone(), tx);
        let mut pending = Pending {
            endpoint: self,
            id: &call_id,
            dispatched: false,
        };
        let call = FunctionCall {
            call_id: call_id.clone(),
            name: params["name"].as_str().unwrap().to_owned(),
            arguments: params
                .get("arguments")
                .map_or_else(|| "{}".into(), Value::to_string),
        };
        self.events
            .send(AgentEvent::Tool(call))
            .await
            .map_err(|_| closed)?;
        pending.dispatched = true;
        rx.await.map_err(|_| closed)
    }
}

struct Closing<'a>(&'a Endpoint);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        self.0.closing.store(true, Ordering::Release);
    }
}

/// Clean up a cancelled or disconnected HTTP request even if no host answer arrives.
struct Pending<'a> {
    endpoint: &'a Endpoint,
    id: &'a str,
    dispatched: bool,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let unanswered = self.endpoint.pending.lock().unwrap().remove(self.id).is_some();
        if self.dispatched && unanswered && !self.endpoint.closing.load(Ordering::Acquire) {
            self.endpoint.mark_expired(self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped_config() -> McpBridgeConfig {
        McpBridgeConfig {
            tool_mode: McpToolMode::WrappedCallMcpTool,
            session_meta_key: Some("antigravity.google/conversation_id".into()),
            ..McpBridgeConfig::default()
        }
    }

    #[tokio::test]
    async fn prompt_depends_on_the_role_catalog_only() {
        let render = |names: Vec<&'static str>, mode: McpToolMode| async move {
            let tools = names
                .into_iter()
                .map(|name| json!({"name": name, "parameters": {"type": "object"}}))
                .collect();
            let (tx, _rx) = mpsc::channel(1);
            let config = McpBridgeConfig {
                tool_mode: mode,
                ..McpBridgeConfig::default()
            };
            let server = Server::open(tools, tx, config).await.unwrap();
            let mut instructions = "assignment".to_owned();
            server.append_reference(&mut instructions);
            assert!(!instructions.contains(&server.endpoint.path));
            instructions
        };
        let worker = render(vec!["read", "done"], McpToolMode::WrappedCallMcpTool).await;
        assert_eq!(
            worker,
            render(vec!["done", "read"], McpToolMode::WrappedCallMcpTool).await
        );
        assert!(worker.contains("call_mcp_tool"));
        assert!(!worker.contains("open_evidence"));
        let flat = render(vec!["read", "done"], McpToolMode::Flat).await;
        assert!(!flat.contains("call_mcp_tool"));
        assert!(flat.contains("read_tool_result"));
        assert!(flat.contains("workspace paths"));
        let review = render(vec!["open_evidence"], McpToolMode::WrappedCallMcpTool).await;
        assert!(review.contains("read_tool_result"));
        assert!(!review.contains("workspace paths"));
        assert!(
            !render(vec![], McpToolMode::WrappedCallMcpTool)
                .await
                .contains("call_mcp_tool")
        );
    }

    #[test]
    fn compact_reference_preserves_required_and_nested_schemas() {
        let nested = json!({
            "type":"array","items":{"type":"object","properties":{"target":{"type":"string"}},
            "required":["target"],"additionalProperties":false}
        });
        let tool = |required: Vec<&str>| {
            json!({"inputSchema":{
                "type":"object", "properties":{"metadata":nested}, "required":required
            }})
        };
        let tools = BTreeMap::from([
            ("a".into(), tool(vec![])),
            ("b".into(), tool(vec![])),
            ("c".into(), tool(vec!["metadata"])),
        ]);
        let compact = reference(&tools);
        assert_eq!(compact["$defs"]["metadata"], nested);
        assert_eq!(
            compact["tools"][0]["inputSchema"]["properties"]["metadata"]["$ref"],
            "#/$defs/metadata"
        );
        assert_eq!(compact["tools"][2], tools["c"]);
        assert_eq!(tools["a"]["inputSchema"]["properties"]["metadata"], nested);
    }

    #[tokio::test]
    async fn flat_mode_calls_do_not_require_provider_meta_and_format_mcp_config() {
        let (tx, mut rx) = mpsc::channel(2);
        let config = McpBridgeConfig {
            tool_mode: McpToolMode::Flat,
            require_bearer: true,
            ..McpBridgeConfig::default()
        };
        let server = Server::open(
            vec![json!({"name":"read","parameters":{"type":"object"}})],
            tx,
            config,
        )
        .await
        .unwrap();
        let mcp_cfg = server.mcp_config_json();
        assert_eq!(mcp_cfg["mcpServers"]["polaris"]["type"], "http");
        assert_eq!(mcp_cfg["mcpServers"]["polaris"]["url"], server.url());
        let expected_auth = format!("Bearer {}", server.bearer_token().unwrap());
        assert_eq!(
            mcp_cfg["mcpServers"]["polaris"]["headers"]["Authorization"],
            expected_auth
        );
        let endpoint = server.endpoint.clone();
        let handler = tokio::spawn(async move {
            endpoint
                .call(&json!({"name": "read", "arguments": {"file": "a.rs"}}))
                .await
        });
        let Some(AgentEvent::Tool(call)) = rx.recv().await else {
            panic!("expected tool event");
        };
        assert_eq!(call.name, "read");
        server
            .reply(&call.call_id, "ok".into(), Vec::new(), false)
            .unwrap();
        let result = handler.await.unwrap().unwrap();
        assert_eq!(result["content"][0]["text"], "ok");
        assert_eq!(result["isError"], false);
    }

    #[tokio::test]
    async fn multimodal_tool_reply_emits_mcp_image_content() {
        let (tx, mut rx) = mpsc::channel(1);
        let server = Server::open(
            vec![json!({"name":"computer_use_screenshot","parameters":{"type":"object"}})],
            tx,
            McpBridgeConfig::default(),
        )
        .await
        .unwrap();
        let endpoint = server.endpoint.clone();
        let handler = tokio::spawn(async move {
            endpoint
                .call(&json!({"name":"computer_use_screenshot","arguments":{}}))
                .await
        });
        let Some(AgentEvent::Tool(call)) = rx.recv().await else {
            panic!("expected tool event");
        };
        let image = polaris_core::ImageAttachment {
            mime: polaris_core::ImageMime::Jpeg,
            data: "AQID".into(),
        };
        server
            .reply(&call.call_id, "captured".into(), vec![image], false)
            .unwrap();
        let result = handler.await.unwrap().unwrap();
        assert_eq!(result["content"][0]["type"], "text");
        assert_eq!(result["content"][0]["text"], "captured");
        assert_eq!(result["content"][1]["type"], "image");
        assert_eq!(result["content"][1]["mimeType"], "image/jpeg");
        assert_eq!(result["content"][1]["data"], "AQID");
        assert_eq!(result["isError"], false);
    }

    #[tokio::test]
    async fn cancelled_tool_callbacks_revoke_the_reply_handle() {
        let (tx, mut rx) = mpsc::channel(1);
        let server = Server::open(
            vec![json!({"name":"open","parameters":{"type":"object"}})],
            tx,
            wrapped_config(),
        )
        .await
        .unwrap();
        server.bind("owner").unwrap();
        let expired = server.expired();
        let endpoint = server.endpoint.clone();
        let handler = tokio::spawn(async move {
            endpoint
                .call(
                    &json!({"name":"open","_meta":{"antigravity.google/conversation_id":"owner"}}),
                )
                .await
        });
        let Some(AgentEvent::Tool(call)) = rx.recv().await else {
            panic!()
        };
        assert!(server.awaiting_host());
        handler.abort();
        assert!(handler.await.unwrap_err().is_cancelled());
        assert!(!server.awaiting_host());
        timeout(Duration::from_secs(1), server.callback_expired())
            .await
            .expect("callback_expired should wake immediately");
        assert!(expired.lock().unwrap().contains(&call.call_id));
        let err = server
            .reply(&call.call_id, String::new(), Vec::new(), false)
            .unwrap_err();
        assert_eq!(err.to_string(), TOOL_CALLBACK_EXPIRED);
        let second = server
            .reply(&call.call_id, String::new(), Vec::new(), false)
            .unwrap_err();
        assert_eq!(second.to_string(), "工具请求不存在或已结束");
        let unknown = server
            .reply("unknown", String::new(), Vec::new(), false)
            .unwrap_err();
        assert_eq!(unknown.to_string(), "工具请求不存在或已结束");
    }

    #[tokio::test]
    async fn server_shutdown_does_not_mark_in_flight_calls_expired() {
        let (tx, mut rx) = mpsc::channel(1);
        let server = Server::open(
            vec![json!({"name":"open","parameters":{"type":"object"}})],
            tx,
            wrapped_config(),
        )
        .await
        .unwrap();
        server.bind("owner").unwrap();
        let expired = server.expired();
        let endpoint = server.endpoint.clone();
        let handler = tokio::spawn(async move {
            endpoint
                .call(
                    &json!({"name":"open","_meta":{"antigravity.google/conversation_id":"owner"}}),
                )
                .await
        });
        let Some(AgentEvent::Tool(call)) = rx.recv().await else {
            panic!()
        };
        drop(Closing(&server.endpoint));
        handler.abort();
        assert!(handler.await.unwrap_err().is_cancelled());
        assert!(!expired.lock().unwrap().contains(&call.call_id));
        assert!(!server.endpoint.expired_flag.load(Ordering::Acquire));
        let err = server
            .reply(&call.call_id, String::new(), Vec::new(), false)
            .unwrap_err();
        assert_eq!(err.to_string(), "工具请求不存在或已结束");
    }

    #[tokio::test]
    async fn expired_call_ids_remain_visible_after_server_drops() {
        let (tx, mut rx) = mpsc::channel(1);
        let server = Server::open(
            vec![json!({"name":"open","parameters":{"type":"object"}})],
            tx,
            wrapped_config(),
        )
        .await
        .unwrap();
        server.bind("owner").unwrap();
        let expired = server.expired();
        let endpoint = server.endpoint.clone();
        let handler = tokio::spawn(async move {
            endpoint
                .call(
                    &json!({"name":"open","_meta":{"antigravity.google/conversation_id":"owner"}}),
                )
                .await
        });
        let Some(AgentEvent::Tool(call)) = rx.recv().await else {
            panic!()
        };
        handler.abort();
        assert!(handler.await.unwrap_err().is_cancelled());
        drop(server);
        assert!(expired.lock().unwrap().remove(&call.call_id));
    }

    #[test]
    fn constant_time_eq_compares_bytes_without_short_circuit_bugs() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"secret-token-123", b"secret-token-123"));
        assert!(!constant_time_eq(b"secret-token-123", b"secret-token-124"));
        assert!(!constant_time_eq(b"secret-token-123", b"xecret-token-123"));
        assert!(!constant_time_eq(b"secret-token-123", b"secret-token-12"));
        assert!(!constant_time_eq(b"secret", b"secret-token-123"));
        assert!(!constant_time_eq(b"", b"a"));
    }
}
