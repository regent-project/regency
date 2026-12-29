//! D65: incoming webhooks. Monitoring (Alertmanager, Grafana alerting, any
//! tool posting JSON) says "this alert fires on that host": the hook runs
//! its runbook there. `hook:{id}` documents in `regency_schedules`, written
//! by recorder (`hook.upsert` / `hook.delete` / `hook.called`); api serves
//! `POST /hooks/v1/{id}`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use regent_sdk::runbook::InputValue;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::labels::LabelSelector;

pub const DEFAULT_COOLDOWN_SEC: u64 = 600;
pub const DEFAULT_HOST_FROM: &str = "labels.instance";
/// Calls a hook takes per minute on one api replica.
pub const CALLS_PER_MINUTE: usize = 60;
/// Alerts read from one call.
pub const MAX_ALERTS: usize = 1000;

pub fn hook_doc_id(hook_id: &str) -> String {
    format!("hook:{hook_id}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookFormat {
    /// Alertmanager's webhook, and Grafana's unified alerting (same JSON).
    #[default]
    Alertmanager,
    /// One JSON object; host and values found by JSON pointer.
    Generic,
}

/// An input of the runbook: written in the hook, or read from the alert.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookValue {
    Value(InputValue),
    /// `labels.<name>` / `annotations.<name>` of an alert, or a JSON
    /// pointer (`/a/b`) of a generic payload.
    Field(String),
}

/// Why an alert ran nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IgnoreReason {
    /// The call was not a payload of the hook's format.
    NotUnderstood,
    /// The hook's principal is gone, disabled or unreadable.
    PrincipalRefused,
    /// Nothing at `host_from`.
    NoHost,
    UnknownHost,
    /// A known host the hook's selector does not select.
    OutsideHosts,
    /// The run itself was refused (rights, change freeze, invalid host…).
    RunRefused,
    /// No longer firing.
    Resolved,
}

impl IgnoreReason {
    /// As serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            IgnoreReason::NotUnderstood => "not_understood",
            IgnoreReason::PrincipalRefused => "principal_refused",
            IgnoreReason::NoHost => "no_host",
            IgnoreReason::UnknownHost => "unknown_host",
            IgnoreReason::OutsideHosts => "outside_hosts",
            IgnoreReason::RunRefused => "run_refused",
            IgnoreReason::Resolved => "resolved",
        }
    }
}

/// Hosts kept per reason, the latest first.
const IGNORED_HOSTS: usize = 5;
/// Characters kept of a host or detail coming from outside.
const IGNORED_TEXT: usize = 300;

/// The alerts ignored for one reason.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ignored {
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    /// The latest error.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

impl Ignored {
    fn seen(&mut self, host: &str) {
        if host.is_empty() {
            return;
        }
        let host: String = host.chars().take(IGNORED_TEXT).collect();
        self.hosts.retain(|known| *known != host);
        self.hosts.insert(0, host);
        self.hosts.truncate(IGNORED_HOSTS);
    }

    fn add(&mut self, newer: &Ignored) {
        self.count += newer.count;
        self.last = self.last.max(newer.last);
        for host in newer.hosts.iter().rev() {
            self.seen(host);
        }
        if !newer.detail.is_empty() {
            self.detail = newer.detail.clone();
        }
    }
}

/// The alerts of a call, or of every call, that ran nothing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IgnoredBy(pub BTreeMap<IgnoreReason, Ignored>);

impl IgnoredBy {
    pub fn push(&mut self, reason: IgnoreReason, at: DateTime<Utc>, host: &str, detail: &str) {
        let entry = self.0.entry(reason).or_default();
        entry.count += 1;
        entry.last = Some(at);
        entry.seen(host);
        if !detail.is_empty() {
            entry.detail = detail.chars().take(IGNORED_TEXT).collect();
        }
    }

    pub fn add(&mut self, newer: &IgnoredBy) {
        for (reason, ignored) in &newer.0 {
            self.0.entry(*reason).or_default().add(ignored);
        }
    }

