use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::{AgentId, TaskId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", content = "role", rename_all = "snake_case")]
pub enum ChatSender {
    User,
    Role(AgentId),
    Conversation { task_id: TaskId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    Message,
    Reply,
    Delivery,
    Tool,
    Handoff,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatQuoteSource {
    Message { message_id: Uuid },
    /// Server-generated only, on an explicit response to a Launchpad card.
    AutonomousItem { item_id: Uuid },
    Goal,
    Result,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ChatQuote {
    pub source: ChatQuoteSource,
    pub text: String,
}

pub const MAX_IMAGE_COUNT: usize = 12;
pub const MAX_IMAGE_ENCODED_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ImageMime {
    Png,
    Jpeg,
    Webp,
}

impl ImageMime {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }

    fn format(&self) -> image::ImageFormat {
        match self {
            Self::Png => image::ImageFormat::Png,
            Self::Jpeg => image::ImageFormat::Jpeg,
            Self::Webp => image::ImageFormat::WebP,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ImageAttachment {
    pub mime: ImageMime,
    pub data: String,
}

impl ImageAttachment {
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime.as_str(), self.data)
    }
}

pub fn validate_images(images: &[ImageAttachment]) -> Result<(), &'static str> {
    if images.len() > MAX_IMAGE_COUNT {
        return Err("每条消息最多可附加 12 张图片");
    }
    if images.iter().map(|image| image.data.len()).sum::<usize>() > MAX_IMAGE_ENCODED_BYTES {
        return Err("图片编码后合计不能超过 64 MiB；请缩小图片或移除部分图片");
    }
    for image in images {
        let invalid = "图片无效或尺寸过大；请重新粘贴不超过 16384 × 16384 的 PNG、JPEG 或 WebP 图片";
        let bytes = STANDARD.decode(&image.data).map_err(|_| invalid)?;
        let format = image.mime.format();
        if image::guess_format(&bytes).ok() != Some(format) {
            return Err(invalid);
        }
        let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some(256 * 1024 * 1024);
        reader.limits(limits);
        reader.decode().map_err(|_| invalid)?;
    }
    Ok(())
}

/// A server-owned immutable deliverable. The conversation carries metadata,
/// never execution-host paths or large base64 payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ArtifactRef {
    pub id: Uuid,
    pub name: String,
    pub mime: String,
    pub size_bytes: u32,
    pub sha256: String,
}

/// Structured metadata for a single tool execution step displayed in chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ToolStepKind {
    Inspect,
    Read,
    Edit,
    Replace,
    Run,
    Delegate,
    Recall,
    Conversation,
    ListModels,
    GenerateImage,
}

/// The host reached its deadline. The shell may already have exited while
/// another process still held an output pipe open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CommandTimeout {
    pub seconds: u32,
    pub shell_exit: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ToolStep {
    pub kind: ToolStepKind,
    pub intent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub timeout: Option<CommandTimeout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub lines_changed: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stderr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub diff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChatReviewStatus {
    /// Published to the user while independent quality review is still running.
    Reviewing,
    /// Independent quality review rejected this reply and a revision is pending.
    NeedsRevision,
    /// Superseded by a subsequent correction message in the same turn.
    Superseded,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ChatMessage {
    pub id: Uuid,
    pub seq: u64,
    pub task_id: TaskId,
    pub timestamp: DateTime<Utc>,
    pub sender: ChatSender,
    pub recipients: Vec<AgentId>,
    pub kind: ChatKind,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tool: Option<Box<ToolStep>>,
    pub reply_to: Option<Uuid>,
    pub quote: Option<ChatQuote>,
    pub private: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(optional, as = "Option<_>")]
    pub images: Vec<ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(optional, as = "Option<_>")]
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub review_status: Option<ChatReviewStatus>,
    pub deliveries: Vec<ChatDelivery>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ChatDelivery {
    pub role: AgentId,
    pub status: DeliveryStatus,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Pending,
    Processing,
    Delivered,
    /// The task or role stopped before this request could be answered.
    Interrupted,
    Failed,
}

pub fn message_recipients(
    recipients: Vec<AgentId>,
    broadcast: bool,
    confirmation: Option<&str>,
    members: &[AgentId],
    root: AgentId,
) -> Result<Vec<AgentId>, &'static str> {
    if broadcast {
        if confirmation != Some("YES") {
            return Err("向全体成员发送前需要输入 YES");
        }
        return Ok(members.to_vec());
    }
    let mut unique = Vec::new();
    for id in recipients {
        if !members.contains(&id) {
            return Err("接收对象不属于这个任务");
        }
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    if members.len() > 1 && unique.len() == members.len() {
        return Err("请使用 @全体成员并输入 YES 确认");
    }
    if unique.is_empty() {
        unique.push(root);
    }
    Ok(unique)
}

#[cfg(test)]
mod image_tests {
    use super::*;

    #[test]
    fn attachment_limits_apply_before_decoding() {
        let valid = ImageAttachment {
            mime: ImageMime::Png,
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".into(),
        };
        assert!(validate_images(std::slice::from_ref(&valid)).is_ok());
        assert!(validate_images(&vec![valid.clone(); MAX_IMAGE_COUNT + 1]).is_err());
        let large = ImageAttachment {
            data: "a".repeat(MAX_IMAGE_ENCODED_BYTES / 2 + 4),
            ..valid.clone()
        };
        assert!(validate_images(&[large.clone(), large])
            .unwrap_err()
            .contains("64 MiB"));
        assert!(validate_images(&[ImageAttachment {
            mime: ImageMime::Jpeg,
            ..valid.clone()
        }])
        .is_err());
        assert!(validate_images(&[ImageAttachment {
            data: valid.data[..60].into(),
            ..valid
        }])
        .is_err());
    }

    #[test]
    fn accepts_valid_images_exceeding_two_mib_encoded() {
        // Generate an incompressible 900x900 RGB PNG (> 2 MiB base64 encoded).
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let width = 900u32;
        let height = 900u32;
        let mut raw = vec![0u8; (width * height * 3) as usize];
        for byte in &mut raw {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = (state >> 56) as u8;
        }
        let img = image::RgbImage::from_raw(width, height, raw).unwrap();
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        let encoded = STANDARD.encode(&png_bytes);
        assert!(
            encoded.len() > 2 * 1024 * 1024,
            "expected > 2 MiB encoded PNG, got {} bytes",
            encoded.len()
        );
        let attachment = ImageAttachment {
            mime: ImageMime::Png,
            data: encoded,
        };
        assert!(validate_images(&[attachment]).is_ok());
    }
}
