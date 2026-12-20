//! Manifest-backed runtime configuration for the Claude Code agent plugin.
use std::{collections::BTreeMap, time::Duration};

use anyhow::{ensure, Context, Result};
use polaris_plugin_sdk::{mcp_bridge::PageLimits, plugin_io::PluginConfiguration};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct Config {
    pub cli_path: Option<String>,
    pub open: Duration,
    pub idle: Duration,
    pub write: Duration,
    pub cli_close: Duration,
    pub session_close: Duration,
    pub poll: Duration,
    pub batch: usize,
    pub events: usize,
    pub messages: usize,
    pub frame_bytes: usize,
    pub clients: usize,
    pub header: Duration,
    pub body: Duration,
    pub body_bytes: usize,
    pub page: PageLimits,
}

const PLUGIN: &str = include_str!("../plugin.json");

impl Config {
    pub fn defaults() -> Result<Self> {
        Self::parse(PluginConfiguration::defaults(PLUGIN)?)
    }

    pub fn parse(settings: BTreeMap<String, String>) -> Result<Self> {
        let mut values: BTreeMap<String, Value> = PluginConfiguration::decode(PLUGIN, &settings)?;
        let cli_path = values
            .remove("cli-path")
            .and_then(|v| v.as_str().map(str::trim).map(str::to_owned))
            .filter(|s| !s.is_empty());
        let mut number = |id: &str| -> Result<usize> {
            values
                .remove(id)
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .with_context(|| format!("Missing or invalid integer setting {id}"))
        };
        let mut seconds = |id: &str| number(id).map(|n| Duration::from_secs(n as u64));
        let config = Self {
            cli_path,
            open: seconds("cli-open-seconds")?,
            idle: seconds("cli-idle-seconds")?,
            write: seconds("cli-write-seconds")?,
            cli_close: seconds("cli-close-seconds")?,
            session_close: seconds("session-close-seconds")?,
            poll: seconds("poll-seconds")?,
            header: seconds("mcp-header-seconds")?,
            body: seconds("mcp-body-seconds")?,
            batch: number("poll-batch")?,
            events: number("event-queue")?,
            messages: number("message-queue")?,
            frame_bytes: number("cli-frame-kib")? * 1024,
            clients: number("mcp-clients")?,
            body_bytes: number("mcp-body-kib")? * 1024,
            page: PageLimits {
                inline: number("mcp-inline-bytes")?,
                before: number("mcp-before-bytes")?,
                after: number("mcp-after-bytes")?,
            },
        };
        ensure!(values.is_empty(), "Claude Code 配置包含未知字段");
        ensure!(
            config.cli_close < config.session_close,
            "cli-close-seconds 必须小于 session-close-seconds，给会话保存留出时间"
        );
        ensure!(
            config.batch <= config.events,
            "poll-batch 不能大于 event-queue"
        );
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_and_worker_agree_on_all_ranges() {
        let manifest: Value = serde_json::from_str(PLUGIN).unwrap();
        let fields = manifest["settings"].as_array().unwrap();
        let defaults = PluginConfiguration::defaults(PLUGIN).unwrap();
        assert_eq!(fields.len(), defaults.len());
        let config = Config::defaults().unwrap();
        assert!(config.cli_path.is_none());
        assert_eq!(config.page.inline, 10 * 1024);
        for field in fields {
            let Some(range) = field.get("range").and_then(Value::as_array) else {
                continue;
            };
            let id = field["id"].as_str().unwrap();
            let min = range[0].as_u64().unwrap() as usize;
            let max = range[1].as_u64().unwrap() as usize;
            for value in [min.checked_sub(1), Some(max + 1), None] {
                let mut settings = defaults.clone();
                settings.insert(
                    id.to_owned(),
                    value.map(|n| n.to_string()).unwrap_or_default(),
                );
                assert!(
                    Config::parse(settings).is_err(),
                    "expected invalid value for {id} to fail"
                );
            }
        }
    }
}
