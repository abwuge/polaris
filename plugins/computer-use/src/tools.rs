use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use polaris_plugin_sdk::tool::{
    ToolImageOutput, ToolInvokeRequest, ToolInvokeResponse, ToolRiskLevel, ToolSpec,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::RwLock;

use crate::config::{
    app_names_match, matches_app_list, validate_focus_target_identifier, ComputerUseConfig,
    CoordinateSpace,
};
use crate::coords::{resolve_point, resolve_rect, select_display, LogicalPoint};
use crate::platform::{
    AppInfo, DesktopBackend, FocusAppRequest, KeyboardRequest, MouseActionKind, MouseRequest,
    ScreenshotRequest,
};
use crate::safety::{
    ActionContext, ActionKind, AppIdentity, EmergencyStopFlag, SafetyDecision, SafetyPolicy,
};

const MAX_WAIT_MS: u64 = 10_000;
const WAIT_POLL_MS: u64 = 50;

pub struct ToolService<B: DesktopBackend + ?Sized = dyn DesktopBackend> {
    backend: Arc<B>,
    config: RwLock<ComputerUseConfig>,
    emergency_stop: EmergencyStopFlag,
    monitor_active: AtomicBool,
}

impl<B: DesktopBackend + ?Sized> ToolService<B> {
    pub fn new(backend: Arc<B>, config: ComputerUseConfig) -> Self {
        let emergency_stop = EmergencyStopFlag::new();
        let active = backend
            .start_emergency_stop_monitor(emergency_stop.clone(), config.emergency_stop_hotkey)
            .unwrap_or(false);
        Self {
            backend,
            config: RwLock::new(config),
            emergency_stop,
            monitor_active: AtomicBool::new(active),
        }
    }

    pub async fn update_config(&self, next: ComputerUseConfig) {
        let hotkey = next.emergency_stop_hotkey;
        *self.config.write().await = next;
        let active = self
            .backend
            .start_emergency_stop_monitor(self.emergency_stop.clone(), hotkey)
            .unwrap_or(false);
        self.monitor_active.store(active, Ordering::Release);
    }

    pub fn emergency_stop_flag(&self) -> &EmergencyStopFlag {
        &self.emergency_stop
    }

    pub fn reset_emergency_stop(&self) {
        self.emergency_stop.reset();
    }

    pub fn list_tools(&self) -> Vec<ToolSpec> {
        tool_specs()
    }

    pub async fn invoke_tool(&self, request: ToolInvokeRequest) -> ToolInvokeResponse {
        match request.tool.as_str() {
            "status" => self.handle_status().await,
            "screenshot" => self.handle_screenshot(request).await,
            "ui_tree" => self.handle_ui_tree(request).await,
            "list_apps" => self.handle_list_apps().await,
            "mouse" => self.handle_mouse(request).await,
            "keyboard" => self.handle_keyboard(request).await,
            "focus_app" => self.handle_focus_app(request).await,
            "wait" => self.handle_wait(request).await,
            unknown => ToolInvokeResponse::err(format!(
                "Unknown computer_use tool '{unknown}'. Available tools: status, screenshot, ui_tree, list_apps, mouse, keyboard, focus_app, wait."
            )),
        }
    }

    async fn frontmost_app(&self) -> Option<AppIdentity> {
        self.backend
            .list_apps_and_windows()
            .await
            .ok()?
            .into_iter()
            .find(|app| app.frontmost)
            .map(|app| app.identity())
    }

    async fn verify_screenshot_safe(&self, cfg: &ComputerUseConfig) -> Result<(), String> {
        let apps = self.backend.list_apps_and_windows().await.map_err(|err| {
            format!(
                "Screenshot blocked: unable to verify frontmost application (list_apps_and_windows failed: {err})."
            )
        })?;
        let frontmost = apps.iter().find(|app| app.frontmost).map(AppInfo::identity);
        if let Some(reason) = SafetyPolicy::check_screenshot_allowed(cfg, frontmost.as_ref()) {
            return Err(reason);
        }
        Ok(())
    }

    async fn capture_post_action_image(
        &self,
        cfg: &ComputerUseConfig,
        display_id: Option<u32>,
    ) -> Result<ToolImageOutput, String> {
        self.verify_screenshot_safe(cfg).await?;
        let shot = self
            .backend
            .capture_screenshot(ScreenshotRequest {
                display_id,
                region: None,
                max_width: cfg.max_screenshot_width,
                quality: cfg.screenshot_quality,
            })
            .await
            .map_err(|e| e.to_string())?;
        Ok(ToolImageOutput {
            image: shot.image,
            summary: shot.summary,
        })
    }

    async fn evaluate_read_only(&self, tool: &str) -> Option<ToolInvokeResponse> {
        let cfg = self.config.read().await.clone();
        let decision = SafetyPolicy::evaluate(
            &cfg,
            &self.emergency_stop,
            &ActionContext {
                kind: ActionKind::ReadOnly {
                    tool: tool.to_owned(),
                },
                frontmost_app: None,
                confirmed: false,
            },
        );
        decision_to_response(decision)
    }

    async fn handle_status(&self) -> ToolInvokeResponse {
        if let Some(blocked) = self.evaluate_read_only("status").await {
            return blocked;
        }
        let cfg = self.config.read().await.clone();
        let perms = match self.backend.permission_status().await {
            Ok(p) => p,
            Err(err) => return ToolInvokeResponse::err(format!("Failed to check status: {err}")),
        };
        let displays = self.backend.list_displays().await.unwrap_or_default();
        let frontmost = self.frontmost_app().await;

        let payload = json!({
            "platform": perms.platform,
            "supported": perms.supported,
            "permissions": {
                "screen_recording": perms.screen_recording,
                "accessibility": perms.accessibility,
                "screen_recording_settings_url": perms.screen_recording_settings_url,
                "accessibility_settings_url": perms.accessibility_settings_url,
                "guidance": perms.guidance,
            },
            "emergency_stopped": self.emergency_stop.is_triggered(),
            "emergency_stop_hotkey": cfg.emergency_stop_hotkey.as_str(),
            "emergency_stop_monitor_active": self.monitor_active.load(Ordering::Acquire),
            "safety_mode": cfg.safety_mode.as_str(),
            "coordinate_space": cfg.coordinate_space.as_str(),
            "allowed_apps": cfg.allowed_apps,
            "denied_apps": cfg.denied_apps,
            "displays": displays,
            "frontmost_app": frontmost.map(|a| json!({
                "name": a.name,
                "bundle_id": a.bundle_id,
            })),
        });

        ToolInvokeResponse::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
    }

    async fn handle_screenshot(&self, request: ToolInvokeRequest) -> ToolInvokeResponse {
        let args: ScreenshotArgs = match serde_json::from_value(request.arguments) {
            Ok(a) => a,
            Err(err) => return ToolInvokeResponse::err(format!("Invalid screenshot arguments: {err}")),
        };
        let cfg = self.config.read().await.clone();
        if let Err(reason) = self.verify_screenshot_safe(&cfg).await {
            return ToolInvokeResponse::err(reason);
        }
        let space = match args.coordinate_space.as_deref() {
            Some(raw) => match CoordinateSpace::parse(raw) {
                Ok(s) => s,
                Err(err) => return ToolInvokeResponse::err(err.to_string()),
            },
            None => cfg.coordinate_space,
        };

        let displays = match self.backend.list_displays().await {
            Ok(d) => d,
            Err(err) => {
                return ToolInvokeResponse::err(format!("Failed to list displays: {err}"));
            }
        };

        let region = if let Some(r) = args.region {
            if r.width <= 0.0 || r.height <= 0.0 {
                return ToolInvokeResponse::err("region width and height must be > 0");
            }
            let Some(disp) = select_display(&displays, args.display_id) else {
                return ToolInvokeResponse::err("No active displays available for region capture");
            };
            Some(resolve_rect(disp, r.x, r.y, r.width, r.height, space))
        } else {
            None
        };

        let shot = match self
            .backend
            .capture_screenshot(ScreenshotRequest {
                display_id: args.display_id,
                region,
                max_width: cfg.max_screenshot_width,
                quality: cfg.screenshot_quality,
            })
            .await
        {
            Ok(s) => s,
            Err(err) => return ToolInvokeResponse::err(format!("Screenshot failed: {err}")),
        };

        let meta = json!({
            "summary": shot.summary,
            "image_width": shot.image_width,
            "image_height": shot.image_height,
            "coordinate_space": space.as_str(),
            "display": shot.display,
            "region": shot.region,
            "frontmost_app": shot.frontmost_app,
        });

        ToolInvokeResponse::ok(serde_json::to_string_pretty(&meta).unwrap_or_default()).with_images(
            vec![ToolImageOutput {
                image: shot.image,
                summary: shot.summary,
            }],
        )
    }

    async fn handle_ui_tree(&self, request: ToolInvokeRequest) -> ToolInvokeResponse {
        let args: UiTreeArgs = match serde_json::from_value(request.arguments) {
            Ok(a) => a,
            Err(err) => return ToolInvokeResponse::err(format!("Invalid ui_tree arguments: {err}")),
        };
        let cfg = self.config.read().await.clone();
        let apps = self.backend.list_apps_and_windows().await.ok();
        let target_app =
            resolve_ui_tree_target(&cfg, apps.as_deref(), args.app_name.as_deref(), args.pid);
        if let Some(reason) = SafetyPolicy::evaluate_ui_tree(&cfg, target_app.as_ref()) {
            return ToolInvokeResponse::err(reason);
        }

        let max_depth = args.max_depth.unwrap_or(cfg.ax_max_depth).clamp(1, 12);
        let max_nodes = args.max_nodes.unwrap_or(cfg.ax_max_nodes).clamp(1, 400);

        match self
            .backend
            .inspect_ui_tree(args.app_name, args.pid, max_depth, max_nodes)
            .await
        {
            Ok(tree) => {
                ToolInvokeResponse::ok(serde_json::to_string_pretty(&tree).unwrap_or_default())
            }
            Err(err) => ToolInvokeResponse::err(format!("ui_tree failed: {err}")),
        }
    }

    async fn handle_list_apps(&self) -> ToolInvokeResponse {
        match self.backend.list_apps_and_windows().await {
            Ok(apps) => {
                let payload = json!({
                    "count": apps.len(),
                    "apps": apps,
                });
                ToolInvokeResponse::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
            }
            Err(err) => ToolInvokeResponse::err(format!("list_apps failed: {err}")),
        }
    }

    async fn handle_mouse(&self, request: ToolInvokeRequest) -> ToolInvokeResponse {
        let args: MouseArgs = match serde_json::from_value(request.arguments) {
            Ok(a) => a,
            Err(err) => return ToolInvokeResponse::err(format!("Invalid mouse arguments: {err}")),
        };
        let cfg = self.config.read().await.clone();
        let space = match args.coordinate_space.as_deref() {
            Some(raw) => match CoordinateSpace::parse(raw) {
                Ok(s) => s,
                Err(err) => return ToolInvokeResponse::err(err.to_string()),
            },
            None => cfg.coordinate_space,
        };

        let apps = self.backend.list_apps_and_windows().await.ok();
        let frontmost = apps
            .as_deref()
            .and_then(|list| list.iter().find(|app| app.frontmost).map(AppInfo::identity));
        let decision = SafetyPolicy::evaluate(
            &cfg,
            &self.emergency_stop,
            &ActionContext {
                kind: ActionKind::Mouse {
                    action: args.action.as_str().to_owned(),
                    summary: format!("mouse {}", args.action.as_str()),
                },
                frontmost_app: frontmost,
                confirmed: request.confirmed,
            },
        );
        if let Some(blocked) = decision_to_response(decision) {
            return blocked;
        }

        let displays = match self.backend.list_displays().await {
            Ok(d) => d,
            Err(err) => return ToolInvokeResponse::err(format!("Failed to list displays: {err}")),
        };
        let display = select_display(&displays, args.display_id);

        let point = match (args.x, args.y) {
            (Some(x), Some(y)) => match display {
                Some(d) => Some(resolve_point(d, x, y, space)),
                None => return ToolInvokeResponse::err("No active display available to resolve coordinates"),
            },
            (None, None) => None,
            _ => return ToolInvokeResponse::err("Both x and y must be provided together"),
        };

        let to_point = match (args.to_x, args.to_y) {
            (Some(x), Some(y)) => match display {
                Some(d) => Some(resolve_point(d, x, y, space)),
                None => return ToolInvokeResponse::err("No active display available to resolve drag target"),
            },
            (None, None) => None,
            _ => return ToolInvokeResponse::err("Both to_x and to_y must be provided together"),
        };

        if args.action == MouseActionKind::Drag && (point.is_none() || to_point.is_none()) {
            return ToolInvokeResponse::err("drag requires x, y, to_x, and to_y");
        }
        if args.action == MouseActionKind::Move && point.is_none() {
            return ToolInvokeResponse::err("move requires x and y");
        }

        if let Some(app_list) = apps.as_deref() {
            if let Some(pt) = point {
                if let Some(target_app) = topmost_window_app_at(app_list, pt) {
                    if let Some(reason) =
                        SafetyPolicy::check_target_app_policy(&cfg, &target_app, "target window")
                    {
                        return ToolInvokeResponse::err(reason);
                    }
                }
            }
            if let Some(dest_pt) = to_point {
                if let Some(dest_app) = topmost_window_app_at(app_list, dest_pt) {
                    if let Some(reason) = SafetyPolicy::check_target_app_policy(
                        &cfg,
                        &dest_app,
                        "drag destination window",
                    ) {
                        return ToolInvokeResponse::err(reason);
                    }
                }
            }
        }

        let action_msg = match self
            .backend
            .mouse_action(MouseRequest {
                action: args.action,
                point,
                to_point,
                delta_x: args.delta_x.unwrap_or(0),
                delta_y: args.delta_y.unwrap_or(0),
            })
            .await
        {
            Ok(msg) => msg,
            Err(err) => return ToolInvokeResponse::err(format!("mouse action failed: {err}")),
        };

        let capture_after = args.capture_after.unwrap_or(true);
        let mut images = Vec::new();
        let mut capture_warning: Option<String> = None;
        if capture_after {
            match self.capture_post_action_image(&cfg, args.display_id).await {
                Ok(img) => images.push(img),
                Err(err) => capture_warning = Some(err),
            }
        }

        let payload = json!({
            "ok": true,
            "action": args.action.as_str(),
            "message": action_msg,
            "logical_point": point,
            "logical_to_point": to_point,
            "capture_after": capture_after,
            "capture_warning": capture_warning,
        });
        ToolInvokeResponse::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
            .with_images(images)
    }

    async fn handle_keyboard(&self, request: ToolInvokeRequest) -> ToolInvokeResponse {
        let args: KeyboardArgs = match serde_json::from_value(request.arguments) {
            Ok(a) => a,
            Err(err) => {
                return ToolInvokeResponse::err(format!("Invalid keyboard arguments: {err}"));
            }
        };
        let cfg = self.config.read().await.clone();

        let (action_kind, backend_req) = match args.action {
            KeyboardActionArg::TypeText => {
                let Some(text) = args.text else {
                    return ToolInvokeResponse::err("type_text requires the 'text' field");
                };
                if text.is_empty() {
                    return ToolInvokeResponse::err("type_text 'text' must not be empty");
                }
                let char_count = text.chars().count();
                let preview: String = if char_count <= 40 {
                    text.clone()
                } else {
                    let mut p: String = text.chars().take(40).collect();
                    p.push('…');
                    p
                };
                (
                    ActionKind::KeyboardTypeText {
                        char_count,
                        preview,
                    },
                    KeyboardRequest::TypeText { text },
                )
            }
            KeyboardActionArg::KeyPress => {
                let Some(key) = args.key.filter(|k| !k.trim().is_empty()) else {
                    return ToolInvokeResponse::err("key_press requires a non-empty 'key' field");
                };
                let modifiers = args.modifiers.unwrap_or_default();
                (
                    ActionKind::KeyboardKeyPress {
                        key: key.clone(),
                        modifiers: modifiers.clone(),
                    },
                    KeyboardRequest::KeyPress { key, modifiers },
                )
            }
            KeyboardActionArg::Hotkey => {
                let keys = args.keys.unwrap_or_default();
                if keys.is_empty() {
                    return ToolInvokeResponse::err("hotkey requires a non-empty 'keys' array");
                }
                (
                    ActionKind::KeyboardHotkey { keys: keys.clone() },
                    KeyboardRequest::Hotkey { keys },
                )
            }
        };

        let frontmost = self.frontmost_app().await;
        let decision = SafetyPolicy::evaluate(
            &cfg,
            &self.emergency_stop,
            &ActionContext {
                kind: action_kind,
                frontmost_app: frontmost,
                confirmed: request.confirmed,
            },
        );
        if let Some(blocked) = decision_to_response(decision) {
            return blocked;
        }

        let action_msg = match self.backend.keyboard_action(backend_req).await {
            Ok(msg) => msg,
            Err(err) => return ToolInvokeResponse::err(format!("keyboard action failed: {err}")),
        };

        let capture_after = args.capture_after.unwrap_or(true);
        let mut images = Vec::new();
        let mut capture_warning: Option<String> = None;
        if capture_after {
            match self.capture_post_action_image(&cfg, None).await {
                Ok(img) => images.push(img),
                Err(err) => capture_warning = Some(err),
            }
        }

        let payload = json!({
            "ok": true,
            "message": action_msg,
            "capture_after": capture_after,
            "capture_warning": capture_warning,
        });
        ToolInvokeResponse::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
            .with_images(images)
    }

    async fn handle_focus_app(&self, request: ToolInvokeRequest) -> ToolInvokeResponse {
        let args: FocusAppArgs = match serde_json::from_value(request.arguments) {
            Ok(a) => a,
            Err(err) => {
                return ToolInvokeResponse::err(format!("Invalid focus_app arguments: {err}"));
            }
        };
        let app_name = match args.app_name {
            Some(raw) => match validate_focus_target_identifier(&raw, "app_name") {
                Ok(v) => Some(v),
                Err(err) => return ToolInvokeResponse::err(err.to_string()),
            },
            None => None,
        };
        let bundle_id = match args.bundle_id {
            Some(raw) => match validate_focus_target_identifier(&raw, "bundle_id") {
                Ok(v) => Some(v),
                Err(err) => return ToolInvokeResponse::err(err.to_string()),
            },
            None => None,
        };
        if app_name.is_none() && bundle_id.is_none() {
            return ToolInvokeResponse::err("focus_app requires either 'app_name' or 'bundle_id'");
        }
        if app_name.is_some() && bundle_id.is_some() {
            return ToolInvokeResponse::err(
                "focus_app accepts either 'app_name' or 'bundle_id', not both",
            );
        }

        let cfg = self.config.read().await.clone();
        let apps = match self.backend.list_apps_and_windows().await {
            Ok(apps) => apps,
            Err(err) => {
                return ToolInvokeResponse::err(format!(
                    "Action blocked: unable to verify frontmost application (list_apps_and_windows failed: {err})."
                ));
            }
        };
        let frontmost = apps.iter().find(|app| app.frontmost).map(AppInfo::identity);
        let (eval_app_name, eval_bundle_id) =
            enrich_focus_target(&apps, app_name.clone(), bundle_id.clone());
        let decision = SafetyPolicy::evaluate(
            &cfg,
            &self.emergency_stop,
            &ActionContext {
                kind: ActionKind::FocusApp {
                    target_app: eval_app_name,
                    target_bundle_id: eval_bundle_id,
                },
                frontmost_app: frontmost,
                confirmed: request.confirmed,
            },
        );
        if let Some(blocked) = decision_to_response(decision) {
            return blocked;
        }

        let action_msg = match self
            .backend
            .focus_app(FocusAppRequest {
                app_name: app_name.clone(),
                bundle_id: bundle_id.clone(),
            })
            .await
        {
            Ok(msg) => msg,
            Err(err) => return ToolInvokeResponse::err(format!("focus_app failed: {err}")),
        };

        let capture_after = args.capture_after.unwrap_or(true);
        let mut images = Vec::new();
        let mut capture_warning: Option<String> = None;
        if capture_after {
            match self.capture_post_action_image(&cfg, None).await {
                Ok(img) => images.push(img),
                Err(err) => capture_warning = Some(err),
            }
        }

        let payload = json!({
            "ok": true,
            "message": action_msg,
            "app_name": app_name,
            "bundle_id": bundle_id,
            "capture_after": capture_after,
            "capture_warning": capture_warning,
        });
        ToolInvokeResponse::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
            .with_images(images)
    }

    async fn handle_wait(&self, request: ToolInvokeRequest) -> ToolInvokeResponse {
        let args: WaitArgs = match serde_json::from_value(request.arguments) {
            Ok(a) => a,
            Err(err) => return ToolInvokeResponse::err(format!("Invalid wait arguments: {err}")),
        };

        let clamped_ms = args.ms.min(MAX_WAIT_MS);
        let mut elapsed = 0u64;
        while elapsed < clamped_ms {
            if self.emergency_stop.is_triggered() {
                return ToolInvokeResponse::emergency_stop(format!(
                    "Wait interrupted after {elapsed}ms because emergency stop was triggered."
                ));
            }
            let step = (clamped_ms - elapsed).min(WAIT_POLL_MS);
            tokio::time::sleep(Duration::from_millis(step)).await;
            elapsed += step;
        }
        if self.emergency_stop.is_triggered() {
            return ToolInvokeResponse::emergency_stop(format!(
                "Wait interrupted after {elapsed}ms because emergency stop was triggered."
            ));
        }

        let cfg = self.config.read().await.clone();
        let capture_after = args.capture_after.unwrap_or(false);
        let mut images = Vec::new();
        let mut capture_warning: Option<String> = None;
        if capture_after {
            match self.capture_post_action_image(&cfg, None).await {
                Ok(img) => images.push(img),
                Err(err) => capture_warning = Some(err),
            }
        }

        let payload = json!({
            "ok": true,
            "requested_ms": args.ms,
            "waited_ms": elapsed,
            "clamped": args.ms > MAX_WAIT_MS,
            "capture_after": capture_after,
            "capture_warning": capture_warning,
        });
        ToolInvokeResponse::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
            .with_images(images)
    }
}

fn app_matches_query(app: &AppInfo, query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return false;
    }
    app_names_match(&app.name, query)
        || app
            .bundle_id
            .as_deref()
            .is_some_and(|bid| bid.eq_ignore_ascii_case(query))
}

