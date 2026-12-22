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
    #[serde(alias = "handoff")]
    Message,
    Reply,
    Delivery,
    Tool,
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

pub const MAX_IMAGE_ENCODED_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_ATTACHMENT_ENCODED_BYTES: usize = MAX_IMAGE_ENCODED_BYTES;
pub const MAX_USER_ATTACHMENTS: usize = 64;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct UserFileAttachment {
    pub name: String,
    pub data: String,
}

pub fn validate_images(images: &[ImageAttachment]) -> Result<(), &'static str> {
    if images.len() > MAX_USER_ATTACHMENTS {
        return Err("单次最多只能附加 64 个文件或图片；请分批发送");
    }
    if images.iter().map(|image| image.data.len()).sum::<usize>() > MAX_ATTACHMENT_ENCODED_BYTES {
        return Err("附件编码后合计不能超过 64 MiB；请缩小或移除部分文件");
    }
    for image in images {
        let invalid = "图片无效或尺寸过大；请使用不超过 16384 × 16384 的 PNG、JPEG 或 WebP 图片";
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

pub fn validate_user_attachments(
    images: &[ImageAttachment],
    files: &[UserFileAttachment],
) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    if images.len().saturating_add(files.len()) > MAX_USER_ATTACHMENTS {
        return Err("单次最多只能附加 64 个文件或图片；请分批发送");
    }
    let image_bytes = images.iter().map(|image| image.data.len()).sum::<usize>();
    let file_bytes = files.iter().map(|file| file.data.len()).sum::<usize>();
    if image_bytes.saturating_add(file_bytes) > MAX_ATTACHMENT_ENCODED_BYTES {
        return Err("附件编码后合计不能超过 64 MiB；请缩小或移除部分文件");
    }
    validate_images(images)?;
    let mut decoded = Vec::with_capacity(files.len());
    for file in files {
        let name = file.name.trim();
        if name.is_empty()
            || name.len() > 255
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || name.chars().any(char::is_control)
        {
            return Err("附件文件名无效");
        }
        let bytes = STANDARD
            .decode(&file.data)
            .map_err(|_| "无法读取附件内容，请重新选择或拖入文件")?;
        decoded.push((name.to_owned(), bytes));
    }
    Ok(decoded)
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
    Critique,
    Delegate,
    Recall,
    Conversation,
    ListModels,
    GenerateImage,
    PluginTool,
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
        // No arbitrary image count cap: more than 12 images are allowed within the byte budget.
        assert!(validate_images(&vec![valid.clone(); 20]).is_ok());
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
    fn validates_general_user_file_attachments_with_shared_budget() {
        let valid_img = ImageAttachment {
            mime: ImageMime::Png,
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".into(),
        };
        let pdf = UserFileAttachment {
            name: "report.pdf".into(),
            data: STANDARD.encode(b"%PDF-1.7 sample"),
        };
        let empty = UserFileAttachment {
            name: ".gitkeep".into(),
            data: String::new(),
        };
        let decoded = validate_user_attachments(&vec![valid_img.clone(); 15], &[pdf.clone(), empty])
            .unwrap();
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].0, "report.pdf");
        assert_eq!(decoded[0].1, b"%PDF-1.7 sample");
        assert_eq!(decoded[1].0, ".gitkeep");
        assert!(decoded[1].1.is_empty());

        for bad_name in ["", "   ", ".", "..", "../secret.txt", "a/b.txt", "a\\b.txt", "bad\0name"] {
            assert!(validate_user_attachments(&[], &[UserFileAttachment {
                name: bad_name.into(),
                data: pdf.data.clone(),
            }]).is_err());
        }
        assert!(validate_user_attachments(&[], &[UserFileAttachment {
            name: "broken.txt".into(),
            data: "%%%not-base64%%%".into(),
        }]).is_err());

        let half = "A".repeat(MAX_ATTACHMENT_ENCODED_BYTES / 2 + 4);
        assert!(validate_user_attachments(
            &[ImageAttachment { mime: ImageMime::Png, data: half.clone() }],
            &[UserFileAttachment { name: "big.bin".into(), data: half }],
        )
        .unwrap_err()
        .contains("64 MiB"));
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

    #[test]
    fn rejects_excessive_tiny_attachments_by_count_cap() {
        let valid = ImageAttachment {
            mime: ImageMime::Png,
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".into(),
        };
        let tiny_file = UserFileAttachment {
            name: "empty.txt".into(),
            data: String::new(),
        };
        assert!(validate_images(&vec![valid.clone(); MAX_USER_ATTACHMENTS]).is_ok());
        assert!(validate_images(&vec![valid.clone(); MAX_USER_ATTACHMENTS + 1]).is_err());
        assert!(
            validate_user_attachments(&[], &vec![tiny_file.clone(); MAX_USER_ATTACHMENTS]).is_ok()
        );
        assert!(
            validate_user_attachments(&[], &vec![tiny_file.clone(); MAX_USER_ATTACHMENTS + 1])
                .is_err()
        );
        // Combined images + files also respect the single-request cap.
        let half = MAX_USER_ATTACHMENTS / 2;
        assert!(validate_user_attachments(
            &vec![valid; half + 1],
            &vec![tiny_file; MAX_USER_ATTACHMENTS - half],
        )
        .is_err());
    }
}
