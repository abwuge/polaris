//! Shared Responses protocol transport, independent of model providers.
pub mod image_generation;
pub mod remote_compaction;
pub mod responses;
pub mod responses_ws;
pub mod transport_error;
use polaris_plugin_sdk::llm::*;

fn responses_usage(value: &serde_json::Value) -> TokenUsage {
    let count = |value: &serde_json::Value| value.as_u64().and_then(|n| u32::try_from(n).ok());
    TokenUsage {
        input_tokens: count(&value["input_tokens"]).unwrap_or_default(),
        output_tokens: count(&value["output_tokens"]).unwrap_or_default(),
        cached_input_tokens: count(&value["input_tokens_details"]["cached_tokens"]),
        ..TokenUsage::default()
    }
}

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(300))
        .build()
        .expect("HTTP client")
}

/// A bounded inference may not transparently submit another POST. The runtime
/// obtains a new durable reservation for each retry.
pub fn single_attempt_http() -> &'static reqwest::Client {
        static SINGLE: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        SINGLE.get_or_init(|| reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none()).retry(reqwest::retry::never())
            .connect_timeout(std::time::Duration::from_secs(15))
            .read_timeout(std::time::Duration::from_secs(300)).build().expect("bounded HTTP client"))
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

/// Keep the provider's order and distinguish an absent catalog from zero levels.
pub fn reasoning_efforts(levels: &serde_json::Value) -> Option<Vec<String>> {
    let mut efforts = Vec::new();
    for level in levels.as_array()? {
        if let Some(value) = level["effort"].as_str().or_else(|| level.as_str()) {
            if !value.trim().is_empty() && !efforts.iter().any(|item| item == value) {
                efforts.push(value.to_owned());
            }
        }
    }
    Some(efforts)
}

#[cfg(test)]
mod catalog_tests {
    use super::reasoning_efforts;
    use serde_json::json;

    #[test]
    fn preserves_new_levels_and_distinguishes_missing_from_empty() {
        let levels = json!([{"effort":"persistent"}, null, "low", "", "low", {"effort":"future"}]);
        assert_eq!(reasoning_efforts(&levels).unwrap(), ["persistent", "low", "future"]);
        assert_eq!(reasoning_efforts(&json!([])), Some(vec![]));
        assert_eq!(reasoning_efforts(&json!(null)), None);
    }
}