fn enrich_focus_target(
    apps: &[AppInfo],
    app_name: Option<String>,
    bundle_id: Option<String>,
) -> (Option<String>, Option<String>) {
    match (&app_name, &bundle_id) {
        (Some(name), None) => {
            if let Some(found) = apps.iter().find(|app| app_matches_query(app, name)) {
                (app_name, found.bundle_id.clone())
            } else {
                (app_name, None)
            }
        }
        (None, Some(bid)) => {
            if let Some(found) = apps.iter().find(|app| {
                app.bundle_id
                    .as_deref()
                    .is_some_and(|b| b.eq_ignore_ascii_case(bid))
            }) {
                (Some(found.name.clone()), bundle_id)
            } else {
                (None, bundle_id)
            }
        }
        _ => (app_name, bundle_id),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct WindowZRank {
    missing_z_order: bool,
    z_order: u32,
    not_frontmost: bool,
    app_idx: usize,
    win_idx: usize,
}

fn topmost_window_app_at(apps: &[AppInfo], point: LogicalPoint) -> Option<AppIdentity> {
    let mut best: Option<(WindowZRank, &AppInfo)> = None;
    for (app_idx, app) in apps.iter().enumerate() {
        for (win_idx, win) in app.windows.iter().enumerate() {
            if !win.on_screen || !win.bounds.contains_point(point) {
                continue;
            }
            let rank = WindowZRank {
                missing_z_order: win.z_order.is_none(),
                z_order: win.z_order.unwrap_or(u32::MAX),
                not_frontmost: !app.frontmost,
                app_idx,
                win_idx,
            };
            if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
                best = Some((rank, app));
            }
        }
    }
    best.map(|(_, app)| app.identity())
}

fn resolve_ui_tree_target(
    cfg: &ComputerUseConfig,
    apps: Option<&[AppInfo]>,
    app_name: Option<&str>,
    pid: Option<i32>,
) -> Option<AppIdentity> {
    if let Some(explicit_pid) = pid {
        return apps
            .and_then(|list| list.iter().find(|app| app.pid == explicit_pid))
            .map(AppInfo::identity);
    }
    if let Some(name) = app_name.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(list) = apps {
            if let Some(found) = list.iter().find(|app| app_matches_query(app, name)) {
                return Some(found.identity());
            }
            return Some(AppIdentity {
                name: name.to_owned(),
                bundle_id: None,
            });
        }
        if matches_app_list(&cfg.denied_apps, Some(name), Some(name)) {
            return Some(AppIdentity {
                name: name.to_owned(),
                bundle_id: None,
            });
        }
        return None;
    }
    apps.and_then(|list| list.iter().find(|app| app.frontmost))
        .map(AppInfo::identity)
}

