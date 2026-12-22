//! What the notifier follows (`_changes` of `regency_state`, the catalog,
//! the host pauses of `regency_schedules`, `regency_collab` and the jobs
//! databases) and the events it detects in it (D38). Pure logic: no I/O.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use chrono::{DateTime, Utc};
use regencylib::collab::{ApprovalDoc, ApprovalStatus, EventKind, SubscriptionDoc};
use regencylib::labels::{HostLabels, LabelSelector};
use regencylib::messages::JobState;
use regencylib::model::{
    AssignmentDef, CatalogBody, CatalogItem, HostDef, HostDoc, HostPause, JobDoc,
};
use regencylib::rollout::{RolloutDoc, RolloutState};
use regencylib::selector::assignments_of;
use regent_sdk::task::Mode;

/// Remembered keys of sent events (job ids, Apply origins), at most.
const REMEMBERED: usize = 100_000;

/// Something a subscription may be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub kind: EventKind,
    /// The host it is about (an approval's first host).
    pub host_id: String,
    /// Hosts an approval request concerns (filtering).
    pub hosts: Vec<String>,
    /// Unique per event (PagerDuty `dedup_key`, deduplication).
    pub key: String,
    /// What decides the shard that sends it.
    pub shard_key: String,
    pub at: DateTime<Utc>,
    /// One line for people.
    pub line: String,
    /// The job, origin or approval, for links.
    pub job_id: String,
    /// D65: `host_remediated`: the attributes remediated (rule filter).
    pub attributes: Vec<String>,
}

