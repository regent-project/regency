//! `/etc/regency/notifier.toml` (D38).

use crate::config::CommonConfig;
use regent_sdk::secrets::SecretReference;
use serde::{Deserialize, Serialize};

use crate::security::{Level, Violations};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    #[serde(flatten)]
    pub common: CommonConfig,
    #[serde(default)]
    pub notifier: NotifierSection,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NotifierSection {
    /// Events are sent by the owner of their host's shard (D3 machinery).
    #[serde(default = "default_shards")]
    pub shards: u32,
    #[serde(default = "default_lock_retry")]
    pub lock_retry_sec: u64,
    /// Events of one notification rule are grouped over this window into one
    /// message (a failed Apply on 500 hosts is one notification).
    #[serde(default = "default_batch")]
    pub batch_sec: u64,
    /// An agent-based host not reporting for this long is offline.
    #[serde(default = "default_offline")]
    pub offline_after_sec: u64,
    /// Public URL of the web client, for links in messages
    /// (`https://regency.example.com`); empty = no links.
    #[serde(default)]
    pub link: String,
    /// E-mail delivery; absent = no e-mail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smtp: Option<SmtpConfig>,
    /// Named channels the notification rules can send to.
    #[serde(default)]
    pub channels: Vec<ChannelConfig>,
}

fn default_shards() -> u32 {
    64
}
fn default_lock_retry() -> u64 {
    5
}
fn default_batch() -> u64 {
    30
}
fn default_offline() -> u64 {
    3600
}

impl Default for NotifierSection {
    fn default() -> Self {
        Self {
            shards: default_shards(),
            lock_retry_sec: default_lock_retry(),
            batch_sec: default_batch(),
            offline_after_sec: default_offline(),
            link: String::new(),
            smtp: None,
            channels: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SmtpSecurity {
    /// Implicit TLS (port 465).
    Tls,
    /// STARTTLS (port 587).
    Starttls,
    /// Clear text (level 0 or 1 only).
    None,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SmtpConfig {
    pub server: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default = "default_smtp_security")]
    pub security: SmtpSecurity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<SecretReference>,
    /// `regency <regency@example.com>`
    pub from: String,
}

fn default_smtp_security() -> SmtpSecurity {
    SmtpSecurity::Starttls
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    /// Slack (or Mattermost, Rocket.Chat…) incoming webhook: `{"text": …}`.
    Slack,
    /// PagerDuty Events API v2 (`url` = its routing key).
    Pagerduty,
    /// Any HTTP endpoint: the events as JSON.
    Webhook,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelConfig {
    /// What users pick, e.g. `ops-slack`.
    pub name: String,
    pub kind: ChannelKind,
    /// The webhook URL (Slack, webhook) or the routing key (PagerDuty): a
    /// secret reference (D9).
    pub url: SecretReference,
}

/// D19 checks of the external level: SMTP credentials (level 1+) and
/// encryption (level 2+); channel URLs are checked when resolved
/// ([`check_channel_url`]).
pub fn external_checks(config: &Config) -> Vec<Result<(), String>> {
    let level = config.common.security.external;
    let mut v = Violations::default();
    if let Some(smtp) = &config.notifier.smtp {
        if level >= Level::Authenticated {
            v.require(
                smtp.username.is_some() && smtp.password.is_some(),
                "notifier.smtp needs username and password",
            );
        }
        if level >= Level::Encrypted {
            v.require(
                smtp.security != SmtpSecurity::None,
                "notifier.smtp.security must be tls or starttls",
            );
        }
    }
    let mut names = std::collections::BTreeSet::new();
    for channel in &config.notifier.channels {
        v.require(
            !channel.name.is_empty() && !channel.name.contains(','),
            format!("invalid channel name {:?}", channel.name),
        );
        v.require(
            names.insert(channel.name.clone()),
            format!("channel {} is defined twice", channel.name),
        );
    }
    vec![v.into_result("external", level)]
}

/// May a resolved channel URL be used at `level` (D19: `https://` from 2)?
pub fn check_channel_url(level: Level, kind: ChannelKind, url: &str) -> Result<(), String> {
    if kind == ChannelKind::Pagerduty {
        return Ok(());
    }
    let scheme = url.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    match scheme.as_deref() {
        Some("https") => Ok(()),
        Some("http") if level < Level::Encrypted => Ok(()),
        Some("http") => Err(format!(
            "security level {level} requires https:// notification channels"
        )),
        _ => Err("a channel URL starts with https://".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_govern_smtp_and_urls() {
        let mut config: Config = toml::from_str(
            r#"
            [notifier.smtp]
            server = "smtp.example.com"
            security = "none"
            from = "regency <regency@example.com>"
            "#,
        )
        .unwrap();
        config.common.security.external = Level::Open;
        assert!(external_checks(&config)[0].is_ok());
        config.common.security.external = Level::Encrypted;
        let error = external_checks(&config)[0].clone().unwrap_err();
        assert!(error.contains("username") && error.contains("starttls"));
        assert!(check_channel_url(Level::Hardened, ChannelKind::Slack, "https://h/x").is_ok());
        assert!(check_channel_url(Level::Encrypted, ChannelKind::Webhook, "http://h/x").is_err());
        assert!(
            check_channel_url(Level::Authenticated, ChannelKind::Webhook, "http://h/x").is_ok()
        );
    }
}
