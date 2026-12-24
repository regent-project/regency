//! D38: the activity stream. What people do to the fleet, from the audit
//! log (D37: every accepted command with its principal), joined with the
//! progress of their runs (jobs whose key is `run:{command_id}:…`). Every
//! replica keeps the last 24 hours in memory: the audit databases of the
//! current and previous month are read at start, then followed.
//!
//! Also the Applies in progress per host (any origin, schedules included),
//! for D38's concurrent Apply warning.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use regencylib::collab::is_activity;
use regencylib::couch::{Since, follow};
use regencylib::messages::JobState;
use regencylib::model::{AuditEvent, AuditOutcome, JobDoc, audit_db, jobs_db, month_offset};
use regent_sdk::task::Mode;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::view::View;

/// How long entries are kept.
pub const KEEP_HOURS: i64 = 24;
/// Runs whose jobs are read again at start.
const SEEDED_RUNS: usize = 200;

/// One entry of the stream.
#[derive(Debug, Clone)]
pub struct Entry {
    pub event: AuditEvent,
    pub mode: Option<Mode>,
    /// Jobs of the run by state (runs only).
    pub jobs: BTreeMap<String, u32>,
    pub in_progress: bool,
}

#[derive(Default)]
struct Run {
    /// job id → state
    jobs: HashMap<String, JobState>,
    at: Option<DateTime<Utc>>,
}

#[derive(Default)]
struct Inner {
    entries: BTreeMap<String, AuditEvent>,
    /// command id → entry ids (a run, the approval it came from)
    by_command: HashMap<String, Vec<String>>,
    /// command id → its jobs
    runs: HashMap<String, Run>,
    /// host → (job id → origin) of Applies not finished
    applying: HashMap<String, HashMap<String, String>>,
}

/// Another principal's Apply in progress on a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Concurrent {
    pub host_id: String,
    /// `User::"bob"`, or `schedule <id>`
    pub by: String,
    pub origin: String,
}

pub struct ActivityHub {
    inner: RwLock<Inner>,
    /// Ids of changed entries.
    pub changes: broadcast::Sender<String>,
}

fn mode_of(event: &AuditEvent) -> Option<Mode> {
    if event.action != "run" && event.action != "approval.request" {
        return None;
    }
    if event.target.starts_with("apply") {
        Some(Mode::Apply)
    } else if event.target.starts_with("assess") {
        Some(Mode::Assess)
    } else {
        None
    }
}

/// The run's command id of a job (`run:{command_id}:{host}…` keys, D10).
fn run_of(job: &JobDoc) -> Option<&str> {
    job.job_id
        .starts_with("run:")
        .then_some(job.origin.as_str())
        .filter(|origin| !origin.is_empty())
}

