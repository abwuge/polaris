#[cfg(feature = "chatgpt")]
mod chatgpt;
#[cfg(feature = "chatgpt")]
mod chatgpt_client;
#[cfg(feature = "api")]
pub mod genai_client;
#[cfg(any(feature = "api", feature = "chatgpt"))]
mod remote_compaction;
#[cfg(any(feature = "api", feature = "chatgpt"))]
mod responses;

use polaris_runtime::llm::models::ModelProvider;
#[cfg(any(feature = "api", feature = "chatgpt"))]
use polaris_runtime::llm::*;
use std::{path::PathBuf, sync::Arc};

pub fn providers(_home: PathBuf) -> Vec<Arc<dyn ModelProvider>> {
    vec![
        #[cfg(feature = "api")]
        Arc::new(genai_client::ApiProvider {
            credentials: _home.join("credentials"),
        }),
        #[cfg(feature = "chatgpt")]
        Arc::new(chatgpt::ChatGptProvider(chatgpt::ChatGptAuth::new(_home))),
    ]
}

#[cfg(any(feature = "api", feature = "chatgpt"))]
fn responses_usage(value: &serde_json::Value) -> TokenUsage {
    let count = |value: &serde_json::Value| value.as_u64().and_then(|n| u32::try_from(n).ok());
    TokenUsage {
        input_tokens: count(&value["input_tokens"]).unwrap_or_default(),
        output_tokens: count(&value["output_tokens"]).unwrap_or_default(),
        cached_input_tokens: count(&value["input_tokens_details"]["cached_tokens"]),
        ..TokenUsage::default()
    }
}

#[cfg(any(feature = "api", feature = "chatgpt"))]
fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(300))
        .build()
        .expect("HTTP client")
}

#[cfg(any(feature = "api", feature = "chatgpt"))]
fn http_error(status: u16) -> String {
    match status {
        401 => "API 认证失败，请检查密钥".into(),
        403 => "当前账号无权调用该模型".into(),
        404 => "模型或 API 路径不存在，请检查设置".into(),
        429 => "模型接口达到用量或速率限制，请稍后重试或查看服务商用量".into(),
        500..=599 => format!("模型服务暂时不可用（HTTP {status}），请稍后重试"),
        _ => format!("模型接口拒绝请求（HTTP {status}），请检查协议和模型"),
    }
}