/// Bounded set of keys, oldest forgotten first.
#[derive(Default)]
struct Remembered {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl Remembered {
    /// `true` the first time.
    fn insert(&mut self, key: String) -> bool {
        if !self.set.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        while self.order.len() > REMEMBERED {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

#[derive(Default)]
pub struct Fleet {
    pub hosts: HashMap<String, HostDoc>,
    items: HashMap<String, CatalogItem>,
    hostdefs: Vec<HostDef>,
    assignment_defs: Vec<AssignmentDef>,
    catalog_dirty: bool,
    pub subscriptions: HashMap<String, SubscriptionDoc>,
    approvals: HashMap<String, ApprovalStatus>,
    sent_jobs: Remembered,
    sent_applies: Remembered,
    /// host → `last_seen` it was reported offline at
    offline: HashMap<String, DateTime<Utc>>,
    /// D45: host id → pause
    pauses: HashMap<String, HostPause>,
    sent_expiries: Remembered,
}

/// D45: how late an expired pause is still told (a notifier started after
/// it does not tell old ones).
const EXPIRY_GRACE_MINUTES: i64 = 5;

fn compliance_kind(compliance: &str) -> Option<EventKind> {
    match compliance {
        "non_compliant" => Some(EventKind::HostNonCompliant),
        "failed" | "error" => Some(EventKind::HostFailed),
        _ => None,
    }
}

impl Fleet {
    // ------------------------------------------------------------ feeds

    pub fn set_catalog_item(&mut self, id: &str, item: Option<CatalogItem>) {
        self.items.remove(id);
        if let Some(item) = item {
            self.items.insert(id.to_string(), item);
        }
        self.catalog_dirty = true;
    }

    /// D58: merges collected labels again (their state keys go stale with
    /// time) when the catalog has some.
    pub fn refresh_collected(&mut self) {
        if self
            .items
            .values()
            .any(|i| matches!(i.body, CatalogBody::CollectorStatus(_)))
        {
            self.catalog_dirty = true;
            self.catalog_applied();
        }
    }

    /// After a batch of catalog changes.
    pub fn catalog_applied(&mut self) {
        if !self.catalog_dirty {
            return;
        }
        self.catalog_dirty = false;
        // D58: with the labels workload managers give them
        self.hostdefs =
            regencylib::wlm::hostdefs(self.items.values(), chrono::Utc::now().timestamp());
        self.assignment_defs = self
            .items
            .values()
            .filter_map(|i| match &i.body {
                CatalogBody::Assignment(d) => Some(d.clone()),
                _ => None,
            })
            .collect();
    }

    /// D39: a test message asked for a rule, seen live (not at catch-up:
    /// a restart never sends old tests again).
    pub fn test_requested(
        &self,
        test: Option<regencylib::collab::SubscriptionTest>,
        live: bool,
    ) -> Vec<Event> {
        let Some(test) = test.filter(|_| live) else {
            return Vec::new();
        };
        let name = self
            .subscriptions
            .get(&test.subscription_id)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        vec![Event {
            kind: EventKind::Test,
            host_id: String::new(),
            hosts: Vec::new(),
            key: test.command_id.clone(),
            shard_key: test.subscription_id.clone(),
            at: test.at,
            line: format!(
                "Test message for the rule \"{name}\", asked by {}: delivery works.",
                principal_name(&test.requested_by)
            ),
            job_id: String::new(),
            attributes: Vec::new(),
        }]
    }

    pub fn set_subscription(&mut self, id: &str, doc: Option<SubscriptionDoc>) {
        self.subscriptions.remove(id);
        if let Some(doc) = doc {
            self.subscriptions.insert(id.to_string(), doc);
        }
    }

    /// A host document changed; events only when `live` (not while
    /// catching up at start).
    pub fn host_changed(&mut self, host_id: &str, doc: Option<HostDoc>, live: bool) -> Vec<Event> {
        let Some(doc) = doc else {
            self.hosts.remove(host_id);
            self.offline.remove(host_id);
            return Vec::new();
        };
        let before = self.hosts.insert(host_id.to_string(), doc.clone());
        if !live {
            return Vec::new();
        }
        let mut events = Vec::new();
        let at = doc.state_at.unwrap_or(doc.last_seen);
        let previous = before.as_ref().map(|b| b.state.compliance.as_str());
        if let Some(kind) = compliance_kind(&doc.state.compliance)
            && previous.and_then(compliance_kind) != Some(kind)
            && !doc.state_cleared
        {
            let detail = match &doc.state.error {
                Some(error) => format!(": {error}"),
                None if !doc.state.items.is_empty() => {
                    format!(" ({} item(s))", doc.state.items.len())
                }
                None => String::new(),
            };
            events.push(Event {
                kind,
                host_id: host_id.to_string(),
                hosts: vec![host_id.to_string()],
                key: format!("{}:{host_id}:{}", kind.as_str(), at.timestamp()),
                shard_key: host_id.to_string(),
                at,
                line: format!(
                    "{host_id}: {}{detail}",
                    doc.state.compliance.replace('_', " ")
                ),
                job_id: String::new(),
                attributes: Vec::new(),
            });
        }
        let known: BTreeSet<&String> = before
            .as_ref()
            .map(|b| b.certs.pending.iter().collect())
            .unwrap_or_default();
        for fingerprint in doc.certs.pending.iter().filter(|f| !known.contains(f)) {
            events.push(Event {
                kind: EventKind::CertPending,
                host_id: host_id.to_string(),
                hosts: vec![host_id.to_string()],
                key: format!("cert:{host_id}:{fingerprint}"),
                shard_key: host_id.to_string(),
                at: Utc::now(),
                line: format!("{host_id}: certificate {fingerprint} awaits approval"),
                job_id: String::new(),
                attributes: Vec::new(),
            });
        }
        // a host reporting again is online again
        if before.is_some_and(|b| b.last_seen < doc.last_seen) {
            self.offline.remove(host_id);
        }
        events
    }

    /// A job document changed (feeds started at "now": always live).
    pub fn job_changed(&mut self, job: &JobDoc) -> Vec<Event> {
        if job.repl.is_some() {
            return Vec::new();
        }
        let mut events = Vec::new();
        let failed = match job.state {
            JobState::Failed | JobState::Expired => Some(job.state.as_str().to_lowercase()),
            JobState::Completed => job
                .result
                .as_ref()
                .filter(|r| r.compliance == "error" || r.compliance == "failed")
                .map(|r| match &r.error {
                    Some(error) => format!("{}: {error}", r.compliance),
                    None => r.compliance.clone(),
                }),
            _ => None,
        };
        if let Some(why) = failed
            && self.sent_jobs.insert(format!("failed:{}", job.job_id))
        {
            let mode = if job.mode == Mode::Apply {
                "Apply"
            } else {
                "Assess"
            };
            events.push(Event {
                kind: EventKind::JobFailed,
                host_id: job.host_id.clone(),
                hosts: vec![job.host_id.clone()],
                key: format!("job_failed:{}", job.job_id),
                shard_key: job.host_id.clone(),
                at: Utc::now(),
                line: format!("{}: {mode} job {why}", job.host_id),
                job_id: job.job_id.clone(),
                attributes: Vec::new(),
            });
        }
        if let Some(result) = &job.result {
            let notes = &result.notes;
            let mut per_job = |kind: EventKind, line: String, attributes: Vec<String>| {
                if self
                    .sent_jobs
                    .insert(format!("{}:{}", kind.as_str(), job.job_id))
                {
                    events.push(Event {
                        kind,
                        host_id: job.host_id.clone(),
                        hosts: vec![job.host_id.clone()],
                        key: format!("{}:{}", kind.as_str(), job.job_id),
                        shard_key: job.host_id.clone(),
                        at: Utc::now(),
                        line,
                        job_id: job.job_id.clone(),
                        attributes,
                    });
                }
            };
            if result.compliance == "remediated" {
                let how = match &notes.runbook {
                    Some(runbook) => format!(" ({runbook})"),
                    None if !notes.runbooks.is_empty() => {
                        format!(" (by runbook: {})", notes.runbooks.join(", "))
                    }
                    None => String::new(),
                };
                per_job(
                    EventKind::HostRemediated,
                    format!("{}: remediated{how}", job.host_id),
                    notes.remediated.clone(),
                );
            }
            if !notes.limit_reached.is_empty() {
                per_job(
                    EventKind::RemediationLimitReached,
                    format!(
                        "{}: remediation limit reached, not remediated: {}",
                        job.host_id,
                        notes.limit_reached.join(", ")
                    ),
                    Vec::new(),
                );
            }
            if !notes.refused.is_empty() {
                per_job(
                    EventKind::MisconfiguredRemediation,
                    format!(
                        "{}: runbook needs a runner, not remediated: {}",
                        job.host_id,
                        notes.refused.join(", ")
                    ),
                    Vec::new(),
                );
            }
        }
        if job.mode == Mode::Apply && job.state == JobState::Running {
            // one per origin and host here; subscriptions dedupe per origin
            events.push(Event {
                kind: EventKind::ApplyStarted,
                host_id: job.host_id.clone(),
                hosts: vec![job.host_id.clone()],
                key: format!("apply_started:{}", job.origin),
                shard_key: job.origin.clone(),
                at: Utc::now(),
                line: format!(
                    "Apply started (origin {}), first on {}",
                    job.origin, job.host_id
                ),
                job_id: job.job_id.clone(),
                attributes: Vec::new(),
            });
        }
        events
    }

    /// D59: a rollout reached a state people are told about.
    pub fn rollout_changed(&mut self, doc: &RolloutDoc) -> Vec<Event> {
        let kind = match doc.state {
            RolloutState::Stopped => EventKind::RolloutStopped,
            RolloutState::Waiting => EventKind::RolloutWaiting,
            RolloutState::Completed => EventKind::RolloutCompleted,
            RolloutState::Running | RolloutState::Paused => return Vec::new(),
        };
        let key = format!("{}:{}:{}", kind.as_str(), doc.rollout_id, doc.waves.len());
        if !self.sent_jobs.insert(key.clone()) {
            return Vec::new();
        }
        let planned = doc.planned_waves().len();
        let reason = if doc.reason.is_empty() {
            String::new()
        } else {
            format!(": {}", doc.reason)
        };
        vec![Event {
            kind,
            host_id: doc.hosts.first().cloned().unwrap_or_default(),
            hosts: doc.hosts.clone(),
            key,
            shard_key: doc.origin.clone(),
            at: doc.updated_at.unwrap_or_else(Utc::now),
            line: format!(
                "Rollout {} by {} ({} host(s), wave {} of {}) {}{reason}",
                doc.rollout_id,
                principal_name(&doc.author),
                doc.hosts.len(),
                doc.waves.len(),
                planned,
                doc.state.as_str().to_lowercase(),
            ),
            job_id: doc.rollout_id.clone(),
            attributes: Vec::new(),
        }]
    }

    /// An approval request appeared or changed.
    pub fn approval_changed(
        &mut self,
        id: &str,
        doc: Option<ApprovalDoc>,
        live: bool,
    ) -> Vec<Event> {
        let Some(doc) = doc else {
            self.approvals.remove(id);
            return Vec::new();
        };
        let before = self.approvals.insert(id.to_string(), doc.status);
        if !live || before.is_some() || doc.status != ApprovalStatus::Pending {
            return Vec::new();
        }
        vec![Event {
            kind: EventKind::ApprovalRequested,
            host_id: doc.hosts.first().cloned().unwrap_or_default(),
            hosts: doc.hosts.clone(),
            key: format!("approval:{id}"),
            shard_key: id.to_string(),
            at: doc.requested_at,
            line: format!(
                "{} asks to {} ({} host(s)){}",
                principal_name(&doc.requested_by),
                doc.summary,
                doc.hosts.len(),
                if doc.reason.is_empty() {
                    String::new()
                } else {
                    format!(": {}", doc.reason)
                }
            ),
            job_id: id.to_string(),
            attributes: Vec::new(),
        }]
    }

    /// D45: a pause set (told when `live`) or removed.
    pub fn pause_changed(
        &mut self,
        host_id: &str,
        doc: Option<HostPause>,
        live: bool,
    ) -> Vec<Event> {
        let Some(pause) = doc else {
            self.pauses.remove(host_id);
            return Vec::new();
        };
        let before = self.pauses.insert(host_id.to_string(), pause.clone());
        if !live || before.is_some_and(|b| b.since == pause.since) {
            return Vec::new();
        }
        let until = match pause.until {
            Some(until) => format!(" until {}", until.format("%Y-%m-%d %H:%M UTC")),
            None => " until resumed".to_string(),
        };
        vec![Event {
            kind: EventKind::HostPaused,
            host_id: host_id.to_string(),
            hosts: vec![host_id.to_string()],
            key: format!("host_paused:{host_id}:{}", pause.since.timestamp()),
            shard_key: host_id.to_string(),
            at: pause.since,
            line: format!(
                "{host_id}: Apply paused by {}{until}: {}",
                principal_name(&pause.by),
                pause.reason
            ),
            job_id: String::new(),
            attributes: Vec::new(),
        }]
    }

    /// D45: pauses whose end just passed (once each).
    pub fn pause_scan(&mut self, now: DateTime<Utc>) -> Vec<Event> {
        let mut events = Vec::new();
        for (host_id, pause) in &self.pauses {
            let Some(until) = pause.until else {
                continue;
            };
            if until > now || now - until > chrono::Duration::minutes(EXPIRY_GRACE_MINUTES) {
                continue;
            }
            let key = format!("pause_expired:{host_id}:{}", until.timestamp());
            if !self.sent_expiries.insert(key.clone()) {
                continue;
            }
            events.push(Event {
                kind: EventKind::PauseExpired,
                host_id: host_id.clone(),
                hosts: vec![host_id.clone()],
                key,
                shard_key: host_id.clone(),
                at: until,
                line: format!(
                    "{host_id}: pause by {} ended, scheduled Applies run again (it was: {})",
                    principal_name(&pause.by),
                    pause.reason
                ),
                job_id: String::new(),
                attributes: Vec::new(),
            });
        }
        events
    }

    /// Agent-based hosts silent for `after` (once per silence).
    pub fn offline_scan(&mut self, now: DateTime<Utc>, after: chrono::Duration) -> Vec<Event> {
        let mut events = Vec::new();
        for (host_id, doc) in &self.hosts {
            if doc.agent.is_none() || now - doc.last_seen < after {
                continue;
            }
            if self.offline.get(host_id) == Some(&doc.last_seen) {
                continue;
            }
            self.offline.insert(host_id.clone(), doc.last_seen);
            events.push(Event {
                kind: EventKind::HostOffline,
                host_id: host_id.clone(),
                hosts: vec![host_id.clone()],
                key: format!("offline:{host_id}:{}", doc.last_seen.timestamp()),
                shard_key: host_id.clone(),
                at: now,
                line: format!(
                    "{host_id}: agent silent since {}",
                    doc.last_seen.format("%Y-%m-%d %H:%M UTC")
                ),
                job_id: String::new(),
                attributes: Vec::new(),
            });
        }
        events
    }

    // ------------------------------------------------------------ matching

    /// A host's labels: its definitions', plus its agent's (definitions
    /// win, D28).
    fn labels_of(&self, host_id: &str) -> HostLabels {
        let defs: Vec<&HostDef> = self
            .hostdefs
            .iter()
            .filter(|d| d.host_id == host_id)
            .collect();
        let agent = self.hosts.get(host_id).and_then(|h| h.agent.as_ref());
        let mut labels: BTreeMap<String, String> =
            agent.map(|a| a.labels.clone()).unwrap_or_default();
        labels.extend(defs.iter().flat_map(|d| d.labels.clone()));
        let mut sources: Vec<&str> = defs.iter().map(|d| d.source_id.as_str()).collect();
        if let Some(agent) = agent {
            sources.push(agent.agent.as_str());
        }
        let engine = match (defs.first(), agent) {
            (Some(def), _) => def.engine.as_str(),
            (None, Some(agent)) => agent.engine.as_str(),
            (None, None) => regent_sdk::engine::EngineKind::Embedded.as_str(),
        };
        HostLabels::new(host_id, sources, engine, &labels)
    }

    fn concerns(&self, subscription: &SubscriptionDoc, host_id: &str) -> bool {
        let labels = self.labels_of(host_id);
        if let Some(text) = &subscription.selector
            && !LabelSelector::parse(text).is_ok_and(|s| s.matches(&labels))
        {
            return false;
        }
        let assignments = assignments_of(&labels, &self.assignment_defs);
        subscription.assignments.is_empty()
            || subscription
                .assignments
                .iter()
                .any(|a| assignments.contains(a))
    }

    /// The subscriptions told of `event` (Apply started: once per origin
    /// and subscription).
    pub fn recipients(&mut self, event: &Event) -> Vec<SubscriptionDoc> {
        // D39: a test goes to its own rule (its shard key), paused or not
        if event.kind == EventKind::Test {
            return self
                .subscriptions
                .get(&event.shard_key)
                .cloned()
                .into_iter()
                .collect();
        }
        let mut found = Vec::new();
        for subscription in self.subscriptions.values() {
            if !subscription.enabled || !subscription.events.contains(&event.kind) {
                continue;
            }
            if event.kind == EventKind::HostRemediated
                && !subscription.attributes.is_empty()
                && !event
                    .attributes
                    .iter()
                    .any(|attribute| subscription.attributes.contains(attribute))
            {
                continue;
            }
            if !event.hosts.iter().any(|h| self.concerns(subscription, h)) {
                continue;
            }
            found.push(subscription.clone());
        }
        if event.kind == EventKind::ApplyStarted {
            found.retain(|s| {
                self.sent_applies
                    .insert(format!("{}:{}", event.key, s.subscription_id))
            });
        }
        found
    }
}

/// `User::"alice"` → `alice`.
pub fn principal_name(principal: &str) -> String {
    match principal.split_once("::") {
        Some((_, name)) => name.trim_matches('"').to_string(),
        None => principal.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regencylib::collab::Delivery;
    use regencylib::model::HostState;

    fn host(id: &str, compliance: &str) -> HostDoc {
        let mut doc = HostDoc::empty(id, Utc::now());
        doc.state = HostState {
            compliance: compliance.to_string(),
            items: Vec::new(),
            error: None,
            notes: regencylib::model::StateNotes::default(),
        };
        doc.state_at = Some(Utc::now());
        doc
    }

    fn subscription(events: &[EventKind]) -> SubscriptionDoc {
        SubscriptionDoc {
            kind: "subscription".into(),
            subscription_id: "s1".into(),
            name: "ops".into(),
            updated_by: "User::\"alice\"".into(),
            events: events.iter().copied().collect(),
            selector: None,
            assignments: Vec::new(),
            attributes: Vec::new(),
            delivery: Delivery {
                email: vec!["a@example.com".into()],
                channels: Vec::new(),
            },
            enabled: true,
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn transitions_make_events_once() {
        let mut fleet = Fleet::default();
        assert!(
            fleet
                .host_changed("a", Some(host("a", "non_compliant")), false)
                .is_empty()
        );
        // still non-compliant: nothing new
        assert!(
            fleet
                .host_changed("a", Some(host("a", "non_compliant")), true)
                .is_empty()
        );
        let events = fleet.host_changed("a", Some(host("a", "error")), true);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::HostFailed);
        assert!(
            fleet
                .host_changed("a", Some(host("a", "compliant")), true)
                .is_empty()
        );
        let mut pending = host("a", "compliant");
        pending.certs.pending.insert("AB:CD".into());
        let events = fleet.host_changed("a", Some(pending.clone()), true);
        assert_eq!(events[0].kind, EventKind::CertPending);
        assert!(fleet.host_changed("a", Some(pending), true).is_empty());
    }

    #[test]
    fn subscriptions_follow_their_selector_and_dedupe_applies() {
        let mut fleet = Fleet::default();
        fleet.host_changed("a", Some(host("a", "compliant")), false);
        let event = fleet
            .host_changed("a", Some(host("a", "non_compliant")), true)
            .remove(0);
        fleet.set_subscription("s1", Some(subscription(&[EventKind::HostNonCompliant])));
        assert_eq!(fleet.recipients(&event).len(), 1, "every host by default");
        let mut elsewhere = subscription(&[EventKind::HostNonCompliant]);
        elsewhere.selector = Some(r#"{host="b"}"#.into());
        fleet.set_subscription("s1", Some(elsewhere));
        assert!(fleet.recipients(&event).is_empty(), "host not selected");
        fleet.set_subscription("s1", Some(subscription(&[EventKind::ApplyStarted])));
        let mut job: JobDoc = serde_json::from_value(serde_json::json!({
            "type": "job", "job_id": "run:c:a", "host_id": "a", "mode": "Apply",
            "origin": "c", "created_at": "2026-12-07T00:00:00Z",
            "state": "RUNNING", "states": {}
        }))
        .unwrap();
        let start = fleet.job_changed(&job).remove(0);
        assert_eq!(fleet.recipients(&start).len(), 1);
        job.job_id = "run:c:b".into();
        let again = fleet.job_changed(&job).remove(0);
        assert!(fleet.recipients(&again).is_empty(), "once per origin");
    }

    #[test]
    fn failed_jobs_and_silent_agents() {
        let mut fleet = Fleet::default();
        let job: JobDoc = serde_json::from_value(serde_json::json!({
            "type": "job", "job_id": "j", "host_id": "a", "mode": "Assess",
            "origin": "o", "created_at": "2026-12-07T00:00:00Z",
            "state": "FAILED", "states": {}
        }))
        .unwrap();
        assert_eq!(fleet.job_changed(&job)[0].kind, EventKind::JobFailed);
        assert!(fleet.job_changed(&job).is_empty());
        let remediated: JobDoc = serde_json::from_value(serde_json::json!({
            "type": "job", "job_id": "k", "host_id": "a", "mode": "Apply",
            "origin": "o", "created_at": "2026-12-07T00:00:00Z",
            "state": "COMPLETED", "states": {},
            "result": {"compliance": "remediated", "notes": {
                "runbooks": ["app answers"],
                "limit_reached": ["pool"],
                "refused": ["drain"]
            }}
        }))
        .unwrap();
        let events = fleet.job_changed(&remediated);
        let kinds: Vec<EventKind> = events.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            [
                EventKind::HostRemediated,
                EventKind::RemediationLimitReached,
                EventKind::MisconfiguredRemediation
            ]
        );
        assert!(
            events[0].line.contains("by runbook: app answers"),
            "{}",
            events[0].line
        );
        assert!(events[1].line.contains("pool"), "{}", events[1].line);
        assert!(fleet.job_changed(&remediated).is_empty(), "once");
        // D65: a rule on some attributes hears only of those
        let remediated_pool: JobDoc = serde_json::from_value(serde_json::json!({
            "type": "job", "job_id": "m", "host_id": "a", "mode": "Apply",
            "origin": "o", "created_at": "2026-12-07T00:00:00Z",
            "state": "COMPLETED", "states": {},
            "result": {"compliance": "remediated", "notes": {"remediated": ["pool"]}}
        }))
        .unwrap();
        let event = fleet.job_changed(&remediated_pool).remove(0);
        assert_eq!(event.attributes, ["pool"]);
        let mut rule = subscription(&[EventKind::HostRemediated]);
        rule.attributes = vec!["site".into()];
        fleet
            .subscriptions
            .insert(rule.subscription_id.clone(), rule.clone());
        assert!(fleet.recipients(&event).is_empty());
        rule.attributes.push("pool".into());
        fleet
            .subscriptions
            .insert(rule.subscription_id.clone(), rule);
        assert_eq!(fleet.recipients(&event).len(), 1);
        let mut agent = host("b", "compliant");
        agent.last_seen = Utc::now() - chrono::Duration::hours(2);
        agent.agent = Some(
            serde_json::from_value(serde_json::json!({
                "agent": "regops", "at": "2026-12-07T00:00:00Z"
            }))
            .unwrap(),
        );
        fleet.host_changed("b", Some(agent), false);
        let hour = chrono::Duration::hours(1);
        assert_eq!(fleet.offline_scan(Utc::now(), hour).len(), 1);
        assert!(fleet.offline_scan(Utc::now(), hour).is_empty());
    }

    #[test]
    fn pauses_are_told_when_set_and_when_they_expire() {
        let mut fleet = Fleet::default();
        let now = Utc::now();
        let pause = HostPause {
            kind: HostPause::KIND.to_string(),
            host_id: "web-01".to_string(),
            reason: "hotfix".to_string(),
            by: "User::\"alice\"".to_string(),
            since: now,
            until: Some(now + chrono::Duration::minutes(30)),
        };
        assert!(
            fleet
                .pause_changed("web-01", Some(pause.clone()), false)
                .is_empty()
        );
        let mut again = pause.clone();
        again.since = now + chrono::Duration::seconds(1);
        let events = fleet.pause_changed("web-01", Some(again), true);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::HostPaused);
        assert!(fleet.pause_scan(now).is_empty());
        let later = now + chrono::Duration::minutes(31);
        let expired = fleet.pause_scan(later);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].kind, EventKind::PauseExpired);
        assert!(fleet.pause_scan(later).is_empty());
        assert!(
            fleet
                .pause_scan(now + chrono::Duration::hours(2))
                .is_empty()
        );
        assert!(fleet.pause_changed("web-01", None, true).is_empty());
    }

    #[test]
    fn a_rollout_is_told_once_per_state_and_wave() {
        let mut doc: RolloutDoc = serde_json::from_value(serde_json::json!({
            "type": "rollout",
            "rollout_id": "c1",
            "origin": "c1",
            "author": "User::\"alice\"",
            "created_at": "2026-12-12T10:00:00Z",
            "plan": { "Sizes": [1, "50%"] },
            "hosts": ["web-01", "web-02", "web-03"],
            "body": { "kind": "schedule", "schedule_id": "s", "revision": "r" },
            "job_prefix": "job:chg:s:r:",
            "state": "RUNNING"
        }))
        .unwrap();
        let mut fleet = Fleet::default();
        assert!(fleet.rollout_changed(&doc).is_empty());
        doc.state = RolloutState::Stopped;
        doc.reason = "wave 1 failed on 1 of 1 hosts".to_string();
        let events = fleet.rollout_changed(&doc);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::RolloutStopped);
        assert_eq!(events[0].hosts.len(), 3);
        assert!(events[0].line.contains("alice"), "{}", events[0].line);
        assert!(fleet.rollout_changed(&doc).is_empty());
    }
}
