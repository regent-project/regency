//! D38: collaborative teamwork. Documents of `regency_collab` (never
//! rotated), written by recorder only (D8): comments on hosts, jobs and
//! assignments, saved views of the web client, notification subscriptions
//! (sent by the notifier) and Apply approval requests (change freeze).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::messages::RunCommand;

/// Longest comment, characters.
pub const COMMENT_MAX_CHARS: usize = 4000;
/// Longest saved view query, bytes.
pub const VIEW_QUERY_MAX_BYTES: usize = 4000;
/// How long an approval request waits for a decision.
pub const APPROVAL_TTL_HOURS: i64 = 24;
/// Settings key of the change freeze (`regency_settings`).
pub const CHANGE_FREEZE_KEY: &str = "change_freeze";

pub fn comment_doc_id(id: &str) -> String {
    format!("comment:{id}")
}
pub fn view_doc_id(id: &str) -> String {
    format!("view:{id}")
}
pub fn subscription_doc_id(id: &str) -> String {
    format!("subscription:{id}")
}
/// D39: the latest test message asked for a notification rule.
pub fn subscription_test_doc_id(id: &str) -> String {
    format!("subscription_test:{id}")
}
pub fn approval_doc_id(id: &str) -> String {
    format!("approval:{id}")
}

/// Ids chosen by clients: no `:` or `/` (they end up in document ids and
/// URLs), at most 128 characters.
pub fn check_id(id: &str, what: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!(
            "{what} id must be 1 to 128 letters, digits, '-', '_' or '.'"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- comments

/// What a comment is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CommentTarget {
    Host(String),
    /// A job id (idempotency key).
    Job(String),
    /// `source/name`
    Assignment(String),
}

impl CommentTarget {
    /// `host:web-01`, `job:<key>`, `assignment:src/name`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (kind, id) = text
            .split_once(':')
            .ok_or_else(|| format!("invalid comment target {text:?}"))?;
        if id.is_empty() {
            return Err(format!("invalid comment target {text:?}"));
        }
        match kind {
            "host" => Ok(Self::Host(id.to_string())),
            "job" => Ok(Self::Job(id.to_string())),
            "assignment" if id.contains('/') => Ok(Self::Assignment(id.to_string())),
            _ => Err(format!(
                "a comment target is host:<id>, job:<id> or assignment:<source>/<name>, not {text:?}"
            )),
        }
    }

    pub fn as_string(&self) -> String {
        match self {
            Self::Host(id) => format!("host:{id}"),
            Self::Job(id) => format!("job:{id}"),
            Self::Assignment(id) => format!("assignment:{id}"),
        }
    }
}

/// `comment:{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentDoc {
    #[serde(rename = "type", default = "comment_kind")]
    pub kind: String,
    pub comment_id: String,
    /// [`CommentTarget::as_string`]
    pub target: String,
    /// For a job comment, the job's host (authorization without the job).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host_id: String,
    /// `User::"alice"`
    pub author: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<DateTime<Utc>>,
    pub text: String,
}

fn comment_kind() -> String {
    "comment".to_string()
}

