pub mod genai_client;
pub mod remote_compaction;
pub mod responses;
pub mod responses_ws;
mod transport_error;

use polaris_runtime::llm::models::ModelProvider;
use polaris_runtime::llm::*;
use std::{path::PathBuf, sync::Arc};

pub fn providers(home: PathBuf) -> Vec<Arc<dyn ModelProvider>> {
    vec![
        Arc::new(genai_client::ApiProvider {
            credentials: home.join("credentials"),
        }),
    ]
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

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(300))
        .build()
        .expect("HTTP client")
}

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