    pub fn count(&self) -> u64 {
        self.0.values().map(|ignored| ignored.count).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What calls did, kept on the hook (best effort, for the UI).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HookStats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_call: Option<DateTime<Utc>>,
    #[serde(default)]
    pub accepted: u64,
    #[serde(default)]
    pub ignored: u64,
    /// Those counted since reasons are kept.
    #[serde(default, skip_serializing_if = "IgnoredBy::is_empty")]
    pub ignored_by: IgnoredBy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookDef {
    pub hook_id: String,
    pub runbook: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, HookValue>,
    #[serde(default)]
    pub format: HookFormat,
    #[serde(default = "default_host_from")]
    pub host_from: String,
    /// Bounds the hosts the hook may touch (`{}` written explicitly for
    /// any host).
    pub selector: LabelSelector,
    #[serde(default = "default_cooldown")]
    pub cooldown_sec: u64,
    /// The principal its runs are made as (who saved it last), re-checked
    /// at every call.
    pub run_as: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_as_groups: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Hex SHA-256 of the bearer token (the token is shown once).
    pub token_hash: String,
    /// Kept by recorder across upserts.
    #[serde(default)]
    pub stats: HookStats,
}

fn default_host_from() -> String {
    DEFAULT_HOST_FROM.to_string()
}

fn default_cooldown() -> u64 {
    DEFAULT_COOLDOWN_SEC
}

fn yes() -> bool {
    true
}

impl HookDef {
    /// Checks shared by api and recorder.
    pub fn validate(&self) -> Result<(), String> {
        if self.hook_id.is_empty()
            || !self
                .hook_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err("hook id: letters, digits, '-', '_' or '.'".to_string());
        }
        if self.runbook.is_empty() {
            return Err("the hook needs a runbook".to_string());
        }
        if self.run_as.is_empty() {
            return Err("run_as is required".to_string());
        }
        if self.token_hash.len() != 64 || !self.token_hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("token_hash: hex SHA-256".to_string());
        }
        if self.cooldown_sec == 0 {
            return Err("cooldown_sec must be above 0".to_string());
        }
        check_field(self.format, &self.host_from).map_err(|e| format!("host_from: {e}"))?;
        for (name, value) in &self.inputs {
            if let HookValue::Field(field) = value {
                check_field(self.format, field).map_err(|e| format!("input {name}: {e}"))?;
            }
        }
        Ok(())
    }

    /// The cooldown window `at` falls in: one run per (hook, host, window).
    pub fn window(&self, at: DateTime<Utc>) -> i64 {
        at.timestamp().div_euclid(self.cooldown_sec.max(1) as i64)
    }

    /// The command id of a host's run in a window: the same for every call
    /// of the window, so its job key is too (D4/D8).
    pub fn command_id(&self, host_id: &str, window: i64) -> String {
        let safe: String = host_id
            .chars()
            .map(|c| if c == ':' { '_' } else { c })
            .collect();
        format!("hook.{}.{window}.{safe}", self.hook_id)
    }