impl CommentDoc {
    pub fn validate(&self) -> Result<(), String> {
        check_id(&self.comment_id, "comment")?;
        CommentTarget::parse(&self.target)?;
        if self.text.trim().is_empty() {
            return Err("a comment needs some text".to_string());
        }
        if self.text.chars().count() > COMMENT_MAX_CHARS {
            return Err(format!(
                "a comment is at most {COMMENT_MAX_CHARS} characters"
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- saved views

/// Who sees a saved view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "group")]
pub enum ViewScope {
    /// Its owner only.
    Private,
    /// Members of a group (a team).
    Group(String),
    Everyone,
}

impl ViewScope {
    /// `private`, `group:<name>`, `everyone`.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "" | "private" => Ok(Self::Private),
            "everyone" => Ok(Self::Everyone),
            other => match other.strip_prefix("group:") {
                Some(group) if !group.trim().is_empty() => Ok(Self::Group(group.to_string())),
                _ => Err(format!(
                    "scope must be private, group:<name> or everyone, not {other:?}"
                )),
            },
        }
    }

    pub fn as_string(&self) -> String {
        match self {
            Self::Private => "private".to_string(),
            Self::Group(group) => format!("group:{group}"),
            Self::Everyone => "everyone".to_string(),
        }
    }

    pub fn is_shared(&self) -> bool {
        !matches!(self, Self::Private)
    }
}

/// `view:{id}`: a named page state of the web client (D38, e.g. the Hosts
/// page's filters).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedView {
    #[serde(rename = "type", default = "view_kind")]
    pub kind: String,
    pub view_id: String,
    pub name: String,
    /// `hosts`, `jobs`, `map`
    pub page: String,
    /// URL query string, without `?`.
    pub query: String,
    pub scope: ViewScope,
    /// `User::"alice"`
    pub owner: String,
    pub updated_at: DateTime<Utc>,
}

fn view_kind() -> String {
    "view".to_string()
}

impl SavedView {
    pub const PAGES: &[&str] = &["hosts", "jobs", "map"];

    pub fn validate(&self) -> Result<(), String> {
        check_id(&self.view_id, "view")?;
        if self.name.trim().is_empty() || self.name.chars().count() > 100 {
            return Err("a view needs a name of at most 100 characters".to_string());
        }
        if !Self::PAGES.contains(&self.page.as_str()) {
            return Err(format!("page must be one of {}", Self::PAGES.join(", ")));
        }
        if self.query.len() > VIEW_QUERY_MAX_BYTES {
            return Err(format!(
                "a view's query is at most {VIEW_QUERY_MAX_BYTES} bytes"
            ));
        }
        Ok(())
    }

    /// Whether `principal` (display form) with `groups` sees it.
    pub fn visible_to(&self, principal: &str, groups: &[String]) -> bool {
        self.owner == principal
            || match &self.scope {
                ViewScope::Private => false,
                ViewScope::Group(group) => groups.contains(group),
                ViewScope::Everyone => true,
            }
    }
}

// ---------------------------------------------------------------- notifications

/// What a subscription is notified of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A job ended `FAILED` / `EXPIRED`, or its report is an error or a
    /// failed remediation.
    JobFailed,
    /// A host's state became non-compliant.
    HostNonCompliant,
    /// A host's state became failed or error.
    HostFailed,
    /// An agent-based host stopped reporting.
    HostOffline,
    /// A self-signed agent certificate awaits approval (D13).
    CertPending,
    /// An Apply started (first job of a run or a schedule's slot).
    ApplyStarted,
    /// An Apply waits for approval (change freeze).
    ApprovalRequested,
    /// D45: Apply paused on a host.
    HostPaused,
    /// D45: a host's pause reached its end (Apply runs again).
    PauseExpired,
    /// D59: a rollout stopped (failures over its threshold, or by someone).
    RolloutStopped,
    /// D59: a rollout waits for Continue.
    RolloutWaiting,
    /// D59: every wave of a rollout ran.
    RolloutCompleted,
    /// D63: an Apply remediated a host.
    HostRemediated,
    /// D63: an attribute was left non-compliant: its remediation limit was
    /// reached.
    RemediationLimitReached,
    /// D63: an attribute was left non-compliant: its runbook runs `From:
    /// Runner` and no runner took part.
    MisconfiguredRemediation,
    /// D39: a test message asked by an admin (never subscribed to).
    Test,
}

impl EventKind {
    pub const ALL: [EventKind; 15] = [
        EventKind::JobFailed,
        EventKind::HostNonCompliant,
        EventKind::HostFailed,
        EventKind::HostOffline,
        EventKind::CertPending,
        EventKind::ApplyStarted,
        EventKind::ApprovalRequested,
        EventKind::HostPaused,
        EventKind::PauseExpired,
        EventKind::RolloutStopped,
        EventKind::RolloutWaiting,
        EventKind::RolloutCompleted,
        EventKind::HostRemediated,
        EventKind::RemediationLimitReached,
        EventKind::MisconfiguredRemediation,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::JobFailed => "job_failed",
            EventKind::HostNonCompliant => "host_non_compliant",
            EventKind::HostFailed => "host_failed",
            EventKind::HostOffline => "host_offline",
            EventKind::CertPending => "cert_pending",
            EventKind::ApplyStarted => "apply_started",
            EventKind::ApprovalRequested => "approval_requested",
            EventKind::HostPaused => "host_paused",
            EventKind::PauseExpired => "pause_expired",
            EventKind::RolloutStopped => "rollout_stopped",
            EventKind::RolloutWaiting => "rollout_waiting",
            EventKind::RolloutCompleted => "rollout_completed",
            EventKind::HostRemediated => "host_remediated",
            EventKind::RemediationLimitReached => "remediation_limit_reached",
            EventKind::MisconfiguredRemediation => "misconfigured_remediation",
            EventKind::Test => "test",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == text)
    }

