//! Optional outbound webhook delivery for autonomous notifications so remote/mobile
//! clients can still be reached when WebRTC DataChannels are offline or suspended.

use std::time::Duration;

use polaris_core::{AutonomousItem, AutonomousItemKind};
use serde_json::{json, Value};
use tracing::{debug, warn};
use url::Url;

const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookPayload {
    Json(Value),
    NtfyText {
        title: String,
        body: String,
        tags: String,
    },
}

fn kind_label(kind: AutonomousItemKind) -> &'static str {
    match kind {
        AutonomousItemKind::Ask => "question",
        AutonomousItemKind::Preview => "preview",
        AutonomousItemKind::Topic => "suggestion",
        AutonomousItemKind::Done => "completed",
    }
}

fn concise_body(item: &AutonomousItem) -> String {
    let summary = item.summary.trim();
    if summary.is_empty() {
        format!("[{}] {}", kind_label(item.kind), item.title.trim())
    } else {
        summary.chars().take(500).collect()
    }
}

fn formatted_message(item: &AutonomousItem) -> String {
    let title = item.title.trim();
    let summary = item.summary.trim();
    if summary.is_empty() {
        format!("[Polaris] {title}")
    } else {
        let short: String = summary.chars().take(500).collect();
        format!("[Polaris] {title}\n{short}")
    }
}

