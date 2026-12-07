//! D38 delivery: events are grouped per subscription over `batch_sec`,
//! then sent to its e-mail addresses (SMTP) and channels (Slack, PagerDuty
//! Events API v2, webhooks). Best effort: a few retries, then logged and
//! counted.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use regencylib::collab::{EventKind, SubscriptionDoc};
use regencylib::config::resolve_secret;
use regencylib::security::Level;
use regencylib::services::notifier::{
    ChannelKind, NotifierSection, SmtpSecurity, check_channel_url,
};
use regent_sdk::secrets::SecretProvidersPool;
use serde_json::json;
use tracing::{info, warn};

use crate::fleet::Event;

/// Lines of one message, at most.
const MAX_LINES: usize = 50;
/// PagerDuty incidents of one batch, at most.
const MAX_PAGES: usize = 20;
const ATTEMPTS: u32 = 3;

/// Events waiting for their batch to close, per subscription.
#[derive(Default)]
pub struct Outbox {
    pending: HashMap<String, (SubscriptionDoc, Vec<Event>, Instant)>,
}

impl Outbox {
    pub fn push(&mut self, subscription: SubscriptionDoc, event: Event) {
        let entry = self
            .pending
            .entry(subscription.subscription_id.clone())
            .or_insert_with(|| (subscription.clone(), Vec::new(), Instant::now()));
        entry.0 = subscription;
        if !entry.1.iter().any(|e| e.key == event.key) {
            entry.1.push(event);
        }
    }

    /// Batches older than `window`.
    pub fn due(&mut self, window: Duration) -> Vec<(SubscriptionDoc, Vec<Event>)> {
        let ids: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, (_, _, first))| first.elapsed() >= window)
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| self.pending.remove(&id))
            .map(|(subscription, events, _)| (subscription, events))
            .collect()
    }
}

struct Channel {
    kind: ChannelKind,
    url: String,
}

pub struct Sender {
    smtp: Option<(AsyncSmtpTransport<Tokio1Executor>, Mailbox)>,
    channels: HashMap<String, Channel>,
    http: reqwest::Client,
    link: String,
    pagerduty_url: String,
}

/// `[regency] 3 events: 2 × Host not compliant, 1 × Job failed`
pub fn subject(events: &[Event]) -> String {
    let mut counts: Vec<(EventKind, usize)> = Vec::new();
    for event in events {
        match counts.iter_mut().find(|(k, _)| *k == event.kind) {
            Some((_, n)) => *n += 1,
            None => counts.push((event.kind, 1)),
        }
    }
    let parts: Vec<String> = counts
        .iter()
        .map(|(kind, n)| format!("{n} × {}", kind.title()))
        .collect();
    format!(
        "[regency] {} event{}: {}",
        events.len(),
        if events.len() == 1 { "" } else { "s" },
        parts.join(", ")
    )
}

