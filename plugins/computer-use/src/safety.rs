use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use polaris_plugin_sdk::tool::{ToolConfirmationRequest, ToolRiskLevel};

use crate::config::{app_names_match, matches_app_list, ComputerUseConfig, SafetyMode};

#[derive(Debug, Clone, Default)]
pub struct EmergencyStopFlag(Arc<AtomicBool>);

impl EmergencyStopFlag {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn is_triggered(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn trigger(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn reset(&self) {
        self.0.store(false, Ordering::Release);
    }

    pub fn as_arc(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIdentity {
    pub name: String,
    pub bundle_id: Option<String>,
}

impl AppIdentity {
    pub fn display_label(&self) -> String {
        match &self.bundle_id {
            Some(bid) if !bid.is_empty() => format!("{} ({bid})", self.name),
            _ => self.name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionKind {
    ReadOnly {
        tool: String,
    },
    Mouse {
        action: String,
        summary: String,
    },
    KeyboardTypeText {
        char_count: usize,
        preview: String,
    },
    KeyboardKeyPress {
        key: String,
        modifiers: Vec<String>,
    },
    KeyboardHotkey {
        keys: Vec<String>,
    },
    FocusApp {
        target_app: Option<String>,
        target_bundle_id: Option<String>,
    },
}

impl ActionKind {
    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnly { .. })
    }
}

#[derive(Debug, Clone)]
pub struct ActionContext {
    pub kind: ActionKind,
    pub frontmost_app: Option<AppIdentity>,
    pub confirmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyDecision {
    Allow,
    RequireConfirmation(ToolConfirmationRequest),
    Deny(String),
    EmergencyStopped,
}

pub struct SafetyPolicy;

impl SafetyPolicy {
    pub fn evaluate(
        config: &ComputerUseConfig,
        emergency_stop: &EmergencyStopFlag,
        ctx: &ActionContext,
    ) -> SafetyDecision {
        // 1. Emergency stop always blocks every non-read-only action.
        if emergency_stop.is_triggered() {
            if let ActionKind::ReadOnly { tool } = &ctx.kind {
                let _ = tool.as_str();
                return SafetyDecision::Allow;
            }
            return SafetyDecision::EmergencyStopped;
        }

        // 2. Read-only actions are always allowed regardless of mode.
        if ctx.kind.is_read_only() {
            return SafetyDecision::Allow;
        }

        // 3. ReadOnly mode denies all mutating or focus actions.
        if config.safety_mode == SafetyMode::ReadOnly {
            return SafetyDecision::Deny(
                "Safety mode is set to 'readonly'; desktop mutations and app focusing are disabled."
                    .into(),
            );
        }

        // 4. Denied-apps blocklist always applies (even when confirmed == true or auto mode).
        if let Some(reason) = check_denied_apps(config, ctx) {
            return SafetyDecision::Deny(reason);
        }

        // 5. Allowed-apps allowlist (when non-empty) always applies.
        if let Some(reason) = check_allowed_apps(config, ctx) {
            return SafetyDecision::Deny(reason);
        }

        // 6. Auto mode allows everything that passed emergency stop, denylist, and allowlist.
        if config.safety_mode == SafetyMode::Auto {
            return SafetyDecision::Allow;
        }

        // 7. Tiered mode: require confirmation for sensitive/destructive operations unless confirmed.
        if let Some(request) = tiered_confirmation_needed(config, ctx) {
            if ctx.confirmed {
                SafetyDecision::Allow
            } else {
                SafetyDecision::RequireConfirmation(request)
            }
        } else {
            SafetyDecision::Allow
        }
    }

    /// Evaluates `denied-apps` and `allowed-apps` against a resolved target application
    /// (for example, the topmost on-screen window under a mouse click or drag endpoint).
    pub fn check_target_app_policy(
        config: &ComputerUseConfig,
        app: &AppIdentity,
        target_role: &str,
    ) -> Option<String> {
        if !config.denied_apps.is_empty()
            && matches_app_list(
                &config.denied_apps,
                Some(&app.name),
                app.bundle_id.as_deref(),
            )
        {
            return Some(format!(
                "Action blocked: {target_role} application '{}' is protected by denied-apps.",
                app.display_label()
            ));
        }
        if !config.allowed_apps.is_empty()
            && !matches_app_list(
                &config.allowed_apps,
                Some(&app.name),
                app.bundle_id.as_deref(),
            )
        {
            return Some(format!(
                "Action blocked: {target_role} application '{}' is not in allowed-apps.",
                app.display_label()
            ));
        }
        None
    }

    /// Evaluates fail-closed `denied-apps` protection for screenshot and post-action
    /// image captures. Blocks capture if the frontmost app is protected by `denied-apps`
    /// or cannot be identified when `denied-apps` is non-empty.
    pub fn check_screenshot_allowed(
        config: &ComputerUseConfig,
        frontmost_app: Option<&AppIdentity>,
    ) -> Option<String> {
        if config.denied_apps.is_empty() {
            return None;
        }
        match frontmost_app {
            Some(front) => {
                if matches_app_list(
                    &config.denied_apps,
                    Some(&front.name),
                    front.bundle_id.as_deref(),
                ) {
                    Some(format!(
                        "Screenshot blocked: frontmost application '{}' is protected by denied-apps.",
                        front.display_label()
                    ))
                } else {
                    None
                }
            }
            None => Some(
                "Screenshot blocked: unable to verify frontmost application against denied-apps."
                    .into(),
            ),
        }
    }

    /// Evaluates `denied-apps` and `allowed-apps` for `ui_tree` inspection with fail-closed
    /// semantics when either list is non-empty and the target application cannot be identified.
    pub fn evaluate_ui_tree(
        config: &ComputerUseConfig,
        target_app: Option<&AppIdentity>,
    ) -> Option<String> {
        if !config.denied_apps.is_empty() {
            match target_app {
                Some(app) => {
                    if matches_app_list(
                        &config.denied_apps,
                        Some(&app.name),
                        app.bundle_id.as_deref(),
                    ) {
                        return Some(format!(
                            "Action blocked: ui_tree target application '{}' is protected by denied-apps.",
                            app.display_label()
                        ));
                    }
                }
                None => {
                    return Some(
                        "Action blocked: unable to verify ui_tree target application against denied-apps."
                            .into(),
                    );
                }
            }
        }
        if !config.allowed_apps.is_empty() {
            match target_app {
                Some(app) => {
                    if !matches_app_list(
                        &config.allowed_apps,
                        Some(&app.name),
                        app.bundle_id.as_deref(),
                    ) {
                        return Some(format!(
                            "Action blocked: ui_tree target application '{}' is not in allowed-apps.",
                            app.display_label()
                        ));
                    }
                }
                None => {
                    return Some(
                        "Action blocked: unable to verify ui_tree target application against allowed-apps."
                            .into(),
                    );
                }
            }
        }
        None
    }
}

fn check_denied_apps(config: &ComputerUseConfig, ctx: &ActionContext) -> Option<String> {
    if config.denied_apps.is_empty() {
        return None;
    }

    match &ctx.kind {
        ActionKind::ReadOnly { .. } => None,
        ActionKind::FocusApp {
            target_app,
            target_bundle_id,
        } => {
            if matches_app_list(
                &config.denied_apps,
                target_app.as_deref(),
                target_bundle_id.as_deref(),
            ) {
                let target = target_app
                    .as_deref()
                    .or(target_bundle_id.as_deref())
                    .unwrap_or("unknown");
                return Some(format!(
                    "Action blocked: target application '{target}' is protected by denied-apps."
                ));
            }
            match &ctx.frontmost_app {
                Some(front) => {
                    if matches_app_list(
                        &config.denied_apps,
                        Some(&front.name),
                        front.bundle_id.as_deref(),
                    ) {
                        return Some(format!(
                            "Action blocked: frontmost application '{}' is protected by denied-apps.",
                            front.display_label()
                        ));
                    }
                    None
                }
                None => Some(
                    "Action blocked: unable to verify frontmost application against denied-apps."
                        .into(),
                ),
            }
        }
        ActionKind::Mouse { .. }
        | ActionKind::KeyboardTypeText { .. }
        | ActionKind::KeyboardKeyPress { .. }
        | ActionKind::KeyboardHotkey { .. } => match &ctx.frontmost_app {
            Some(front) => {
                if matches_app_list(
                    &config.denied_apps,
                    Some(&front.name),
                    front.bundle_id.as_deref(),
                ) {
                    Some(format!(
                        "Action blocked: frontmost application '{}' is protected by denied-apps.",
                        front.display_label()
                    ))
                } else {
                    None
                }
            }
            None => Some(
                "Action blocked: unable to verify frontmost application against denied-apps."
                    .into(),
            ),
        },
    }
}

fn check_allowed_apps(config: &ComputerUseConfig, ctx: &ActionContext) -> Option<String> {
    if config.allowed_apps.is_empty() {
        return None;
    }

    match &ctx.kind {
        ActionKind::ReadOnly { .. } => None,
        ActionKind::FocusApp {
            target_app,
            target_bundle_id,
        } => {
            if !matches_app_list(
                &config.allowed_apps,
                target_app.as_deref(),
                target_bundle_id.as_deref(),
            ) {
                let target = target_app
                    .as_deref()
                    .or(target_bundle_id.as_deref())
                    .unwrap_or("unknown");
                return Some(format!(
                    "Action blocked: target application '{target}' is not in allowed-apps."
                ));
            }
            None
        }
        ActionKind::Mouse { .. }
        | ActionKind::KeyboardTypeText { .. }
        | ActionKind::KeyboardKeyPress { .. }
        | ActionKind::KeyboardHotkey { .. } => match &ctx.frontmost_app {
            Some(front)
                if matches_app_list(
                    &config.allowed_apps,
                    Some(&front.name),
                    front.bundle_id.as_deref(),
                ) =>
            {
                None
            }
            Some(front) => Some(format!(
                "Action blocked: frontmost application '{}' is not in allowed-apps.",
                front.display_label()
            )),
            None => Some(
                "Action blocked: unable to verify frontmost application against allowed-apps."
                    .into(),
            ),
        },
    }
}

fn tiered_confirmation_needed(
    config: &ComputerUseConfig,
    ctx: &ActionContext,
) -> Option<ToolConfirmationRequest> {
    let front_label = ctx.frontmost_app.as_ref().map(|a| a.name.clone());

    match &ctx.kind {
        ActionKind::ReadOnly { .. } => None,
        ActionKind::Mouse { .. } => None,
        ActionKind::KeyboardTypeText {
            char_count,
            preview,
        } => Some(ToolConfirmationRequest {
            action_summary: format!("Type text ({char_count} chars): \"{preview}\""),
            target_app: front_label,
            risk: ToolRiskLevel::Sensitive,
            reason: "Typing arbitrary text into a desktop application requires confirmation in tiered safety mode.".into(),
        }),
        ActionKind::KeyboardKeyPress { key, modifiers } => {
            let mut combined = modifiers.clone();
            combined.push(key.clone());
            if let Some(desc) = classify_dangerous_hotkey(&combined) {
                return Some(ToolConfirmationRequest {
                    action_summary: format!("Press hotkey {}", combined.join("+")),
                    target_app: front_label,
                    risk: ToolRiskLevel::Destructive,
                    reason: format!("Dangerous hotkey detected ({desc})."),
                });
            }
            if is_submit_key(key) {
                let label = if modifiers.is_empty() {
                    key.clone()
                } else {
                    combined.join("+")
                };
                return Some(ToolConfirmationRequest {
                    action_summary: format!("Press submit key '{label}'"),
                    target_app: front_label,
                    risk: ToolRiskLevel::Sensitive,
                    reason: "Pressing Return/Enter can submit forms or execute commands.".into(),
                });
            }
            None
        }
        ActionKind::KeyboardHotkey { keys } => {
            if let Some(desc) = classify_dangerous_hotkey(keys) {
                return Some(ToolConfirmationRequest {
                    action_summary: format!("Press hotkey {}", keys.join("+")),
                    target_app: front_label,
                    risk: ToolRiskLevel::Destructive,
                    reason: format!("Dangerous hotkey detected ({desc})."),
                });
            }
            if keys.iter().any(|k| is_submit_key(k)) {
                return Some(ToolConfirmationRequest {
                    action_summary: format!("Press hotkey {}", keys.join("+")),
                    target_app: front_label,
                    risk: ToolRiskLevel::Sensitive,
                    reason: "Hotkey includes Return/Enter which can submit forms or execute commands.".into(),
                });
            }
            None
        }
        ActionKind::FocusApp {
            target_app,
            target_bundle_id,
        } => {
            let already_frontmost = ctx.frontmost_app.as_ref().is_some_and(|front| {
                target_app
                    .as_deref()
                    .is_some_and(|name| app_names_match(&front.name, name))
                    || target_bundle_id.as_deref().is_some_and(|bid| {
                        front
                            .bundle_id
                            .as_deref()
                            .is_some_and(|fbid| fbid.eq_ignore_ascii_case(bid.trim()))
                    })
            });
            if already_frontmost {
                return None;
            }
            let explicitly_allowed = !config.allowed_apps.is_empty()
                && matches_app_list(
                    &config.allowed_apps,
                    target_app.as_deref(),
                    target_bundle_id.as_deref(),
                );
            if explicitly_allowed {
                return None;
            }
            let target_label = target_app
                .clone()
                .or_else(|| target_bundle_id.clone())
                .unwrap_or_else(|| "unknown".into());
            Some(ToolConfirmationRequest {
                action_summary: format!("Switch focus to application '{target_label}'"),
                target_app: Some(target_label),
                risk: ToolRiskLevel::Sensitive,
                reason: "Switching focus across applications outside allowed-apps requires confirmation in tiered safety mode.".into(),
            })
        }
    }
}

pub fn normalize_key_token(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cmd" | "command" | "meta" | "super" | "⌘" => "cmd".into(),
        "shift" | "⇧" => "shift".into(),
        "opt" | "option" | "alt" | "⌥" => "opt".into(),
        "ctrl" | "control" | "⌃" => "ctrl".into(),
        "esc" | "escape" => "esc".into(),
        "del" | "delete" | "backspace" | "forward_delete" | "forwarddelete" => "delete".into(),
        "return" | "enter" | "kp_enter" => "return".into(),
        other => other.to_owned(),
    }
}

pub fn is_submit_key(key: &str) -> bool {
    normalize_key_token(key) == "return"
}

/// Detects high-risk macOS shortcuts regardless of key ordering or modifier aliases.
pub fn classify_dangerous_hotkey(keys: &[String]) -> Option<&'static str> {
    let set: BTreeSet<String> = keys
        .iter()
        .map(|k| normalize_key_token(k))
        .filter(|k| !k.is_empty())
        .collect();

    let matches = |expected: &[&str]| -> bool {
        set.len() == expected.len() && expected.iter().all(|k| set.contains(*k))
    };

    if matches(&["cmd", "q"]) {
        Some("Quit application (Cmd+Q)")
    } else if matches(&["cmd", "w"]) {
        Some("Close window or tab (Cmd+W)")
    } else if matches(&["cmd", "shift", "delete"]) {
        Some("Empty Trash / destructive delete (Cmd+Shift+Delete)")
    } else if matches(&["cmd", "opt", "esc"]) {
        Some("Force Quit Applications (Cmd+Opt+Esc)")
    } else if matches(&["cmd", "shift", "q"]) {
        Some("Log out macOS user session (Cmd+Shift+Q)")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn safari() -> Option<AppIdentity> {
        Some(AppIdentity {
            name: "Safari".into(),
            bundle_id: Some("com.apple.Safari".into()),
        })
    }

    fn one_password() -> Option<AppIdentity> {
        Some(AppIdentity {
            name: "1Password".into(),
            bundle_id: Some("com.1password.1password".into()),
        })
    }

    #[test]
    fn emergency_stop_blocks_all_mutations_but_allows_read_only_and_resets() {
        let cfg = ComputerUseConfig::default();
        let flag = EmergencyStopFlag::new();
        flag.trigger();

        let status_ctx = ActionContext {
            kind: ActionKind::ReadOnly {
                tool: "status".into(),
            },
            frontmost_app: safari(),
            confirmed: false,
        };
        assert_eq!(
            SafetyPolicy::evaluate(&cfg, &flag, &status_ctx),
            SafetyDecision::Allow
        );

        let click_ctx = ActionContext {
            kind: ActionKind::Mouse {
                action: "left_click".into(),
                summary: "click".into(),
            },
            frontmost_app: safari(),
            confirmed: true,
        };
        assert_eq!(
            SafetyPolicy::evaluate(&cfg, &flag, &click_ctx),
            SafetyDecision::EmergencyStopped
        );

        flag.reset();
        assert_eq!(
            SafetyPolicy::evaluate(&cfg, &flag, &click_ctx),
            SafetyDecision::Allow
        );
    }

    #[test]
    fn readonly_mode_allows_only_read_only_tools() {
        let cfg = ComputerUseConfig {
            safety_mode: SafetyMode::ReadOnly,
            ..ComputerUseConfig::default()
        };
        let flag = EmergencyStopFlag::new();

        for tool in ["status", "screenshot", "ui_tree", "list_apps", "wait"] {
            let ctx = ActionContext {
                kind: ActionKind::ReadOnly { tool: tool.into() },
                frontmost_app: safari(),
                confirmed: false,
            };
            assert_eq!(
                SafetyPolicy::evaluate(&cfg, &flag, &ctx),
                SafetyDecision::Allow
            );
        }

        let mouse_ctx = ActionContext {
            kind: ActionKind::Mouse {
                action: "move".into(),
                summary: "move".into(),
            },
            frontmost_app: safari(),
            confirmed: true,
        };
        assert!(matches!(
            SafetyPolicy::evaluate(&cfg, &flag, &mouse_ctx),
            SafetyDecision::Deny(_)
        ));
    }

    #[test]
    fn denied_apps_always_blocked_in_tiered_and_auto_modes() {
        let flag = EmergencyStopFlag::new();
        for mode in [SafetyMode::Tiered, SafetyMode::Auto] {
            let cfg = ComputerUseConfig {
                safety_mode: mode,
                ..ComputerUseConfig::default()
            };

            // Frontmost denied app blocks mouse/keyboard even when confirmed == true
            let click = ActionContext {
                kind: ActionKind::Mouse {
                    action: "left_click".into(),
                    summary: "click".into(),
                },
                frontmost_app: one_password(),
                confirmed: true,
            };
            assert!(matches!(
                SafetyPolicy::evaluate(&cfg, &flag, &click),
                SafetyDecision::Deny(_)
            ));

            // Focus into denied app blocked (case-insensitive)
            let focus = ActionContext {
                kind: ActionKind::FocusApp {
                    target_app: Some("keychain access".into()),
                    target_bundle_id: None,
                },
                frontmost_app: safari(),
                confirmed: true,
            };
            assert!(matches!(
                SafetyPolicy::evaluate(&cfg, &flag, &focus),
                SafetyDecision::Deny(_)
            ));
        }
    }

    #[test]
    fn allowed_apps_restricts_mutations_and_focus() {
        let cfg = ComputerUseConfig {
            allowed_apps: vec!["Safari".into(), "com.apple.Notes".into()],
            ..ComputerUseConfig::default()
        };
        let flag = EmergencyStopFlag::new();

        // Allowed frontmost -> ok
        let allowed_click = ActionContext {
            kind: ActionKind::Mouse {
                action: "left_click".into(),
                summary: "click".into(),
            },
            frontmost_app: safari(),
            confirmed: false,
        };
        assert_eq!(
            SafetyPolicy::evaluate(&cfg, &flag, &allowed_click),
            SafetyDecision::Allow
        );

        // Non-allowed frontmost -> denied
        let terminal_click = ActionContext {
            kind: ActionKind::Mouse {
                action: "left_click".into(),
                summary: "click".into(),
            },
            frontmost_app: Some(AppIdentity {
                name: "Terminal".into(),
                bundle_id: Some("com.apple.Terminal".into()),
            }),
            confirmed: true,
        };
        assert!(matches!(
            SafetyPolicy::evaluate(&cfg, &flag, &terminal_click),
            SafetyDecision::Deny(_)
        ));

        // Focus into allowed bundle_id -> auto-allowed even in tiered mode
        let focus_notes = ActionContext {
            kind: ActionKind::FocusApp {
                target_app: Some("Notes".into()),
                target_bundle_id: Some("com.apple.Notes".into()),
            },
            frontmost_app: safari(),
            confirmed: false,
        };
        assert_eq!(
            SafetyPolicy::evaluate(&cfg, &flag, &focus_notes),
            SafetyDecision::Allow
        );
    }

    #[test]
    fn tiered_mode_confirmation_matrix() {
        let cfg = ComputerUseConfig::default();
        let flag = EmergencyStopFlag::new();

        // Standard actions: mouse click & navigation key -> Allow
        assert_eq!(
            SafetyPolicy::evaluate(
                &cfg,
                &flag,
                &ActionContext {
                    kind: ActionKind::Mouse {
                        action: "scroll".into(),
                        summary: "scroll".into(),
                    },
                    frontmost_app: safari(),
                    confirmed: false,
                }
            ),
            SafetyDecision::Allow
        );
        assert_eq!(
            SafetyPolicy::evaluate(
                &cfg,
                &flag,
                &ActionContext {
                    kind: ActionKind::KeyboardKeyPress {
                        key: "down".into(),
                        modifiers: vec![],
                    },
                    frontmost_app: safari(),
                    confirmed: false,
                }
            ),
            SafetyDecision::Allow
        );

        // Type text -> RequireConfirmation(Sensitive), then Allow when confirmed
        let type_ctx = ActionContext {
            kind: ActionKind::KeyboardTypeText {
                char_count: 5,
                preview: "hello".into(),
            },
            frontmost_app: safari(),
            confirmed: false,
        };
        match SafetyPolicy::evaluate(&cfg, &flag, &type_ctx) {
            SafetyDecision::RequireConfirmation(req) => {
                assert_eq!(req.risk, ToolRiskLevel::Sensitive);
                assert_eq!(req.target_app.as_deref(), Some("Safari"));
            }
            other => panic!("expected confirmation, got {other:?}"),
        }
        assert_eq!(
            SafetyPolicy::evaluate(
                &cfg,
                &flag,
                &ActionContext {
                    confirmed: true,
                    ..type_ctx
                }
            ),
            SafetyDecision::Allow
        );

        // Return / Enter -> RequireConfirmation(Sensitive)
        for key in ["return", "enter", "Return"] {
            let enter_ctx = ActionContext {
                kind: ActionKind::KeyboardKeyPress {
                    key: key.into(),
                    modifiers: vec![],
                },
                frontmost_app: safari(),
                confirmed: false,
            };
            assert!(matches!(
                SafetyPolicy::evaluate(&cfg, &flag, &enter_ctx),
                SafetyDecision::RequireConfirmation(ref r) if r.risk == ToolRiskLevel::Sensitive
            ));
        }

        // All 5 dangerous hotkeys -> RequireConfirmation(Destructive)
        let dangerous = [
            vec!["cmd", "q"],
            vec!["command", "w"],
            vec!["cmd", "shift", "delete"],
            vec!["cmd", "option", "escape"],
            vec!["meta", "shift", "q"],
        ];
        for combo in dangerous {
            let ctx = ActionContext {
                kind: ActionKind::KeyboardHotkey {
                    keys: combo.iter().map(|s| (*s).to_owned()).collect(),
                },
                frontmost_app: safari(),
                confirmed: false,
            };
            assert!(
                matches!(
                    SafetyPolicy::evaluate(&cfg, &flag, &ctx),
                    SafetyDecision::RequireConfirmation(ref r) if r.risk == ToolRiskLevel::Destructive
                ),
                "expected destructive confirmation for {combo:?}"
            );
            assert_eq!(
                SafetyPolicy::evaluate(
                    &cfg,
                    &flag,
                    &ActionContext {
                        confirmed: true,
                        ..ctx
                    }
                ),
                SafetyDecision::Allow
            );
        }

        // Cross-app focus when allowed_apps is empty -> RequireConfirmation(Sensitive)
        let focus_ctx = ActionContext {
            kind: ActionKind::FocusApp {
                target_app: Some("Notes".into()),
                target_bundle_id: None,
            },
            frontmost_app: safari(),
            confirmed: false,
        };
        assert!(matches!(
            SafetyPolicy::evaluate(&cfg, &flag, &focus_ctx),
            SafetyDecision::RequireConfirmation(ref r) if r.risk == ToolRiskLevel::Sensitive
        ));
        assert_eq!(
            SafetyPolicy::evaluate(
                &cfg,
                &flag,
                &ActionContext {
                    confirmed: true,
                    ..focus_ctx
                }
            ),
            SafetyDecision::Allow
        );
    }

    #[test]
    fn auto_mode_allows_sensitive_and_dangerous_hotkeys_for_non_denied_apps() {
        let cfg = ComputerUseConfig {
            safety_mode: SafetyMode::Auto,
            ..ComputerUseConfig::default()
        };
        let flag = EmergencyStopFlag::new();

        let cmd_q = ActionContext {
            kind: ActionKind::KeyboardHotkey {
                keys: vec!["cmd".into(), "q".into()],
            },
            frontmost_app: safari(),
            confirmed: false,
        };
        assert_eq!(
            SafetyPolicy::evaluate(&cfg, &flag, &cmd_q),
            SafetyDecision::Allow
        );
    }

    #[test]
    fn denied_apps_fails_closed_when_frontmost_is_unknown() {
        let flag = EmergencyStopFlag::new();
        for mode in [SafetyMode::Tiered, SafetyMode::Auto] {
            let cfg = ComputerUseConfig {
                safety_mode: mode,
                ..ComputerUseConfig::default()
            };

            let actions = [
                ActionKind::Mouse {
                    action: "left_click".into(),
                    summary: "click".into(),
                },
                ActionKind::KeyboardTypeText {
                    char_count: 5,
                    preview: "hello".into(),
                },
                ActionKind::KeyboardKeyPress {
                    key: "a".into(),
                    modifiers: vec![],
                },
                ActionKind::KeyboardHotkey {
                    keys: vec!["cmd".into(), "c".into()],
                },
            ];

            for kind in actions {
                let decision = SafetyPolicy::evaluate(
                    &cfg,
                    &flag,
                    &ActionContext {
                        kind,
                        frontmost_app: None,
                        confirmed: true,
                    },
                );
                assert!(
                    matches!(decision, SafetyDecision::Deny(ref msg) if msg.contains("denied-apps")),
                    "expected fail-closed deny in mode {mode:?}, got {decision:?}"
                );
            }
        }

        // If denied_apps and allowed_apps are both empty, unknown frontmost does not block.
        let open_cfg = ComputerUseConfig {
            safety_mode: SafetyMode::Auto,
            denied_apps: vec![],
            allowed_apps: vec![],
            ..ComputerUseConfig::default()
        };
        assert_eq!(
            SafetyPolicy::evaluate(
                &open_cfg,
                &flag,
                &ActionContext {
                    kind: ActionKind::Mouse {
                        action: "left_click".into(),
                        summary: "click".into(),
                    },
                    frontmost_app: None,
                    confirmed: false,
                }
            ),
            SafetyDecision::Allow
        );
    }

    #[test]
    fn focus_app_blocks_path_and_dot_app_variants_and_bundle_ids() {
        let cfg = ComputerUseConfig::default();
        let flag = EmergencyStopFlag::new();

        for target in [
            "Keychain Access.app",
            "/System/Applications/Utilities/Keychain Access.app",
            "/System/Applications/Utilities/Keychain Access.app/",
            "1Password.APP",
            "/Applications/Bitwarden.app",
        ] {
            let decision = SafetyPolicy::evaluate(
                &cfg,
                &flag,
                &ActionContext {
                    kind: ActionKind::FocusApp {
                        target_app: Some(target.into()),
                        target_bundle_id: None,
                    },
                    frontmost_app: safari(),
                    confirmed: true,
                },
            );
            assert!(
                matches!(decision, SafetyDecision::Deny(ref msg) if msg.contains("denied-apps")),
                "expected deny for target `{target}`, got {decision:?}"
            );
        }

        for bundle_id in [
            "com.apple.keychainaccess",
            "com.1password.1password",
            "com.agilebits.onepassword7",
            "com.bitwarden.desktop",
            "com.apple.systempreferences",
            "com.apple.Passwords",
        ] {
            let decision = SafetyPolicy::evaluate(
                &cfg,
                &flag,
                &ActionContext {
                    kind: ActionKind::FocusApp {
                        target_app: None,
                        target_bundle_id: Some(bundle_id.into()),
                    },
                    frontmost_app: safari(),
                    confirmed: true,
                },
            );
            assert!(
                matches!(decision, SafetyDecision::Deny(ref msg) if msg.contains("denied-apps")),
                "expected deny for bundle_id `{bundle_id}`, got {decision:?}"
            );
        }
    }

    #[test]
    fn ui_tree_and_target_window_policy_enforce_denylist_and_allowlist() {
        let default_cfg = ComputerUseConfig::default();
        assert!(SafetyPolicy::evaluate_ui_tree(&default_cfg, safari().as_ref()).is_none());
        assert!(SafetyPolicy::evaluate_ui_tree(&default_cfg, one_password().as_ref())
            .is_some_and(|m| m.contains("denied-apps")));
        assert!(SafetyPolicy::evaluate_ui_tree(&default_cfg, None)
            .is_some_and(|m| m.contains("denied-apps")));

        let restricted_cfg = ComputerUseConfig {
            allowed_apps: vec!["Safari".into()],
            ..ComputerUseConfig::default()
        };
        let notes = AppIdentity {
            name: "Notes".into(),
            bundle_id: Some("com.apple.Notes".into()),
        };
        assert!(SafetyPolicy::evaluate_ui_tree(&restricted_cfg, safari().as_ref()).is_none());
        assert!(SafetyPolicy::evaluate_ui_tree(&restricted_cfg, Some(&notes))
            .is_some_and(|m| m.contains("allowed-apps")));
        assert!(SafetyPolicy::check_target_app_policy(
            &restricted_cfg,
            &notes,
            "target window"
        )
        .is_some_and(|m| m.contains("allowed-apps")));
        assert!(SafetyPolicy::check_target_app_policy(
            &default_cfg,
            one_password().as_ref().unwrap(),
            "target window"
        )
        .is_some_and(|m| m.contains("denied-apps")));
    }

    #[test]
    fn focus_app_and_screenshot_fail_closed_when_frontmost_denied_or_unknown() {
        let cfg = ComputerUseConfig::default();
        let flag = EmergencyStopFlag::new();

        // FocusApp must fail closed when frontmost app is unknown and denied-apps is non-empty.
        let focus_unknown = ActionContext {
            kind: ActionKind::FocusApp {
                target_app: Some("Safari".into()),
                target_bundle_id: None,
            },
            frontmost_app: None,
            confirmed: true,
        };
        assert!(matches!(
            SafetyPolicy::evaluate(&cfg, &flag, &focus_unknown),
            SafetyDecision::Deny(ref msg) if msg.contains("denied-apps")
        ));

        // FocusApp must fail closed when a denied app is frontmost.
        let focus_from_denied = ActionContext {
            kind: ActionKind::FocusApp {
                target_app: Some("Safari".into()),
                target_bundle_id: None,
            },
            frontmost_app: one_password(),
            confirmed: true,
        };
        assert!(matches!(
            SafetyPolicy::evaluate(&cfg, &flag, &focus_from_denied),
            SafetyDecision::Deny(ref msg) if msg.contains("denied-apps")
        ));

        // Screenshot protection blocks denied frontmost and unknown frontmost, allows safe frontmost.
        assert!(SafetyPolicy::check_screenshot_allowed(&cfg, safari().as_ref()).is_none());
        assert!(SafetyPolicy::check_screenshot_allowed(&cfg, one_password().as_ref())
            .is_some_and(|m| m.contains("denied-apps")));
        assert!(SafetyPolicy::check_screenshot_allowed(&cfg, None)
            .is_some_and(|m| m.contains("denied-apps")));
    }
}