/// Adapt the webhook payload format to well-known notification receivers (Feishu/Lark,
/// DingTalk, WeCom, Discord, Slack, Telegram, ntfy) while falling back to a clean
/// Bark-compatible generic JSON payload.
pub fn build_webhook_payload(webhook_url: &str, item: &AutonomousItem) -> WebhookPayload {
    let parsed = Url::parse(webhook_url).ok();
    let host = parsed
        .as_ref()
        .and_then(|u| u.host_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let path = parsed
        .as_ref()
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_default();

    let title = item.title.trim().to_string();
    let body = concise_body(item);
    let combined = formatted_message(item);

    if host == "open.feishu.cn"
        || host == "open.larksuite.com"
        || path.contains("/open-apis/bot/v2/hook/")
    {
        return WebhookPayload::Json(json!({
            "msg_type": "text",
            "content": { "text": combined },
        }));
    }

    if host == "oapi.dingtalk.com"
        || host == "qyapi.weixin.qq.com"
        || path.contains("/cgi-bin/webhook/send")
    {
        return WebhookPayload::Json(json!({
            "msgtype": "text",
            "text": { "content": combined },
        }));
    }

    if host == "discord.com"
        || host == "discordapp.com"
        || path.contains("/api/webhooks/")
    {
        return WebhookPayload::Json(json!({
            "content": format!("**[Polaris] {}**\n{}", title, body),
        }));
    }

    if host == "hooks.slack.com" {
        return WebhookPayload::Json(json!({
            "text": format!("*[Polaris] {}*\n{}", title, body),
        }));
    }

    if host == "api.telegram.org" {
        return WebhookPayload::Json(json!({
            "text": combined,
        }));
    }

    if host == "ntfy.sh" || host.starts_with("ntfy.") {
        let tags = match item.kind {
            AutonomousItemKind::Ask => "question,polaris",
            AutonomousItemKind::Preview => "sparkles,polaris",
            AutonomousItemKind::Topic => "bulb,polaris",
            AutonomousItemKind::Done => "white_check_mark,polaris",
        };
        return WebhookPayload::NtfyText {
            title: format!("Polaris: {title}"),
            body,
            tags: tags.to_string(),
        };
    }

    // Default: generic JSON payload that also works natively with Bark (title/body/group).
    WebhookPayload::Json(json!({
        "event": "autonomous_item_ready",
        "source": "polaris",
        "item_id": item.id,
        "kind": item.kind,
        "title": title,
        "body": body,
        "summary": item.summary,
        "text": combined,
        "group": "Polaris",
        "workspace": item.workspace,
        "task_id": item.task_id,
        "created_at": item.created_at,
    }))
}

pub async fn deliver_webhook_notification(
    webhook_url: &str,
    item: &AutonomousItem,
) -> Result<(), String> {
    let normalized = polaris_core::validate_notification_webhook_url(webhook_url)?
        .ok_or_else(|| "empty webhook url".to_string())?;
    let client = reqwest::Client::builder()
        .timeout(WEBHOOK_TIMEOUT)
        .build()
        .map_err(|e| format!("failed to build webhook http client: {e}"))?;

    let req = match build_webhook_payload(&normalized, item) {
        WebhookPayload::Json(payload) => client.post(&normalized).json(&payload),
        WebhookPayload::NtfyText { title, body, tags } => {
            // HTTP headers require visible ASCII; keep UTF-8 title inside body if non-ASCII.
            let mut builder = client.post(&normalized).header("Tags", tags);
            if title.is_ascii() {
                builder = builder.header("Title", title);
                builder.body(body)
            } else {
                builder.body(format!("{title}\n{body}"))
            }
        }
    };

    let resp = req
        .send()
        .await
        .map_err(|e| format!("webhook request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("webhook returned HTTP {}", status.as_u16()));
    }
    Ok(())
}

/// Fire-and-forget webhook delivery spawned off the watcher loop so network latency
/// never stalls local WebSocket/WebRTC event broadcasts.
pub fn spawn_webhook_delivery(webhook_url: String, item: AutonomousItem) {
    tokio::spawn(async move {
        let item_id = item.id;
        match deliver_webhook_notification(&webhook_url, &item).await {
            Ok(()) => debug!(%item_id, "delivered autonomous webhook notification"),
            Err(error) => warn!(%item_id, %error, "autonomous webhook notification failed"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};
    use chrono::Utc;
    use polaris_core::AutonomousItemStatus;
    use std::sync::Arc;
    use tokio::sync::Mutex;
    use uuid::Uuid;

    fn sample_item() -> AutonomousItem {
        let now = Utc::now();
        AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Preview,
            status: AutonomousItemStatus::Active,
            workspace: Some("/repo/polaris".into()),
            task_id: None,
            title: "WebRTC notifications ready".into(),
            summary: "Interactive preview is waiting on Launchpad.".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: vec![],
            commit_sha: None,
            unread: true,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn builds_platform_specific_and_generic_payloads() {
        let item = sample_item();

        match build_webhook_payload("https://open.feishu.cn/open-apis/bot/v2/hook/abc", &item) {
            WebhookPayload::Json(v) => {
                assert_eq!(v["msg_type"], "text");
                assert!(v["content"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("WebRTC notifications ready"));
            }
            other => panic!("expected json, got {other:?}"),
        }

        match build_webhook_payload("https://discord.com/api/webhooks/1/tok", &item) {
            WebhookPayload::Json(v) => {
                assert!(v["content"]
                    .as_str()
                    .unwrap()
                    .contains("**[Polaris] WebRTC notifications ready**"));
            }
            other => panic!("expected json, got {other:?}"),
        }

        match build_webhook_payload("https://hooks.slack.com/services/T/B/X", &item) {
            WebhookPayload::Json(v) => {
                assert!(v["text"]
                    .as_str()
                    .unwrap()
                    .contains("*[Polaris] WebRTC notifications ready*"));
            }
            other => panic!("expected json, got {other:?}"),
        }

        match build_webhook_payload("https://ntfy.sh/polaris-demo", &item) {
            WebhookPayload::NtfyText { title, body, tags } => {
                assert_eq!(title, "Polaris: WebRTC notifications ready");
                assert!(body.contains("Interactive preview"));
                assert!(tags.contains("polaris"));
            }
            other => panic!("expected ntfy text, got {other:?}"),
        }

        match build_webhook_payload("https://api.day.app/my-bark-key", &item) {
            WebhookPayload::Json(v) => {
                assert_eq!(v["event"], "autonomous_item_ready");
                assert_eq!(v["title"], "WebRTC notifications ready");
                assert_eq!(v["group"], "Polaris");
                assert_eq!(v["body"], "Interactive preview is waiting on Launchpad.");
            }
            other => panic!("expected json, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn delivers_webhook_json_to_local_endpoint() {
        let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = received.clone();
        let app = Router::new().route(
            "/hook",
            post(move |Json(payload): Json<Value>| {
                let sink = sink.clone();
                async move {
                    sink.lock().await.push(payload);
                    axum::http::StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let item = sample_item();
        let url = format!("http://{addr}/hook");
        deliver_webhook_notification(&url, &item).await.unwrap();

        let captured = received.lock().await;
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0]["event"], "autonomous_item_ready");
        assert_eq!(captured[0]["item_id"], item.id.to_string());
        assert_eq!(captured[0]["title"], item.title);

        server.abort();
    }

    #[tokio::test]
    async fn rejects_invalid_scheme_without_network_call() {
        let item = sample_item();
        let err = deliver_webhook_notification("ftp://example.com/hook", &item)
            .await
            .unwrap_err();
        assert!(err.contains("http:// or https://"));
    }
}
