use std::collections::{BTreeMap, HashSet};

use anyhow::{bail, Result};
use polaris_plugin_sdk::plugin_io::PluginConfiguration;
use serde::{Deserialize, Serialize};

pub const MANIFEST_JSON: &str = include_str!("../plugin.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyMode {
    Tiered,
    ReadOnly,
    Auto,
}

impl SafetyMode {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tiered" => Ok(Self::Tiered),
            "readonly" => Ok(Self::ReadOnly),
            "auto" => Ok(Self::Auto),
            other => bail!("Invalid safety-mode '{other}': expected tiered, readonly, or auto"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tiered => "tiered",
            Self::ReadOnly => "readonly",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordinateSpace {
    Normalized,
    Logical,
}

impl CoordinateSpace {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "normalized" => Ok(Self::Normalized),
            "logical" => Ok(Self::Logical),
            other => bail!("Invalid coordinate-space '{other}': expected normalized or logical"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normalized => "normalized",
            Self::Logical => "logical",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmergencyStopHotkey {
    CmdShiftEsc,
    Disabled,
}

impl EmergencyStopHotkey {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cmd+shift+esc" => Ok(Self::CmdShiftEsc),
            "disabled" => Ok(Self::Disabled),
            other => bail!(
                "Invalid emergency-stop-hotkey '{other}': expected cmd+shift+esc or disabled"
            ),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CmdShiftEsc => "cmd+shift+esc",
            Self::Disabled => "disabled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerUseConfig {
    pub safety_mode: SafetyMode,
    pub allowed_apps: Vec<String>,
    pub denied_apps: Vec<String>,
    pub max_screenshot_width: u32,
    pub screenshot_quality: u8,
    pub coordinate_space: CoordinateSpace,
    pub emergency_stop_hotkey: EmergencyStopHotkey,
    pub ax_max_depth: u32,
    pub ax_max_nodes: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct DecodedSettings {
    safety_mode: String,
    allowed_apps: String,
    denied_apps: String,
    max_screenshot_width: u32,
    screenshot_quality: u32,
    coordinate_space: String,
    emergency_stop_hotkey: String,
    ax_max_depth: u32,
    ax_max_nodes: u32,
}

impl Default for ComputerUseConfig {
    fn default() -> Self {
        let defaults = PluginConfiguration::defaults(MANIFEST_JSON)
            .expect("embedded computer-use plugin.json defaults must be valid");
        Self::parse(&defaults).expect("embedded computer-use default settings must be valid")
    }
}

impl ComputerUseConfig {
    pub fn parse(settings: &BTreeMap<String, String>) -> Result<Self> {
        let decoded: DecodedSettings = PluginConfiguration::decode(MANIFEST_JSON, settings)?;
        let screenshot_quality = u8::try_from(decoded.screenshot_quality)
            .map_err(|_| anyhow::anyhow!("screenshot-quality out of u8 range"))?;
        Ok(Self {
            safety_mode: SafetyMode::parse(&decoded.safety_mode)?,
            allowed_apps: normalize_app_list(&decoded.allowed_apps),
            denied_apps: normalize_app_list(&decoded.denied_apps),
            max_screenshot_width: decoded.max_screenshot_width,
            screenshot_quality,
            coordinate_space: CoordinateSpace::parse(&decoded.coordinate_space)?,
            emergency_stop_hotkey: EmergencyStopHotkey::parse(&decoded.emergency_stop_hotkey)?,
            ax_max_depth: decoded.ax_max_depth,
            ax_max_nodes: decoded.ax_max_nodes,
        })
    }
}

/// Splits a comma-separated app name / bundle ID list, trimming whitespace,
/// dropping empty entries, and deduplicating case-insensitively while preserving order.
pub fn normalize_app_list(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if seen.insert(lower) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn looks_like_bundle_id(s: &str) -> bool {
    if s.contains('/') || s.contains('\\') || s.chars().any(char::is_whitespace) {
        return false;
    }
    let mut parts = s.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty()
        || !first.as_bytes()[0].is_ascii_alphabetic()
        || !first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return false;
    }
    let mut count = 1usize;
    for part in parts {
        if part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return false;
        }
        count += 1;
    }
    count >= 3
}

/// Normalizes an application name or macOS `.app` path for policy comparison:
/// trims whitespace and trailing `/`, strips directory prefixes, and removes a
/// case-insensitive `.app` suffix unless the bare string looks like a reverse-DNS
/// bundle identifier (such as `com.example.app`).
pub fn normalize_app_name(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let no_trailing = trimmed.trim_end_matches('/').trim();
    if no_trailing.is_empty() {
        return None;
    }
    let has_path_sep = no_trailing.contains('/');
    let base = no_trailing.rsplit('/').next().unwrap_or(no_trailing).trim();
    if base.is_empty() {
        return None;
    }
    if !has_path_sep && looks_like_bundle_id(base) {
        return Some(base);
    }
    if base.len() > 4 && base.as_bytes()[base.len() - 4..].eq_ignore_ascii_case(b".app") {
        let stripped = base[..base.len() - 4].trim();
        if !stripped.is_empty() {
            return Some(stripped);
        }
    }
    Some(base)
}

/// Compares two application names case-insensitively, accepting raw exact matches
/// as well as normalized `.app` / path variants.
pub fn app_names_match(lhs: &str, rhs: &str) -> bool {
    let lhs = lhs.trim();
    let rhs = rhs.trim();
    if lhs.is_empty() || rhs.is_empty() {
        return false;
    }
    if lhs.eq_ignore_ascii_case(rhs) {
        return true;
    }
    match (normalize_app_name(lhs), normalize_app_name(rhs)) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

/// Validates an application name or bundle ID passed to `focus_app`.
/// Rejects empty values, path separators (`/` or `\`), leading `-` (CLI flag injection),
/// and control characters.
pub fn validate_focus_target_identifier(raw: &str, field: &str) -> Result<String> {
    if raw.chars().any(char::is_control) {
        bail!("focus_app '{field}' must not contain control characters");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("focus_app '{field}' must not be empty");
    }
    if trimmed.starts_with('-') {
        bail!("focus_app '{field}' must not start with '-'");
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        bail!("focus_app '{field}' must not contain path separators ('/' or '\\')");
    }
    Ok(trimmed.to_owned())
}

/// Case-insensitive check whether either `app_name` or `bundle_id` appears in `list`.
/// Preserves raw exact matching (including bundle IDs) while also matching normalized
/// application names with stripped path prefixes, trailing `/`, and `.app` suffixes.
pub fn matches_app_list(
    list: &[String],
    app_name: Option<&str>,
    bundle_id: Option<&str>,
) -> bool {
    let app_name = app_name.map(str::trim).filter(|s| !s.is_empty());
    let bundle_id = bundle_id.map(str::trim).filter(|s| !s.is_empty());
    list.iter().any(|entry| {
        let entry = entry.trim();
        if entry.is_empty() {
            return false;
        }
        if app_name.is_some_and(|name| name.eq_ignore_ascii_case(entry))
            || bundle_id.is_some_and(|bid| bid.eq_ignore_ascii_case(entry))
        {
            return true;
        }
        app_name.is_some_and(|name| app_names_match(name, entry))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_manifest() {
        let cfg = ComputerUseConfig::default();
        assert_eq!(cfg.safety_mode, SafetyMode::Tiered);
        assert!(cfg.allowed_apps.is_empty());
        assert_eq!(
            cfg.denied_apps,
            vec![
                "Keychain Access",
                "1Password",
                "Bitwarden",
                "System Settings",
                "Passwords",
                "com.apple.keychainaccess",
                "com.1password.1password",
                "com.agilebits.onepassword7",
                "com.bitwarden.desktop",
                "com.apple.systempreferences",
                "com.apple.Passwords",
            ]
        );
        assert_eq!(cfg.max_screenshot_width, 1280);
        assert_eq!(cfg.screenshot_quality, 75);
        assert_eq!(cfg.coordinate_space, CoordinateSpace::Normalized);
        assert_eq!(cfg.emergency_stop_hotkey, EmergencyStopHotkey::CmdShiftEsc);
        assert_eq!(cfg.ax_max_depth, 6);
        assert_eq!(cfg.ax_max_nodes, 150);
    }

    #[test]
    fn manifest_setting_ids_are_kebab_case() {
        let value: serde_json::Value = serde_json::from_str(MANIFEST_JSON).unwrap();
        assert_eq!(value["version"], 3);
        assert_eq!(value["id"], "computer-use");
        assert_eq!(value["kind"], "tool");
        assert_eq!(value["browser_extension"], false);
        assert_eq!(value["tool"]["namespace"], "computer_use");
        let settings = value["settings"].as_array().unwrap();
        assert_eq!(settings.len(), 9);
        for field in settings {
            let id = field["id"].as_str().unwrap();
            assert!(
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "invalid setting id: {id}"
            );
        }
    }

    #[test]
    fn parse_valid_custom_settings_and_normalize_lists() {
        let mut settings = PluginConfiguration::defaults(MANIFEST_JSON).unwrap();
        settings.insert("safety-mode".into(), " AUTO ".into());
        settings.insert(
            "allowed-apps".into(),
            " Safari, com.apple.Notes , safari, , Terminal ".into(),
        );
        settings.insert("denied-apps".into(), "1Password,Keychain Access".into());
        settings.insert("max-screenshot-width".into(), "1920".into());
        settings.insert("screenshot-quality".into(), "85".into());
        settings.insert("coordinate-space".into(), "Logical".into());
        settings.insert("emergency-stop-hotkey".into(), "disabled".into());
        settings.insert("ax-max-depth".into(), "10".into());
        settings.insert("ax-max-nodes".into(), "300".into());

        let cfg = ComputerUseConfig::parse(&settings).unwrap();
        assert_eq!(cfg.safety_mode, SafetyMode::Auto);
        assert_eq!(cfg.allowed_apps, vec!["Safari", "com.apple.Notes", "Terminal"]);
        assert_eq!(cfg.denied_apps, vec!["1Password", "Keychain Access"]);
        assert_eq!(cfg.max_screenshot_width, 1920);
        assert_eq!(cfg.screenshot_quality, 85);
        assert_eq!(cfg.coordinate_space, CoordinateSpace::Logical);
        assert_eq!(cfg.emergency_stop_hotkey, EmergencyStopHotkey::Disabled);
        assert_eq!(cfg.ax_max_depth, 10);
        assert_eq!(cfg.ax_max_nodes, 300);
    }

    #[test]
    fn parse_rejects_out_of_range_and_invalid_enums() {
        let base = PluginConfiguration::defaults(MANIFEST_JSON).unwrap();

        let invalid_cases = [
            ("safety-mode", "unsafe"),
            ("coordinate-space", "physical"),
            ("emergency-stop-hotkey", "ctrl+alt+del"),
            ("max-screenshot-width", "639"),
            ("max-screenshot-width", "2561"),
            ("screenshot-quality", "29"),
            ("screenshot-quality", "96"),
            ("ax-max-depth", "1"),
            ("ax-max-depth", "13"),
            ("ax-max-nodes", "19"),
            ("ax-max-nodes", "401"),
        ];

        for (key, value) in invalid_cases {
            let mut s = base.clone();
            s.insert(key.into(), value.into());
            assert!(
                ComputerUseConfig::parse(&s).is_err(),
                "expected error for {key}={value}"
            );
        }
    }

    #[test]
    fn matches_app_list_is_case_insensitive_for_name_and_bundle_id() {
        let list = normalize_app_list("Keychain Access, com.1password.1password, com.example");
        assert!(matches_app_list(&list, Some("keychain access"), None));
        assert!(matches_app_list(
            &list,
            Some("1Password"),
            Some("COM.1PASSWORD.1PASSWORD")
        ));
        assert!(!matches_app_list(
            &list,
            Some("Safari"),
            Some("com.apple.Safari")
        ));

        // Path prefix, trailing slash, and case-insensitive `.app` suffix must all match.
        assert!(matches_app_list(&list, Some("Keychain Access.app"), None));
        assert!(matches_app_list(&list, Some("KEYCHAIN ACCESS.APP/"), None));
        assert!(matches_app_list(
            &list,
            Some("/System/Applications/Utilities/Keychain Access.app"),
            None
        ));
        assert!(matches_app_list(
            &list,
            Some("/System/Applications/Utilities/Keychain Access.app/"),
            None
        ));

        // Reverse-DNS bundle IDs ending with `.app` must not be stripped into a shorter package name.
        assert!(!matches_app_list(&list, Some("com.example.app"), None));
        assert!(!matches_app_list(&list, None, Some("com.example.app")));
        let bundle_list = normalize_app_list("com.example.app, /Applications/Safari.app/");
        assert!(matches_app_list(&bundle_list, None, Some("com.example.app")));
        assert!(!matches_app_list(&bundle_list, Some("com.example"), None));
        assert!(matches_app_list(&bundle_list, Some("Safari"), None));
        assert!(matches_app_list(
            &bundle_list,
            Some("/Applications/Safari.app"),
            None
        ));
    }

    #[test]
    fn validate_focus_target_identifier_rejects_paths_leading_dash_and_control_chars() {
        assert_eq!(
            validate_focus_target_identifier("  Safari  ", "app_name").unwrap(),
            "Safari"
        );
        assert_eq!(
            validate_focus_target_identifier("com.apple.Safari", "bundle_id").unwrap(),
            "com.apple.Safari"
        );
        assert_eq!(
            validate_focus_target_identifier("Visual Studio Code", "app_name").unwrap(),
            "Visual Studio Code"
        );
        for bad in [
            "",
            "   ",
            "-a",
            "  -n",
            "/Applications/Safari.app",
            "dir/app",
            "dir\\app",
            "..\\evil",
            "Safari\0",
            "Safari\n",
        ] {
            assert!(
                validate_focus_target_identifier(bad, "app_name").is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }
}
