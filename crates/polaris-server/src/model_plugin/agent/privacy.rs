//! Final outbound check for every agent role, including recovery transcripts,
//! tool results and evidence opened separately by reviewers and reflection.
use anyhow::{Context, Result};
use polaris_runtime::redact_with_secrets;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub struct Privacy {
    credentials: PathBuf,
    device_token: Arc<str>,
}

impl Privacy {
    pub fn new(home: &Path, token: &str) -> Self {
        Self {
            credentials: home.join("credentials"),
            device_token: token.into(),
        }
    }

    pub(super) async fn load(&self) -> Result<Secrets> {
        // Accounts may be added or rotated during a long assignment.
        let dir = self.credentials.clone();
        let mut registered = tokio::task::spawn_blocking(move || {
            polaris_plugin_sdk::credentials::redaction_values(&dir)
        })
        .await?
        .map_err(anyhow::Error::msg)
        .context("无法读取本地凭据以隐藏敏感信息，已停止发送代理任务内容")?;
        registered.push(self.device_token.to_string());
        Ok(Secrets(registered))
    }
}

pub(super) struct Secrets(Vec<String>);

impl Secrets {
    pub(super) fn clean(&self, text: &mut String) {
        if text.trim_start().starts_with(['{', '[']) {
            if let Ok(mut value) = serde_json::from_str::<Value>(text) {
                self.fields(&mut value);
                *text = value.to_string();
                return;
            }
        }
        *text = redact_with_secrets(text, Some(&self.0));
    }

    fn fields(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = redact_with_secrets(text, Some(&self.0)),
            Value::Array(items) => items.iter_mut().for_each(|item| self.fields(item)),
            Value::Object(fields) => {
                for (key, mut item) in std::mem::take(fields) {
                    if matches!(
                        key.to_ascii_lowercase().as_str(),
                        "token"
                            | "password"
                            | "secret"
                            | "apikey"
                            | "api_key"
                            | "access_token"
                            | "accesstoken"
                            | "refreshtoken"
                            | "refresh_token"
                    ) {
                        item = Value::String("[REDACTED]".into());
                    } else {
                        self.fields(&mut item);
                    }
                    fields.insert(redact_with_secrets(&key, Some(&self.0)), item);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn evidence_preserves_structure_and_tracks_rotated_credentials() {
        let temp = tempfile::tempdir().unwrap();
        let privacy = Privacy::new(temp.path(), "device-123");
        let mut text = "Authorization: Bearer private-token".to_owned();
        privacy.load().await.unwrap().clean(&mut text);
        assert!(!text.contains("private-token"));
        polaris_plugin_sdk::credentials::write_credential(
            &temp.path().join("credentials"),
            "provider",
            "opaque-456",
        )
        .unwrap();
        let mut body = serde_json::json!({"opened_evidence":[
            {"evidence_id":"check:19","stdout":"device-123 opaque-456","exit_code":0},
            {"password":"not-registered","observations":["useful"],"opaque-456":"label"}
        ]})
        .to_string();
        privacy.load().await.unwrap().clean(&mut body);
        assert!(!body.contains("opaque-456"));
        let value = serde_json::from_str::<Value>(&body).unwrap();
        assert_eq!(
            value["opened_evidence"][0]["stdout"],
            "[REDACTED] [REDACTED]"
        );
        assert_eq!(value["opened_evidence"][0]["evidence_id"], "check:19");
        assert_eq!(value["opened_evidence"][0]["exit_code"], 0);
        assert_eq!(value["opened_evidence"][1]["password"], "[REDACTED]");
        assert_eq!(value["opened_evidence"][1]["observations"][0], "useful");
        std::fs::write(temp.path().join("credentials/provider"), "malformed").unwrap();
        assert!(privacy.load().await.is_err());
    }
}
