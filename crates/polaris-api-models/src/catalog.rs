use anyhow::{anyhow, ensure, Result};
use polaris_core::{ModelOption, ProviderProfile};
use reqwest::Url;
use std::time::Duration;

pub fn validate_url(base: &str, raw: &str) -> Result<Url> {
    let base = Url::parse(base).map_err(|_| anyhow!("API 地址无效"))?;
    let url = Url::parse(raw).map_err(|_| anyhow!("模型目录 URL 无效"))?;
    ensure!(
        matches!(url.scheme(), "https" | "http") && url.origin() == base.origin(),
        "模型目录与 API 地址的协议、主机和端口必须相同"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "模型目录 URL 不能包含登录信息或片段标识"
    );
    Ok(url)
}

pub(crate) async fn fetch(
    profile: &ProviderProfile,
    base: &str,
    key: Option<&str>,
) -> Result<Vec<ModelOption>> {
    let (url, seconds) = if let Some(raw) = &profile.model_catalog_url {
        (validate_url(base, raw)?, 90)
    } else {
        let path = if profile.protocol == "ollama" {
            "api/tags"
        } else {
            "models"
        };
        (
            Url::parse(&format!("{}/{path}", base.trim_end_matches('/')))
                .map_err(|_| anyhow!("API 地址无效"))?,
            10,
        )
    };
    // No redirect may forward a provider-specific authentication header to another origin.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(seconds))
        .build()?;
    let mut request = client.get(url);
    if let Some(key) = key {
        request = match profile.protocol.as_str() {
            "anthropic" => request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01"),
            "gemini" => request.header("x-goog-api-key", key),
            _ => request.bearer_auth(key),
        };
    }
    let response = request.send().await.map_err(request_error)?;
    let status = response.status();
    ensure!(
        !status.is_redirection(),
        "模型目录发生重定向，请填写最终地址"
    );
    ensure!(
        status.is_success(),
        "模型目录请求失败（HTTP {}）",
        status.as_u16()
    );
    let data = response.json().await.map_err(request_error)?;
    parse(&profile.protocol, &data)
}

fn request_error(error: reqwest::Error) -> anyhow::Error {
    if error.is_timeout() {
        anyhow!("模型目录请求超时")
    } else if error.is_decode() {
        anyhow!("模型目录未返回有效 JSON")
    } else if error.is_connect() {
        anyhow!("无法连接模型目录服务")
    } else {
        anyhow!("模型目录请求失败")
    }
}

fn parse(protocol: &str, data: &serde_json::Value) -> Result<Vec<ModelOption>> {
    let models = data["data"]
        .as_array()
        .or_else(|| data["models"].as_array())
        .ok_or_else(|| anyhow!("模型列表格式无法识别"))?;
    let mut recognized = models.is_empty();
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in models {
        let native = matches!(protocol, "ollama" | "gemini")
            && item["name"].is_string()
            && !item["slug"].is_string()
            && !item["id"].is_string();
        recognized |= native || item["slug"].is_string() || item["id"].is_string();
        if native
            && protocol == "gemini"
            && !item["supportedGenerationMethods"]
                .as_array()
                .is_some_and(|methods| methods.iter().any(|method| method == "generateContent"))
        {
            continue;
        }
        if item["visibility"].as_str().is_some_and(|v| v != "list")
            || item["supported_in_api"] == false
        {
            continue;
        }
        let Some(name) = (if native {
            item["name"].as_str()
        } else {
            item["slug"].as_str().or_else(|| item["id"].as_str())
        }) else {
            continue;
        };
        let id = if native {
            name.strip_prefix("models/").unwrap_or(name)
        } else {
            name
        };
        if id.is_empty()
            || [
                "text-embedding",
                "whisper",
                "tts",
                "dall-e",
                "gpt-image",
                "omni-moderation",
            ]
            .iter()
            .any(|prefix| id.starts_with(prefix))
            || ["-realtime", "-audio", "-transcribe"]
                .iter()
                .any(|suffix| id.contains(suffix))
            || !seen.insert(id)
        {
            continue;
        }
        let tokens = |key: &str| {
            item.get(key)?
                .as_u64()?
                .try_into()
                .ok()
                .filter(|n: &u32| *n > 0)
        };
        let limits = polaris_core::ModelLimits {
            context: tokens("context_length")
                .or_else(|| tokens("context_window"))
                .or_else(|| tokens("max_context_window")),
            input: tokens("inputTokenLimit").or_else(|| tokens("max_input_tokens")),
            output: tokens("outputTokenLimit").or_else(|| tokens("max_output_tokens")),
        };
        result.push(polaris_core::ModelOption {
            limits: (limits != polaris_core::ModelLimits::default()).then_some(limits),
            id: id.into(),
            name: item["display_name"]
                .as_str()
                .or_else(|| item["displayName"].as_str())
                .unwrap_or(id)
                .into(),
            capabilities: None,
            cost_hint: None,
            reasoning_efforts: polaris_responses::reasoning_efforts(&item["supported_reasoning_levels"]),
            default_reasoning_effort: polaris_responses::default_reasoning_effort(
                item["default_reasoning_level"].as_str(), item["default_reasoning_effort"].as_str(),
            ),
        });
    }
    ensure!(recognized, "模型目录缺少模型标识");
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requires_same_origin_without_credentials_or_fragment() {
        let base = "https://example.org/v1";
        assert!(validate_url(base, "https://EXAMPLE.org:443/catalog?v=1").is_ok());
        for bad in [
            "/models",
            "http://example.org",
            "https://example.org:444",
            "https://example.org.test",
            "https://user@example.org",
            "https://example.org/#key",
            "file:///models",
        ] {
            assert!(validate_url(base, bad).is_err());
        }
    }

    #[test]
    fn list_formats_preserve_native_filters_and_dynamic_capabilities() {
        let items = parse(
            "openai",
            &json!({"models":[
                {"slug":"new","display_name":"New","context_window":64000,"visibility":"list",
                 "supported_reasoning_levels":[{"effort":"future"},"low"], "default_reasoning_level":"future"},
                {"slug":"hidden","visibility":"hide"},{"slug":"disabled","supported_in_api":false},
                {"slug":"new"}
            ]}),
        )
        .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "New");
        assert_eq!(items[0].default_reasoning_effort.as_deref(), Some("future"));
        assert_eq!(items[0].limits.unwrap().context, Some(64000));
        assert_eq!(
            items[0].reasoning_efforts.as_ref().unwrap(),
            &["future", "low"]
        );
        assert_eq!(
            parse("openai", &json!({"data":[{"id":"native"}]})).unwrap()[0].id,
            "native"
        );
        assert_eq!(parse("gemini",&json!({"models":[{"name":"models/a"},{"name":"models/b","supportedGenerationMethods":["generateContent"]}]})).unwrap()[0].id,"b");
        assert!(parse("openai", &json!({"models":[{"unexpected":"invalid"}]})).is_err());
    }
}
