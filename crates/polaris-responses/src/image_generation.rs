//! Native hosted image-generation tool over the configured Responses endpoint.
//! Never inject image bytes into the text/reasoning replay history.
use futures_util::StreamExt;
use serde_json::{json, Value};
use polaris_plugin_sdk::llm::{GeneratedImage, ImageGenerationRequest, LlmError};
use crate::{http_error, responses::ErrorMapper, responses_usage, transport_error};

const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_BASE64: usize = 22_369_624;

fn parse_image(response: &Value) -> Result<GeneratedImage, LlmError> {
    if response["status"] != "completed" {
        return Err(LlmError::Provider("图像生成未完成".into()));
    }
    let image = response["output"].as_array().into_iter().flatten()
        .find(|item| item["type"] == "image_generation_call" && item["status"] == "completed")
        .and_then(|item| item["result"].as_str())
        .filter(|data| !data.is_empty() && data.len() <= MAX_IMAGE_BASE64)
        .ok_or_else(|| LlmError::Parse("图像生成没有返回有效的 PNG 数据".into()))?;
    Ok(GeneratedImage { data: image.to_owned(), usage: responses_usage(&response["usage"]) })
}

pub async fn generate(
    http: &reqwest::Client, endpoint: &str, token: Option<&str>,
    request: ImageGenerationRequest, mapper: ErrorMapper,
) -> Result<GeneratedImage, LlmError> {
    if !matches!(request.size.as_str(), "auto" | "1024x1024" | "1536x1024" | "1024x1536")
        || request.prompt.trim().is_empty() || request.prompt.len() > 32000
    {
        return Err(LlmError::Parse("图像生成参数无效".into()));
    }
    let mut outbound = http.post(format!("{}/responses", endpoint.trim_end_matches('/')))
        .json(&json!({
            "model": request.model.id, "reasoning": {"effort": request.model.effort},
            "input": request.prompt, "store":false, "stream":true,
            "tools":[{"type":"image_generation","size":request.size,"output_format":"png"}],
            "tool_choice":{"type":"image_generation"}
        }));
    if let Some(token) = token { outbound = outbound.bearer_auth(token); }
    // An interrupted image operation may have already been billed. Never
    // automatically replay it through the text-completion retry wrapper.
    let response = outbound.send().await.map_err(transport_error::reqwest)?;
    let status = response.status();
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(transport_error::reqwest)?;
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(LlmError::Parse("图像响应过大".into()));
        }
        body.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        let error = serde_json::from_slice::<Value>(&body).unwrap_or_default();
        if let Some(error) = mapper.and_then(|map| map(error.get("error").unwrap_or(&error))) {
            return Err(error);
        }
        return Err(LlmError::Provider(format!("原生图像生成不可用：{}；当前账号或模型可能未开放此工具", http_error(status.as_u16()))));
    }
    if let Ok(response) = serde_json::from_slice::<Value>(&body) {
        return parse_image(&response);
    }
    let s = std::str::from_utf8(&body).map_err(|_| LlmError::Parse("图像响应格式错误".into()))?;
    // The terminal response owns the completed tool result; partial images
    // and successful-looking intermediate tool events are not deliveries.
    for line in s.lines().filter_map(|line| line.strip_prefix("data:")) {
        let Ok(event) = serde_json::from_str::<Value>(line.trim()) else { continue; };
        match event["type"].as_str() {
            Some("response.completed") => return parse_image(&event["response"]),
            Some("error" | "response.failed" | "response.incomplete") => {
                let error = event.get("error").or_else(|| event["response"].get("error")).unwrap_or(&event);
                if let Some(error) = mapper.and_then(|map| map(error)) { return Err(error); }
                return Err(LlmError::Provider("原生图像生成失败或未完成".into()));
            }
            _ => {}
        }
    }
    Err(LlmError::transient(polaris_plugin_sdk::llm::TransientKind::InterruptedStream))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn native_tool_request_and_sse_delivery() {
        use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("POST /v1/responses "));
            let mut length = None;
            loop {
                line.clear();
                assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" { break; }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = Some(n.trim().parse::<usize>().unwrap());
                }
            }
            let mut bytes = vec![0; length.unwrap()];
            socket.read_exact(&mut bytes).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["model"], "gpt-test");
            assert_eq!(body["reasoning"], json!({"effort": "high"}));
            assert_eq!(body["input"], "A concept image");
            assert_eq!(body["tool_choice"]["type"], "image_generation");
            assert_eq!(body["tools"][0]["output_format"], "png");
            assert_eq!(body["tools"][0]["size"], "1536x1024");
            let event = json!({"type":"response.completed","response":{"status":"completed",
                "output":[{"type":"image_generation_call","status":"completed","result":"aW1hZ2U="}],
                "usage":{"input_tokens":11,"output_tokens":21}}});
            let sse = format!("data: {event}\n\n");
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",sse.len()).as_bytes()).await.unwrap();
        });
        let http = reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(5)).build().unwrap();
        let image = generate(&http,&endpoint,None,ImageGenerationRequest {
            model: polaris_plugin_sdk::llm::ModelId::new("gpt-test")
                .with_effort(polaris_plugin_sdk::llm::ReasoningEffort::new("high").unwrap()),
            prompt:"A concept image".into(),size:"1536x1024".into()
        },None).await.unwrap();
        assert_eq!(image.data,"aW1hZ2U=");
        assert_eq!(image.usage.total(),32);
        server.await.unwrap();
    }

    #[test]
    fn only_completed_image_results_are_delivered() {
        let completed = json!({"status":"completed","output":[{"type":"image_generation_call","status":"completed","result":"aW1hZ2U="}],"usage":{"input_tokens":12,"output_tokens":20}});
        let result = parse_image(&completed).unwrap();
        assert_eq!(result.data,"aW1hZ2U=");
        assert_eq!(result.usage.total(),32);
        assert!(parse_image(&json!({"status":"incomplete","output":completed["output"]})).is_err());
        assert!(parse_image(&json!({"status":"completed","output":[{"type":"message","content":"image generated"}]})).is_err());
    }
}
