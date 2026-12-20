use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::DynamicImage;
use polaris_core::{ImageAttachment, ImageMime};
use serde::{Deserialize, Serialize};

use crate::config::EmergencyStopHotkey;
use crate::coords::{DisplayInfo, LogicalPoint, LogicalRect, NormalizedPoint};
use crate::safety::{AppIdentity, EmergencyStopFlag};

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(not(target_os = "macos"))]
pub mod stub;

pub const SCREEN_RECORDING_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
pub const ACCESSIBILITY_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionStatus {
    pub platform: String,
    pub supported: bool,
    pub screen_recording: bool,
    pub accessibility: bool,
    pub screen_recording_settings_url: String,
    pub accessibility_settings_url: String,
    pub guidance: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub window_id: u32,
    pub title: String,
    pub bounds: LogicalRect,
    pub layer: i32,
    pub on_screen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z_order: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppInfo {
    pub name: String,
    pub pid: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub frontmost: bool,
    pub windows: Vec<WindowInfo>,
}

impl AppInfo {
    pub fn identity(&self) -> AppIdentity {
        AppIdentity {
            name: self.name.clone(),
            bundle_id: self.bundle_id.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScreenshotRequest {
    pub display_id: Option<u32>,
    pub region: Option<LogicalRect>,
    pub max_width: u32,
    pub quality: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotResult {
    pub image: ImageAttachment,
    pub summary: String,
    pub image_width: u32,
    pub image_height: u32,
    pub display: DisplayInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<LogicalRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontmost_app: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiNode {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<LogicalRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub center_logical: Option<LogicalPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub center_normalized: Option<NormalizedPoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<UiNode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiTreeResult {
    pub app_name: String,
    pub pid: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub total_nodes: usize,
    pub truncated: bool,
    pub nodes: Vec<UiNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseActionKind {
    Move,
    LeftClick,
    RightClick,
    DoubleClick,
    TripleClick,
    MiddleClick,
    MouseDown,
    MouseUp,
    Drag,
    Scroll,
}

impl MouseActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::LeftClick => "left_click",
            Self::RightClick => "right_click",
            Self::DoubleClick => "double_click",
            Self::TripleClick => "triple_click",
            Self::MiddleClick => "middle_click",
            Self::MouseDown => "mouse_down",
            Self::MouseUp => "mouse_up",
            Self::Drag => "drag",
            Self::Scroll => "scroll",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MouseRequest {
    pub action: MouseActionKind,
    pub point: Option<LogicalPoint>,
    pub to_point: Option<LogicalPoint>,
    pub delta_x: i32,
    pub delta_y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyboardRequest {
    TypeText {
        text: String,
    },
    KeyPress {
        key: String,
        modifiers: Vec<String>,
    },
    Hotkey {
        keys: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusAppRequest {
    pub app_name: Option<String>,
    pub bundle_id: Option<String>,
}

#[async_trait]
pub trait DesktopBackend: Send + Sync {
    async fn permission_status(&self) -> Result<PermissionStatus>;
    async fn list_displays(&self) -> Result<Vec<DisplayInfo>>;
    async fn list_apps_and_windows(&self) -> Result<Vec<AppInfo>>;
    async fn capture_screenshot(&self, request: ScreenshotRequest) -> Result<ScreenshotResult>;
    async fn inspect_ui_tree(
        &self,
        app_name: Option<String>,
        pid: Option<i32>,
        max_depth: u32,
        max_nodes: u32,
    ) -> Result<UiTreeResult>;
    async fn mouse_action(&self, request: MouseRequest) -> Result<String>;
    async fn keyboard_action(&self, request: KeyboardRequest) -> Result<String>;
    async fn focus_app(&self, request: FocusAppRequest) -> Result<String>;
    fn start_emergency_stop_monitor(
        &self,
        flag: EmergencyStopFlag,
        hotkey: EmergencyStopHotkey,
    ) -> Result<bool>;
}

pub fn default_backend() -> Arc<dyn DesktopBackend> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacOsBackend::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(stub::StubBackend::new())
    }
}

/// Resizes `img` proportionally so its width does not exceed `max_width`,
/// encodes it as JPEG at `quality`, and returns `(ImageAttachment, width, height)`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn encode_resized_jpeg(
    img: DynamicImage,
    max_width: u32,
    quality: u8,
) -> Result<(ImageAttachment, u32, u32)> {
    let orig_w = img.width().max(1);
    let orig_h = img.height().max(1);
    let resized = if max_width > 0 && orig_w > max_width {
        let new_h = ((u64::from(orig_h) * u64::from(max_width)) / u64::from(orig_w)).max(1) as u32;
        img.resize_exact(max_width, new_h, FilterType::Triangle)
    } else {
        img
    };
    let final_w = resized.width();
    let final_h = resized.height();
    let rgb = resized.to_rgb8();
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut bytes, quality.clamp(30, 95));
    encoder
        .encode(
            rgb.as_raw(),
            final_w,
            final_h,
            image::ExtendedColorType::Rgb8,
        )
        .context("Failed to encode screenshot as JPEG")?;
    let attachment = ImageAttachment {
        mime: ImageMime::Jpeg,
        data: STANDARD.encode(&bytes),
    };
    Ok((attachment, final_w, final_h))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn format_screenshot_summary(
    image_width: u32,
    image_height: u32,
    display: &DisplayInfo,
    region: Option<LogicalRect>,
    frontmost_app: Option<&str>,
) -> String {
    let app_part = frontmost_app
        .filter(|s| !s.is_empty())
        .map(|name| format!(", frontmost={name}"))
        .unwrap_or_default();
    let region_part = region
        .map(|r| {
            format!(
                ", region=({:.0},{:.0},{:.0}x{:.0})",
                r.x, r.y, r.width, r.height
            )
        })
        .unwrap_or_default();
    format!(
        "Desktop screenshot {}x{} JPEG (display '{}' logical {:.0}x{:.0} @ {:.2}x{}{})",
        image_width,
        image_height,
        display.name,
        display.logical_width,
        display.logical_height,
        display.effective_scale_factor(),
        region_part,
        app_part,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};
    use polaris_core::validate_images;

    #[test]
    fn encode_resized_jpeg_scales_proportionally_and_passes_core_validation() {
        let buf: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(2560, 1440, |x, y| Rgb([(x % 256) as u8, (y % 256) as u8, 64]));
        let (attachment, w, h) =
            encode_resized_jpeg(DynamicImage::ImageRgb8(buf), 1280, 75).unwrap();
        assert_eq!(w, 1280);
        assert_eq!(h, 720);
        assert_eq!(attachment.mime, ImageMime::Jpeg);
        assert!(validate_images(&[attachment]).is_ok());
    }
}