    /// e.g. "Job failed".
    pub fn title(self) -> &'static str {
        match self {
            EventKind::JobFailed => "Job failed",
            EventKind::HostNonCompliant => "Host not compliant",
            EventKind::HostFailed => "Host failed",
            EventKind::HostOffline => "Agent not reporting",
            EventKind::CertPending => "Certificate pending approval",
            EventKind::ApplyStarted => "Apply started",
            EventKind::ApprovalRequested => "Apply awaiting approval",
            EventKind::HostPaused => "Apply paused on a host",
            EventKind::PauseExpired => "Host pause expired",
            EventKind::RolloutStopped => "Rollout stopped",
            EventKind::RolloutWaiting => "Rollout waiting for Continue",
            EventKind::RolloutCompleted => "Rollout completed",
            EventKind::HostRemediated => "Host remediated",
            EventKind::RemediationLimitReached => "Remediation limit reached",
            EventKind::MisconfiguredRemediation => "Runbook needs a runner",
            EventKind::Test => "Test message",
        }
    }

    /// PagerDuty-like severity.
    pub fn severity(self) -> &'static str {
        match self {
            EventKind::JobFailed
            | EventKind::HostFailed
            | EventKind::HostOffline
            | EventKind::RolloutStopped => "error",
            EventKind::HostNonCompliant
            | EventKind::RemediationLimitReached
            | EventKind::MisconfiguredRemediation
            | EventKind::CertPending
            | EventKind::PauseExpired
            | EventKind::RolloutWaiting => "warning",
            EventKind::ApplyStarted
            | EventKind::ApprovalRequested
            | EventKind::HostPaused
            | EventKind::RolloutCompleted
            | EventKind::HostRemediated
            | EventKind::Test => "info",
        }
    }
}

/// Where a subscription's notifications go: e-mail addresses (the notifier's
/// SMTP server) and channels named in the notifier's configuration (Slack,
/// PagerDuty, webhooks: their URLs and keys stay secret references there,
/// D9).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub email: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
}

/// `subscription:{id}`: a fleet-wide notification rule, managed by holders
/// of `notification.manage` (not tied to anyone's account or rights).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionDoc {
    #[serde(rename = "type", default = "subscription_kind")]
    pub kind: String,
    pub subscription_id: String,
    pub name: String,
    /// `User::"alice"`: who saved it last.
    pub updated_by: String,
    pub events: BTreeSet<EventKind>,
    /// Hosts whose labels match (D26 text form); `None` = every host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// Hosts selected by one of these assignments (`source/name`); empty =
    /// no such restriction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignments: Vec<String>,
    /// D65: `host_remediated` only when one of these attributes (by
    /// `Name`) was remediated; empty = any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<String>,
    pub delivery: Delivery,
    #[serde(default = "enabled")]
    pub enabled: bool,
    pub updated_at: DateTime<Utc>,
}

fn subscription_kind() -> String {
    "subscription".to_string()
}
fn enabled() -> bool {
    true
}

impl SubscriptionDoc {
    pub fn validate(&self) -> Result<(), String> {
        check_id(&self.subscription_id, "subscription")?;
        if self.name.trim().is_empty() || self.name.chars().count() > 100 {
            return Err("a subscription needs a name of at most 100 characters".to_string());
        }
        if self.events.is_empty() {
            return Err("choose at least one event".to_string());
        }
        if self.delivery.email.is_empty() && self.delivery.channels.is_empty() {
            return Err("choose at least one e-mail address or channel".to_string());
        }
        for address in &self.delivery.email {
            let valid = address
                .split_once('@')
                .is_some_and(|(user, domain)| !user.is_empty() && domain.contains('.'))
                && !address.contains(char::is_whitespace)
                && !address.contains(['<', '>', ',', ';']);
            if !valid {
                return Err(format!("invalid e-mail address {address:?}"));
            }
        }
        if self.delivery.email.len() + self.delivery.channels.len() > 20 {
            return Err("at most 20 recipients per subscription".to_string());
        }
        if let Some(selector) = &self.selector {
            crate::labels::LabelSelector::parse(selector)?;
        }
        Ok(())
    }
}

