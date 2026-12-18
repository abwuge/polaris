//! Optional outbound webhook delivery for autonomous and task-completion notifications
//! so remote/mobile clients can still be reached when WebRTC DataChannels are offline or suspended.

use std::time::Duration;

use polaris_core::{AutonomousItem, AutonomousItemKind, TaskId, TaskStatus};
use serde_json::{json, Value};
use tracing::{debug, warn};
use url::Url;

const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCompletionNotice {
    pub task_id: TaskId,
    pub status: TaskStatus,
    pub title: String,
    pub workspace: String,
}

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

fn task_status_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Succeeded => "succeeded",
        TaskStatus::Failed => "failed",
        TaskStatus::Aborted => "aborted",
        TaskStatus::Halted => "halted",
        TaskStatus::Running => "running",
        TaskStatus::Pending => "pending",
    }
}

fn task_status_heading(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Succeeded => "Task completed",
        TaskStatus::Failed => "Task failed",
        TaskStatus::Aborted => "Task stopped",
        TaskStatus::Halted => "Task halted",
        TaskStatus::Running => "Task running",
        TaskStatus::Pending => "Task pending",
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

fn adapt_platform_payload(
    webhook_url: &str,
    title: &str,
    body: &str,
    combined: &str,
    ntfy_tags: &str,
) -> Option<WebhookPayload> {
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

    if host == "open.feishu.cn"
        || host == "open.larksuite.com"
        || path.contains("/open-apis/bot/v2/hook/")
    {
        return Some(WebhookPayload::Json(json!({
            "msg_type": "text",
            "content": { "text": combined },
        })));
    }

    if host == "oapi.dingtalk.com"
        || host == "qyapi.weixin.qq.com"
        || path.contains("/cgi-bin/webhook/send")
    {
        return Some(WebhookPayload::Json(json!({
            "msgtype": "text",
            "text": { "content": combined },
        })));
    }

    if host == "discord.com"
        || host == "discordapp.com"
        || path.contains("/api/webhooks/")
    {
        return Some(WebhookPayload::Json(json!({
            "content": format!("**[Polaris] {title}**\n{body}"),
        })));
    }

    if host == "hooks.slack.com" {
        return Some(WebhookPayload::Json(json!({
            "text": format!("*[Polaris] {title}*\n{body}"),
        })));
    }

    if host == "api.telegram.org" {
        return Some(WebhookPayload::Json(json!({
            "text": combined,
        })));
    }

    if host == "ntfy.sh" || host.starts_with("ntfy.") {
        return Some(WebhookPayload::NtfyText {
            title: format!("Polaris: {title}"),
            body: body.to_string(),
            tags: ntfy_tags.to_string(),
        });
    }

    None
}

/// Adapt the webhook payload format to well-known notification receivers (Feishu/Lark,
/// DingTalk, WeCom, Discord, Slack, Telegram, ntfy) while falling back to a clean
/// Bark-compatible generic JSON payload.
pub fn build_webhook_payload(webhook_url: &str, item: &AutonomousItem) -> WebhookPayload {
    let title = item.title.trim().to_string();
    let body = concise_body(item);
    let combined = formatted_message(item);
    let ntfy_tags = match item.kind {
        AutonomousItemKind::Ask => "question,polaris",
        AutonomousItemKind::Preview => "sparkles,polaris",
        AutonomousItemKind::Topic => "bulb,polaris",
        AutonomousItemKind::Done => "white_check_mark,polaris",
    };

    if let Some(adapted) = adapt_platform_payload(webhook_url, &title, &body, &combined, ntfy_tags)
    {
        return adapted;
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

pub fn build_task_completion_webhook_payload(
    webhook_url: &str,
    notice: &TaskCompletionNotice,
) -> WebhookPayload {
    let heading = task_status_heading(notice.status);
    let trimmed_title = notice.title.trim();
    let title = if trimmed_title.is_empty() {
        heading.to_string()
    } else {
        format!("{heading}: {trimmed_title}")
    };
    let workspace = notice.workspace.trim();
    let body = if workspace.is_empty() {
        format!("Status: {}", task_status_label(notice.status))
    } else {
        format!(
            "Status: {} · {}",
            task_status_label(notice.status),
            workspace
        )
    };
    let combined = format!("[Polaris] {title}\n{body}");
    let ntfy_tags = match notice.status {
        TaskStatus::Succeeded => "white_check_mark,polaris",
        TaskStatus::Failed => "x,polaris",
        TaskStatus::Aborted | TaskStatus::Halted => "warning,polaris",
        TaskStatus::Running | TaskStatus::Pending => "bell,polaris",
    };

    if let Some(adapted) = adapt_platform_payload(webhook_url, &title, &body, &combined, ntfy_tags)
    {
        return adapted;
    }

    WebhookPayload::Json(json!({
        "event": "task_completed",
        "source": "polaris",
        "task_id": notice.task_id,
        "status": notice.status,
        "title": title,
        "task_title": trimmed_title,
        "body": body,
        "text": combined,
        "group": "Polaris",
        "workspace": notice.workspace,
    }))
}

async fn send_webhook_payload(webhook_url: &str, payload: WebhookPayload) -> Result<(), String> {
    let normalized = polaris_core::validate_notification_webhook_url(webhook_url)?
        .ok_or_else(|| "empty webhook url".to_string())?;
    let client = reqwest::Client::builder()
        .timeout(WEBHOOK_TIMEOUT)
        .build()
        .map_err(|e| format!("failed to build webhook http client: {e}"))?;

    let req = match payload {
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

pub async fn deliver_webhook_notification(
    webhook_url: &str,
    item: &AutonomousItem,
) -> Result<(), String> {
    let normalized = polaris_core::validate_notification_webhook_url(webhook_url)?
        .ok_or_else(|| "empty webhook url".to_string())?;
    let payload = build_webhook_payload(&normalized, item);
    send_webhook_payload(&normalized, payload).await
}

pub async fn deliver_task_completion_webhook(
    webhook_url: &str,
    notice: &TaskCompletionNotice,
) -> Result<(), String> {
    let normalized = polaris_core::validate_notification_webhook_url(webhook_url)?
        .ok_or_else(|| "empty webhook url".to_string())?;
    let payload = build_task_completion_webhook_payload(&normalized, notice);
    send_webhook_payload(&normalized, payload).await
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

pub fn spawn_task_completion_webhook_delivery(
    webhook_url: String,
    notice: TaskCompletionNotice,
) {
    tokio::spawn(async move {
        let task_id = notice.task_id;
        match deliver_task_completion_webhook(&webhook_url, &notice).await {
            Ok(()) => debug!(%task_id, "delivered task completion webhook notification"),
            Err(error) => warn!(%task_id, %error, "task completion webhook notification failed"),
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

    #[test]
    fn builds_task_completion_webhook_payloads_across_platforms() {
        let notice = TaskCompletionNotice {
            task_id: TaskId(Uuid::new_v4()),
            status: TaskStatus::Failed,
            title: "Build release bundle".into(),
            workspace: "/repo/polaris".into(),
        };

        match build_task_completion_webhook_payload(
            "https://open.feishu.cn/open-apis/bot/v2/hook/abc",
            &notice,
        ) {
            WebhookPayload::Json(v) => {
                assert_eq!(v["msg_type"], "text");
                let text = v["content"]["text"].as_str().unwrap();
                assert!(text.contains("Task failed: Build release bundle"));
                assert!(text.contains("/repo/polaris"));
            }
            other => panic!("expected json, got {other:?}"),
        }

        match build_task_completion_webhook_payload("https://ntfy.sh/polaris-demo", &notice) {
            WebhookPayload::NtfyText { title, body, tags } => {
                assert_eq!(title, "Polaris: Task failed: Build release bundle");
                assert!(body.contains("failed"));
                assert_eq!(tags, "x,polaris");
            }
            other => panic!("expected ntfy text, got {other:?}"),
        }

        match build_task_completion_webhook_payload("https://api.day.app/my-bark-key", &notice) {
            WebhookPayload::Json(v) => {
                assert_eq!(v["event"], "task_completed");
                assert_eq!(v["task_id"], notice.task_id.to_string());
                assert_eq!(v["status"], "failed");
                assert_eq!(v["task_title"], "Build release bundle");
                assert_eq!(v["group"], "Polaris");
            }
            other => panic!("expected json, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn delivers_task_completion_webhook_to_local_endpoint() {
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

        let notice = TaskCompletionNotice {
            task_id: TaskId(Uuid::new_v4()),
            status: TaskStatus::Succeeded,
            title: "Ship task notifications".into(),
            workspace: "/repo/polaris".into(),
        };
        let url = format!("http://{addr}/hook");
        deliver_task_completion_webhook(&url, &notice).await.unwrap();

        let captured = received.lock().await;
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0]["event"], "task_completed");
        assert_eq!(captured[0]["task_id"], notice.task_id.to_string());
        assert_eq!(captured[0]["status"], "succeeded");
        assert_eq!(captured[0]["task_title"], "Ship task notifications");

        server.abort();
    }
}