impl ActivityHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: RwLock::default(),
            changes: broadcast::channel(4096).0,
        })
    }

    fn entry(&self, inner: &Inner, event: &AuditEvent) -> Entry {
        let mut jobs = BTreeMap::new();
        if let Some(run) = inner.runs.get(&event.command_id)
            && (event.action == "run" || event.action.starts_with("approval."))
        {
            for state in run.jobs.values() {
                *jobs.entry(state.as_str().to_string()).or_insert(0) += 1;
            }
        }
        let in_progress = inner
            .runs
            .get(&event.command_id)
            .is_some_and(|run| run.jobs.values().any(|s| !s.is_terminal()));
        Entry {
            event: event.clone(),
            mode: mode_of(event),
            jobs,
            in_progress: in_progress && event.action == "run",
        }
    }

    /// Entries newer than `since`, oldest first.
    pub fn entries_since(&self, since: DateTime<Utc>) -> Vec<Entry> {
        let inner = self.inner.read().expect("activity");
        inner
            .entries
            .values()
            .filter(|e| e.at >= since)
            .map(|e| self.entry(&inner, e))
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<Entry> {
        let inner = self.inner.read().expect("activity");
        inner.entries.get(id).map(|e| self.entry(&inner, e))
    }

    /// Who issued a run (`None`: not a known run, e.g. a schedule's).
    pub fn issuer_of(&self, command_id: &str) -> Option<String> {
        let inner = self.inner.read().expect("activity");
        inner
            .by_command
            .get(command_id)?
            .iter()
            .filter_map(|id| inner.entries.get(id))
            .find(|e| e.action == "run" || e.action == "approval.request")
            .map(|e| e.principal.clone())
    }

    /// Applies in progress on `hosts` not issued by `principal`.
    pub fn concurrent_applies(&self, hosts: &[String], principal: &str) -> Vec<Concurrent> {
        let applying: Vec<(String, String)> = {
            let inner = self.inner.read().expect("activity");
            hosts
                .iter()
                .filter_map(|h| inner.applying.get(h).map(|jobs| (h, jobs)))
                .flat_map(|(h, jobs)| jobs.values().map(move |o| (h.clone(), o.clone())))
                .collect()
        };
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for (host_id, origin) in applying {
            let by = self
                .issuer_of(&origin)
                .unwrap_or_else(|| format!("schedule {origin}"));
            if by == principal || !seen.insert((host_id.clone(), origin.clone())) {
                continue;
            }
            found.push(Concurrent {
                host_id,
                by,
                origin,
            });
        }
        found.sort_by(|a, b| a.host_id.cmp(&b.host_id));
        found
    }

    pub fn add_event(&self, event: AuditEvent) {
        if event.outcome != AuditOutcome::Ok || !is_activity(&event.action, &event.target) {
            return;
        }
        if event.at < Utc::now() - chrono::Duration::hours(KEEP_HOURS) {
            return;
        }
        let id = event.id.clone();
        {
            let mut inner = self.inner.write().expect("activity");
            if inner.entries.contains_key(&id) {
                return;
            }
            if !event.command_id.is_empty() {
                inner
                    .by_command
                    .entry(event.command_id.clone())
                    .or_default()
                    .push(id.clone());
            }
            inner.entries.insert(id.clone(), event);
        }
        let _ = self.changes.send(id);
    }

    pub fn add_job(&self, job: &JobDoc) {
        if job.repl.is_some() {
            return;
        }
        let changed: Vec<String> = {
            let mut inner = self.inner.write().expect("activity");
            if job.mode == Mode::Apply {
                let jobs = inner.applying.entry(job.host_id.clone()).or_default();
                if job.state.is_terminal() {
                    jobs.remove(&job.job_id);
                } else {
                    jobs.insert(job.job_id.clone(), job.origin.clone());
                }
                if jobs.is_empty() {
                    inner.applying.remove(&job.host_id);
                }
            }
            let Some(command) = run_of(job) else {
                return;
            };
            let run = inner.runs.entry(command.to_string()).or_default();
            let state = run.jobs.entry(job.job_id.clone()).or_insert(job.state);
            // forward-only (D7)
            if job.state.rank() >= state.rank() {
                *state = job.state;
            }
            run.at = Some(job.created_at);
            inner.by_command.get(command).cloned().unwrap_or_default()
        };
        for id in changed {
            let _ = self.changes.send(id);
        }
    }

    /// Forget what is older than [`KEEP_HOURS`].
    pub fn prune(&self) {
        let limit = Utc::now() - chrono::Duration::hours(KEEP_HOURS);
        let mut inner = self.inner.write().expect("activity");
        inner.entries.retain(|_, e| e.at >= limit);
        inner
            .runs
            .retain(|_, run| run.at.is_none_or(|at| at >= limit));
        let Inner {
            entries,
            by_command,
            runs: _,
            applying: _,
        } = &mut *inner;
        by_command.retain(|_, ids| {
            ids.retain(|id| entries.contains_key(id));
            !ids.is_empty()
        });
    }

    /// Read the last day, then follow the audit and job feeds.
    pub fn spawn(self: &Arc<Self>, view: &Arc<View>, cancel: &CancellationToken) {
        let (hub, view2, cancel2) = (self.clone(), view.clone(), cancel.clone());
        tokio::spawn(async move {
            let mut jobs = view2.job_changes.subscribe();
            loop {
                tokio::select! {
                    _ = cancel2.cancelled() => return,
                    job = jobs.recv() => match job {
                        Ok(job) => hub.add_job(&job),
                        Err(broadcast::error::RecvError::Lagged(missed)) => {
                            warn!(missed, "activity: job updates lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    },
                }
            }
        });
        let (hub, view, cancel) = (self.clone(), view.clone(), cancel.clone());
        tokio::spawn(async move {
            let mut followed: HashMap<String, CancellationToken> = HashMap::new();
            let mut seeded = false;
            loop {
                let now = Utc::now();
                let months = [month_offset(now, 0), month_offset(now, -1)];
                let wanted: HashSet<String> = months.iter().map(|m| audit_db(m)).collect();
                followed.retain(|db, token| {
                    let keep = wanted.contains(db);
                    if !keep {
                        token.cancel();
                    }
                    keep
                });
                for db in &wanted {
                    if followed.contains_key(db) {
                        continue;
                    }
                    let token = cancel.child_token();
                    followed.insert(db.clone(), token.clone());
                    let (hub, view, db) = (hub.clone(), view.clone(), db.clone());
                    tokio::spawn(async move {
                        let couch = view.couch.clone();
                        follow(
                            &couch,
                            &db,
                            Since::Now,
                            &token,
                            |change| {
                                if !change.deleted
                                    && change.id.starts_with("audit:")
                                    && let Some(event) = change
                                        .doc
                                        .and_then(|d| serde_json::from_value::<AuditEvent>(d).ok())
                                {
                                    hub.add_event(event);
                                }
                            },
                            || {},
                        )
                        .await;
                    });
                }
                if !seeded {
                    seeded = hub.seed(&view, &months).await;
                }
                hub.prune();
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
            }
        });
    }

    /// The last day's entries, the jobs of its runs and the Applies in
    /// progress; `false` to try again later.
    async fn seed(&self, view: &View, months: &[String]) -> bool {
        let since = Utc::now() - chrono::Duration::hours(KEEP_HOURS);
        let start = format!("audit:{:013}", since.timestamp_millis().max(0));
        let mut ok = true;
        for month in months {
            match view
                .couch
                .all_docs_range::<AuditEvent>(
                    &audit_db(month),
                    &start,
                    "audit:\u{fff0}",
                    false,
                    20_000,
                )
                .await
            {
                Ok(rows) => rows.into_iter().for_each(|row| self.add_event(row.doc)),
                Err(e) if e.is_not_found() => {}
                Err(e) => {
                    warn!(error = %e, "activity: cannot read the audit log yet");
                    ok = false;
                }
            }
        }
        let runs: Vec<String> = {
            let inner = self.inner.read().expect("activity");
            let mut runs: Vec<(&String, &AuditEvent)> = inner
                .entries
                .iter()
                .filter(|(_, e)| e.action == "run")
                .collect();
            runs.sort_by(|a, b| b.0.cmp(a.0));
            runs.into_iter()
                .take(SEEDED_RUNS)
                .map(|(_, e)| e.command_id.clone())
                .collect()
        };
        for month in months {
            let db = jobs_db(month);
            for command in &runs {
                let rows = view
                    .couch
                    .view::<Value, Value>(
                        &db,
                        "regency",
                        "by_origin",
                        &[
                            ("startkey", json!([command])),
                            ("endkey", json!([command, {}])),
                            ("include_docs", json!(true)),
                            ("limit", json!(5000)),
                        ],
                    )
                    .await
                    .unwrap_or_default();
                for row in rows {
                    if let Some(job) = row
                        .doc
                        .and_then(|d| serde_json::from_value::<JobDoc>(d).ok())
                    {
                        self.add_job(&job);
                    }
                }
            }
            for state in ["PENDING", "RUNNING", "CANCELLING"] {
                let rows = view
                    .couch
                    .view::<Value, Value>(
                        &db,
                        "regency",
                        "by_state",
                        &[
                            ("startkey", json!([state, since])),
                            ("endkey", json!([state, {}])),
                            ("include_docs", json!(true)),
                            ("limit", json!(5000)),
                        ],
                    )
                    .await
                    .unwrap_or_default();
                for row in rows {
                    if let Some(job) = row
                        .doc
                        .and_then(|d| serde_json::from_value::<JobDoc>(d).ok())
                    {
                        self.add_job(&job);
                    }
                }
            }
        }
        if ok {
            info!(
                entries = self.inner.read().expect("activity").entries.len(),
                "activity loaded"
            );
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap as Map;

    fn event(id: &str, action: &str, target: &str, command: &str, who: &str) -> AuditEvent {
        AuditEvent {
            id: id.to_string(),
            at: Utc::now(),
            principal: who.to_string(),
            via: "session".to_string(),
            action: action.to_string(),
            target: target.to_string(),
            outcome: AuditOutcome::Ok,
            detail: String::new(),
            address: String::new(),
            command_id: command.to_string(),
            before: None,
            after: None,
            kind: String::new(),
            ticket: String::new(),
        }
    }

    fn job(id: &str, host: &str, origin: &str, mode: Mode, state: JobState) -> JobDoc {
        JobDoc {
            kind: "job".to_string(),
            job_id: id.to_string(),
            host_id: host.to_string(),
            mode,
            origin: origin.to_string(),
            created_at: Utc::now(),
            state,
            states: Map::from([(state, Utc::now())]),
            report: None,
            result: None,
            details: Map::new(),
            repl: None,
            runbook: None,
            runbooks: Vec::new(),
            terminal_refused: false,
        }
    }

    #[test]
    fn runs_progress_and_concurrent_applies() {
        let hub = ActivityHub::new();
        hub.add_event(event(
            "1",
            "run",
            "apply: hosts a,b",
            "c1",
            "User::\"alice\"",
        ));
        hub.add_event(event("2", "login", "", "", "User::\"alice\""));
        hub.add_job(&job("run:c1:a", "a", "c1", Mode::Apply, JobState::Running));
        hub.add_job(&job("run:c1:b", "b", "c1", Mode::Apply, JobState::Pending));
        hub.add_job(&job(
            "rec:s:1:1:b",
            "b",
            "nightly",
            Mode::Apply,
            JobState::Running,
        ));
        let entries = hub.entries_since(Utc::now() - chrono::Duration::hours(1));
        assert_eq!(entries.len(), 1, "logins are not activity");
        assert!(entries[0].in_progress);
        assert_eq!(entries[0].mode, Some(Mode::Apply));
        assert_eq!(entries[0].jobs.get("RUNNING"), Some(&1));
        let hosts = ["a".to_string(), "b".to_string()];
        let bob = hub.concurrent_applies(&hosts, "User::\"bob\"");
        assert_eq!(bob.len(), 3);
        let alice = hub.concurrent_applies(&hosts, "User::\"alice\"");
        assert_eq!(alice.len(), 1);
        assert_eq!(alice[0].by, "schedule nightly");
        hub.add_job(&job(
            "run:c1:a",
            "a",
            "c1",
            Mode::Apply,
            JobState::Completed,
        ));
        hub.add_job(&job(
            "run:c1:b",
            "b",
            "c1",
            Mode::Apply,
            JobState::Completed,
        ));
        // a late update never moves a job back (D7)
        hub.add_job(&job("run:c1:b", "b", "c1", Mode::Apply, JobState::Running));
        let entry = hub.get("1").unwrap();
        assert!(!entry.in_progress);
        assert_eq!(entry.jobs.get("COMPLETED"), Some(&2));
    }
}