/// `subscription_test:{id}`: D39, a test message to send through a rule
/// (rewritten at each request; the notifier sends it when it sees it live).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionTest {
    #[serde(rename = "type", default = "subscription_test_kind")]
    pub kind: String,
    pub subscription_id: String,
    pub requested_by: String,
    pub at: DateTime<Utc>,
    pub command_id: String,
}

fn subscription_test_kind() -> String {
    "subscription_test".to_string()
}

// ---------------------------------------------------------------- approvals

/// The change freeze (settings key [`CHANGE_FREEZE_KEY`]): while it holds,
/// an Apply asked through api waits for someone else's approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeFreeze {
    pub reason: String,
    /// Unix seconds; `None`: until lifted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub since: i64,
}

impl ChangeFreeze {
    /// The settings value: `null` (or absent) = no freeze.
    pub fn from_value(value: Option<&serde_json::Value>) -> Option<Self> {
        value
            .filter(|v| !v.is_null())
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    pub fn active_at(&self, now: DateTime<Utc>) -> bool {
        self.until.is_none_or(|until| now.timestamp() < until)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.reason.trim().is_empty() || self.reason.chars().count() > 500 {
            return Err("a change freeze needs a reason of at most 500 characters".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
    /// Taken back by its requester.
    Withdrawn,
}

impl ApprovalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalStatus::Pending => "pending",
            ApprovalStatus::Approved => "approved",
            ApprovalStatus::Rejected => "rejected",
            ApprovalStatus::Withdrawn => "withdrawn",
        }
    }
}

/// A decision on an approval request (`approval.decide`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDecision {
    pub status: ApprovalStatus,
    pub by: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// `approval:{id}` (id = the run's command id): an Apply asked during a
/// change freeze. Approving it publishes the run with that command id, so
/// its jobs keep their keys (D10).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalDoc {
    #[serde(rename = "type", default = "approval_kind")]
    pub kind: String,
    pub approval_id: String,
    pub requested_by: String,
    pub requested_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub run: RunCommand,
    /// What the run does, for people (`apply: assignments web`).
    pub summary: String,
    /// Hosts resolved when asked.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Why the requester needs it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// The freeze's reason when asked.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub freeze_reason: String,
    pub status: ApprovalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ApprovalDecision>,
    /// D44: the requester's change reference, carried by the approved run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
}

fn approval_kind() -> String {
    "approval".to_string()
}

impl ApprovalDoc {
    pub fn is_open_at(&self, now: DateTime<Utc>) -> bool {
        self.status == ApprovalStatus::Pending && now < self.expires_at
    }

    /// Apply a decision: only a pending request changes, once (the first
    /// decision wins; a late one is refused).
    pub fn decide(&mut self, decision: ApprovalDecision) -> Result<(), String> {
        if self.status != ApprovalStatus::Pending {
            return Err(format!("already {}", self.status.as_str()));
        }
        if decision.status == ApprovalStatus::Pending {
            return Err("a decision approves, rejects or withdraws".to_string());
        }
        if decision.status == ApprovalStatus::Withdrawn && decision.by != self.requested_by {
            return Err("only its requester withdraws a request".to_string());
        }
        if decision.status != ApprovalStatus::Withdrawn && decision.by == self.requested_by {
            return Err("a request is decided by someone else (four eyes)".to_string());
        }
        self.status = decision.status;
        self.decision = Some(decision);
        Ok(())
    }
}

// ---------------------------------------------------------------- activity

/// Audit actions shown in the activity stream (what people do to the
/// fleet): runs, cancellations, schedules, catalog changes, hosts,
/// comments, approvals, the change freeze. Logins, accounts, policies and
/// configuration stay in the audit log only.
pub fn is_activity(action: &str, target: &str) -> bool {
    matches!(
        action,
        "run"
            | "cancel"
            | "source.refresh"
            | "host.delete"
            | "host.approve_cert"
            | "host.reset_remediations"
    ) || ["schedule.", "catalog.", "comment.", "approval."]
        .iter()
        .any(|prefix| action.starts_with(prefix))
        || (action == "settings.set" && target == CHANGE_FREEZE_KEY)
}