fn decision_to_response(decision: SafetyDecision) -> Option<ToolInvokeResponse> {
    match decision {
        SafetyDecision::Allow => None,
        SafetyDecision::Deny(reason) => Some(ToolInvokeResponse::err(reason)),
        SafetyDecision::EmergencyStopped => Some(ToolInvokeResponse::emergency_stop(
            "Emergency stop is active. All desktop mutations are blocked until emergency stop is reset.",
        )),
        SafetyDecision::RequireConfirmation(req) => {
            let msg = format!(
                "Confirmation required before executing '{}': {}",
                req.action_summary, req.reason
            );
            Some(ToolInvokeResponse::confirmation_required(msg, req))
        }
    }
}

#[derive(Debug, Deserialize)]
struct RegionArg {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Debug, Default, Deserialize)]
struct ScreenshotArgs {
    #[serde(default)]
    display_id: Option<u32>,
    #[serde(default)]
    region: Option<RegionArg>,
    #[serde(default)]
    coordinate_space: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct UiTreeArgs {
    #[serde(default)]
    app_name: Option<String>,
    #[serde(default)]
    pid: Option<i32>,
    #[serde(default)]
    max_depth: Option<u32>,
    #[serde(default)]
    max_nodes: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct MouseArgs {
    action: MouseActionKind,
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    #[serde(default)]
    to_x: Option<f64>,
    #[serde(default)]
    to_y: Option<f64>,
    #[serde(default)]
    delta_x: Option<i32>,
    #[serde(default)]
    delta_y: Option<i32>,
    #[serde(default)]
    display_id: Option<u32>,
    #[serde(default)]
    coordinate_space: Option<String>,
    #[serde(default)]
    capture_after: Option<bool>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum KeyboardActionArg {
    TypeText,
    KeyPress,
    Hotkey,
}

#[derive(Debug, Deserialize)]
struct KeyboardArgs {
    action: KeyboardActionArg,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    modifiers: Option<Vec<String>>,
    #[serde(default)]
    keys: Option<Vec<String>>,
    #[serde(default)]
    capture_after: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct FocusAppArgs {
    #[serde(default)]
    app_name: Option<String>,
    #[serde(default)]
    bundle_id: Option<String>,
    #[serde(default)]
    capture_after: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct WaitArgs {
    ms: u64,
    #[serde(default)]
    capture_after: Option<bool>,
}

pub fn parse_tool_invoke_request(data: Value) -> Result<ToolInvokeRequest> {
    serde_json::from_value(data).map_err(|e| anyhow!("Invalid invoke_tool payload: {e}"))
}

pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "status".into(),
            description: "Inspect macOS Computer Use readiness: Screen Recording & Accessibility permissions, System Settings deep links, emergency stop state, safety mode, allow/deny lists, active displays, and frontmost application.".into(),
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            risk: ToolRiskLevel::ReadOnly,
            supports_multimodal: false,
            allowed_roles: Vec::new(),
        },
        ToolSpec {
            name: "screenshot".into(),
            description: "Capture a desktop screenshot (full display or region) resized to the configured max width and returned as a multimodal JPEG attachment alongside display metadata.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "display_id": {
                        "type": "integer",
                        "description": "Optional display ID from status; defaults to main display."
                    },
                    "region": {
                        "type": "object",
                        "description": "Optional sub-rectangle to capture in coordinate_space.",
                        "properties": {
                            "x": { "type": "number" },
                            "y": { "type": "number" },
                            "width": { "type": "number" },
                            "height": { "type": "number" }
                        },
                        "required": ["x", "y", "width", "height"]
                    },
                    "coordinate_space": {
                        "type": "string",
                        "enum": ["normalized", "logical"],
                        "description": "Coordinate space for region (normalized 0..1000 or logical points)."
                    }
                },
                "additionalProperties": false
            }),
            risk: ToolRiskLevel::ReadOnly,
            supports_multimodal: true,
            allowed_roles: Vec::new(),
        },
        ToolSpec {
            name: "ui_tree".into(),
            description: "Inspect the macOS Accessibility (AX) element hierarchy of the frontmost or specified application, returning roles, labels, values, bounds, and both logical and normalized (0..1000) click centers.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "app_name": {
                        "type": "string",
                        "description": "Optional application name or bundle ID; defaults to frontmost app."
                    },
                    "pid": {
                        "type": "integer",
                        "description": "Optional target process ID."
                    },
                    "max_depth": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 12,
                        "description": "Maximum tree depth to traverse."
                    },
                    "max_nodes": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 400,
                        "description": "Maximum total AX nodes to return."
                    }
                },
                "additionalProperties": false
            }),
            risk: ToolRiskLevel::ReadOnly,
            supports_multimodal: false,
            allowed_roles: Vec::new(),
        },
        ToolSpec {
            name: "list_apps".into(),
            description: "List visible running desktop applications and their on-screen windows (name, pid, bundle_id, frontmost status, and logical bounds).".into(),
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            risk: ToolRiskLevel::ReadOnly,
            supports_multimodal: false,
            allowed_roles: Vec::new(),
        },
        ToolSpec {
            name: "mouse".into(),
            description: "Perform a native mouse action (move, left_click, right_click, double_click, triple_click, middle_click, mouse_down, mouse_up, drag, scroll). Coordinates default to normalized 0..1000 on the target display unless coordinate_space='logical'. Captures an updated screenshot afterward by default.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "move",
                            "left_click",
                            "right_click",
                            "double_click",
                            "triple_click",
                            "middle_click",
                            "mouse_down",
                            "mouse_up",
                            "drag",
                            "scroll"
                        ]
                    },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "to_x": { "type": "number", "description": "Drag destination X." },
                    "to_y": { "type": "number", "description": "Drag destination Y." },
                    "delta_x": { "type": "integer", "description": "Horizontal scroll lines." },
                    "delta_y": { "type": "integer", "description": "Vertical scroll lines (positive=up, negative=down)." },
                    "display_id": { "type": "integer" },
                    "coordinate_space": {
                        "type": "string",
                        "enum": ["normalized", "logical"]
                    },
                    "capture_after": {
                        "type": "boolean",
                        "default": true
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            risk: ToolRiskLevel::Standard,
            supports_multimodal: true,
            allowed_roles: Vec::new(),
        },
        ToolSpec {
            name: "keyboard".into(),
            description: "Perform native keyboard input (type_text with full Unicode support, key_press with optional modifiers, or hotkey). Sensitive inputs (typing text, Return/Enter, dangerous hotkeys) require confirmation in tiered safety mode. Captures a screenshot afterward by default.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["type_text", "key_press", "hotkey"]
                    },
                    "text": { "type": "string", "description": "Text to type for action='type_text'." },
                    "key": { "type": "string", "description": "Key name for action='key_press'." },
                    "modifiers": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Modifier keys for action='key_press' (cmd, shift, opt, ctrl)."
                    },
                    "keys": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Key combination for action='hotkey' (e.g. ['cmd', 'c'])."
                    },
                    "capture_after": {
                        "type": "boolean",
                        "default": true
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            risk: ToolRiskLevel::Sensitive,
            supports_multimodal: true,
            allowed_roles: Vec::new(),
        },
        ToolSpec {
            name: "focus_app".into(),
            description: "Bring a macOS application to the foreground by app_name or bundle_id. Denied applications are always blocked; cross-app switches outside allowed_apps require confirmation in tiered mode. Captures a screenshot afterward by default.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "app_name": { "type": "string" },
                    "bundle_id": { "type": "string" },
                    "capture_after": {
                        "type": "boolean",
                        "default": true
                    }
                },
                "additionalProperties": false
            }),
            risk: ToolRiskLevel::Standard,
            supports_multimodal: true,
            allowed_roles: Vec::new(),
        },
        ToolSpec {
            name: "wait".into(),
            description: "Pause for up to 10000 ms while polling the emergency stop flag every 50 ms so an emergency stop interrupts immediately. Optionally captures a screenshot afterward (default false).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 10000
                    },
                    "capture_after": {
                        "type": "boolean",
                        "default": false
                    }
                },
                "required": ["ms"],
                "additionalProperties": false
            }),
            risk: ToolRiskLevel::ReadOnly,
            supports_multimodal: true,
            allowed_roles: Vec::new(),
        },
    ]
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use polaris_core::{ImageAttachment, ImageMime};
    use polaris_plugin_sdk::tool::is_valid_tool_ident;

    use crate::config::{EmergencyStopHotkey, SafetyMode};
    use crate::coords::{DisplayInfo, LogicalPoint, LogicalRect, NormalizedPoint};
    use crate::platform::{
        AppInfo, PermissionStatus, ScreenshotResult, UiNode, UiTreeResult, WindowInfo,
        ACCESSIBILITY_SETTINGS_URL, SCREEN_RECORDING_SETTINGS_URL,
    };

    #[derive(Default)]
    pub struct MockBackend {
        pub apps: Mutex<Vec<AppInfo>>,
        pub fail_list_apps: AtomicBool,
        pub mouse_calls: Mutex<Vec<MouseRequest>>,
        pub keyboard_calls: Mutex<Vec<KeyboardRequest>>,
        pub focus_calls: Mutex<Vec<FocusAppRequest>>,
        pub screenshot_calls: Mutex<Vec<ScreenshotRequest>>,
    }

    impl MockBackend {
        pub fn with_frontmost(name: &str, bundle_id: &str) -> Arc<Self> {
            Arc::new(Self {
                apps: Mutex::new(vec![AppInfo {
                    name: name.into(),
                    pid: 4242,
                    bundle_id: Some(bundle_id.into()),
                    frontmost: true,
                    windows: vec![WindowInfo {
                        window_id: 100,
                        title: format!("{name} Main"),
                        bounds: LogicalRect {
                            x: 100.0,
                            y: 50.0,
                            width: 1200.0,
                            height: 800.0,
                        },
                        layer: 0,
                        on_screen: true,
                        z_order: Some(0),
                    }],
                }]),
                ..Self::default()
            })
        }

        fn mock_display() -> DisplayInfo {
            DisplayInfo {
                id: 1,
                name: "Display 1 (Main)".into(),
                is_main: true,
                origin_x: 0.0,
                origin_y: 0.0,
                logical_width: 1600.0,
                logical_height: 1000.0,
                pixel_width: 3200,
                pixel_height: 2000,
                backing_scale_factor: 2.0,
            }
        }
    }

    #[async_trait]
    impl DesktopBackend for MockBackend {
        async fn permission_status(&self) -> Result<PermissionStatus> {
            Ok(PermissionStatus {
                platform: "macos".into(),
                supported: true,
                screen_recording: true,
                accessibility: true,
                screen_recording_settings_url: SCREEN_RECORDING_SETTINGS_URL.into(),
                accessibility_settings_url: ACCESSIBILITY_SETTINGS_URL.into(),
                guidance: vec!["Screen Recording and Accessibility permissions are granted.".into()],
            })
        }

        async fn list_displays(&self) -> Result<Vec<DisplayInfo>> {
            Ok(vec![Self::mock_display()])
        }

        async fn list_apps_and_windows(&self) -> Result<Vec<AppInfo>> {
            if self.fail_list_apps.load(Ordering::Acquire) {
                anyhow::bail!("mock list_apps_and_windows failure");
            }
            Ok(self.apps.lock().unwrap().clone())
        }

        async fn capture_screenshot(&self, request: ScreenshotRequest) -> Result<ScreenshotResult> {
            self.screenshot_calls.lock().unwrap().push(request.clone());
            let disp = Self::mock_display();
            Ok(ScreenshotResult {
                image: ImageAttachment {
                    mime: ImageMime::Jpeg,
                    data: "ZmFrZWpwZWc=".into(),
                },
                summary: "Desktop screenshot 1280x800 JPEG (display 'Display 1 (Main)' logical 1600x1000 @ 2.00x)".into(),
                image_width: 1280,
                image_height: 800,
                display: disp,
                region: request.region,
                frontmost_app: self
                    .apps
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|a| a.frontmost)
                    .map(|a| a.name.clone()),
            })
        }

        async fn inspect_ui_tree(
            &self,
            app_name: Option<String>,
            pid: Option<i32>,
            _max_depth: u32,
            _max_nodes: u32,
        ) -> Result<UiTreeResult> {
            Ok(UiTreeResult {
                app_name: app_name.unwrap_or_else(|| "Safari".into()),
                pid: pid.unwrap_or(4242),
                bundle_id: Some("com.apple.Safari".into()),
                total_nodes: 2,
                truncated: false,
                nodes: vec![UiNode {
                    role: "AXWindow".into(),
                    title: Some("Safari Main".into()),
                    description: None,
                    value: None,
                    enabled: Some(true),
                    focused: Some(true),
                    bounds: Some(LogicalRect {
                        x: 100.0,
                        y: 50.0,
                        width: 1200.0,
                        height: 800.0,
                    }),
                    center_logical: Some(LogicalPoint { x: 700.0, y: 450.0 }),
                    center_normalized: Some(NormalizedPoint { x: 437.5, y: 450.0 }),
                    children: vec![UiNode {
                        role: "AXButton".into(),
                        title: Some("Reload".into()),
                        description: Some("Reload page".into()),
                        value: None,
                        enabled: Some(true),
                        focused: Some(false),
                        bounds: Some(LogicalRect {
                            x: 120.0,
                            y: 70.0,
                            width: 40.0,
                            height: 24.0,
                        }),
                        center_logical: Some(LogicalPoint { x: 140.0, y: 82.0 }),
                        center_normalized: Some(NormalizedPoint { x: 87.5, y: 82.0 }),
                        children: Vec::new(),
                    }],
                }],
            })
        }

        async fn mouse_action(&self, request: MouseRequest) -> Result<String> {
            self.mouse_calls.lock().unwrap().push(request.clone());
            Ok(format!("mock mouse {}", request.action.as_str()))
        }

        async fn keyboard_action(&self, request: KeyboardRequest) -> Result<String> {
            self.keyboard_calls.lock().unwrap().push(request);
            Ok("mock keyboard ok".into())
        }

        async fn focus_app(&self, request: FocusAppRequest) -> Result<String> {
            self.focus_calls.lock().unwrap().push(request);
            Ok("mock focus ok".into())
        }

        fn start_emergency_stop_monitor(
            &self,
            _flag: EmergencyStopFlag,
            hotkey: EmergencyStopHotkey,
        ) -> Result<bool> {
            Ok(hotkey != EmergencyStopHotkey::Disabled)
        }
    }

    fn req(tool: &str, arguments: Value, confirmed: bool) -> ToolInvokeRequest {
        ToolInvokeRequest {
            tool: tool.into(),
            arguments,
            intent: "test".into(),
            task_id: None,
            workspace: None,
            confirmed,
        }
    }

    #[test]
    fn all_eight_tool_specs_are_valid() {
        let specs = tool_specs();
        assert_eq!(specs.len(), 8);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "status",
                "screenshot",
                "ui_tree",
                "list_apps",
                "mouse",
                "keyboard",
                "focus_app",
                "wait",
            ]
        );
        for spec in &specs {
            assert!(is_valid_tool_ident(&spec.name, 38));
            assert_eq!(spec.parameters["type"], "object");
        }
    }

    #[tokio::test]
    async fn invokes_all_eight_tools_with_mock_backend_and_capture_after() {
        let backend = MockBackend::with_frontmost("Safari", "com.apple.Safari");
        let service = ToolService::new(backend.clone(), ComputerUseConfig::default());

        // 1. status
        let status = service.invoke_tool(req("status", json!({}), false)).await;
        assert!(!status.is_error);
        let status_json: Value = serde_json::from_str(&status.output).unwrap();
        assert_eq!(status_json["safety_mode"], "tiered");
        assert_eq!(status_json["frontmost_app"]["name"], "Safari");
        assert_eq!(status_json["emergency_stopped"], false);

        // 2. screenshot (with normalized region)
        let shot = service
            .invoke_tool(req(
                "screenshot",
                json!({"region": {"x": 250, "y": 250, "width": 500, "height": 500}}),
                false,
            ))
            .await;
        assert!(!shot.is_error);
        assert_eq!(shot.images.len(), 1);
        assert_eq!(shot.images[0].image.mime, ImageMime::Jpeg);
        let recorded_shot = backend.screenshot_calls.lock().unwrap().last().unwrap().clone();
        let region = recorded_shot.region.unwrap();
        assert!((region.x - 400.0).abs() < 1e-6);
        assert!((region.y - 250.0).abs() < 1e-6);
        assert!((region.width - 800.0).abs() < 1e-6);
        assert!((region.height - 500.0).abs() < 1e-6);

        // 3. ui_tree
        let tree = service
            .invoke_tool(req("ui_tree", json!({"max_depth": 4, "max_nodes": 50}), false))
            .await;
        assert!(!tree.is_error);
        let tree_json: Value = serde_json::from_str(&tree.output).unwrap();
        assert_eq!(tree_json["app_name"], "Safari");
        assert_eq!(tree_json["nodes"][0]["children"][0]["title"], "Reload");

        // 4. list_apps
        let apps = service.invoke_tool(req("list_apps", json!({}), false)).await;
        assert!(!apps.is_error);
        let apps_json: Value = serde_json::from_str(&apps.output).unwrap();
        assert_eq!(apps_json["count"], 1);

        // 5. mouse (normalized 500,500 -> logical 800,500 + capture_after default true)
        let mouse = service
            .invoke_tool(req(
                "mouse",
                json!({"action": "left_click", "x": 500, "y": 500}),
                false,
            ))
            .await;
        assert!(!mouse.is_error);
        assert_eq!(mouse.images.len(), 1);
        let recorded_mouse = backend.mouse_calls.lock().unwrap().last().unwrap().clone();
        assert_eq!(recorded_mouse.point, Some(LogicalPoint { x: 800.0, y: 500.0 }));

        // 6. keyboard: unconfirmed type_text requires confirmation; confirmed executes & captures
        let kb_gate = service
            .invoke_tool(req(
                "keyboard",
                json!({"action": "type_text", "text": "hello world"}),
                false,
            ))
            .await;
        assert!(kb_gate.is_error);
        assert!(kb_gate.requires_confirmation.is_some());
        assert!(backend.keyboard_calls.lock().unwrap().is_empty());

        let kb_ok = service
            .invoke_tool(req(
                "keyboard",
                json!({"action": "type_text", "text": "hello world"}),
                true,
            ))
            .await;
        assert!(!kb_ok.is_error);
        assert_eq!(kb_ok.images.len(), 1);
        assert_eq!(backend.keyboard_calls.lock().unwrap().len(), 1);

        // 7. focus_app: cross-app unconfirmed requires confirmation; confirmed succeeds with capture_after=false
        let focus_gate = service
            .invoke_tool(req("focus_app", json!({"app_name": "Notes"}), false))
            .await;
        assert!(focus_gate.requires_confirmation.is_some());
        let focus_ok = service
            .invoke_tool(req(
                "focus_app",
                json!({"app_name": "Notes", "capture_after": false}),
                true,
            ))
            .await;
        assert!(!focus_ok.is_error);
        assert!(focus_ok.images.is_empty());
        assert_eq!(backend.focus_calls.lock().unwrap().len(), 1);

        // 8. wait (with capture_after=true)
        let waited = service
            .invoke_tool(req("wait", json!({"ms": 20, "capture_after": true}), false))
            .await;
        assert!(!waited.is_error);
        assert_eq!(waited.images.len(), 1);
    }

    #[tokio::test]
    async fn wait_interrupts_immediately_on_emergency_stop_and_denied_app_blocks() {
        let backend = MockBackend::with_frontmost("1Password", "com.1password.1password");
        let service = ToolService::new(backend.clone(), ComputerUseConfig::default());

        // Denied frontmost blocks mouse even if confirmed
        let denied = service
            .invoke_tool(req(
                "mouse",
                json!({"action": "left_click", "x": 100, "y": 100}),
                true,
            ))
            .await;
        assert!(denied.is_error);
        assert!(denied.requires_confirmation.is_none());
        assert!(denied.output.contains("denied-apps"));

        // Emergency stop interrupts wait promptly
        let flag = service.emergency_stop_flag().clone();
        let trigger_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            flag.trigger();
        });
        let started = std::time::Instant::now();
        let wait_res = service
            .invoke_tool(req("wait", json!({"ms": 5000}), false))
            .await;
        trigger_task.await.unwrap();
        assert!(wait_res.emergency_stopped);
        assert!(started.elapsed() < Duration::from_secs(1));

        // Reset emergency stop restores normal operation
        service.reset_emergency_stop();
        let cfg = ComputerUseConfig {
            safety_mode: SafetyMode::Auto,
            ..ComputerUseConfig::default()
        };
        service.update_config(cfg).await;
        let status = service.invoke_tool(req("status", json!({}), false)).await;
        let status_json: Value = serde_json::from_str(&status.output).unwrap();
        assert_eq!(status_json["emergency_stopped"], false);
        assert_eq!(status_json["safety_mode"], "auto");
    }

    #[tokio::test]
    async fn focus_app_enriches_missing_identity_from_running_apps_before_policy() {
        let backend = Arc::new(MockBackend {
            apps: Mutex::new(vec![
                AppInfo {
                    name: "Safari".into(),
                    pid: 100,
                    bundle_id: Some("com.apple.Safari".into()),
                    frontmost: true,
                    windows: vec![],
                },
                AppInfo {
                    name: "钥匙串访问".into(),
                    pid: 200,
                    bundle_id: Some("com.apple.keychainaccess".into()),
                    frontmost: false,
                    windows: vec![],
                },
                AppInfo {
                    name: "VaultApp".into(),
                    pid: 300,
                    bundle_id: Some("com.example.vault".into()),
                    frontmost: false,
                    windows: vec![],
                },
            ]),
            ..MockBackend::default()
        });

        let service = ToolService::new(backend.clone(), ComputerUseConfig::default());

        // Localized app_name resolves bundle_id com.apple.keychainaccess -> blocked by default denied-apps
        let localized = service
            .invoke_tool(req("focus_app", json!({"app_name": "钥匙串访问"}), true))
            .await;
        assert!(localized.is_error);
        assert!(localized.output.contains("denied-apps"));
        assert!(backend.focus_calls.lock().unwrap().is_empty());

        // .app suffix bypass attempt -> blocked by denied-apps
        let suffix_bypass = service
            .invoke_tool(req(
                "focus_app",
                json!({"app_name": "Keychain Access.app"}),
                true,
            ))
            .await;
        assert!(suffix_bypass.is_error);
        assert!(suffix_bypass.output.contains("denied-apps"));

        // Path separator attempt -> rejected outright before backend invocation
        let path_bypass = service
            .invoke_tool(req(
                "focus_app",
                json!({"app_name": "/System/Applications/Utilities/Keychain Access.app"}),
                true,
            ))
            .await;
        assert!(path_bypass.is_error);
        assert!(path_bypass.output.contains("path separator"));

        // Custom name-only denied-apps still blocks bundle_id-only request via running app enrichment
        let custom_cfg = ComputerUseConfig {
            denied_apps: vec!["VaultApp".into()],
            ..ComputerUseConfig::default()
        };
        service.update_config(custom_cfg).await;
        let bundle_only = service
            .invoke_tool(req(
                "focus_app",
                json!({"bundle_id": "com.example.vault"}),
                true,
            ))
            .await;
        assert!(bundle_only.is_error);
        assert!(bundle_only.output.contains("denied-apps"));
        assert!(backend.focus_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn mouse_blocks_non_frontmost_denied_and_non_allowed_windows_by_z_order() {
        let backend = Arc::new(MockBackend {
            apps: Mutex::new(vec![
                AppInfo {
                    name: "Safari".into(),
                    pid: 100,
                    bundle_id: Some("com.apple.Safari".into()),
                    frontmost: true,
                    windows: vec![WindowInfo {
                        window_id: 1,
                        title: "Safari".into(),
                        bounds: LogicalRect {
                            x: 0.0,
                            y: 0.0,
                            width: 800.0,
                            height: 600.0,
                        },
                        layer: 0,
                        on_screen: true,
                        z_order: Some(0),
                    }],
                },
                AppInfo {
                    name: "1Password".into(),
                    pid: 200,
                    bundle_id: Some("com.1password.1password".into()),
                    frontmost: false,
                    windows: vec![WindowInfo {
                        window_id: 2,
                        title: "1Password".into(),
                        bounds: LogicalRect {
                            x: 400.0,
                            y: 0.0,
                            width: 800.0,
                            height: 600.0,
                        },
                        layer: 0,
                        on_screen: true,
                        z_order: Some(1),
                    }],
                },
                AppInfo {
                    name: "Terminal".into(),
                    pid: 300,
                    bundle_id: Some("com.apple.Terminal".into()),
                    frontmost: false,
                    windows: vec![WindowInfo {
                        window_id: 3,
                        title: "Terminal".into(),
                        bounds: LogicalRect {
                            x: 0.0,
                            y: 650.0,
                            width: 400.0,
                            height: 300.0,
                        },
                        layer: 0,
                        on_screen: true,
                        z_order: Some(2),
                    }],
                },
            ]),
            ..MockBackend::default()
        });

        let service = ToolService::new(
            backend.clone(),
            ComputerUseConfig {
                safety_mode: SafetyMode::Auto,
                ..ComputerUseConfig::default()
            },
        );

        // Clicking inside overlap (600, 300): Safari (z_order 0) occludes 1Password (z_order 1) -> ALLOWED
        let occluded = service
            .invoke_tool(req(
                "mouse",
                json!({
                    "action": "left_click",
                    "x": 600.0,
                    "y": 300.0,
                    "coordinate_space": "logical",
                    "capture_after": false
                }),
                true,
            ))
            .await;
        assert!(!occluded.is_error, "expected occluded click allowed: {}", occluded.output);
        assert_eq!(backend.mouse_calls.lock().unwrap().len(), 1);

        // Clicking exposed 1Password region (1000, 300) -> BLOCKED
        let click_denied = service
            .invoke_tool(req(
                "mouse",
                json!({
                    "action": "left_click",
                    "x": 1000.0,
                    "y": 300.0,
                    "coordinate_space": "logical",
                    "capture_after": false
                }),
                true,
            ))
            .await;
        assert!(click_denied.is_error);
        assert!(click_denied.output.contains("denied-apps"));
        assert_eq!(backend.mouse_calls.lock().unwrap().len(), 1);

        // Dragging from Safari (200, 200) into exposed 1Password region (1000, 300) -> BLOCKED
        let drag_denied = service
            .invoke_tool(req(
                "mouse",
                json!({
                    "action": "drag",
                    "x": 200.0,
                    "y": 200.0,
                    "to_x": 1000.0,
                    "to_y": 300.0,
                    "coordinate_space": "logical",
                    "capture_after": false
                }),
                true,
            ))
            .await;
        assert!(drag_denied.is_error);
        assert!(drag_denied.output.contains("denied-apps"));
        assert_eq!(backend.mouse_calls.lock().unwrap().len(), 1);

        // Empty desktop area (1500, 900) falls back to frontmost_app (Safari) -> ALLOWED
        let empty_area = service
            .invoke_tool(req(
                "mouse",
                json!({
                    "action": "left_click",
                    "x": 1500.0,
                    "y": 900.0,
                    "coordinate_space": "logical",
                    "capture_after": false
                }),
                true,
            ))
            .await;
        assert!(!empty_area.is_error);
        assert_eq!(backend.mouse_calls.lock().unwrap().len(), 2);

        // With allowed_apps = ["Safari"], clicking visible Terminal window (100, 750) -> BLOCKED
        service
            .update_config(ComputerUseConfig {
                safety_mode: SafetyMode::Auto,
                allowed_apps: vec!["Safari".into()],
                ..ComputerUseConfig::default()
            })
            .await;
        let click_non_allowed = service
            .invoke_tool(req(
                "mouse",
                json!({
                    "action": "left_click",
                    "x": 100.0,
                    "y": 750.0,
                    "coordinate_space": "logical",
                    "capture_after": false
                }),
                true,
            ))
            .await;
        assert!(click_non_allowed.is_error);
        assert!(click_non_allowed.output.contains("allowed-apps"));
        assert_eq!(backend.mouse_calls.lock().unwrap().len(), 2);

        // Fallback when z_order is None: frontmost app window takes precedence over non-frontmost
        {
            let mut apps = backend.apps.lock().unwrap();
            for app in apps.iter_mut() {
                for win in &mut app.windows {
                    win.z_order = None;
                }
            }
        }
        let fallback_occluded = service
            .invoke_tool(req(
                "mouse",
                json!({
                    "action": "left_click",
                    "x": 600.0,
                    "y": 300.0,
                    "coordinate_space": "logical",
                    "capture_after": false
                }),
                true,
            ))
            .await;
        assert!(!fallback_occluded.is_error);
        assert_eq!(backend.mouse_calls.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn ui_tree_enforces_denied_apps_allowed_apps_and_fail_closed() {
        let backend = Arc::new(MockBackend {
            apps: Mutex::new(vec![
                AppInfo {
                    name: "Safari".into(),
                    pid: 100,
                    bundle_id: Some("com.apple.Safari".into()),
                    frontmost: true,
                    windows: vec![],
                },
                AppInfo {
                    name: "钥匙串访问".into(),
                    pid: 200,
                    bundle_id: Some("com.apple.keychainaccess".into()),
                    frontmost: false,
                    windows: vec![],
                },
                AppInfo {
                    name: "Notes".into(),
                    pid: 300,
                    bundle_id: Some("com.apple.Notes".into()),
                    frontmost: false,
                    windows: vec![],
                },
            ]),
            ..MockBackend::default()
        });
        let service = ToolService::new(backend.clone(), ComputerUseConfig::default());

        // Frontmost allowed app succeeds
        let ok = service.invoke_tool(req("ui_tree", json!({}), false)).await;
        assert!(!ok.is_error);

        // Explicit pid of denied app (with localized name + denied bundle_id) -> blocked
        let denied_pid = service
            .invoke_tool(req("ui_tree", json!({"pid": 200}), false))
            .await;
        assert!(denied_pid.is_error);
        assert!(denied_pid.output.contains("denied-apps"));

        // Explicit localized app_name of denied app -> blocked
        let denied_name = service
            .invoke_tool(req("ui_tree", json!({"app_name": "钥匙串访问"}), false))
            .await;
        assert!(denied_name.is_error);
        assert!(denied_name.output.contains("denied-apps"));

        // Unknown pid when denied-apps is non-empty -> fail-closed blocked
        let unknown_pid = service
            .invoke_tool(req("ui_tree", json!({"pid": 99999}), false))
            .await;
        assert!(unknown_pid.is_error);
        assert!(unknown_pid.output.contains("denied-apps"));

        // Allowed-apps rejects non-whitelisted app
        service
            .update_config(ComputerUseConfig {
                allowed_apps: vec!["Safari".into()],
                ..ComputerUseConfig::default()
            })
            .await;
        let non_allowed = service
            .invoke_tool(req("ui_tree", json!({"app_name": "Notes"}), false))
            .await;
        assert!(non_allowed.is_error);
        assert!(non_allowed.output.contains("allowed-apps"));

        // Missing frontmost app when denied-apps is non-empty -> fail-closed blocked
        backend.apps.lock().unwrap().clear();
        let no_frontmost = service.invoke_tool(req("ui_tree", json!({}), false)).await;
        assert!(no_frontmost.is_error);
        assert!(no_frontmost.output.contains("denied-apps"));
    }

    #[tokio::test]
    async fn focus_app_rejects_mixed_app_name_bundle_id_and_unsafe_identifiers() {
        let backend = MockBackend::with_frontmost("Safari", "com.apple.Safari");
        let service = ToolService::new(
            backend.clone(),
            ComputerUseConfig {
                safety_mode: SafetyMode::Auto,
                allowed_apps: vec!["Safari".into()],
                ..ComputerUseConfig::default()
            },
        );

        // Mixing an allowed app_name with a non-allowed bundle_id must be rejected (no allowlist bypass).
        let mixed = service
            .invoke_tool(req(
                "focus_app",
                json!({
                    "app_name": "Safari",
                    "bundle_id": "com.apple.Terminal",
                    "capture_after": false
                }),
                true,
            ))
            .await;
        assert!(mixed.is_error);
        assert!(mixed.output.contains("not both"));
        assert!(backend.focus_calls.lock().unwrap().is_empty());

        // Path separators and leading '-' must be rejected for both app_name and bundle_id.
        for bad_args in [
            json!({"app_name": "/Applications/Safari.app"}),
            json!({"app_name": "dir\\Safari"}),
            json!({"app_name": "-n"}),
            json!({"bundle_id": "-a"}),
            json!({"bundle_id": "com.apple/Safari"}),
            json!({"bundle_id": "com.apple\\Safari"}),
        ] {
            let res = service.invoke_tool(req("focus_app", bad_args, true)).await;
            assert!(res.is_error, "expected rejection, got ok: {}", res.output);
        }
        assert!(backend.focus_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn screenshot_post_action_and_focus_app_fail_closed_on_denied_frontmost_or_list_failure() {
        // Case 1: denied app (1Password) is frontmost -> screenshot, post-action capture, and focus_app all fail closed.
        let denied_backend = MockBackend::with_frontmost("1Password", "com.1password.1password");
        let denied_service = ToolService::new(
            denied_backend.clone(),
            ComputerUseConfig {
                safety_mode: SafetyMode::Auto,
                ..ComputerUseConfig::default()
            },
        );

        let shot = denied_service
            .invoke_tool(req("screenshot", json!({}), false))
            .await;
        assert!(shot.is_error);
        assert!(shot.images.is_empty());
        assert!(shot.output.contains("denied-apps"));
        assert!(denied_backend.screenshot_calls.lock().unwrap().is_empty());

        let waited = denied_service
            .invoke_tool(req("wait", json!({"ms": 1, "capture_after": true}), false))
            .await;
        assert!(!waited.is_error);
        assert!(waited.images.is_empty(), "post-action capture must not leak denied frontmost screen");
        let waited_json: Value = serde_json::from_str(&waited.output).unwrap();
        assert!(waited_json["capture_warning"]
            .as_str()
            .unwrap()
            .contains("denied-apps"));
        assert!(denied_backend.screenshot_calls.lock().unwrap().is_empty());

        let focus = denied_service
            .invoke_tool(req("focus_app", json!({"app_name": "Safari"}), true))
            .await;
        assert!(focus.is_error);
        assert!(focus.output.contains("denied-apps"));
        assert!(denied_backend.focus_calls.lock().unwrap().is_empty());

        // Case 2: list_apps_and_windows() fails -> screenshot, post-action capture, and focus_app all fail closed.
        let fail_backend = MockBackend::with_frontmost("Safari", "com.apple.Safari");
        fail_backend.fail_list_apps.store(true, Ordering::Release);
        let fail_service = ToolService::new(
            fail_backend.clone(),
            ComputerUseConfig {
                safety_mode: SafetyMode::Auto,
                ..ComputerUseConfig::default()
            },
        );

        let shot_err = fail_service
            .invoke_tool(req("screenshot", json!({}), false))
            .await;
        assert!(shot_err.is_error);
        assert!(shot_err.images.is_empty());
        assert!(shot_err.output.contains("list_apps_and_windows failed"));
        assert!(fail_backend.screenshot_calls.lock().unwrap().is_empty());

        let wait_err = fail_service
            .invoke_tool(req("wait", json!({"ms": 1, "capture_after": true}), false))
            .await;
        assert!(wait_err.images.is_empty());
        let wait_err_json: Value = serde_json::from_str(&wait_err.output).unwrap();
        assert!(wait_err_json["capture_warning"]
            .as_str()
            .unwrap()
            .contains("list_apps_and_windows failed"));
        assert!(fail_backend.screenshot_calls.lock().unwrap().is_empty());

        let focus_err = fail_service
            .invoke_tool(req("focus_app", json!({"app_name": "Safari"}), true))
            .await;
        assert!(focus_err.is_error);
        assert!(focus_err.output.contains("list_apps_and_windows failed"));
        assert!(fail_backend.focus_calls.lock().unwrap().is_empty());
    }
}