    /// The firing alerts of a call: their hosts and the runbook's inputs.
    pub fn alerts(&self, body: &Value) -> Result<Calls, String> {
        let mut calls = Calls::default();
        let alerts: Vec<&Value> = match self.format {
            HookFormat::Generic => vec![body],
            HookFormat::Alertmanager => body
                .get("alerts")
                .and_then(Value::as_array)
                .ok_or("no `alerts` list: not an Alertmanager / Grafana payload")?
                .iter()
                .take(MAX_ALERTS)
                .collect(),
        };
        for alert in alerts {
            if self.format == HookFormat::Alertmanager
                && alert
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|status| status != "firing")
            {
                calls.resolved += 1;
                continue;
            }
            let Some(host) = read_field(self.format, alert, &self.host_from)
                .and_then(|value| value.as_str().map(host_of))
                .filter(|host| !host.is_empty())
            else {
                calls.without_host += 1;
                continue;
            };
            let mut inputs = BTreeMap::new();
            for (name, value) in &self.inputs {
                let value = match value {
                    HookValue::Value(value) => Some(value.clone()),
                    HookValue::Field(field) => {
                        read_field(self.format, alert, field).and_then(input_of)
                    }
                };
                if let Some(value) = value {
                    inputs.insert(name.clone(), value);
                }
            }
            calls.alerts.push(Alert { host, inputs });
        }
        Ok(calls)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub host: String,
    pub inputs: BTreeMap<String, InputValue>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Calls {
    pub alerts: Vec<Alert>,
    /// Alerts no longer firing (`resolved`).
    pub resolved: usize,
    pub without_host: usize,
}

impl Calls {
    /// The hosts named, each once with its first alert's inputs.
    pub fn by_host(self) -> Vec<Alert> {
        let mut seen = BTreeSet::new();
        self.alerts
            .into_iter()
            .filter(|alert| seen.insert(alert.host.clone()))
            .collect()
    }
}

/// `web-01:9100` → `web-01`; `[::1]:9100` → `::1`; a bare IPv6 stays.
fn host_of(text: &str) -> String {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('[') {
        return rest.split(']').next().unwrap_or_default().to_string();
    }
    match text.rsplit_once(':') {
        Some((host, port))
            if !host.contains(':')
                && !port.is_empty()
                && port.chars().all(|c| c.is_ascii_digit()) =>
        {
            host.to_string()
        }
        _ => text.to_string(),
    }
}

fn check_field(format: HookFormat, field: &str) -> Result<(), String> {
    match format {
        HookFormat::Generic if field.starts_with('/') => Ok(()),
        HookFormat::Generic => Err(format!("`{field}`: a JSON pointer such as /host")),
        HookFormat::Alertmanager => match field.split_once('.') {
            Some(("labels" | "annotations", name)) if !name.is_empty() => Ok(()),
            _ => Err(format!("`{field}`: labels.<name> or annotations.<name>")),
        },
    }
}

fn read_field<'a>(format: HookFormat, alert: &'a Value, field: &str) -> Option<&'a Value> {
    match format {
        HookFormat::Generic => alert.pointer(field),
        HookFormat::Alertmanager => {
            let (part, name) = field.split_once('.')?;
            alert.get(part)?.get(name)
        }
    }
}

