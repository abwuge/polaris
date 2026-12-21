//! Shared Responses protocol transport, independent of model providers.
pub mod image_generation;
pub mod remote_compaction;
pub mod responses;
pub mod responses_ws;
pub mod transport_error;
pub use responses::repetition::Watch as RepetitionWatch;
use futures_util::StreamExt;
use polaris_plugin_sdk::{llm::*, plugin_io::RepetitionPolicy};

/// Maximum bytes read from a non-2xx HTTP error response body for diagnostics.
pub const MAX_ERROR_BODY_BYTES: usize = 256 * 1024;

/// Read a response body up to `max_bytes`, rejecting oversized payloads before
/// unbounded allocation.
pub async fn read_bounded_bytes(
    response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, LlmError> {
    if response.content_length().is_some_and(|len| len > max_bytes as u64) {
        return Err(LlmError::Parse(format!("响应体大小超出上限（>{max_bytes} 字节）")));
    }
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(transport_error::reqwest)?;
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(LlmError::Parse(format!("响应体大小超出上限（>{max_bytes} 字节）")));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Read at most `max_bytes` from an error response body, truncating cleanly so
/// an oversized upstream error payload cannot exhaust memory.
pub async fn read_bounded_error_body(response: reqwest::Response, max_bytes: usize) -> String {
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(Ok(chunk)) = stream.next().await {
        let remaining = max_bytes.saturating_sub(body.len());
        if remaining == 0 {
            break;
        }
        if chunk.len() >= remaining {
            body.extend_from_slice(&chunk[..remaining]);
            break;
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8_lossy(&body).into_owned()
}

fn responses_usage(value: &serde_json::Value) -> TokenUsage {
    let count = |value: &serde_json::Value| value.as_u64().and_then(|n| u32::try_from(n).ok());
    TokenUsage {
        input_tokens: count(&value["input_tokens"]).unwrap_or_default(),
        output_tokens: count(&value["output_tokens"]).unwrap_or_default(),
        cached_input_tokens: count(&value["input_tokens_details"]["cached_tokens"]),
        ..TokenUsage::default()
    }
}

/// Keep local API requests and credentials on the same machine even when
/// the platform proxy ignores its loopback exclusion. Never infer a local
/// endpoint from a substring, an arbitrary DNS lookup or a private LAN IP.
pub fn is_loopback_endpoint(endpoint: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint) else { return false };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else { return false };
    matches!(host, "localhost" | "localhost.")
        || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Reuse connection pools per timeout policy. Authentication
/// stays on each request. A bounded generation cannot follow a redirect or
/// retry a POST without a new reservation from the runtime.
#[derive(Clone)]
pub struct Transport {
    regular: reqwest::Client,
    bounded: reqwest::Client,
    local: std::sync::Arc<std::sync::OnceLock<reqwest::Client>>,
    pub(crate) connect: std::time::Duration,
    pub(crate) idle: std::time::Duration,
    pub repetition: RepetitionPolicy,
}

impl Transport {
    pub fn new(connect: std::time::Duration, idle: std::time::Duration, repetition: RepetitionPolicy) -> Self {
        let builder = || reqwest::Client::builder().connect_timeout(connect).read_timeout(idle);
        Self {
            regular: builder().build().expect("HTTP client"),
            local: Default::default(),
            bounded: builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()
                .expect("bounded HTTP client"),
            connect,
            idle,
            repetition,
        }
    }

    pub fn regular(&self, endpoint: &str) -> &reqwest::Client {
        if is_loopback_endpoint(endpoint) {
            self.local_client()
        } else {
            &self.regular
        }
    }

    pub fn single_attempt(&self, endpoint: &str) -> &reqwest::Client {
        if is_loopback_endpoint(endpoint) {
            self.local_client()
        } else {
            &self.bounded
        }
    }

    pub fn idle_timeout(&self) -> std::time::Duration {
        self.idle
    }

    pub fn connect_timeout(&self) -> std::time::Duration {
        self.connect
    }

    fn local_client(&self) -> &reqwest::Client {
        self.local.get_or_init(|| {
            // A local redirect must never turn the direct client into an
            // outbound request that bypasses the user's remote proxy.
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(self.connect)
                .read_timeout(self.idle)
                .build()
                .expect("loopback HTTP client")
        })
    }
}

#[test]
fn only_loopback_http_origins_share_the_direct_pool() {
    let http = Transport::default();
    let local = http.regular("http://127.0.0.1:11434");
    for origin in ["http://localhost", "https://LOCALHOST.:1234/v1", "http://127.2.3.4",
                   "http://[::1]:443", "http://[::ffff:127.0.0.1]/models"] {
        assert!(std::ptr::eq(local, http.clone().single_attempt(origin)), "{origin}");
    }
    for origin in ["https://localhost.example", "http://127.0.0.1@service.invalid",
                   "https://example.invalid/localhost", "https://192.168.1.2",
                   "https://[::]", "http://localhost.invalid", "file://localhost", ""] {
        assert!(std::ptr::eq(http.regular(origin), &http.regular), "{origin}");
        assert!(std::ptr::eq(http.single_attempt(origin), &http.bounded), "{origin}");
    }
}

impl Default for Transport {
    fn default() -> Self {
        let policy = polaris_plugin_sdk::plugin_io::WorkerPolicy::default();
        Self::new(policy.model_connect, policy.model_idle, policy.repetition)
    }
}

pub fn http_error(status: u16) -> String {
    match status {
        401 => "API 认证失败，请检查密钥".into(),
        403 => "当前账号无权调用该模型".into(),
        404 => "模型或 API 路径不存在，请检查设置".into(),
        429 => "模型接口达到用量或速率限制，请稍后重试或查看服务商用量".into(),
        500..=599 => format!("模型服务暂时不可用（HTTP {status}），请稍后重试"),
        _ => format!("模型接口拒绝请求（HTTP {status}），请检查协议和模型"),
    }
}

pub fn default_reasoning_effort(level: Option<&str>, effort: Option<&str>) -> Option<String> {
    [level, effort].into_iter().flatten()
        .find_map(|value| ReasoningEffort::new(value).ok())
        .map(|value| value.as_str().to_owned())
}

/// Keep the provider's order and distinguish an absent catalog from zero levels.
pub fn reasoning_efforts(levels: &serde_json::Value) -> Option<Vec<String>> {
    let mut efforts = Vec::new();
    for level in levels.as_array()? {
        let Some(value) = level["effort"].as_str().or_else(|| level.as_str()) else { continue };
        let Ok(value) = ReasoningEffort::new(value) else { continue };
        if !efforts.iter().any(|item| item == value.as_str()) {
            efforts.push(value.as_str().to_owned());
        }
    }
    Some(efforts)
}

#[cfg(test)]
mod catalog_tests {
    use super::{default_reasoning_effort, reasoning_efforts};
    use serde_json::json;

    #[test]
    fn preserves_new_levels_and_distinguishes_missing_from_empty() {
        let levels = json!([{"effort":"persistent"}, null, "low", "", "low", " invalid", {"effort":"future"}]);
        assert_eq!(reasoning_efforts(&levels).unwrap(), ["persistent", "low", "future"]);
        assert_eq!(reasoning_efforts(&json!([])), Some(vec![]));
        assert_eq!(reasoning_efforts(&json!(null)), None);
        assert_eq!(default_reasoning_effort(Some(" "), Some("low")).as_deref(), Some("low"));
        assert_eq!(default_reasoning_effort(None, None), None);
    }
}
