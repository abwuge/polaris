use anyhow::{bail, Result};
use async_trait::async_trait;

use crate::config::EmergencyStopHotkey;
use crate::coords::DisplayInfo;
use crate::platform::{
    AppInfo, DesktopBackend, FocusAppRequest, KeyboardRequest, MouseRequest, PermissionStatus,
    ScreenshotRequest, ScreenshotResult, UiTreeResult, ACCESSIBILITY_SETTINGS_URL,
    SCREEN_RECORDING_SETTINGS_URL,
};
use crate::safety::EmergencyStopFlag;

#[derive(Debug, Default)]
pub struct StubBackend;

impl StubBackend {
    pub fn new() -> Self {
        Self
    }

    fn unsupported_message() -> String {
        format!(
            "Computer Use desktop automation is currently only implemented on macOS (current platform: {}).",
            std::env::consts::OS
        )
    }
}

#[async_trait]
impl DesktopBackend for StubBackend {
    async fn permission_status(&self) -> Result<PermissionStatus> {
        Ok(PermissionStatus {
            platform: std::env::consts::OS.to_owned(),
            supported: false,
            screen_recording: false,
            accessibility: false,
            screen_recording_settings_url: SCREEN_RECORDING_SETTINGS_URL.to_owned(),
            accessibility_settings_url: ACCESSIBILITY_SETTINGS_URL.to_owned(),
            guidance: vec![Self::unsupported_message()],
        })
    }

    async fn list_displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(Vec::new())
    }

    async fn list_apps_and_windows(&self) -> Result<Vec<AppInfo>> {
        Ok(Vec::new())
    }

    async fn capture_screenshot(&self, _request: ScreenshotRequest) -> Result<ScreenshotResult> {
        bail!("{}", Self::unsupported_message())
    }

    async fn inspect_ui_tree(
        &self,
        _app_name: Option<String>,
        _pid: Option<i32>,
        _max_depth: u32,
        _max_nodes: u32,
    ) -> Result<UiTreeResult> {
        bail!("{}", Self::unsupported_message())
    }

    async fn mouse_action(&self, _request: MouseRequest) -> Result<String> {
        bail!("{}", Self::unsupported_message())
    }

    async fn keyboard_action(&self, _request: KeyboardRequest) -> Result<String> {
        bail!("{}", Self::unsupported_message())
    }

    async fn focus_app(&self, _request: FocusAppRequest) -> Result<String> {
        bail!("{}", Self::unsupported_message())
    }

    fn start_emergency_stop_monitor(
        &self,
        _flag: EmergencyStopFlag,
        _hotkey: EmergencyStopHotkey,
    ) -> Result<bool> {
        Ok(false)
    }
}