fn input_of(value: &Value) -> Option<InputValue> {
    match value {
        Value::Bool(flag) => Some(InputValue::Bool(*flag)),
        Value::Number(number) => number.as_f64().map(InputValue::Number),
        Value::String(text) => Some(InputValue::Text(text.clone())),
        Value::Array(items) => Some(InputValue::List(
            items
                .iter()
                .map(|item| match item {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect(),
        )),
        Value::Null | Value::Object(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn hook(format: HookFormat) -> HookDef {
        HookDef {
            hook_id: "disk-full".into(),
            runbook: "purge-logs".into(),
            inputs: BTreeMap::from([
                (
                    "Days".to_string(),
                    HookValue::Value(InputValue::Number(7.0)),
                ),
                (
                    "Mount".to_string(),
                    HookValue::Field(match format {
                        HookFormat::Alertmanager => "labels.mountpoint".into(),
                        HookFormat::Generic => "/disk/mount".into(),
                    }),
                ),
            ]),
            format,
            host_from: match format {
                HookFormat::Alertmanager => DEFAULT_HOST_FROM.into(),
                HookFormat::Generic => "/host".into(),
            },
            selector: LabelSelector::parse(r#"{role="web"}"#).unwrap(),
            cooldown_sec: 600,
            run_as: "User::\"alice\"".into(),
            run_as_groups: Vec::new(),
            enabled: true,
            description: String::new(),
            token_hash: "a".repeat(64),
            stats: HookStats::default(),
        }
    }

    #[test]
    fn alertmanager_firing_alerts_give_hosts_and_inputs() {
        let hook = hook(HookFormat::Alertmanager);
        hook.validate().unwrap();
        let body = json!({
            "version": "4",
            "status": "firing",
            "alerts": [
                { "status": "firing", "labels": { "instance": "web-01:9100", "mountpoint": "/var" } },
                { "status": "firing", "labels": { "instance": "web-01:9100", "mountpoint": "/" } },
                { "status": "resolved", "labels": { "instance": "web-02:9100" } },
                { "status": "firing", "labels": { "job": "node" } },
                { "status": "firing", "labels": { "instance": "[::1]:9100" } },
            ]
        });
        let calls = hook.alerts(&body).unwrap();
        assert_eq!((calls.resolved, calls.without_host), (1, 1));
        let hosts = calls.by_host();
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].host, "web-01");
        assert_eq!(
            hosts[0].inputs,
            BTreeMap::from([
                ("Days".to_string(), InputValue::Number(7.0)),
                ("Mount".to_string(), InputValue::Text("/var".into())),
            ])
        );
        assert_eq!(hosts[1].host, "::1");
        assert!(hook.alerts(&json!({ "status": "firing" })).is_err());
    }

    #[test]
    fn generic_payloads_use_json_pointers() {
        let hook = hook(HookFormat::Generic);
        hook.validate().unwrap();
        let calls = hook
            .alerts(&json!({ "host": "db-01", "disk": { "mount": "/data" } }))
            .unwrap();
        assert_eq!(calls.alerts[0].host, "db-01");
        assert_eq!(
            calls.alerts[0].inputs["Mount"],
            InputValue::Text("/data".into())
        );
        let mut wrong = hook.clone();
        wrong.host_from = "labels.instance".into();
        assert!(wrong.validate().is_err());
    }

    #[test]
    fn one_run_per_host_and_window() {
        let hook = hook(HookFormat::Alertmanager);
        let at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let window = hook.window(at);
        assert_eq!(window, hook.window(at + chrono::Duration::seconds(199)));
        assert_ne!(window, hook.window(at + chrono::Duration::seconds(600)));
        let id = hook.command_id("web:01", window);
        assert_eq!(id, format!("hook.disk-full.{window}.web_01"));
        assert!(!id.contains(':'));
    }

    #[test]
    fn ids_and_tokens_are_checked() {
        let mut bad = hook(HookFormat::Alertmanager);
        bad.hook_id = "a:b".into();
        assert!(bad.validate().is_err());
        let mut bad = hook(HookFormat::Alertmanager);
        bad.token_hash = "secret".into();
        assert!(bad.validate().is_err());
        let mut bad = hook(HookFormat::Alertmanager);
        bad.inputs
            .insert("X".into(), HookValue::Field("status".into()));
        assert!(bad.validate().is_err());
    }

    #[test]
    fn ignored_alerts_add_up_per_reason() {
        let at = |seconds| DateTime::from_timestamp(seconds, 0).unwrap();
        let mut total = IgnoredBy::default();
        for n in 0..7 {
            let mut call = IgnoredBy::default();
            call.push(
                IgnoreReason::UnknownHost,
                at(n),
                &format!("web-{}", n % 6),
                "",
            );
            call.push(IgnoreReason::Resolved, at(n), "", "");
            total.add(&call);
        }
        assert_eq!(total.count(), 14);
        let unknown = &total.0[&IgnoreReason::UnknownHost];
        assert_eq!((unknown.count, unknown.last), (7, Some(at(6))));
        assert_eq!(
            unknown.hosts,
            ["web-0", "web-5", "web-4", "web-3", "web-2"],
            "the latest first, each once"
        );
        let mut refused = IgnoredBy::default();
        refused.push(IgnoreReason::RunRefused, at(9), "web-1", "change freeze");
        total.add(&refused);
        assert_eq!(total.0[&IgnoreReason::RunRefused].detail, "change freeze");
        let json = serde_json::to_value(&total).unwrap();
        for reason in total.0.keys() {
            assert!(json.get(reason.as_str()).is_some(), "{json}");
        }
        assert_eq!(serde_json::from_value::<IgnoredBy>(json).unwrap(), total);
    }

    #[test]
    fn stats_written_before_reasons_are_read() {
        let stats: HookStats =
            serde_json::from_value(json!({ "accepted": 1, "ignored": 4 })).unwrap();
        assert_eq!(stats.ignored, 4);
        assert!(stats.ignored_by.is_empty());
    }
}