impl Sender {
    pub async fn new(
        section: &NotifierSection,
        secrets: &SecretProvidersPool,
        level: Level,
    ) -> anyhow::Result<Self> {
        let smtp = match &section.smtp {
            None => None,
            Some(smtp) => {
                let mut builder = match smtp.security {
                    SmtpSecurity::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&smtp.server)?,
                    SmtpSecurity::Starttls => {
                        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&smtp.server)?
                    }
                    SmtpSecurity::None => {
                        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&smtp.server)
                    }
                };
                if let Some(port) = smtp.port {
                    builder = builder.port(port);
                }
                if let (Some(user), Some(password)) = (&smtp.username, &smtp.password) {
                    let password = resolve_secret(secrets, password).await?;
                    builder = builder.credentials(Credentials::new(user.clone(), password));
                }
                let from: Mailbox = smtp
                    .from
                    .parse()
                    .map_err(|e| anyhow::anyhow!("notifier.smtp.from: {e}"))?;
                Some((builder.build(), from))
            }
        };
        let mut channels = HashMap::new();
        for channel in &section.channels {
            let url = resolve_secret(secrets, &channel.url).await?;
            check_channel_url(level, channel.kind, &url)
                .map_err(|e| anyhow::anyhow!("channel {}: {e}", channel.name))?;
            channels.insert(
                channel.name.clone(),
                Channel {
                    kind: channel.kind,
                    url,
                },
            );
        }
        Ok(Self {
            smtp,
            channels,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()?,
            link: section.link.trim_end_matches('/').to_string(),
            pagerduty_url: "https://events.pagerduty.com/v2/enqueue".to_string(),
        })
    }

    /// What instances advertise (D25): channel names, e-mail available.
    pub fn advertised(&self) -> (String, bool) {
        let mut names: Vec<&str> = self.channels.keys().map(String::as_str).collect();
        names.sort();
        (names.join(","), self.smtp.is_some())
    }

    fn host_link(&self, event: &Event) -> Option<String> {
        if self.link.is_empty() {
            return None;
        }
        Some(match event.kind {
            EventKind::ApprovalRequested => format!("{}/approvals", self.link),
            _ if !event.host_id.is_empty() => {
                format!("{}/hosts/{}", self.link, urlencode(&event.host_id))
            }
            _ => format!("{}/activity", self.link),
        })
    }

    fn lines(&self, events: &[Event]) -> Vec<String> {
        let mut lines: Vec<String> = events
            .iter()
            .take(MAX_LINES)
            .map(|e| match self.host_link(e) {
                Some(link) => format!("• {} — {} <{link}>", e.kind.title(), e.line),
                None => format!("• {} — {}", e.kind.title(), e.line),
            })
            .collect();
        if events.len() > MAX_LINES {
            lines.push(format!("… and {} more", events.len() - MAX_LINES));
        }
        lines
    }

    /// Send one batch to every recipient of its subscription; the errors
    /// of the recipients that failed.
    pub async fn send(&self, subscription: &SubscriptionDoc, events: &[Event]) -> Vec<String> {
        let subject = subject(events);
        let lines = self.lines(events);
        let footer = format!(
            "Subscription \"{}\"{} — change it in regency (Profile → Notifications).",
            subscription.name,
            subscription
                .team
                .as_ref()
                .map(|t| format!(" of team {t}"))
                .unwrap_or_default()
        );
        let mut errors = Vec::new();
        for address in &subscription.delivery.email {
            let body = format!("{}\n\n{footer}\n", lines.join("\n"));
            if let Err(e) = self.email(address, &subject, body).await {
                errors.push(format!("{address}: {e}"));
            }
        }
        for name in &subscription.delivery.channels {
            let Some(channel) = self.channels.get(name) else {
                errors.push(format!(
                    "{name}: no such channel in this notifier's configuration"
                ));
                continue;
            };
            let result = match channel.kind {
                ChannelKind::Slack => {
                    let text = format!("*{subject}*\n{}\n_{footer}_", lines.join("\n"));
                    self.post(&channel.url, &json!({ "text": text })).await
                }
                ChannelKind::Webhook => {
                    let payload = json!({
                        "subscription": {
                            "id": subscription.subscription_id,
                            "name": subscription.name,
                            "team": subscription.team,
                        },
                        "summary": subject,
                        "events": events.iter().map(|e| json!({
                            "kind": e.kind.as_str(),
                            "host_id": e.host_id,
                            "key": e.key,
                            "at": e.at,
                            "text": e.line,
                            "job_id": e.job_id,
                            "link": self.host_link(e),
                        })).collect::<Vec<_>>(),
                    });
                    self.post(&channel.url, &payload).await
                }
                ChannelKind::Pagerduty => {
                    let mut result = Ok(());
                    for event in events.iter().take(MAX_PAGES) {
                        let payload = json!({
                            "routing_key": channel.url,
                            "event_action": "trigger",
                            "dedup_key": event.key,
                            "payload": {
                                "summary": format!("{}: {}", event.kind.title(), event.line),
                                "source": if event.host_id.is_empty() { "regency" } else { event.host_id.as_str() },
                                "severity": event.kind.severity(),
                                "component": "regency",
                                "class": event.kind.as_str(),
                            },
                            "links": self.host_link(event).map(|href| vec![json!({"href": href, "text": "regency"})]).unwrap_or_default(),
                        });
                        if let Err(e) = self.post(&self.pagerduty_url, &payload).await {
                            result = Err(e);
                        }
                    }
                    result
                }
            };
            if let Err(e) = result {
                errors.push(format!("{name}: {e}"));
            }
        }
        if errors.is_empty() {
            info!(
                subscription_id = %subscription.subscription_id,
                events = events.len(),
                "notification sent"
            );
        }
        errors
    }

    async fn email(&self, to: &str, subject: &str, body: String) -> Result<(), String> {
        let Some((transport, from)) = &self.smtp else {
            return Err("e-mail is not configured on the notifier".to_string());
        };
        let to: Mailbox = to.parse().map_err(|e| format!("{e}"))?;
        let message = Message::builder()
            .from(from.clone())
            .to(to)
            .subject(subject)
            .body(body)
            .map_err(|e| e.to_string())?;
        let mut last = String::new();
        for attempt in 0..ATTEMPTS {
            match transport.send(message.clone()).await {
                Ok(_) => return Ok(()),
                Err(e) => {
                    last = e.to_string();
                    warn!(attempt, error = %last, "e-mail not sent, retrying");
                    tokio::time::sleep(Duration::from_secs(2u64.pow(attempt))).await;
                }
            }
        }
        Err(last)
    }

    async fn post(&self, url: &str, payload: &serde_json::Value) -> Result<(), String> {
        let mut last = String::new();
        for attempt in 0..ATTEMPTS {
            match self.http.post(url).json(payload).send().await {
                Ok(response) if response.status().is_success() => return Ok(()),
                // a client error will not get better
                Ok(response) if response.status().is_client_error() => {
                    return Err(format!("HTTP {}", response.status()));
                }
                Ok(response) => last = format!("HTTP {}", response.status()),
                Err(e) => last = e.without_url().to_string(),
            }
            warn!(attempt, error = %last, "notification not delivered, retrying");
            tokio::time::sleep(Duration::from_secs(2u64.pow(attempt))).await;
        }
        Err(last)
    }
}