/// Job counts of a run, by lifecycle state (D7).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCounts {
    pub states: BTreeMap<String, u32>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selector::HostSelector;
    use regent_sdk::task::Mode;

    #[test]
    fn targets_scopes_and_events_round_trip() {
        for text in ["host:web-01", "job:run:1:web-01", "assignment:s/web"] {
            assert_eq!(CommentTarget::parse(text).unwrap().as_string(), text);
        }
        assert!(CommentTarget::parse("assignment:web").is_err());
        assert!(CommentTarget::parse("hostweb").is_err());
        for text in ["private", "group:ops", "everyone"] {
            assert_eq!(ViewScope::parse(text).unwrap().as_string(), text);
        }
        assert!(ViewScope::parse("group:").is_err());
        for kind in EventKind::ALL {
            assert_eq!(EventKind::parse(kind.as_str()), Some(kind));
        }
    }

    #[test]
    fn views_are_seen_by_their_audience() {
        let view = |scope| SavedView {
            kind: "view".into(),
            view_id: "v1".into(),
            name: "prod".into(),
            page: "hosts".into(),
            query: "state=failed".into(),
            scope,
            owner: "User::\"alice\"".into(),
            updated_at: Utc::now(),
        };
        let ops = vec!["ops".to_string()];
        assert!(view(ViewScope::Private).visible_to("User::\"alice\"", &[]));
        assert!(!view(ViewScope::Private).visible_to("User::\"bob\"", &ops));
        assert!(view(ViewScope::Group("ops".into())).visible_to("User::\"bob\"", &ops));
        assert!(!view(ViewScope::Group("ops".into())).visible_to("User::\"bob\"", &[]));
        assert!(view(ViewScope::Everyone).visible_to("User::\"bob\"", &[]));
        assert!(view(ViewScope::Private).validate().is_ok());
    }

    #[test]
    fn approvals_need_four_eyes_and_one_decision() {
        let mut doc = ApprovalDoc {
            kind: "approval".into(),
            approval_id: "a".into(),
            requested_by: "User::\"alice\"".into(),
            requested_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::hours(1),
            run: RunCommand {
                selector: HostSelector::default(),
                ad_hoc: None,
                mode: Mode::Apply,
                pool: None,
                repl: None,
                ignore_pause: false,
                waves: None,
                author_groups: Vec::new(),
                runbook: None,
                runbooks: Vec::new(),
                runbook_versions: Vec::new(),
            },
            summary: String::new(),
            hosts: Vec::new(),
            reason: String::new(),
            freeze_reason: String::new(),
            status: ApprovalStatus::Pending,
            decision: None,
            ticket: None,
        };
        let decision = |status, by: &str| ApprovalDecision {
            status,
            by: by.to_string(),
            at: Utc::now(),
            note: String::new(),
        };
        assert!(doc.is_open_at(Utc::now()));
        assert!(
            doc.decide(decision(ApprovalStatus::Approved, "User::\"alice\""))
                .is_err()
        );
        assert!(
            doc.decide(decision(ApprovalStatus::Withdrawn, "User::\"bob\""))
                .is_err()
        );
        doc.decide(decision(ApprovalStatus::Approved, "User::\"bob\""))
            .unwrap();
        assert_eq!(doc.status, ApprovalStatus::Approved);
        assert!(
            doc.decide(decision(ApprovalStatus::Rejected, "User::\"carol\""))
                .is_err()
        );
        assert!(!doc.is_open_at(Utc::now()));
    }

    #[test]
    fn freezes_end_when_they_say() {
        let freeze = ChangeFreeze {
            reason: "release".into(),
            until: Some(Utc::now().timestamp() + 60),
            by: String::new(),
            since: 0,
        };
        assert!(freeze.active_at(Utc::now()));
        assert!(!freeze.active_at(Utc::now() + chrono::Duration::seconds(120)));
        assert_eq!(
            ChangeFreeze::from_value(Some(&serde_json::Value::Null)),
            None
        );
        let value = serde_json::to_value(&freeze).unwrap();
        assert_eq!(ChangeFreeze::from_value(Some(&value)), Some(freeze));
    }

    #[test]
    fn activity_keeps_fleet_actions() {
        assert!(is_activity("run", "apply: hosts a"));
        assert!(is_activity("comment.upsert", "host:a"));
        assert!(is_activity("settings.set", CHANGE_FREEZE_KEY));
        assert!(!is_activity("settings.set", "retention_months"));
        assert!(!is_activity("login", ""));
        assert!(!is_activity("user.upsert", "bob"));
    }
}
