//! Shared Responses protocol transport, independent of model providers.
pub mod image_generation;
pub mod remote_compaction;
pub mod responses;
pub mod responses_ws;
pub mod transport_error;
use polaris_plugin_sdk::{llm::*, plugin_io::RepetitionPolicy};

fn responses_usage(value: &serde_json::Value) -> TokenUsage {
    let count = |value: &serde_json::Value| value.as_u64().and_then(|n| u32::try_from(n).ok());
    TokenUsage {
        input_tokens: count(&value["input_tokens"]).unwrap_or_default(),
        output_tokens: count(&value["output_tokens"]).unwrap_or_default(),
        cached_input_tokens: count(&value["input_tokens_details"]["cached_tokens"]),
        ..TokenUsage::default()
    }
}

/// Reuse one pair of connection pools per timeout policy. Authentication
/// stays on each request. A bounded generation cannot follow a redirect or
/// retry a POST without a new reservation from the runtime.
#[derive(Clone)]
pub struct Transport {
    regular: reqwest::Client,
    bounded: reqwest::Client,
    pub(crate) connect: std::time::Duration,
    pub(crate) idle: std::time::Duration,
    pub repetition: RepetitionPolicy,
}

impl Transport {
    pub fn new(connect: std::time::Duration, idle: std::time::Duration, repetition: RepetitionPolicy) -> Self {
        let builder = || reqwest::Client::builder().connect_timeout(connect).read_timeout(idle);
        Self {
            regular: builder().build().expect("HTTP client"),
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

    pub fn regular(&self) -> &reqwest::Client {
        &self.regular
    }

    pub fn single_attempt(&self) -> &reqwest::Client {
        &self.bounded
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