fn urlencode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: EventKind, key: &str) -> Event {
        Event {
            kind,
            host_id: "web-01".into(),
            hosts: vec!["web-01".into()],
            key: key.into(),
            shard_key: "web-01".into(),
            at: chrono::Utc::now(),
            line: "web-01: non compliant".into(),
            job_id: String::new(),
        }
    }

    #[test]
    fn batches_group_and_dedupe() {
        let subscription: SubscriptionDoc = serde_json::from_value(json!({
            "subscription_id": "s", "name": "n", "owner": "User::\"a\"",
            "events": ["job_failed"], "delivery": {"email": ["a@example.com"]},
            "updated_at": "2026-12-07T00:00:00Z"
        }))
        .unwrap();
        let mut outbox = Outbox::default();
        outbox.push(
            subscription.clone(),
            event(EventKind::HostNonCompliant, "1"),
        );
        outbox.push(
            subscription.clone(),
            event(EventKind::HostNonCompliant, "1"),
        );
        outbox.push(subscription, event(EventKind::JobFailed, "2"));
        assert!(outbox.due(Duration::from_secs(60)).is_empty());
        let due = outbox.due(Duration::ZERO);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].1.len(), 2);
        assert_eq!(
            subject(&due[0].1),
            "[regency] 2 events: 1 × Host not compliant, 1 × Job failed"
        );
    }
}
