//! The manifest owns the defaults. A successful configure replaces one
//! immutable snapshot, never the limits of an in-flight ACP session.
use std::{collections::BTreeMap, time::Duration};

use anyhow::{ensure, Context, Result};
use polaris_plugin_sdk::plugin_io::PluginConfiguration;

#[derive(Debug)]
pub struct Config {
    pub status: Duration,
    pub login: Duration,
    pub usage: Duration,
    pub open: Duration,
    pub idle: Duration,
    pub write: Duration,
    pub acp_close: Duration,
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

#[derive(Debug, Clone, Copy)]
pub struct PageLimits {
    pub inline: usize,
    pub before: usize,
    pub after: usize,
}

const PLUGIN: &str = include_str!("../plugin.json");

impl Config {
    pub fn defaults() -> Result<Self> {
        Self::parse(PluginConfiguration::defaults(PLUGIN)?)
    }

    pub fn parse(settings: BTreeMap<String, String>) -> Result<Self> {
        let mut values: BTreeMap<String, usize> = PluginConfiguration::decode(PLUGIN, &settings)?;
        let mut number = |id: &str| values.remove(id).with_context(|| format!("Missing {id}"));
        let mut seconds = |id: &str| number(id).map(|n| Duration::from_secs(n as u64));
        let config = Self {
            status: seconds("cli-status-seconds")?,
            login: seconds("cli-login-seconds")?,
            usage: seconds("cli-usage-seconds")?,
            open: seconds("acp-open-seconds")?,
            idle: seconds("acp-idle-seconds")?,
            write: seconds("acp-write-seconds")?,
            acp_close: seconds("acp-close-seconds")?,
            session_close: seconds("session-close-seconds")?,
            poll: seconds("poll-seconds")?,
            header: seconds("mcp-header-seconds")?,
            body: seconds("mcp-body-seconds")?,
            batch: number("poll-batch")?,
            events: number("event-queue")?,
            messages: number("message-queue")?,
            frame_bytes: number("acp-frame-kib")? * 1024,
            clients: number("mcp-clients")?,
            body_bytes: number("mcp-body-kib")? * 1024,
            page: PageLimits {
                inline: number("mcp-inline-bytes")?,
                before: number("mcp-before-bytes")?,
                after: number("mcp-after-bytes")?,
            },
        };
        ensure!(values.is_empty(), "Antigravity 配置包含未知字段");
        ensure!(
            config.acp_close < config.session_close,
            "acp-close-seconds 必须小于 session-close-seconds，给会话保存留出时间"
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
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../plugin.json")).unwrap();
        let fields = manifest["settings"].as_array().unwrap();
        let defaults = PluginConfiguration::defaults(PLUGIN).unwrap();
        assert_eq!(fields.len(), defaults.len());
        // Larger ACP results are replaced with an inaccessible file path.
        assert_eq!(Config::defaults().unwrap().page.inline, 10 * 1024);
        for field in fields {
            let id = field["id"].as_str().unwrap();
            let min = field["range"][0].as_u64().unwrap() as usize;
            let max = field["range"][1].as_u64().unwrap() as usize;
            if id == "mcp-inline-bytes" { assert_eq!(max, 10 * 1024); }
            for value in [min.checked_sub(1), Some(max + 1), None] {
                let mut settings = defaults.clone();
                settings.insert(
                    id.to_owned(),
                    value.map(|n| n.to_string()).unwrap_or_default(),
                );
                let error = Config::parse(settings).unwrap_err().to_string();
                assert!(error.contains(id), "{id}: {error}");
            }
        }
        let mut config = defaults.clone();
        config.insert(
            "acp-close-seconds".into(),
            config["session-close-seconds"].clone(),
        );
        assert!(Config::parse(config).is_err());
        let mut config = defaults;
        config.insert("event-queue".into(), "1".into());
        assert!(Config::parse(config).is_err());
    }
}
