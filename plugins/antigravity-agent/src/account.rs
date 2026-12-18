use std::{fs, path::PathBuf};

use anyhow::{ensure, Context, Result};
use polaris_core::{ProviderAccount, ProviderProfile};
use polaris_plugin_sdk::llm::models::ConnectedAccount;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{acp, cli, Config};

const NOT_CONNECTED: &str = "请先连接本机 Antigravity 账号";
const STALE: &str = "此登录请求已失效，请重新连接";

/// One local agy login. Only the identity selected by the user is retained.
#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    id: String,
    email: String,
    connected: bool,
}

impl Account {
    pub async fn status(&self, config: &Config) -> ProviderAccount {
        let signed_in = if !self.connected {
            false
        } else {
            match cli::verify(&self.email, config).await {
                Ok(()) => true,
                // A transient network/timeout probe failure does not indicate
                // sign-out or account switching; keep the connected profile
                // usable so tasks can retry instead of appearing logged out.
                Err(err) if cli::transient_failure(&err).is_some() => true,
                Err(_) => false,
            }
        };
        ProviderAccount {
            email: self.email.clone(),
            client_id: "agy".into(),
            signed_in,
            authorized: signed_in,
        }
    }
}

struct PendingAttempt {
    id: Uuid,
    allow_switch: bool,
}

pub struct Registration {
    root: PathBuf,
    account: Option<Account>,
    pending: Option<PendingAttempt>,
}

impl Registration {
    pub fn load(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root)?;
        let path = root.join("connection.json");
        let account = if path.try_exists()? {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            None
        };
        Ok(Self {
            root,
            account,
            pending: None,
        })
    }

    fn save(&mut self, account: Option<Account>) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(&mut file, &account)?;
        file.persist(self.root.join("connection.json"))?;
        self.account = account;
        self.pending = None;
        Ok(())
    }

    pub fn account(&self, id: &str) -> Option<Account> {
        self.account.as_ref().filter(|a| a.id == id).cloned()
    }

    pub fn email(&self, id: &str) -> Result<String> {
        Ok(self
            .account(id)
            .filter(|a| a.connected)
            .context(NOT_CONNECTED)?
            .email)
    }

    pub fn begin(&mut self, id: Option<String>) -> Result<Uuid> {
        self.begin_with_mode(id, false)
    }

    pub fn begin_with_mode(&mut self, id: Option<String>, allow_switch: bool) -> Result<Uuid> {
        let allow_switch = id.is_none() && allow_switch;
        if let Some(id) = id {
            ensure!(self.account(&id).is_some(), NOT_CONNECTED);
        }
        let attempt = Uuid::new_v4();
        self.pending = Some(PendingAttempt {
            id: attempt,
            allow_switch,
        });
        Ok(attempt)
    }

    pub fn check_attempt(&self, id: Uuid) -> Result<()> {
        ensure!(
            self.pending.as_ref().is_some_and(|pending| pending.id == id),
            STALE
        );
        Ok(())
    }

    pub fn cancel_attempt(&mut self, id: Uuid) -> bool {
        if self.pending.as_ref().is_some_and(|pending| pending.id == id) {
            self.pending = None;
            true
        } else {
            false
        }
    }

    pub async fn complete_connect(
        email: String,
        config: &Config,
    ) -> Result<(String, Vec<polaris_core::ModelOption>)> {
        let catalog = acp::models(config).await?;
        cli::verify(&email, config).await?;
        Ok((email, catalog))
    }

    pub fn finish(
        &mut self,
        attempt: Uuid,
        email: String,
        models: Vec<polaris_core::ModelOption>,
    ) -> Result<ConnectedAccount> {
        let allow_switch = match self.pending.as_ref() {
            Some(pending) if pending.id == attempt => pending.allow_switch,
            _ => anyhow::bail!(STALE),
        };
        let default_model = models
            .first()
            .context("Antigravity 没有可用的模型")?
            .id
            .clone();
        let id = if let Some(account) = &self.account {
            if !allow_switch {
                ensure!(
                    account.email == email,
                    "本机 agy 已切换 Google 账号，请先删除旧连接"
                );
            }
            account.id.clone()
        } else {
            format!("antigravity-{}", Uuid::new_v4())
        };
        self.save(Some(Account {
            id: id.clone(),
            email,
            connected: true,
        }))?;
        Ok(ConnectedAccount {
            profile: ProviderProfile {
                id,
                name: "Antigravity".into(),
                protocol: "antigravity".into(),
                endpoint: String::new(),
                model_catalog_url: None,
                default_model,
            },
            models: Some(models),
        })
    }

    pub fn disconnect(&mut self, id: &str, forget: bool) -> Result<bool> {
        let Some(mut account) = self.account(id) else {
            return Ok(false);
        };
        account.connected = false;
        self.save((!forget).then_some(account))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<polaris_core::ModelOption> {
        vec![serde_json::from_value(serde_json::json!({"id":"model","name":"Model"})).unwrap()]
    }

    #[test]
    fn connection_survives_restart_without_rebinding_to_another_account() {
        let data = tempfile::tempdir().unwrap();
        let load = || Registration::load(data.path().to_owned()).unwrap();
        let mut accounts = load();
        let first = accounts.begin(None).unwrap();
        let second = accounts.begin(None).unwrap();
        let original = "owner@example.invalid";
        assert!(accounts.finish(first, original.into(), sample()).is_err());
        let id = accounts
            .finish(second, original.into(), sample())
            .unwrap()
            .profile
            .id;
        assert_eq!(load().email(&id).unwrap(), original);
        let pending = accounts.begin(Some(id.clone())).unwrap();
        accounts.disconnect(&id, false).unwrap();
        assert!(accounts.finish(pending, original.into(), sample()).is_err());
        let reconnect = accounts.begin(Some(id.clone())).unwrap();
        assert!(accounts
            .finish(reconnect, "other@example.invalid".into(), sample())
            .is_err());
        assert!(load().email(&id).is_err());
        accounts.disconnect(&id, true).unwrap();
        assert!(load().account(&id).is_none());
    }

    #[test]
    fn explicit_switch_updates_email_while_preserving_provider_id() {
        let data = tempfile::tempdir().unwrap();
        let load = || Registration::load(data.path().to_owned()).unwrap();
        let mut accounts = load();
        let initial = accounts.begin_with_mode(None, true).unwrap();
        let id = accounts
            .finish(initial, "first@example.invalid".into(), sample())
            .unwrap()
            .profile
            .id;
        assert_eq!(load().email(&id).unwrap(), "first@example.invalid");

        // Switching without a pinned provider_id updates email and reuses the existing profile ID.
        let switch = accounts.begin_with_mode(None, true).unwrap();
        let switched = accounts
            .finish(switch, "second@example.invalid".into(), sample())
            .unwrap();
        assert_eq!(switched.profile.id, id);
        assert_eq!(load().email(&id).unwrap(), "second@example.invalid");

        // Reconnecting a pinned provider_id still forbids rebinding to another email even if allow_switch is passed.
        let pinned = accounts.begin_with_mode(Some(id.clone()), true).unwrap();
        assert!(accounts
            .finish(pinned, "third@example.invalid".into(), sample())
            .is_err());
        assert_eq!(load().email(&id).unwrap(), "second@example.invalid");
    }
}
