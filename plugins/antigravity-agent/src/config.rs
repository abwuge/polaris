//! The manifest owns the defaults. A successful configure replaces one
//! immutable snapshot, never the limits of an in-flight ACP session.
use std::{collections::BTreeMap, time::Duration};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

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

// agy 1.5.29/1.5.30 replace larger text with a file path. Roles cannot open
// those files, so a smaller page is allowed but a larger one is not.
const AGY_TEXT_LIMIT: usize = 10 * 1024;

#[derive(Deserialize)]
struct Manifest {
    settings: Vec<Field>,
}

#[derive(Deserialize)]
struct Field {
    id: String,
    default: String,
}

impl Config {
    pub fn defaults() -> Result<Self> {
        let manifest: Manifest = serde_json::from_str(include_str!("../plugin.json"))?;
        Self::parse(
            manifest
                .settings
                .into_iter()
                .map(|field| (field.id, field.default))
                .collect(),
        )
    }

    pub fn parse(mut values: BTreeMap<String, String>) -> Result<Self> {
        let mut number = |id: &str, min: usize, max: usize| -> Result<usize> {
            values
                .remove(id)
                .and_then(|raw| raw.trim().parse::<usize>().ok())
                .filter(|n| (min..=max).contains(n))
                .with_context(|| format!("{id} 应为 {min}–{max} 之间的整数"))
        };
        let mut seconds = |id: &str| number(id, 1, 86400).map(|n| Duration::from_secs(n as u64));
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
            batch: number("poll-batch", 1, 4096)?,
            events: number("event-queue", 1, 4096)?,
            messages: number("message-queue", 1, 512)?,
            frame_bytes: number("acp-frame-kib", 1, 16384)? * 1024,
            clients: number("mcp-clients", 1, 256)?,
            body_bytes: number("mcp-body-kib", 1, 8192)? * 1024,
            page: PageLimits {
                inline: number("mcp-inline-bytes", 512, AGY_TEXT_LIMIT)?,
                before: number("mcp-before-bytes", 0, AGY_TEXT_LIMIT)?,
                after: number("mcp-after-bytes", 0, AGY_TEXT_LIMIT)?,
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
        let defaults: BTreeMap<String, String> = fields
            .iter()
            .map(|field| {
                (
                    field["id"].as_str().unwrap().to_owned(),
                    field["default"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(fields.len(), defaults.len());
        assert_eq!(Config::defaults().unwrap().page.inline, AGY_TEXT_LIMIT);
        for field in fields {
            let id = field["id"].as_str().unwrap();
            let (min, max) = field["placeholder"]
                .as_str()
                .unwrap()
                .split_once('–')
                .unwrap();
            let min: usize = min.parse().unwrap();
            let max: usize = max.parse().unwrap();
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
