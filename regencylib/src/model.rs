//! CouchDB document model (D8, D11, D12, D16) and its deterministic merges.
//!
//! `recorder` is the only writer; api, scheduler, agent gateway and sourcesync
//! read these types. Every merge is commutative and idempotent, so concurrent
//! writers (and CouchDB `_conflicts` leaves) converge to the same document.

use crate::labels::LabelSelector;
use std::collections::{BTreeMap, BTreeSet};

use crate::runbooks::RunbookVersion;
use chrono::{DateTime, Datelike, Months, Utc};
use regent_sdk::engine::ansible::AnsibleLayer;
use regent_sdk::engine::{EngineInfo, EngineKind};
use regent_sdk::hosts::managed_host::ManagedHostBuilder;
use regent_sdk::runbook::{RemediationHistory, Runbook, ScriptAction, ScriptFile};
use regent_sdk::secrets::SecretReference;
use regent_sdk::state::DesiredState;
use regent_sdk::state::compliance::ManagedHostStatus;
use regent_sdk::task::{Mode, RegentTaskReport};
use serde::{Deserialize, Serialize};

use crate::messages::JobState;
use crate::recurrence::Recurrence;

pub const DB_SETTINGS: &str = "regency_settings";
pub const DB_ORDERS: &str = "regency_schedules";
pub const DB_USERS: &str = "regency_users";
pub const DB_POLICIES: &str = "regency_policies";
pub const DB_CATALOG: &str = "regency_catalog";
pub const DB_STATE: &str = "regency_state";
/// Central service configuration (D21).
pub const DB_CONFIG: &str = "regency_config";
/// Comments, saved views, notification subscriptions, approvals (D38).
pub const DB_COLLAB: &str = "regency_collab";
pub const JOBS_PREFIX: &str = "regency_jobs_";
pub const OUTCOMES_PREFIX: &str = "regency_reports_";
/// Audit log (D37), monthly like jobs and reports.
pub const AUDIT_PREFIX: &str = "regency_audit_";
/// D49: daily compliance history, kept `compliance_history_months`.
pub const COMPLIANCE_PREFIX: &str = "regency_compliance_";

/// Databases that are never rotated.
pub const STATIC_DATABASES: [&str; 7] = [
    DB_COLLAB,
    DB_SETTINGS,
    DB_ORDERS,
    DB_USERS,
    DB_POLICIES,
    DB_CATALOG,
    DB_STATE,
];

/// `YYYYMM` of a time (D8: from the job's `created_at`).
pub fn month_of(at: DateTime<Utc>) -> String {
    format!("{:04}{:02}", at.year(), at.month())
}

/// `YYYYMM` `offset` months away from `at` (negative: earlier).
pub fn month_offset(at: DateTime<Utc>, offset: i32) -> String {
    let shifted = if offset >= 0 {
        at.checked_add_months(Months::new(offset as u32))
    } else {
        at.checked_sub_months(Months::new(offset.unsigned_abs()))
    };
    month_of(shifted.unwrap_or(at))
}

pub fn jobs_db(month: &str) -> String {
    format!("{JOBS_PREFIX}{month}")
}

pub fn outcomes_db(month: &str) -> String {
    format!("{OUTCOMES_PREFIX}{month}")
}

pub fn audit_db(month: &str) -> String {
    format!("{AUDIT_PREFIX}{month}")
}

/// A stored document: CouchDB metadata + body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stored<T> {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(rename = "_rev", default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    #[serde(rename = "_conflicts", default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    #[serde(
        rename = "_deleted",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub deleted: bool,
    #[serde(flatten)]
    pub doc: T,
}

impl<T> Stored<T> {
    pub fn new(id: impl Into<String>, doc: T) -> Self {
        Self {
            id: id.into(),
            rev: None,
            conflicts: Vec::new(),
            deleted: false,
            doc,
        }
    }
}

// ---------------------------------------------------------------- jobs (D7)

pub fn job_doc_id(job_id: &str) -> String {
    format!("job:{job_id}")
}

/// Reference to a report document, with its month (D8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportRef {
    pub id: String,
    pub month: String,
    pub finished_at: DateTime<Utc>,
    /// Reset by retention (D8): the report no longer exists.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cleared: bool,
}

impl ReportRef {
    /// Newer `finished_at` wins; at equal times a cleared ref wins (a reset
    /// only ever applies to that same report); then the id decides.
    fn key(&self) -> (DateTime<Utc>, bool, &str) {
        (self.finished_at, self.cleared, &self.id)
    }
}

fn newest_ref(a: Option<ReportRef>, b: Option<ReportRef>) -> Option<ReportRef> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.key() > a.key() { b } else { a }),
        (a, b) => a.or(b),
    }
}

/// `job:{key}` in `regency_jobs_YYYYMM`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobDoc {
    #[serde(rename = "type")]
    pub kind: String,
    pub job_id: String,
    pub host_id: String,
    pub mode: Mode,
    pub origin: String,
    pub created_at: DateTime<Utc>,
    /// Current state (highest rank; first terminal one).
    pub state: JobState,
    /// Earliest time each state was seen.
    pub states: BTreeMap<JobState, DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<ReportRef>,
    /// Compliance summary of the report (see [`HostState`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<HostState>,
    /// Details per state (who cancelled, dead-letter reason…).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub details: BTreeMap<JobState, String>,
    /// D34: a REPL command (kept apart from regular jobs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repl: Option<crate::repl::ReplInfo>,
    /// D34: a raw command's host refused the pseudo-terminal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal_refused: bool,
    /// D64: a runbook run on its own: the runbook (never a host's state).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runbook: Option<String>,
    /// D66: versions of the runbooks the job could run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runbooks: Vec<RunbookVersion>,
}

impl JobDoc {
    pub fn from_event(event: &crate::messages::LifecycleEvent) -> Self {
        let mut doc = Self {
            kind: "job".to_string(),
            job_id: event.job_id.clone(),
            host_id: event.host_id.clone(),
            mode: event.mode,
            origin: event.origin.clone(),
            created_at: event.created_at,
            state: event.state,
            states: BTreeMap::from([(event.state, event.at)]),
            report: None,
            result: None,
            details: BTreeMap::new(),
            repl: event.repl.clone(),
            terminal_refused: false,
            runbook: event.runbook.clone(),
            runbooks: event.runbooks.clone(),
        };
        if let Some(details) = &event.details {
            doc.details.insert(event.state, details.clone());
        }
        doc
    }

    /// Job doc carried by a report (`COMPLETED`, or `CANCELLED` for a
    /// cancelled run).
    pub fn from_report(
        result: &RegentTaskReport,
        created_at: DateTime<Utc>,
        origin: &str,
        report: ReportRef,
    ) -> Self {
        let state = if result
            .host_status()
            .is_some_and(ManagedHostStatus::is_cancelled)
        {
            JobState::Cancelled
        } else {
            JobState::Completed
        };
        let mut states = BTreeMap::from([(state, result.finished_at())]);
        states.insert(JobState::Running, result.started_at());
        Self {
            kind: "job".to_string(),
            job_id: result.idempotency_key().to_string(),
            host_id: result.host_id().to_string(),
            mode: result.mode(),
            origin: origin.to_string(),
            created_at,
            state,
            states,
            report: Some(report),
            result: Some(HostState::of_result(result)),
            details: BTreeMap::new(),
            repl: None,
            terminal_refused: false,
            runbook: None,
            runbooks: Vec::new(),
        }
    }

    /// Job doc from a stored report (used when the report already existed:
    /// the first recorded report wins, D4).
    pub fn from_report_doc(doc: &ReportDoc, report: ReportRef) -> Self {
        let state = if doc.state.compliance == "cancelled" {
            JobState::Cancelled
        } else {
            JobState::Completed
        };
        let mut states = BTreeMap::from([(state, doc.finished_at)]);
        states.insert(JobState::Running, doc.started_at);
        Self {
            kind: "job".to_string(),
            job_id: doc.job_id.clone(),
            host_id: doc.host_id.clone(),
            mode: doc.mode,
            origin: doc.origin.clone(),
            created_at: doc.created_at,
            state,
            states,
            report: Some(report),
            result: Some(doc.state.clone()),
            details: BTreeMap::new(),
            repl: doc.repl.clone(),
            terminal_refused: doc.raw.as_ref().is_some_and(|raw| raw.terminal_refused),
            runbook: doc.runbook.clone(),
            runbooks: doc.runbooks.clone(),
        }
    }

    /// Commutative, idempotent merge (D7 forward-only rule).
    pub fn merge(&self, other: &Self) -> Self {
        let mut states = self.states.clone();
        for (state, at) in &other.states {
            states
                .entry(*state)
                .and_modify(|current| *current = (*current).min(*at))
                .or_insert(*at);
        }
        let mut details = self.details.clone();
        for (state, text) in &other.details {
            details
                .entry(*state)
                .and_modify(|current| {
                    if *text < *current {
                        *current = text.clone()
                    }
                })
                .or_insert_with(|| text.clone());
        }
        // highest rank wins; among terminal states, the earliest one recorded
        let state = states
            .iter()
            .max_by(|(a, a_at), (b, b_at)| {
                a.rank()
                    .cmp(&b.rank())
                    .then_with(|| {
                        if a.is_terminal() {
                            b_at.cmp(a_at)
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
                    .then_with(|| b.as_str().cmp(a.as_str()))
            })
            .map(|(state, _)| *state)
            .unwrap_or(self.state);
        let report = newest_ref(self.report.clone(), other.report.clone());
        let result = match (&self.result, &other.result, &report) {
            (Some(a), _, Some(o)) if self.report.as_ref() == Some(o) => Some(a.clone()),
            (_, Some(b), Some(o)) if other.report.as_ref() == Some(o) => Some(b.clone()),
            (a, b, _) => a.clone().or_else(|| b.clone()),
        };
        // identity fields: the smaller value, for determinism (they are equal
        // unless a writer is buggy)
        Self {
            kind: "job".to_string(),
            job_id: self.job_id.clone(),
            host_id: self.host_id.clone().min(other.host_id.clone()),
            mode: self.mode,
            origin: self.origin.clone().min(other.origin.clone()),
            created_at: self.created_at.min(other.created_at),
            state,
            states,
            report,
            result,
            details,
            repl: self.repl.clone().or_else(|| other.repl.clone()),
            terminal_refused: self.terminal_refused || other.terminal_refused,
            runbook: self.runbook.clone().or_else(|| other.runbook.clone()),
            runbooks: self.runbooks.clone().max(other.runbooks.clone()),
        }
    }
}

// ---------------------------------------------------------------- reports

pub fn report_doc_id(job_id: &str) -> String {
    format!("report:{job_id}")
}

/// Name of the attachment holding the original protobuf bytes (D6, D8).
pub const OUTCOME_ATTACHMENT: &str = "result.pb";
/// Name of the attachment holding the run's log (regent-sdk `RunLog`, D24).
pub const RUN_LOG_ATTACHMENT: &str = "run_log.pb";

/// What a report's `run_log.pb` holds (D24), readable without the
/// attachment: the UI warns when the log is incomplete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLogSummary {
    /// Updates kept.
    pub updates: u64,
    /// Size kept, bytes (estimate).
    pub size_bytes: u64,
    /// The limit it was cropped to (0 = none).
    pub limit_bytes: u64,
    /// Updates not kept because of the limit.
    pub omitted_updates: u64,
    /// Updates lost before they reached the log (live view overloaded).
    pub dropped_updates: u64,
}

impl RunLogSummary {
    pub fn of(log: &regent_sdk::hosts::live::RunLog) -> Self {
        Self {
            updates: log.updates().len() as u64,
            size_bytes: log.size_bytes(),
            limit_bytes: log.limit_bytes(),
            omitted_updates: log.omitted_updates(),
            dropped_updates: log.dropped_updates(),
        }
    }

    pub fn cropped(&self) -> bool {
        self.omitted_updates > 0
    }
}

/// Compliance summary of a report, shared by job, host and report docs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostState {
    /// `compliant`, `non_compliant`, `partially_assessed` (D33: nothing to
    /// change found, but some steps could not be checked), `remediated`,
    /// `failed`, `cancelled`, `error` (the task failed), or `unknown` (no
    /// data within retention, D8).
    pub compliance: String,
    /// Remediations still needed (Assess) or actions taken (Apply), as their
    /// SDK JSON form; for `partially_assessed`, the unchecked steps' names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// D63: what an Apply left aside, and a runbook task's runbook.
    #[serde(default, skip_serializing_if = "StateNotes::is_empty")]
    pub notes: StateNotes,
}

/// D63: per-attribute outcomes of an Apply worth showing next to its state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateNotes {
    /// Attributes not remediated: their remediation limit was reached.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limit_reached: Vec<String>,
    /// Attributes not remediated: their runbook runs `From: Runner` and no
    /// runner took part (a regops pass).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
    /// Attributes remediated by a runbook.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runbooks: Vec<String>,
    /// D65: attributes remediated (by their built-in logic or a runbook).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remediated: Vec<String>,
    /// A runbook task (D64): its runbook's one-line summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runbook: Option<String>,
}

impl StateNotes {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub fn of_status(status: &ManagedHostStatus) -> Self {
        let mut notes = Self::default();
        for report in status.attributes() {
            if report.remediation_limit_reached.is_some() {
                notes.limit_reached.push(report.name.clone());
            }
            if report.refused.is_some() {
                notes.refused.push(report.name.clone());
            }
            if report.runbook.is_some() {
                notes.runbooks.push(report.name.clone());
            }
            let left_as_is = report.recheck.is_none()
                && report.runbook.is_none()
                && report.check_output.is_some();
            if report.remediation_limit_reached.is_none() && report.refused.is_none() && !left_as_is
            {
                notes.remediated.push(report.name.clone());
            }
        }
        notes.runbook = status.runbook().map(|report| report.summary());
        notes
    }
}

impl HostState {
    pub fn unknown() -> Self {
        Self {
            compliance: "unknown".to_string(),
            items: Vec::new(),
            error: None,
            notes: StateNotes::default(),
        }
    }

    pub fn of_result(result: &RegentTaskReport) -> Self {
        match result.outcome() {
            Err(error) => Self {
                compliance: "error".to_string(),
                items: Vec::new(),
                error: Some(error.to_string()),
                notes: StateNotes::default(),
            },
            Ok(status) => {
                let compliance = if status.is_cancelled() {
                    "cancelled"
                } else if status.is_partially_assessed() {
                    "partially_assessed"
                } else if status.is_compliant() {
                    "compliant"
                } else if status.is_non_compliant() {
                    "non_compliant"
                } else if status.is_remediated() {
                    "remediated"
                } else if status.is_failed() {
                    "failed"
                } else {
                    "unknown"
                };
                let items = if status.is_partially_assessed() {
                    status
                        .unchecked()
                        .iter()
                        .map(|step| serde_json::Value::from(step.as_str()))
                        .collect()
                } else if status.is_non_compliant() {
                    status
                        .all_remediations()
                        .iter()
                        .filter_map(|r| serde_json::to_value(r).ok())
                        .collect()
                } else {
                    status
                        .changes()
                        .iter()
                        .filter_map(|(r, report)| {
                            Some(serde_json::json!({
                                "remediation": serde_json::to_value(r).ok()?,
                                "result": serde_json::to_value(report).ok()?,
                            }))
                        })
                        .collect()
                };
                Self {
                    compliance: compliance.to_string(),
                    items,
                    error: None,
                    notes: StateNotes::of_status(status),
                }
            }
        }
    }
}

/// `report:{key}` in `regency_reports_YYYYMM`: immutable, created once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportDoc {
    #[serde(rename = "type")]
    pub kind: String,
    pub job_id: String,
    pub host_id: String,
    pub mode: Mode,
    pub origin: String,
    pub publisher: String,
    pub created_at: DateTime<Utc>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub state: HostState,
    /// Revision of the effective desired state (D23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_revision: Option<String>,
    /// An ad hoc raw attribute (D23): history only, never the host state.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ad_hoc: bool,
    /// D30: the assignment checked (`state_revision` is its revision).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<String>,
    /// The decoded result (SDK JSON), for display. The attachment is the
    /// source of truth.
    pub result: serde_json::Value,
    /// The run's log (D24), if kept (attachment `run_log.pb`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_log: Option<RunLogSummary>,
    /// D33: the engine that ran (`None` in reports of SDKs before 0.28:
    /// embedded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineInfo>,
    /// D34: a REPL command's report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repl: Option<crate::repl::ReplInfo>,
    /// D34: a raw REPL command's end (its output: attachment `output.bin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<RawSummary>,
    /// D64: a runbook run on its own: the runbook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runbook: Option<String>,
    /// D66: versions of the runbooks the job could run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runbooks: Vec<RunbookVersion>,
    /// D63: the remediation failure counts an Apply returned (the next
    /// Apply's input, kept on the host doc per assignment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation_history: Option<RemediationHistory>,
}

/// Attachment holding a raw REPL command's output bytes, as received (D34).
pub const OUTPUT_ATTACHMENT: &str = "output.bin";
/// Attachment holding a raw REPL command's `RawResult` protobuf bytes (D34).
pub const RAW_RESULT_ATTACHMENT: &str = "raw_result.pb";

/// How a raw REPL command ended (D34), on its report doc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawSummary {
    /// Exit status (`None`: killed by a signal, or no status).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<u32>,
    /// Signal name without `SIG`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// `cancelled` or `timed_out` when interrupted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    /// Bytes the command printed (all of them, kept or not).
    pub output_bytes: u64,
    /// The host refused the pseudo-terminal: the command ran without one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal_refused: bool,
    /// Bytes kept (attachment), and whether some were cut.
    pub kept_bytes: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// The beginning of the output (base64), for lists.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preview: String,
}

impl HostState {
    /// Summary of a raw REPL command (D34): `succeeded` (exit 0), `failed`
    /// (other status or a signal), `cancelled`, or `error` (not run).
    pub fn of_raw(result: &regent_sdk::RawResult) -> Self {
        use regent_sdk::{RawExit, RawStop};
        let (compliance, error) = match (&result.outcome, result.stopped) {
            (Err(error), _) => ("error", Some(error.to_string())),
            (Ok(_), Some(RawStop::Cancelled)) => ("cancelled", None),
            (Ok(RawExit::Status(0)), None) => ("succeeded", None),
            (Ok(RawExit::Status(status)), stopped) => (
                "failed",
                Some(match stopped {
                    Some(RawStop::TimedOut) => format!("timed out (exit status {status})"),
                    _ => format!("exit status {status}"),
                }),
            ),
            (Ok(RawExit::Signal(signal)), stopped) => (
                "failed",
                Some(match stopped {
                    Some(RawStop::TimedOut) => format!("timed out (SIG{signal})"),
                    _ => format!("killed by SIG{signal}"),
                }),
            ),
            (Ok(RawExit::Closed), _) => (
                "failed",
                Some("session closed without exit status".to_string()),
            ),
        };
        Self {
            compliance: compliance.to_string(),
            items: Vec::new(),
            error,
            notes: StateNotes::default(),
        }
    }
}

impl ReportDoc {
    /// A raw REPL command's report (D34).
    pub fn from_raw(raw: &crate::messages::DecodedRaw) -> Self {
        use base64::Engine as _;
        let result = &raw.result;
        let preview = &raw.output[..raw.output.len().min(crate::repl::PREVIEW_BYTES)];
        Self {
            kind: "report".to_string(),
            job_id: raw.job_id.clone(),
            host_id: result.host_id.clone(),
            mode: Mode::Apply,
            origin: raw.origin.clone(),
            publisher: raw.publisher.clone(),
            created_at: raw.created_at,
            started_at: result.started_at,
            finished_at: result.finished_at,
            state: HostState::of_raw(result),
            state_revision: None,
            ad_hoc: true,
            assignment: None,
            result: serde_json::to_value(result).unwrap_or(serde_json::Value::Null),
            run_log: None,
            engine: None,
            repl: Some(raw.repl.clone()),
            runbook: None,
            runbooks: Vec::new(),
            remediation_history: None,
            raw: Some(RawSummary {
                exit_status: match &result.outcome {
                    Ok(regent_sdk::RawExit::Status(status)) => Some(*status),
                    _ => None,
                },
                signal: match &result.outcome {
                    Ok(regent_sdk::RawExit::Signal(signal)) => Some(signal.clone()),
                    _ => None,
                },
                stopped: result.stopped.map(|stop| match stop {
                    regent_sdk::RawStop::Cancelled => "cancelled".to_string(),
                    regent_sdk::RawStop::TimedOut => "timed_out".to_string(),
                }),
                output_bytes: result.output_bytes,
                terminal_refused: result.terminal_refused,
                kept_bytes: raw.output.len() as u64,
                truncated: raw.output_truncated,
                preview: base64::engine::general_purpose::STANDARD.encode(preview),
            }),
        }
    }

    pub fn from_result(
        result: &RegentTaskReport,
        created_at: DateTime<Utc>,
        origin: &str,
        publisher: &str,
    ) -> Self {
        Self {
            kind: "report".to_string(),
            job_id: result.idempotency_key().to_string(),
            host_id: result.host_id().to_string(),
            mode: result.mode(),
            origin: origin.to_string(),
            publisher: publisher.to_string(),
            created_at,
            started_at: result.started_at(),
            finished_at: result.finished_at(),
            state: HostState::of_result(result),
            state_revision: None,
            ad_hoc: false,
            assignment: None,
            result: serde_json::to_value(result).unwrap_or(serde_json::Value::Null),
            run_log: None,
            engine: result.engine().cloned(),
            repl: None,
            raw: None,
            runbook: None,
            runbooks: Vec::new(),
            remediation_history: result
                .host_status()
                .and_then(|status| status.remediation_history())
                .cloned(),
        }
    }
}

// ---------------------------------------------------------------- hosts

pub fn host_doc_id(host_id: &str) -> String {
    format!("host:{host_id}")
}

/// Client-certificate pinning of a self-signed host (D13).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertPins {
    /// Fingerprints seen and awaiting approval.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pending: BTreeSet<String>,
    /// The approved fingerprint and when it was approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<(String, DateTime<Utc>)>,
}

impl CertPins {
    fn merge(&self, other: &Self) -> Self {
        let pinned = match (&self.pinned, &other.pinned) {
            (Some(a), Some(b)) => Some(if (b.1, &b.0) > (a.1, &a.0) {
                b.clone()
            } else {
                a.clone()
            }),
            (a, b) => a.clone().or_else(|| b.clone()),
        };
        let mut pending: BTreeSet<String> = self.pending.union(&other.pending).cloned().collect();
        if let Some((fingerprint, _)) = &pinned {
            pending.remove(fingerprint);
        }
        Self { pending, pinned }
    }
}

/// `host:{host_id}` in `regency_state`: existence + latest state (D8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostDoc {
    #[serde(rename = "type")]
    pub kind: String,
    pub host_id: String,
    pub first_seen: DateTime<Utc>,
    /// Newest `finished_at` seen.
    pub last_seen: DateTime<Utc>,
    /// Latest report summary; `unknown` when reset by retention.
    pub state: HostState,
    /// `finished_at` of the report the state comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_at: Option<DateTime<Utc>>,
    /// Reset by retention (wins over the same report at equal `state_at`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub state_cleared: bool,
    /// Revision of the effective desired state the state was checked
    /// against (D23); `None`: unknown (e.g. regops pulling from Git).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assess: Option<ReportRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_apply: Option<ReportRef>,
    #[serde(default)]
    pub certs: CertPins,
    /// What an agent-based host's agent last reported about itself (D28).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentReport>,
    /// D30: the host's state per assignment (`source/name`), from the jobs
    /// that checked one assignment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assignments: BTreeMap<String, AssignmentState>,
    /// D51: what the host's agent channel accepts, as of its last opening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<AgentChannel>,
    /// D63: remediation failure counts per assignment ([`WHOLE_STATE`] for
    /// a regops pass of its own repository), from the latest Apply or a
    /// manual reset. Kept through retention (a state, not history).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub remediations: BTreeMap<String, Remediations>,
}

/// D63: the remediation failure counts of one assignment on one host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Remediations {
    pub history: RemediationHistory,
    /// Start of the Apply that returned them, or time of the reset: Applies
    /// never overlap on a host (exclusive lock, D4), so the latest start
    /// wins, and a reset wins over an Apply that started before it.
    pub started_at: DateTime<Utc>,
    /// Who reset them (`host.reset_remediations`); `None` from an Apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_by: Option<String>,
}

impl Remediations {
    /// The newer of two (commutative, idempotent).
    fn newest(a: &Self, b: &Self) -> Self {
        let key = |r: &Self| (r.started_at, serde_json::to_string(r).ok());
        if key(b) > key(a) {
            b.clone()
        } else {
            a.clone()
        }
    }
}

/// D51: an agent-based host's channel, announced by the agent gateway when
/// the host opens it (`host.agent_channel`). Newest `at` wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentChannel {
    pub host_id: String,
    /// Regency may send it tasks (runs, schedules, Regent / Ansible REPL).
    pub accepts_tasks: bool,
    /// Regency may send it raw REPL commands.
    pub accepts_raw: bool,
    pub at: DateTime<Utc>,
}

impl AgentChannel {
    pub fn newest(a: &Option<Self>, b: &Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(a), Some(b)) => Some(
                if (b.at, b.accepts_tasks, b.accepts_raw) > (a.at, a.accepts_tasks, a.accepts_raw) {
                    b.clone()
                } else {
                    a.clone()
                },
            ),
            (a, b) => a.clone().or_else(|| b.clone()),
        }
    }

    /// Same capabilities (`at` aside): no need to announce it again.
    pub fn same_as(&self, other: &Self) -> bool {
        self.accepts_tasks == other.accepts_tasks && self.accepts_raw == other.accepts_raw
    }
}

/// D30: key of [`HostDoc::assignments`] holding the host's newest check of
/// its whole effective state (a report without assignment: a scheduler
/// or runner from before D30). It keeps counting for each assignment while
/// the effective revision is unchanged, even after other assignments got
/// their own checks (which replace the host's latest state).
pub const WHOLE_STATE: &str = "";

/// D30: a host's state for one assignment, from the newest job checking it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssignmentState {
    pub state: HostState,
    /// `finished_at` of that job's report.
    pub at: DateTime<Utc>,
    /// Revision of the assignment checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub mode: Mode,
    pub report: ReportRef,
    /// Reset by retention (wins over the same report at equal `at`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cleared: bool,
}

impl AssignmentState {
    /// The newer of two (commutative, idempotent).
    fn newest(a: &Self, b: &Self) -> Self {
        let key = |s: &Self| (s.at, s.cleared, serde_json::to_string(s).ok());
        if key(b) > key(a) {
            b.clone()
        } else {
            a.clone()
        }
    }
}

/// An agent-based host's agent report (D28), from the newest pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentReport {
    /// e.g. `regops`
    pub agent: String,
    #[serde(default)]
    pub agent_version: String,
    /// `finished_at` of the pass (newest wins).
    pub at: DateTime<Utc>,
    /// The host's labels, from the agent's configuration (checked: invalid
    /// keys are dropped).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// Where the applied desired state comes from (credentials removed by
    /// the agent): repository URL, branch, file and commit.
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub revision: String,
    /// The applied `DesiredState` (serde JSON), if sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desired_state: Option<serde_json::Value>,
    /// D33: the agent's engine (its pass's report), the host's `engine`
    /// label unless a definition sets it.
    #[serde(default = "embedded", skip_serializing_if = "is_embedded")]
    pub engine: EngineKind,
}

impl AgentReport {
    /// From the `ReporterInfo` of a pass (D28); `None` without an agent
    /// name. Invalid label keys are dropped and returned.
    pub fn from_reporter(
        reporter: &regent_sdk::proto::ReporterInfo,
        engine: EngineKind,
        at: DateTime<Utc>,
    ) -> Option<(Self, Vec<String>)> {
        let agent = reporter.agent().to_string();
        if agent.is_empty() {
            return None;
        }
        let mut labels = BTreeMap::new();
        let mut dropped = Vec::new();
        for (key, value) in reporter.labels().iter() {
            let (key, value) = (key.to_string(), value.to_string());
            if crate::labels::valid_key(&key) && !crate::labels::RESERVED.contains(&key.as_str()) {
                labels.insert(key, value);
            } else {
                dropped.push(key);
            }
        }
        let desired_state = Some(reporter.desired_state_json().to_string())
            .filter(|s| !s.is_empty())
            .and_then(|s| serde_json::from_str(&s).ok());
        Some((
            Self {
                agent,
                agent_version: reporter.agent_version().to_string(),
                at,
                labels,
                repo: reporter.source_repo().to_string(),
                branch: reporter.source_branch().to_string(),
                path: reporter.source_path().to_string(),
                revision: reporter.source_revision().to_string(),
                desired_state,
                engine,
            },
            dropped,
        ))
    }

    fn newest(a: &Option<Self>, b: &Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(x), Some(y)) => {
                let key = |r: &Self| (r.at, serde_json::to_string(r).ok());
                Some(if key(y) > key(x) {
                    y.clone()
                } else {
                    x.clone()
                })
            }
            (x, y) => x.clone().or_else(|| y.clone()),
        }
    }
}

impl HostDoc {
    /// A host known only by its certificate (self-signed, pending).
    pub fn empty(host_id: &str, now: DateTime<Utc>) -> Self {
        Self {
            kind: "host".to_string(),
            host_id: host_id.to_string(),
            first_seen: now,
            last_seen: now,
            state: HostState::unknown(),
            state_at: None,
            state_cleared: false,
            state_revision: None,
            last_assess: None,
            last_apply: None,
            certs: CertPins::default(),
            agent: None,
            assignments: BTreeMap::new(),
            channel: None,
            remediations: BTreeMap::new(),
        }
    }

    pub fn from_report(
        result: &RegentTaskReport,
        report: ReportRef,
        state_revision: Option<String>,
    ) -> Self {
        let mut doc = Self::empty(result.host_id(), result.finished_at());
        doc.state = HostState::of_result(result);
        doc.state_at = Some(result.finished_at());
        doc.state_revision = state_revision;
        match result.mode() {
            Mode::Assess => doc.last_assess = Some(report),
            Mode::Apply => doc.last_apply = Some(report),
        }
        doc
    }

    /// Host doc from a stored report.
    pub fn from_report_doc(doc: &ReportDoc, report: ReportRef) -> Self {
        let mut host = Self::empty(&doc.host_id, doc.finished_at);
        host.state = doc.state.clone();
        host.state_at = Some(doc.finished_at);
        host.state_revision = doc.state_revision.clone();
        // a report without assignment checked the whole effective state
        {
            let assignment = doc.assignment.as_deref().unwrap_or(WHOLE_STATE);
            host.assignments.insert(
                assignment.to_string(),
                AssignmentState {
                    state: doc.state.clone(),
                    at: doc.finished_at,
                    revision: doc.state_revision.clone(),
                    mode: doc.mode,
                    report: report.clone(),
                    cleared: false,
                },
            );
        }
        // D63: the next Apply's counts; ad hoc runs do not count
        if let Some(history) = &doc.remediation_history
            && doc.mode == Mode::Apply
            && !doc.ad_hoc
        {
            host.remediations.insert(
                doc.assignment.clone().unwrap_or_default(),
                Remediations {
                    history: history.clone(),
                    started_at: doc.started_at,
                    reset_by: None,
                },
            );
        }
        match doc.mode {
            Mode::Assess => host.last_assess = Some(report),
            Mode::Apply => host.last_apply = Some(report),
        }
        host
    }

    /// A doc written before D30 (no state per assignment): its latest state,
    /// necessarily a whole-state check, as [`WHOLE_STATE`].
    fn whole_state_before_d30(&self) -> Option<AssignmentState> {
        if !self.assignments.is_empty() || self.state_cleared {
            return None;
        }
        let at = self.state_at?;
        let (job, report) = [
            (Mode::Assess, &self.last_assess),
            (Mode::Apply, &self.last_apply),
        ]
        .into_iter()
        .find_map(|(job, r)| {
            r.as_ref()
                .filter(|r| r.finished_at == at && !r.cleared)
                .map(|r| (job, r))
        })?;
        Some(AssignmentState {
            state: self.state.clone(),
            at,
            revision: self.state_revision.clone(),
            mode: job,
            report: report.clone(),
            cleared: false,
        })
    }

    /// Commutative, idempotent merge (newest `finished_at` wins).
    pub fn merge(&self, other: &Self) -> Self {
        let a_key = (self.state_at, self.state_cleared);
        let b_key = (other.state_at, other.state_cleared);
        let tie = |d: &Self| serde_json::to_string(&(&d.state, &d.state_revision)).ok();
        let (state, state_at, state_cleared, state_revision) =
            if b_key > a_key || (b_key == a_key && tie(other) > tie(self)) {
                (
                    other.state.clone(),
                    other.state_at,
                    other.state_cleared,
                    other.state_revision.clone(),
                )
            } else {
                (
                    self.state.clone(),
                    self.state_at,
                    self.state_cleared,
                    self.state_revision.clone(),
                )
            };
        Self {
            kind: "host".to_string(),
            host_id: self.host_id.clone(),
            first_seen: self.first_seen.min(other.first_seen),
            last_seen: self.last_seen.max(other.last_seen),
            state,
            state_at,
            state_cleared,
            state_revision,
            last_assess: newest_ref(self.last_assess.clone(), other.last_assess.clone()),
            last_apply: newest_ref(self.last_apply.clone(), other.last_apply.clone()),
            certs: self.certs.merge(&other.certs),
            agent: AgentReport::newest(&self.agent, &other.agent),
            assignments: {
                let mut merged = self.assignments.clone();
                // a doc from before D30 keeps its whole-state check
                let seeds = [self, other].map(|d| d.whole_state_before_d30());
                let seeded = seeds
                    .iter()
                    .flatten()
                    .map(|s| (WHOLE_STATE.to_string(), s.clone()));
                for (assignment, state) in other.assignments.clone().into_iter().chain(seeded) {
                    let (assignment, state) = (&assignment, &state);
                    merged
                        .entry(assignment.clone())
                        .and_modify(|current| *current = AssignmentState::newest(current, state))
                        .or_insert_with(|| state.clone());
                }
                merged
            },
            channel: AgentChannel::newest(&self.channel, &other.channel),
            remediations: {
                let mut merged = self.remediations.clone();
                for (assignment, counts) in &other.remediations {
                    merged
                        .entry(assignment.clone())
                        .and_modify(|current| *current = Remediations::newest(current, counts))
                        .or_insert_with(|| counts.clone());
                }
                merged
            },
        }
    }

    /// Retention reset (D8): clear what refers to `month`; returns whether
    /// anything changed.
    pub fn clear_month(&mut self, month: &str) -> bool {
        let mut changed = false;
        for reference in [&mut self.last_assess, &mut self.last_apply]
            .into_iter()
            .flatten()
        {
            if reference.month == month && !reference.cleared {
                reference.cleared = true;
                changed = true;
            }
        }
        let state_in_month = [&self.last_assess, &self.last_apply]
            .into_iter()
            .flatten()
            .any(|r| r.month == month && Some(r.finished_at) == self.state_at);
        if state_in_month && !self.state_cleared {
            self.state = HostState::unknown();
            self.state_cleared = true;
            self.state_revision = None;
            changed = true;
        }
        // D30: states per assignment from that month
        for state in self.assignments.values_mut() {
            if state.report.month == month && !state.cleared {
                state.state = HostState::unknown();
                state.revision = None;
                state.report.cleared = true;
                state.cleared = true;
                changed = true;
            }
        }
        changed
    }

    /// Months referred to (retention, D8/D30).
    pub fn months(&self) -> BTreeSet<String> {
        [&self.last_assess, &self.last_apply]
            .into_iter()
            .flatten()
            .map(|r| r.month.clone())
            .chain(self.assignments.values().map(|s| s.report.month.clone()))
            .collect()
    }
}

// ---------------------------------------------------------------- settings

/// The single settings document of `regency_settings`.
pub const SETTINGS_DOC_ID: &str = "settings:global";
pub const DEFAULT_RETENTION_MONTHS: i64 = 3;
/// D44: months of audit log kept (`regency_audit_YYYYMM`), apart from
/// `retention_months`.
pub const AUDIT_RETENTION_MONTHS_KEY: &str = "audit_retention_months";
pub const DEFAULT_AUDIT_RETENTION_MONTHS: i64 = 13;
/// D44: commands that change the fleet or the configuration need a
/// `ticket` (change reference).
pub const REQUIRE_TICKET_KEY: &str = "require_ticket";
/// D25: public URL of the agent gateway shown to regops agents (`https://…`);
/// absent or empty = the web client's host and the agent gateway's port.
pub const AGENT_GATEWAY_URL_KEY: &str = "agent_gateway_url";
/// Size limit of a job's log kept with its report (D24), bytes (estimate).
pub const RUN_LOG_MAX_BYTES_KEY: &str = "run_log_max_bytes";
pub const DEFAULT_RUN_LOG_MAX_BYTES: u64 = 1024 * 1024;

/// Settings: free-form keys set by `settings.set` (D8, D13).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsDoc {
    #[serde(rename = "type", default = "settings_kind")]
    pub kind: String,
    #[serde(default)]
    pub values: BTreeMap<String, serde_json::Value>,
}

fn settings_kind() -> String {
    "settings".to_string()
}

impl SettingsDoc {
    pub fn with_defaults() -> Self {
        Self {
            kind: settings_kind(),
            values: BTreeMap::from([
                (
                    "retention_months".to_string(),
                    serde_json::Value::from(DEFAULT_RETENTION_MONTHS),
                ),
                (
                    AUDIT_RETENTION_MONTHS_KEY.to_string(),
                    serde_json::Value::from(DEFAULT_AUDIT_RETENTION_MONTHS),
                ),
                (
                    crate::evidence::HISTORY_MONTHS_KEY.to_string(),
                    serde_json::Value::from(crate::evidence::DEFAULT_HISTORY_MONTHS),
                ),
                (
                    RUN_LOG_MAX_BYTES_KEY.to_string(),
                    serde_json::Value::from(DEFAULT_RUN_LOG_MAX_BYTES),
                ),
                (
                    crate::repl::SETTING_OUTPUT_MAX_BYTES.to_string(),
                    serde_json::Value::from(crate::repl::DEFAULT_OUTPUT_MAX_BYTES),
                ),
            ]),
        }
    }

    /// D24: size limit of the run log kept with a report; 0 = no log kept.
    /// Absent or not a non-negative integer: the default.
    pub fn run_log_max_bytes(&self) -> u64 {
        self.values
            .get(RUN_LOG_MAX_BYTES_KEY)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(DEFAULT_RUN_LOG_MAX_BYTES)
    }

    /// D34: output kept per host of a raw REPL command (beginning kept).
    pub fn repl_output_max_bytes(&self) -> u64 {
        self.values
            .get(crate::repl::SETTING_OUTPUT_MAX_BYTES)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(crate::repl::DEFAULT_OUTPUT_MAX_BYTES)
    }

    /// D66: total size of the files sent with a runbook, at most
    /// [`RUNBOOK_FILES_MAX_BYTES_CEILING`].
    pub fn runbook_files_max_bytes(&self) -> u64 {
        self.values
            .get(RUNBOOK_FILES_MAX_BYTES_KEY)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(DEFAULT_RUNBOOK_FILES_MAX_BYTES)
            .min(RUNBOOK_FILES_MAX_BYTES_CEILING)
    }

    /// D44: absent = the default; `None` if set but not an integer (no
    /// drop then, like `retention_months`).
    pub fn audit_retention_months(&self) -> Option<i64> {
        match self.values.get(AUDIT_RETENTION_MONTHS_KEY) {
            None => Some(DEFAULT_AUDIT_RETENTION_MONTHS),
            Some(value) => value.as_i64(),
        }
    }

    /// D49: like [`audit_retention_months`](Self::audit_retention_months).
    pub fn compliance_history_months(&self) -> Option<i64> {
        match self.values.get(crate::evidence::HISTORY_MONTHS_KEY) {
            None => Some(crate::evidence::DEFAULT_HISTORY_MONTHS),
            Some(value) => value.as_i64(),
        }
    }

    /// D44
    pub fn require_ticket(&self) -> bool {
        self.values
            .get(REQUIRE_TICKET_KEY)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    /// `None` if absent or not an integer (D8 guard: no drop then).
    pub fn retention_months(&self) -> Option<i64> {
        self.values
            .get("retention_months")
            .and_then(serde_json::Value::as_i64)
    }

    fn list(&self, key: &str) -> BTreeSet<String> {
        self.values
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// D13 deny list.
    pub fn revoked_hosts(&self) -> BTreeSet<String> {
        self.list("revoked_hosts")
    }
    pub fn revoked_serials(&self) -> BTreeSet<String> {
        self.list("revoked_serials")
    }
    pub fn revoked_fingerprints(&self) -> BTreeSet<String> {
        self.list("revoked_fingerprints")
    }
}

/// D13 deny-list keys of the settings document.
pub const REVOKED_HOSTS_KEY: &str = "revoked_hosts";
pub const REVOKED_SERIALS_KEY: &str = "revoked_serials";
pub const REVOKED_FINGERPRINTS_KEY: &str = "revoked_fingerprints";

/// Check a deny list set through `settings.set` and write it the way the
/// agent gateway compares it (exact strings): serials as lowercase hex without
/// separators, fingerprints as uppercase `AB:CD:…` SHA-256; entries trimmed,
/// sorted, deduplicated, empty ones dropped. `None` when `key` is not a
/// deny list.
pub fn normalize_revocation(
    key: &str,
    value: &serde_json::Value,
) -> Option<Result<serde_json::Value, String>> {
    let normalize: fn(&str) -> Result<String, String> = match key {
        REVOKED_HOSTS_KEY => |s| Ok(s.to_string()),
        REVOKED_SERIALS_KEY => |s| {
            let hex: String = s
                .chars()
                .filter(|c| !matches!(c, ':' | ' '))
                .collect::<String>()
                .to_ascii_lowercase();
            let hex = hex.strip_prefix("0x").unwrap_or(&hex).to_string();
            if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("{s:?} is not a hexadecimal serial number"));
            }
            Ok(hex)
        },
        REVOKED_FINGERPRINTS_KEY => |s| {
            let s = s.strip_prefix("SHA256:").unwrap_or(s);
            let hex: String = s
                .chars()
                .filter(|c| !matches!(c, ':' | ' '))
                .collect::<String>()
                .to_ascii_uppercase();
            if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!(
                    "{s:?} is not a SHA-256 fingerprint (64 hex digits, AB:CD:… or plain)"
                ));
            }
            Ok(hex
                .as_bytes()
                .chunks(2)
                .map(|pair| String::from_utf8_lossy(pair).into_owned())
                .collect::<Vec<_>>()
                .join(":"))
        },
        _ => return None,
    };
    let Some(items) = value.as_array() else {
        return Some(Err(format!("{key} must be a list of strings")));
    };
    let mut out = BTreeSet::new();
    for item in items {
        let Some(text) = item.as_str() else {
            return Some(Err(format!("{key} must be a list of strings")));
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        match normalize(text) {
            Ok(entry) => {
                out.insert(entry);
            }
            Err(e) => return Some(Err(format!("{key}: {e}"))),
        }
    }
    Some(Ok(serde_json::Value::from(
        out.into_iter().collect::<Vec<_>>(),
    )))
}

// ---------------------------------------------------------------- pauses (D45)

pub fn pause_doc_id(host_id: &str) -> String {
    format!("pause:{host_id}")
}

/// D45: Apply paused on a host (`puppet agent --disable`), in
/// `regency_schedules` next to the schedules it overrides (read by the
/// scheduler, api and the notifier; also for hosts never run). Resuming
/// deletes it; past `until` it no longer counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostPause {
    #[serde(rename = "type")]
    pub kind: String,
    pub host_id: String,
    pub reason: String,
    /// Principal who paused it (stamped by api).
    pub by: String,
    pub since: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
}

impl HostPause {
    pub const KIND: &'static str = "pause";
    /// Longest reason kept.
    pub const MAX_REASON: usize = 500;

    pub fn is_active(&self, now: DateTime<Utc>) -> bool {
        self.until.is_none_or(|until| now < until)
    }

    /// e.g. `paused by User::"alice" until 2026-12-12 10:00 UTC: disk full`.
    pub fn describe(&self) -> String {
        let until = match self.until {
            Some(until) => format!(" until {}", until.format("%Y-%m-%d %H:%M UTC")),
            None => String::new(),
        };
        format!("host paused by {}{until}: {}", self.by, self.reason)
    }
}

// ---------------------------------------------------------------- schedules (D16)

pub fn schedule_doc_id(schedule_id: &str) -> String {
    format!("schedule:{schedule_id}")
}

/// A schedule in `regency_schedules`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    pub schedule_id: String,
    pub recurrence: Recurrence,
    /// `{source_id}/{name}` of an assignment (D23): its hosts, each with
    /// its effective desired state. Empty for a runbook schedule targeting
    /// `selector` (D65).
    #[serde(default)]
    pub assignment: String,
    /// D65: the hosts of a runbook schedule, instead of an assignment's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<LabelSelector>,
    /// D65: each fire time runs this runbook on the hosts (an Apply).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runbook: Option<regent_sdk::RunbookCall>,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// Principal re-checked at fire time (D12).
    pub author: String,
    /// The author's groups when the order was written (the scheduler does not
    /// read accounts; group changes apply at the next upsert).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub author_groups: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// D50: the Git source defining it (read-only in regency, D11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// D59: each fire time applies its hosts in waves (Apply only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waves: Option<crate::rollout::WavePlan>,
}

fn yes() -> bool {
    true
}

impl Schedule {
    /// The hosts it runs on: its assignment's, or its selector's (D65).
    pub fn targets(&self) -> crate::selector::HostSelector {
        match &self.selector {
            Some(selector) => crate::selector::HostSelector {
                selector: Some(selector.clone()),
                ..crate::selector::HostSelector::default()
            },
            None => crate::selector::HostSelector::assignment(self.assignment.clone()),
        }
    }

    /// Checks shared by api (before publishing) and recorder (before
    /// writing).
    pub fn validate(&self) -> Result<(), String> {
        if self.schedule_id.is_empty() || self.schedule_id.contains(['/', ':']) {
            return Err("schedule_id must be non-empty, without '/' or ':'".to_string());
        }
        self.recurrence.validate().map_err(|e| e.to_string())?;
        match (&self.selector, self.assignment.is_empty()) {
            (Some(_), false) => {
                return Err("a schedule targets an assignment or a selector, not both".to_string());
            }
            (Some(_), true) if self.runbook.is_none() => {
                return Err("only runbook schedules target a selector".to_string());
            }
            (Some(_), true) if self.recurrence == Recurrence::OnChange => {
                return Err("an on-change schedule follows an assignment's revision".to_string());
            }
            (Some(_), true) => {}
            (None, _) if split_ref(&self.assignment).is_none() => {
                return Err("assignment must be <source_id>/<name>".to_string());
            }
            (None, _) => {}
        }
        if let Some(call) = &self.runbook {
            if call.name.is_empty() {
                return Err("the runbook needs a name".to_string());
            }
            if self.mode != Mode::Apply {
                return Err("a runbook schedule is an Apply".to_string());
            }
            if self.waves.is_some() {
                return Err("a runbook schedule runs without waves".to_string());
            }
        }
        if self.author.is_empty() {
            return Err("author is required".to_string());
        }
        if let Some(plan) = &self.waves {
            if self.mode != Mode::Apply {
                return Err("waves are for Apply schedules only".to_string());
            }
            plan.validate()?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- catalog (D11)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Git,
    Api,
    Frontend,
    /// D58: workload managers, collected by sourcesync; they only label
    /// hosts defined elsewhere.
    Slurm,
    Pbs,
    Kubernetes,
}

impl SourceKind {
    /// D58: a source collecting labels from a workload manager.
    pub fn collects(self) -> bool {
        matches!(self, Self::Slurm | Self::Pbs | Self::Kubernetes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceDef {
    pub source_id: String,
    pub kind: SourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Directory inside the repository holding `hosts/`, `inventories/`,
    /// `desired_states/` and `assignments/` (D26 layout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default = "default_poll")]
    pub poll_interval_sec: u64,
    /// Git credentials (D9: a reference only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<SecretReference>,
    /// D50: what a Git source may define besides the catalog.
    #[serde(default, skip_serializing_if = "SourceSync::is_off")]
    pub sync: SourceSync,
    /// D58: how a `slurm`, `pbs` or `kubernetes` source is read
    /// (`credentials`: slurmrestd JWT or Kubernetes bearer token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collector: Option<Collector>,
    /// D48: the repository's Ansible inventory (file or folder, relative to
    /// `path`), Git sources only: its groups become the hosts' `group`
    /// label, and Ansible runs use it (`group_vars` / `host_vars`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ansible_inventory: Option<String>,
}

/// D58: reading a workload manager.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Collector {
    /// slurmrestd (`https://slurm.example.org:6820`) or the Kubernetes API
    /// server; Slurm without it is read over SSH (`ssh_host`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// slurmrestd's API version (`v0.0.41` when empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    /// slurmrestd's `X-SLURM-USER-NAME`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// CA of `endpoint` (system roots otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    /// Slurm login node or PBS server reached over SSH (regent-sdk
    /// connection, secrets as references, D9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<ManagedHostBuilder>,
    #[serde(default, rename = "match")]
    pub name_match: NameMatch,
    #[serde(default)]
    pub states: StateKeys,
    /// Kubernetes: node labels copied as `k8s_<key>` (`zone =
    /// "topology.kubernetes.io/zone"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub copy_labels: BTreeMap<String, String>,
    /// `slurm_cluster` / `pbs_server` / `k8s_cluster` (the source id when
    /// empty, or the cluster name Slurm reports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_name: Option<String>,
    /// Polling interval of Slurm and PBS (default 30 s, at least 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_sec: Option<u64>,
    /// State keys read `stale` once the source is unread for this long
    /// (default 5 × the interval, at least 120 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after_sec: Option<u64>,
}

impl Collector {
    pub const DEFAULT_POLL_SEC: u64 = 30;
    pub const MIN_POLL_SEC: u64 = 10;

    pub fn poll_sec(&self) -> u64 {
        self.poll_interval_sec
            .unwrap_or(Self::DEFAULT_POLL_SEC)
            .max(Self::MIN_POLL_SEC)
    }

    pub fn stale_after_sec(&self) -> u64 {
        self.stale_after_sec.unwrap_or(5 * self.poll_sec()).max(120)
    }
}

/// D58: how node names find host ids.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NameMatch {
    /// node name = host id
    #[default]
    Exact,
    /// both compared up to their first dot
    Short,
}

/// D58: which states become `slurm_state` / `pbs_state` values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StateKeys {
    #[default]
    All,
    /// Only the flags (drain, maint, …) and `down` / `error`: no write at
    /// every job start and end.
    Flags,
}

/// D50: a Git source's `schedules/` and `policies/` folders, off unless an
/// admin turns them on (whoever commits there acts as `run_as` / writes
/// Cedar policies).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSync {
    #[serde(default)]
    pub schedules: bool,
    #[serde(default)]
    pub policies: bool,
    /// Author of its schedules (re-checked at fire time, D12): the principal
    /// who last saved the source with `schedules` on, stamped by api.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_as: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_as_groups: Vec<String>,
}

impl SourceSync {
    pub fn is_off(&self) -> bool {
        *self == Self::default()
    }
}

fn default_poll() -> u64 {
    300
}

/// The commit a Git source was last synchronized at (D28), in
/// `regency_state` as `source_head:{source_id}`; newest `at` wins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceHeadDoc {
    pub source_id: String,
    pub repo: String,
    pub branch: String,
    pub revision: String,
    pub at: DateTime<Utc>,
}

pub fn source_head_doc_id(source_id: &str) -> String {
    format!("source_head:{source_id}")
}

impl SourceHeadDoc {
    pub fn merge(&self, other: &Self) -> Self {
        if (other.at, &other.revision) > (self.at, &self.revision) {
            other.clone()
        } else {
            self.clone()
        }
    }

    /// Does an agent's repository (D28) designate this source's? URLs are
    /// compared without scheme, credentials, trailing `/` or `.git`, case
    /// insensitively; the branch must be the same.
    pub fn serves(&self, repo: &str, branch: &str) -> bool {
        !repo.is_empty()
            && self.branch == branch
            && normalize_repo(&self.repo) == normalize_repo(repo)
    }
}

/// A repository URL reduced to host and path (D28), e.g.
/// `git@github.com:org/infra.git` and `https://u:t@github.com/org/infra/`
/// both give `github.com/org/infra`.
pub fn normalize_repo(url: &str) -> String {
    let url = url.trim();
    let rest = match url.split_once("://") {
        Some((_, rest)) => rest.to_string(),
        // scp-like `user@host:path`
        None => url.replacen(':', "/", 1),
    };
    let end = rest.find('/').unwrap_or(rest.len());
    let rest = match rest[..end].rsplit_once('@') {
        Some((_, host)) => format!("{host}{}", &rest[end..]),
        None => rest,
    };
    let rest = rest.trim_end_matches('/');
    rest.strip_suffix(".git").unwrap_or(rest).to_lowercase()
}

/// A former inventory document (D26, removed by D29: assignments select
/// their hosts themselves). Only read so that it can be deleted (sourcesync
/// removes those of Git sources); nothing else uses it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormerInventory {
    pub source_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostDef {
    pub source_id: String,
    pub host_id: String,
    pub builder: ManagedHostBuilder,
    /// The host's own labels (D26: they decide which inventories it is in;
    /// `host` and `source` are built in, not stored).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// D33: the engine checking this host, exposed as the built-in label
    /// `engine`.
    #[serde(default = "embedded", skip_serializing_if = "is_embedded")]
    pub engine: EngineKind,
    /// D48: its groups in its source's Ansible inventory (set by sourcesync
    /// only), exposed as the built-in multi-valued label `group`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// D58: the workload-manager sources labelling it (merged in memory by
    /// [`crate::wlm::hostdefs`], never stored), in the built-in `source`.
    #[serde(skip)]
    pub collected_sources: Vec<String>,
    /// D61: the credential (`{source_id}/{name}`) the runners log in with;
    /// it replaces the builder's authentication when tasks are built
    /// ([`crate::credential`]), so editing it reaches every host using it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// D61: `credential:{source_id}:{name}`, a named secret reference the
/// runners log in with (D9: the reference, never the secret), chosen by
/// host definitions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialDef {
    pub source_id: String,
    pub name: String,
    pub kind: CredentialKind,
    /// The login (`SshKey` only: a password's secret holds its own).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    pub secret: SecretReference,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// D61: what a credential's secret holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    /// An OpenSSH private key (SSH, SSHOQ).
    SshKey,
    /// `{"Username": …, "Password": …}` (SSH, SSHOQ).
    Password,
    /// A bearer token (SSHOQ).
    Token,
}

impl CredentialDef {
    /// `{source_id}/{name}`.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.source_id, self.name)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() || self.name.contains(['/', ':']) {
            return Err("credential name must be non-empty, without '/' or ':'".to_string());
        }
        if self.secret.sec_ref().trim().is_empty() {
            return Err(format!(
                "credential {}: a secret reference is required",
                self.name
            ));
        }
        match (self.kind, self.username.trim().is_empty()) {
            (CredentialKind::SshKey, true) => Err(format!(
                "credential {}: an SSH key needs the user it logs in as",
                self.name
            )),
            (CredentialKind::Password | CredentialKind::Token, false) => Err(format!(
                "credential {}: a password's or token's secret holds the login (no username)",
                self.name
            )),
            _ => Ok(()),
        }
    }
}

/// D63/D64: `runbook:{source_id}:{name}`, actions run on a host (an
/// attribute's remediation, or an ad hoc run). Names are unique fleet-wide
/// ([`crate::runbooks`]). A script holds its text or its files; one linked
/// to a Git source (D66) holds the link only, its files are in
/// [`RunbookFiles`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredRunbookDef")]
pub struct RunbookDef {
    pub source_id: String,
    pub runbook: Runbook,
}

/// Up to 0.23.0 the description was next to the runbook.
#[derive(Deserialize)]
struct StoredRunbookDef {
    source_id: String,
    runbook: Runbook,
    #[serde(default)]
    description: String,
}

impl From<StoredRunbookDef> for RunbookDef {
    fn from(stored: StoredRunbookDef) -> Self {
        let StoredRunbookDef {
            source_id,
            mut runbook,
            description,
        } = stored;
        if runbook.description.is_none() && !description.is_empty() {
            runbook.description = Some(description);
        }
        Self { source_id, runbook }
    }
}

impl RunbookDef {
    pub fn name(&self) -> &str {
        &self.runbook.name
    }

    /// `{source_id}/{name}`.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.source_id, self.runbook.name)
    }

    /// D66: the Git sources its scripts are linked to.
    pub fn linked_sources(&self) -> BTreeSet<String> {
        self.runbook
            .scripts()
            .filter_map(|script| script.source.clone())
            .collect()
    }

    /// Same actions, whatever the documentation (D66).
    pub fn runs_the_same(&self, other: &Self) -> bool {
        self.runbook == other.runbook
            || self.runbook.clone().without_documentation()
                == other.runbook.clone().without_documentation()
    }

    pub fn validate(&self) -> Result<(), String> {
        let name = &self.runbook.name;
        if name.is_empty() || name.contains(['/', ':']) {
            return Err("runbook name must be non-empty, without '/' or ':'".to_string());
        }
        self.runbook.check().map_err(|e| e.to_string())?;
        for script in self.runbook.scripts() {
            let entrypoint = script.entrypoint.as_deref().unwrap_or_default();
            match &script.source {
                Some(source) if source.is_empty() || source.contains(['/', ':']) => {
                    return Err(format!(
                        "runbook {name}: Source {source:?} is not a source id"
                    ));
                }
                Some(source) if !script.files.is_empty() => {
                    return Err(format!(
                        "runbook {name}: script {entrypoint}: its files come from source {source}, not from the runbook"
                    ));
                }
                None if !script.is_resolved() => {
                    return Err(format!(
                        "runbook {name}: script {entrypoint}: give the Source it comes from, or its files"
                    ));
                }
                Some(_) | None => {}
            }
        }
        Ok(())
    }
}

/// D66: the setting limiting the files of one runbook, and its bounds.
pub const RUNBOOK_FILES_MAX_BYTES_KEY: &str = "runbook_files_max_bytes";
pub const DEFAULT_RUNBOOK_FILES_MAX_BYTES: u64 = 256 * 1024;
pub const RUNBOOK_FILES_MAX_BYTES_CEILING: u64 = 1024 * 1024;

pub type ScriptFiles = BTreeMap<String, ScriptFile>;

pub fn files_bytes(files: &ScriptFiles) -> u64 {
    files
        .values()
        .map(|file| file.bytes().map_or(0, |bytes| bytes.len() as u64))
        .sum()
}

/// What a script asks of a Git source (D66).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ScriptLink {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    pub entrypoint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

impl ScriptLink {
    /// The source `script` is linked to, and what it asks of it.
    pub fn of(script: &ScriptAction) -> Option<(&str, Self)> {
        let source = script.source.as_deref()?;
        Some((
            source,
            Self {
                r#ref: script.r#ref.clone(),
                entrypoint: script.entrypoint.clone()?,
                include: script.include.clone(),
                exclude: script.exclude.clone(),
            },
        ))
    }
}

/// The files of one link, as last read from Git.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkedScript {
    pub link: ScriptLink,
    /// The commit these files were first read at; empty = never read.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: ScriptFiles,
    /// Why the last read failed; the files stay the last good ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// D66: `runbook_files:{source_id}:{runbook source}:{name}`: what a Git
/// source gives the scripts of one runbook linked to it. Written by
/// sourcesync only; its item's `revision` covers the files, not the commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunbookFiles {
    pub source_id: String,
    /// `{source_id}/{name}` of the runbook.
    pub runbook: String,
    pub scripts: Vec<LinkedScript>,
}

impl RunbookFiles {
    /// What was read for this very link: after an edit of the link, the
    /// files of the former one are never used.
    pub fn script(&self, link: &ScriptLink) -> Option<&LinkedScript> {
        self.scripts.iter().find(|script| script.link == *link)
    }

    pub fn into_item(self) -> CatalogItem {
        let content: Vec<(&ScriptLink, &ScriptFiles)> = self
            .scripts
            .iter()
            .map(|script| (&script.link, &script.files))
            .collect();
        let content = serde_json::to_string(&content).unwrap_or_default();
        CatalogItem {
            revision: format!("{:016x}", crate::hashing::stable_hash(&content)),
            body: CatalogBody::RunbookFiles(self),
        }
    }
}

pub fn runbook_files_doc_id(source_id: &str, runbook: &str) -> String {
    format!(
        "runbook_files:{source_id}:{}",
        runbook.replacen('/', ":", 1)
    )
}

pub fn credential_doc_id(reference: &str) -> Option<String> {
    split_ref(reference).map(|(source, name)| format!("credential:{source}:{name}"))
}

/// A path inside a repository: relative, never leaving it.
pub fn relative_path(path: &str) -> bool {
    !path.trim().is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && path.split('/').all(|part| part != "..")
}

pub fn embedded() -> EngineKind {
    EngineKind::Embedded
}

pub fn is_embedded(engine: &EngineKind) -> bool {
    *engine == EngineKind::Embedded
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesiredStateDef {
    pub source_id: String,
    pub name: String,
    pub state: CatalogState,
}

/// A desired state of the catalog, for one engine (D33). Same forms as
/// regent-sdk's `EngineState`: a plain `DesiredState` is embedded (and is
/// written untagged, as before D33); Ansible is `{"Ansible": {..}}`
/// (YAML `!Ansible`).
#[derive(Debug, Clone)]
pub enum CatalogState {
    Embedded(DesiredState),
    Ansible(AnsibleDesiredState),
}

/// One layer of an Ansible stack: a role and its vars, whose files come
/// from a Git source of the catalog (D33: the source itself).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct AnsibleDesiredState {
    /// A role of the stack; empty for a playbook (D48).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// D48: a playbook of the Git source, run as it is (alone in its
    /// assignment's stack; `vars` are then its extra vars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub vars: serde_json::Map<String, serde_json::Value>,
    /// Git source holding the role (`roles/`, `requirements.yml`). Required
    /// for API/frontend states; a Git source's own states use that source
    /// and may not name another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

impl AnsibleDesiredState {
    pub fn validate(&self) -> Result<(), String> {
        match (self.role.trim().is_empty(), &self.playbook) {
            (true, None) => {
                return Err("an Ansible desired state needs a role or a playbook".to_string());
            }
            (false, Some(_)) => {
                return Err(
                    "an Ansible desired state has a role or a playbook, not both".to_string(),
                );
            }
            (true, Some(playbook)) if !relative_path(playbook) => {
                return Err(format!(
                    "Playbook {playbook:?}: a path inside the source, without '..'"
                ));
            }
            _ => {}
        }
        if let Some(content) = &self.content
            && (content.is_empty() || content.contains(['/', ':']))
        {
            return Err("Content must be a source id".to_string());
        }
        Ok(())
    }

    pub fn layer(&self) -> AnsibleLayer {
        AnsibleLayer {
            role: self.role.clone(),
            vars: self.vars.clone(),
        }
    }

    /// The Git source holding its role, for a state defined by `source_id`.
    pub fn content_source<'a>(&'a self, source_id: &'a str) -> &'a str {
        self.content.as_deref().unwrap_or(source_id)
    }
}

impl CatalogState {
    pub fn engine(&self) -> EngineKind {
        match self {
            CatalogState::Embedded(_) => EngineKind::Embedded,
            CatalogState::Ansible(_) => EngineKind::Ansible,
        }
    }

    pub fn as_embedded(&self) -> Option<&DesiredState> {
        match self {
            CatalogState::Embedded(state) => Some(state),
            CatalogState::Ansible(_) => None,
        }
    }

    pub fn as_ansible(&self) -> Option<&AnsibleDesiredState> {
        match self {
            CatalogState::Ansible(state) => Some(state),
            CatalogState::Embedded(_) => None,
        }
    }
}

impl From<DesiredState> for CatalogState {
    fn from(state: DesiredState) -> Self {
        CatalogState::Embedded(state)
    }
}

impl Serialize for CatalogState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            CatalogState::Embedded(state) => state.serialize(serializer),
            CatalogState::Ansible(state) => {
                serializer.serialize_newtype_variant("CatalogState", 1, "Ansible", state)
            }
        }
    }
}

impl<'de> Deserialize<'de> for CatalogState {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{self, EnumAccess, MapAccess, VariantAccess};

        const VARIANTS: &[&str] = &["Embedded", "Ansible"];

        #[derive(Deserialize)]
        enum Tag {
            Embedded,
            Ansible,
        }

        struct StateVisitor;

        impl<'de> de::Visitor<'de> for StateVisitor {
            type Value = CatalogState;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a desired state, or `Ansible: {Role, Vars, Content}`")
            }

            fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<CatalogState, A::Error> {
                let (tag, variant) = data.variant::<Tag>()?;
                Ok(match tag {
                    Tag::Embedded => CatalogState::Embedded(variant.newtype_variant()?),
                    Tag::Ansible => CatalogState::Ansible(variant.newtype_variant()?),
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<CatalogState, A::Error> {
                let Some(key) = map.next_key::<String>()? else {
                    return Ok(CatalogState::Embedded(DesiredState::new()));
                };
                let state = match key.as_str() {
                    "Embedded" => CatalogState::Embedded(map.next_value()?),
                    "Ansible" => CatalogState::Ansible(map.next_value()?),
                    "Attributes" => CatalogState::Embedded(DesiredState {
                        attributes: map.next_value()?,
                    }),
                    other => return Err(de::Error::unknown_variant(other, VARIANTS)),
                };
                if let Some(extra) = map.next_key::<String>()? {
                    return Err(de::Error::unknown_field(&extra, &[]));
                }
                Ok(state)
            }
        }

        deserializer.deserialize_any(StateVisitor)
    }
}

/// An assignment (D23, D27, D29): the hosts whose labels match `selector`
/// get its stack of desired states, the first being the base and each next
/// one overriding the previous ones (last wins). A host gets every
/// assignment selecting it; their final states add up, in `priority` order
/// (lower first), then by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "AssignmentDoc")]
pub struct AssignmentDef {
    pub source_id: String,
    pub name: String,
    /// The hosts it applies to (D26 matchers, `{}` = every host).
    pub selector: LabelSelector,
    /// Schedule among the assignments of a host: lower first (D29).
    #[serde(default)]
    pub priority: i32,
    /// `{source_id}/{name}` of each desired state, base first (D27).
    pub desired_states: Vec<String>,
    /// D49: attributes of the final state neither assessed nor applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<Waiver>,
}

/// D49: an attribute (by `Name`) left out of an assignment, with why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiver {
    pub rule: String,
    pub reason: String,
}

/// Stored form, also reading a stack written as one `desired_state`
/// (before D27). `selector` is required: a document without it (former
/// shapes) is unreadable, never "every host".
#[derive(Deserialize)]
struct AssignmentDoc {
    source_id: String,
    name: String,
    selector: LabelSelector,
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    desired_states: Vec<String>,
    #[serde(default)]
    desired_state: Option<String>,
    #[serde(default)]
    exclude: Vec<Waiver>,
}

impl From<AssignmentDoc> for AssignmentDef {
    fn from(doc: AssignmentDoc) -> Self {
        let mut desired_states = doc.desired_states;
        if desired_states.is_empty()
            && let Some(one) = doc.desired_state
        {
            desired_states.push(one);
        }
        Self {
            source_id: doc.source_id,
            name: doc.name,
            selector: doc.selector,
            priority: doc.priority,
            desired_states,
            exclude: doc.exclude,
        }
    }
}

impl AssignmentDef {
    /// `{source_id}/{name}`.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.source_id, self.name)
    }

    /// Schedule of a host's assignments (D29): priority, then name, then
    /// source (only to be deterministic: same priority and name is
    /// [`ambiguous_with`](Self::ambiguous_with)).
    pub fn order_key(&self) -> (i32, &str, &str) {
        (self.priority, &self.name, &self.source_id)
    }

    /// Whether `other` cannot be ordered against this one (D29: same
    /// priority and same name, from another source).
    pub fn ambiguous_with(&self, other: &AssignmentDef) -> bool {
        self.priority == other.priority
            && self.name == other.name
            && self.source_id != other.source_id
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() || self.name.contains(['/', ':']) {
            return Err("assignment name must be non-empty, without '/' or ':'".to_string());
        }
        if self.desired_states.is_empty() {
            return Err("an assignment needs at least one desired state".to_string());
        }
        for (i, state) in self.desired_states.iter().enumerate() {
            if split_ref(state).is_none() {
                return Err(format!(
                    "desired state {state:?} must be <source_id>/<name>"
                ));
            }
            if self.desired_states[..i].contains(state) {
                return Err(format!("desired state {state} is twice in the stack"));
            }
        }
        for (i, waiver) in self.exclude.iter().enumerate() {
            if waiver.rule.trim().is_empty() {
                return Err("an excluded rule needs the attribute's Name".to_string());
            }
            if waiver.reason.trim().is_empty() {
                return Err(format!(
                    "excluded rule {}: a reason is required",
                    waiver.rule
                ));
            }
            if self.exclude[..i].iter().any(|w| w.rule == waiver.rule) {
                return Err(format!("rule {} is excluded twice", waiver.rule));
            }
        }
        Ok(())
    }
}

/// The assignment among `others` that cannot be ordered against `def`
/// (same priority and name, D29), if any: such an assignment is refused.
pub fn ambiguous_assignment<'a>(
    def: &AssignmentDef,
    others: impl IntoIterator<Item = &'a AssignmentDef>,
) -> Option<&'a AssignmentDef> {
    others.into_iter().find(|o| def.ambiguous_with(o))
}

/// Why an assignment is refused next to `other` (D29).
pub fn ambiguity_message(def: &AssignmentDef, other: &AssignmentDef) -> String {
    format!(
        "assignments {} and {} have the same priority ({}) and the same name: their order is ambiguous; change the priority or the name of one of them",
        def.reference(),
        other.reference(),
        def.priority
    )
}

/// A catalog item (one CouchDB doc each).
// few, rarely copied documents: boxing variants would only add noise
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CatalogBody {
    Source(SourceDef),
    /// Former inventory (D29): read to be deleted only.
    Inventory(FormerInventory),
    Hostdef(HostDef),
    DesiredState(DesiredStateDef),
    Assignment(AssignmentDef),
    SourceRevision(SourceRevision),
    /// D58: labels a workload manager gives one host.
    Labels(CollectedLabels),
    /// D58: the last read of a workload-manager source.
    CollectorStatus(CollectorStatus),
    /// D61: a named secret reference hosts log in with.
    Credential(CredentialDef),
    /// D63/D64: a runbook.
    Runbook(RunbookDef),
    /// D66: the files of a runbook's linked scripts.
    RunbookFiles(RunbookFiles),
}

/// D58: `labels:{source_id}:{host_id}`, written by recorder from
/// `catalog.labels` only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectedLabels {
    pub source_id: String,
    pub host_id: String,
    /// Reserved keys (`slurm_state`, …) → their values.
    pub labels: BTreeMap<String, Vec<String>>,
    /// When the node last changed (Unix seconds).
    pub observed_at: i64,
}

/// D58: `collector:{source_id}`, written by recorder from `catalog.labels`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectorStatus {
    pub source_id: String,
    /// Last successful read (Unix seconds); 0 = never.
    pub read_at: i64,
    pub nodes: u32,
    pub matched: u32,
    /// Node names matching no host (at most 50).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmatched: Vec<String>,
    /// Node names matching several hosts: no labels (at most 50).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clashes: Vec<String>,
    /// The last read's error, if it failed (`read_at` keeps the last success).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn collected_labels_doc_id(source_id: &str, host_id: &str) -> String {
    format!("labels:{source_id}:{host_id}")
}

pub fn collector_status_doc_id(source_id: &str) -> String {
    format!("collector:{source_id}")
}

/// D33: the commit a Git source was last synced at (the item's `revision`),
/// the content revision of the Ansible states using its roles. Kept in the
/// catalog, which scheduler and api follow; written by recorder on
/// `catalog.source_synced` when the commit changes, never by a client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceRevision {
    pub source_id: String,
}

pub fn source_revision_doc_id(source_id: &str) -> String {
    format!("source_revision:{source_id}")
}

/// A catalog item with its source revision (commit sha, content hash).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogItem {
    #[serde(flatten)]
    pub body: CatalogBody,
    pub revision: String,
}

impl CatalogItem {
    /// Checks of an item's content shared by api, recorder and
    /// sourcesync (names, label keys, references).
    pub fn validate(&self) -> Result<(), String> {
        let name_ok = |what: &str, name: &str| {
            if name.is_empty() || name.contains(['/', ':']) {
                Err(format!("{what} must be non-empty, without '/' or ':'"))
            } else {
                Ok(())
            }
        };
        match &self.body {
            CatalogBody::Source(d) => {
                name_ok("source id", &d.source_id)?;
                match &d.ansible_inventory {
                    Some(_) if d.kind != SourceKind::Git => {
                        Err("an Ansible inventory is read from a Git source only".to_string())
                    }
                    Some(path) if !relative_path(path) => Err(format!(
                        "Ansible inventory {path:?}: a path inside the source, without '..'"
                    )),
                    _ => Ok(()),
                }
            }
            CatalogBody::Inventory(_) => Err(
                "inventories are gone (D29): an assignment selects its hosts with a label selector"
                    .to_string(),
            ),
            CatalogBody::DesiredState(d) => {
                name_ok("desired state name", &d.name)?;
                match &d.state {
                    CatalogState::Embedded(_) => Ok(()),
                    CatalogState::Ansible(state) => state.validate(),
                }
            }
            CatalogBody::Assignment(d) => d.validate(),
            CatalogBody::SourceRevision(d) => name_ok("source id", &d.source_id),
            CatalogBody::Labels(d) => {
                name_ok("host id", &d.host_id)?;
                match d
                    .labels
                    .keys()
                    .find(|k| !crate::labels::valid_key(k) || !crate::labels::is_collected(k))
                {
                    Some(key) => Err(format!(
                        "collected label {key:?} must start with {}",
                        crate::labels::COLLECTED_PREFIXES.join(", ")
                    )),
                    None => Ok(()),
                }
            }
            CatalogBody::CollectorStatus(d) => name_ok("source id", &d.source_id),
            CatalogBody::Credential(d) => d.validate(),
            CatalogBody::Runbook(d) => d.validate(),
            CatalogBody::RunbookFiles(d) => match split_ref(&d.runbook) {
                Some(_) => name_ok("source id", &d.source_id),
                None => Err(format!(
                    "runbook {:?} must be <source_id>/<name>",
                    d.runbook
                )),
            },
            CatalogBody::Hostdef(d) => {
                name_ok("host id", &d.host_id)?;
                if let Some(credential) = &d.credential
                    && split_ref(credential).is_none()
                {
                    return Err(format!(
                        "credential {credential:?} must be <source_id>/<name>"
                    ));
                }
                if d.builder.id != d.host_id {
                    return Err("hostdef: builder id and host_id differ".to_string());
                }
                if let Some(group) = d
                    .groups
                    .iter()
                    .find(|g| g.is_empty() || g.contains(crate::labels::VALUES_SEPARATOR))
                {
                    return Err(format!("Ansible group {group:?}: empty or with a ','"));
                }
                crate::labels::check_user_labels(&d.labels)
            }
        }
    }

    pub fn source_id(&self) -> &str {
        match &self.body {
            CatalogBody::Source(d) => &d.source_id,
            CatalogBody::Inventory(d) => &d.source_id,
            CatalogBody::Hostdef(d) => &d.source_id,
            CatalogBody::DesiredState(d) => &d.source_id,
            CatalogBody::Assignment(d) => &d.source_id,
            CatalogBody::SourceRevision(d) => &d.source_id,
            CatalogBody::Labels(d) => &d.source_id,
            CatalogBody::CollectorStatus(d) => &d.source_id,
            CatalogBody::Credential(d) => &d.source_id,
            CatalogBody::Runbook(d) => &d.source_id,
            CatalogBody::RunbookFiles(d) => &d.source_id,
        }
    }

    pub fn doc_id(&self) -> String {
        match &self.body {
            CatalogBody::Source(d) => format!("source:{}", d.source_id),
            CatalogBody::Inventory(d) => format!("inventory:{}:{}", d.source_id, d.name),
            CatalogBody::Hostdef(d) => format!("hostdef:{}:{}", d.source_id, d.host_id),
            CatalogBody::DesiredState(d) => format!("desired_state:{}:{}", d.source_id, d.name),
            CatalogBody::Assignment(d) => format!("assignment:{}:{}", d.source_id, d.name),
            CatalogBody::SourceRevision(d) => source_revision_doc_id(&d.source_id),
            CatalogBody::Labels(d) => collected_labels_doc_id(&d.source_id, &d.host_id),
            CatalogBody::CollectorStatus(d) => collector_status_doc_id(&d.source_id),
            CatalogBody::Credential(d) => format!("credential:{}:{}", d.source_id, d.name),
            CatalogBody::Runbook(d) => format!("runbook:{}:{}", d.source_id, d.runbook.name),
            CatalogBody::RunbookFiles(d) => runbook_files_doc_id(&d.source_id, &d.runbook),
        }
    }
}

/// Splits `{source_id}/{name}`.
pub fn split_ref(reference: &str) -> Option<(&str, &str)> {
    reference
        .split_once('/')
        .filter(|(s, n)| !s.is_empty() && !n.is_empty())
}

pub fn desired_state_doc_id(reference: &str) -> Option<String> {
    split_ref(reference).map(|(source, name)| format!("desired_state:{source}:{name}"))
}

pub fn assignment_doc_id(reference: &str) -> Option<String> {
    split_ref(reference).map(|(source, name)| format!("assignment:{source}:{name}"))
}

// ---------------------------------------------------------------- users, policies (D12)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    User,
    ServiceAccount,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenHash {
    pub token_id: String,
    /// argon2id PHC string.
    pub hash: String,
    /// D39: what it is for, given at creation.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// D39, Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    /// D39: refused from then on (Unix seconds); `None` = never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "is_full_scope")]
    pub scope: crate::identity::TokenScope,
    /// D39: last authentication with it, to the hour (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<i64>,
}

fn is_full_scope(scope: &crate::identity::TokenScope) -> bool {
    *scope == crate::identity::TokenScope::Full
}

impl TokenHash {
    pub fn expired(&self, now: i64) -> bool {
        self.expires_at.is_some_and(|at| now >= at)
    }
}

/// A local account in `regency_users` (`user:{name}`); hashes only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDoc {
    pub name: String,
    pub account: AccountKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<TokenHash>,
    #[serde(default)]
    pub groups: BTreeSet<String>,
    #[serde(default)]
    pub disabled: bool,
    /// The bootstrap admin: can be disabled, not deleted (D12).
    #[serde(default)]
    pub bootstrap: bool,
    /// D36: session tokens issued before (Unix seconds) are refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions_after: Option<i64>,
    /// D37: second factor of a local user; set only by `user.mfa`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mfa: Option<MfaDoc>,
    /// D39: when the password was last set (Unix seconds); `None` = before
    /// D39 (never expires until changed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_changed_at: Option<i64>,
    /// D39: hashes of the previous passwords, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub password_history: Vec<String>,
    /// D39: set by an admin's password reset; sign-ins can then only
    /// change the password.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub must_change_password: bool,
    /// D54: a service account's kind, set by admins (`None`: integration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<crate::identity::ActorKind>,
    /// D53: provisioned by an identity provider through SCIM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scim: Option<ScimLink>,
}

/// D53: what SCIM knows of an account it provisioned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScimLink {
    /// The SCIM resource id (regency's, stable).
    pub id: String,
    /// The identity provider's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<String>,
    /// Unix seconds.
    pub created_at: i64,
    pub updated_at: i64,
}

/// D53: a group pushed by an identity provider (`scim_group:{id}` in
/// `regency_users`); its members get its name as an external group (mapped
/// by `group_mappings`, D39).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScimGroupDoc {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    /// SCIM ids of the member accounts.
    #[serde(default)]
    pub members: BTreeSet<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

pub fn scim_group_doc_id(id: &str) -> String {
    format!("scim_group:{id}")
}

impl UserDoc {
    /// D53: an account of an identity provider (SCIM, no password): it
    /// signs in through OIDC or LDAP, and SCIM's `active` gates that.
    pub fn scim_managed(&self) -> bool {
        self.scim.is_some() && self.password_hash.is_none() && self.account == AccountKind::User
    }

    /// D54: users are `human`.
    pub fn actor(&self) -> crate::identity::ActorKind {
        match self.account {
            AccountKind::User => crate::identity::ActorKind::Human,
            AccountKind::ServiceAccount => self.kind.unwrap_or_default(),
        }
    }

    /// D39: what the account is still to do before using regency.
    pub fn pending_step(
        &self,
        settings: &crate::identity::IdentitySettings,
        now: i64,
    ) -> Option<PendingStep> {
        if self.account != AccountKind::User || self.password_hash.is_none() {
            return None;
        }
        if self.must_change_password || settings.password_expired(self.password_changed_at, now) {
            return Some(PendingStep::ChangePassword);
        }
        if settings.mfa_required && self.mfa.is_none() {
            return Some(PendingStep::SetUpSecondFactor);
        }
        None
    }
}

/// D39: a sign-in that may only finish setting its account up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingStep {
    ChangePassword,
    SetUpSecondFactor,
}

impl PendingStep {
    pub fn as_str(self) -> &'static str {
        match self {
            PendingStep::ChangePassword => "change_password",
            PendingStep::SetUpSecondFactor => "set_up_second_factor",
        }
    }
}

/// D37: a local user's second factors (a TOTP app, D53 security keys and
/// passkeys) and recovery codes. Present = the account has a second factor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MfaDoc {
    /// The TOTP secret, encrypted by api (AES-256-GCM, `api.mfa_seal_key`,
    /// D52): never in clear on RabbitMQ or in CouchDB. Empty = no TOTP app.
    #[serde(default)]
    pub totp_secret: String,
    /// Unix seconds.
    pub enabled_at: i64,
    /// SHA-256 (hex) of the unused recovery codes.
    #[serde(default)]
    pub recovery_codes: Vec<String>,
    /// D53: WebAuthn credentials (public keys, nothing secret).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<SecurityKeyDoc>,
}

impl MfaDoc {
    pub fn has_totp(&self) -> bool {
        !self.totp_secret.is_empty()
    }

    fn is_empty(&self) -> bool {
        !self.has_totp() && self.keys.is_empty()
    }
}

/// D53: a WebAuthn credential of a local user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityKeyDoc {
    /// Credential id, base64url.
    pub id: String,
    /// Given by the user ("YubiKey 5", "laptop passkey").
    pub name: String,
    /// webauthn-rs `SecurityKey` (public key, signature counter).
    pub credential: serde_json::Value,
    /// Unix seconds.
    pub added_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<i64>,
}

/// D37: what a `user.mfa` command changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MfaChange {
    Enable(MfaDoc),
    /// By the user, or by an admin (api checked `user.upsert`).
    Disable,
    UseRecoveryCode {
        code_hash: String,
    },
    NewRecoveryCodes {
        code_hashes: Vec<String>,
    },
    /// D52: the same secret sealed with api's current key; ignored unless
    /// the stored one is still `from` (a new enrolment wins).
    Reseal {
        from: String,
        to: String,
    },
    /// D53: the TOTP app only (security keys stay).
    RemoveTotp,
    /// D53: `recovery_codes` start the account's codes when it had no
    /// second factor yet; otherwise they are ignored.
    AddKey {
        key: SecurityKeyDoc,
        recovery_codes: Vec<String>,
    },
    RemoveKey {
        id: String,
    },
    /// D53: the credential after a sign-in (signature counter); ignored
    /// when the key was removed meanwhile.
    KeyUsed {
        id: String,
        credential: serde_json::Value,
        at: i64,
    },
}

impl MfaChange {
    /// The account's factor after the change; `Err` when it does not apply.
    pub fn apply(&self, current: Option<&MfaDoc>) -> Result<Option<MfaDoc>, String> {
        match self {
            MfaChange::Enable(mfa) => {
                let mut mfa = mfa.clone();
                if let Some(current) = current {
                    for key in &current.keys {
                        if !mfa.keys.iter().any(|k| k.id == key.id) {
                            mfa.keys.push(key.clone());
                        }
                    }
                }
                Ok(Some(mfa))
            }
            MfaChange::Disable => Ok(None),
            MfaChange::RemoveTotp => {
                let mut mfa = current.cloned().ok_or("no second factor")?;
                mfa.totp_secret.clear();
                Ok((!mfa.is_empty()).then_some(mfa))
            }
            MfaChange::AddKey {
                key,
                recovery_codes,
            } => {
                let mut mfa = match current {
                    Some(mfa) => mfa.clone(),
                    None if recovery_codes.is_empty() => {
                        return Err("a first second factor comes with recovery codes".to_string());
                    }
                    None => MfaDoc {
                        totp_secret: String::new(),
                        enabled_at: key.added_at,
                        recovery_codes: recovery_codes.clone(),
                        keys: Vec::new(),
                    },
                };
                if mfa.keys.iter().any(|k| k.id == key.id) {
                    return Err("this security key is already registered".to_string());
                }
                mfa.keys.push(key.clone());
                Ok(Some(mfa))
            }
            MfaChange::RemoveKey { id } => {
                let mut mfa = current.cloned().ok_or("no second factor")?;
                let before = mfa.keys.len();
                mfa.keys.retain(|k| k.id != *id);
                if mfa.keys.len() == before {
                    return Err("no such security key".to_string());
                }
                Ok((!mfa.is_empty()).then_some(mfa))
            }
            MfaChange::KeyUsed { id, credential, at } => Ok(current.cloned().map(|mut mfa| {
                if let Some(key) = mfa.keys.iter_mut().find(|k| k.id == *id) {
                    key.credential = credential.clone();
                    key.last_used = Some(key.last_used.map_or(*at, |last| last.max(*at)));
                }
                mfa
            })),
            MfaChange::UseRecoveryCode { code_hash } => {
                let mut mfa = current.cloned().ok_or("no second factor to recover")?;
                let before = mfa.recovery_codes.len();
                mfa.recovery_codes.retain(|c| c != code_hash);
                if mfa.recovery_codes.len() == before {
                    return Err("recovery code already used or unknown".to_string());
                }
                Ok(Some(mfa))
            }
            MfaChange::NewRecoveryCodes { code_hashes } => {
                let mut mfa = current.cloned().ok_or("no second factor")?;
                mfa.recovery_codes = code_hashes.clone();
                Ok(Some(mfa))
            }
            MfaChange::Reseal { from, to } => Ok(current.cloned().map(|mut mfa| {
                if mfa.totp_secret == *from {
                    mfa.totp_secret = to.clone();
                }
                mfa
            })),
        }
    }
}

/// D37: one entry of the audit log, `audit:{id}` in `regency_audit_YYYYMM`
/// (month of `at`). The id starts with the time, so `_all_docs` reads the
/// log in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    /// `{Unix ms, 13 digits}-{random hex}`
    pub id: String,
    pub at: DateTime<Utc>,
    /// `User::"alice"`; for a refused login, the name tried.
    pub principal: String,
    /// `session`, `api_token`, `oidc`, `anonymous`, `password`, empty.
    #[serde(default)]
    pub via: String,
    /// `login`, `login.mfa`, `user.mfa.enable`, a command kind, a Cedar
    /// action…
    pub action: String,
    #[serde(default)]
    pub target: String,
    pub outcome: AuditOutcome,
    #[serde(default)]
    pub detail: String,
    /// Client address (and `X-Forwarded-For` when present).
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub command_id: String,
    /// D39: the changed item as it was and as it became (JSON, cropped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// D54: the principal's kind (`human`, `ci`, `agent`, `integration`);
    /// empty in entries written before.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// D44: the change reference given with the command.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ticket: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Ok,
    /// Refused by authentication or Cedar.
    Denied,
    /// Refused for another reason (invalid request, unavailable…).
    Failed,
}

impl AuditOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            AuditOutcome::Ok => "ok",
            AuditOutcome::Denied => "denied",
            AuditOutcome::Failed => "failed",
        }
    }
}

impl AuditEvent {
    pub fn new_id(at: DateTime<Utc>, random: u32) -> String {
        format!("{:013}-{random:08x}", at.timestamp_millis().max(0))
    }

    pub fn month(&self) -> String {
        month_of(self.at)
    }
}

pub fn audit_doc_id(id: &str) -> String {
    format!("audit:{id}")
}

pub fn user_doc_id(name: &str) -> String {
    format!("user:{name}")
}

/// D36: a principal's own preferences, `profile:{principal}` in
/// `regency_users` (any principal, OIDC ones included). Empty values mean
/// the default; values a reader does not know read as the default too.
/// D57: the display personalization (density, sidebar, columns, …).
/// Display only: nothing here grants or hides access.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    /// `system`, `light`, `dark`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub theme: String,
    /// `relative`, `absolute`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub timestamps: String,
    /// `local`, `utc`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub timezone: String,
    /// `map`, `attention`, `hosts`, `jobs`, or `view:<saved view id>`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub start_page: String,
    /// `comfortable`, `compact`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub density: String,
    /// Absolute dates as `iso` (8601) or in the browser's `locale`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub date_format: String,
    #[serde(default, skip_serializing_if = "SidebarPrefs::is_empty")]
    pub sidebar: SidebarPrefs,
    /// Table (`hosts`, `jobs`, `attention`) → its columns in order;
    /// `label:<key>` is a column of that label's values.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub columns: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tables: BTreeMap<String, TablePrefs>,
    /// Page → saved view id opened when the page has no query.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_views: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "MapPrefs::is_empty")]
    pub map: MapPrefs,
    /// Masthead counters not shown (`fleet`, `attention`, `approvals`,
    /// `jobs`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masthead_hidden: Vec<String>,
}

/// D57: sidebar entries by route (`/hosts`) or, for `pinned`, any URL path
/// with its query (a saved view).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarPrefs {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
    /// Routes in the wanted order; entries not listed keep their place
    /// after the listed ones of their section.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<Pinned>,
}

impl SidebarPrefs {
    pub fn is_empty(&self) -> bool {
        self.hidden.is_empty() && self.order.is_empty() && self.pinned.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pinned {
    pub label: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablePrefs {
    /// 0 = the table's default.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub page_size: u32,
    /// Column id, `-` first for descending (`-last_seen`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sort: String,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// D57: what the map opens with (D35, D31) and what it draws.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapPrefs {
    /// `assignments`, `labels`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub label_keys: Vec<String>,
    /// `grouped`, `per_host`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub links: String,
    /// `on`, `off` (off anyway with `prefers-reduced-motion`)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub flow: String,
    /// `near`, `default`, `far`: host names shown from a closer or farther
    /// zoom than today's.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub names: String,
    /// Badges not drawn: `engine`, `comments`, `pause`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_badges: Vec<String>,
}

impl MapPrefs {
    pub fn is_empty(&self) -> bool {
        self == &MapPrefs::default()
    }
}

impl Preferences {
    pub const THEMES: &[&str] = &["system", "light", "dark"];
    pub const TIMESTAMPS: &[&str] = &["relative", "absolute"];
    pub const TIMEZONES: &[&str] = &["local", "utc"];
    pub const START_PAGES: &[&str] = &["map", "attention", "hosts", "jobs"];
    pub const DENSITIES: &[&str] = &["comfortable", "compact"];
    pub const DATE_FORMATS: &[&str] = &["iso", "locale"];
    pub const MAP_DISPLAYS: &[&str] = &["assignments", "labels"];
    pub const MAP_LINKS: &[&str] = &["grouped", "per_host"];
    pub const MAP_FLOW: &[&str] = &["on", "off"];
    pub const MAP_NAMES: &[&str] = &["near", "default", "far"];
    pub const MAX_COLUMNS: usize = 50;
    pub const MAX_PINNED: usize = 100;
    pub const MAX_PAGE_SIZE: u32 = 1000;
    pub const MAX_BYTES: usize = 16 * 1024;

    pub fn validate(&self) -> Result<(), String> {
        let start_page = match self.start_page.strip_prefix("view:") {
            Some(id) if !id.is_empty() => "",
            Some(_) => "view:",
            None => self.start_page.as_str(),
        };
        let fields: [(&str, &str, &[&str]); 10] = [
            ("theme", &self.theme, Self::THEMES),
            ("timestamps", &self.timestamps, Self::TIMESTAMPS),
            ("timezone", &self.timezone, Self::TIMEZONES),
            ("start_page", start_page, Self::START_PAGES),
            ("density", &self.density, Self::DENSITIES),
            ("date_format", &self.date_format, Self::DATE_FORMATS),
            ("map.display", &self.map.display, Self::MAP_DISPLAYS),
            ("map.links", &self.map.links, Self::MAP_LINKS),
            ("map.flow", &self.map.flow, Self::MAP_FLOW),
            ("map.names", &self.map.names, Self::MAP_NAMES),
        ];
        for (name, value, allowed) in fields {
            if !value.is_empty() && !allowed.contains(&value) {
                return Err(format!(
                    "{name} must be one of {} (or empty for the default)",
                    allowed.join(", ")
                ));
            }
        }
        for (table, columns) in &self.columns {
            if columns.len() > Self::MAX_COLUMNS {
                return Err(format!(
                    "columns of {table}: at most {} columns",
                    Self::MAX_COLUMNS
                ));
            }
            for column in columns {
                if let Some(key) = column.strip_prefix("label:")
                    && !crate::labels::valid_key(key)
                {
                    return Err(format!("columns of {table}: {key:?} is not a label key"));
                }
            }
        }
        if let Some(key) = self
            .map
            .label_keys
            .iter()
            .find(|k| !crate::labels::valid_key(k))
        {
            return Err(format!("map.label_keys: {key:?} is not a label key"));
        }
        if self.sidebar.pinned.len() > Self::MAX_PINNED {
            return Err(format!(
                "sidebar: at most {} pinned entries",
                Self::MAX_PINNED
            ));
        }
        if let Some(pin) = self
            .sidebar
            .pinned
            .iter()
            .find(|p| !p.path.starts_with('/'))
        {
            return Err(format!(
                "sidebar: pinned {:?} must be a path starting with /",
                pin.path
            ));
        }
        if let Some((table, prefs)) = self
            .tables
            .iter()
            .find(|(_, p)| p.page_size > Self::MAX_PAGE_SIZE)
        {
            return Err(format!(
                "tables.{table}.page_size {} is over {}",
                prefs.page_size,
                Self::MAX_PAGE_SIZE
            ));
        }
        let size = serde_json::to_vec(self)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        if size > Self::MAX_BYTES {
            return Err(format!(
                "preferences take {size} bytes, at most {}",
                Self::MAX_BYTES
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDoc {
    /// [`crate::policy::Principal::display`], e.g. `User::"alice"`.
    pub principal: String,
    #[serde(default)]
    pub preferences: Preferences,
}

pub fn profile_doc_id(principal: &str) -> String {
    format!("profile:{principal}")
}

/// D60: a web or CLI session issued by api (`session:{principal}:{id}` in
/// `regency_users`), listed on its owner's Profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDoc {
    /// [`crate::policy::Principal::display`].
    pub principal: String,
    pub id: String,
    /// Unix seconds.
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub address: String,
    /// The client's `user-agent`.
    #[serde(default)]
    pub agent: String,
    /// Hour of the latest use seen (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
}

pub fn session_doc_id(principal: &str, id: &str) -> String {
    format!("session:{principal}:{id}")
}

/// D60: session documents expired for this long are removed by recorder.
pub const SESSION_FORGOTTEN_AFTER_SEC: i64 = 86_400;

/// A Cedar policy in `regency_policies` (`policy:{id}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDoc {
    pub policy_id: String,
    pub text: String,
    #[serde(default)]
    pub description: String,
    /// D50: the Git source defining it (read-only in regency, D11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

pub fn policy_doc_id(policy_id: &str) -> String {
    format!("policy:{policy_id}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::LifecycleEvent;
    use chrono::TimeZone;

    fn at(s: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000 + s, 0).unwrap()
    }

    #[test]
    fn security_keys_and_totp_make_one_second_factor() {
        let key = |id: &str| SecurityKeyDoc {
            id: id.to_string(),
            name: id.to_string(),
            credential: serde_json::json!({"counter": 0}),
            added_at: 10,
            last_used: None,
        };
        let first = MfaChange::AddKey {
            key: key("k1"),
            recovery_codes: Vec::new(),
        };
        assert!(first.apply(None).is_err());
        let first = MfaChange::AddKey {
            key: key("k1"),
            recovery_codes: vec!["r".to_string()],
        };
        let factor = first.apply(None).unwrap().unwrap();
        assert!(!factor.has_totp());
        assert_eq!(factor.recovery_codes, ["r"]);
        assert!(first.apply(Some(&factor)).is_err());
        let second = MfaChange::AddKey {
            key: key("k2"),
            recovery_codes: vec!["ignored".to_string()],
        };
        let factor = second.apply(Some(&factor)).unwrap().unwrap();
        assert_eq!(factor.keys.len(), 2);
        assert_eq!(factor.recovery_codes, ["r"]);
        let totp = MfaChange::Enable(MfaDoc {
            totp_secret: "v2:k1:s".to_string(),
            enabled_at: 20,
            recovery_codes: vec!["new".to_string()],
            keys: Vec::new(),
        });
        let factor = totp.apply(Some(&factor)).unwrap().unwrap();
        assert!(factor.has_totp());
        assert_eq!(factor.keys.len(), 2, "enrolling a TOTP app keeps the keys");
        let used = MfaChange::KeyUsed {
            id: "k2".to_string(),
            credential: serde_json::json!({"counter": 7}),
            at: 30,
        };
        let factor = used.apply(Some(&factor)).unwrap().unwrap();
        assert_eq!(factor.keys[1].last_used, Some(30));
        assert_eq!(factor.keys[1].credential["counter"], 7);
        let factor = MfaChange::RemoveTotp.apply(Some(&factor)).unwrap().unwrap();
        let factor = MfaChange::RemoveKey {
            id: "k1".to_string(),
        }
        .apply(Some(&factor))
        .unwrap()
        .unwrap();
        assert_eq!(
            MfaChange::RemoveKey {
                id: "k2".to_string()
            }
            .apply(Some(&factor)),
            Ok(None),
            "the last factor removed = no second factor"
        );
    }

    #[test]
    fn a_reseal_never_overwrites_a_new_enrolment() {
        let factor = MfaDoc {
            totp_secret: "v1:old".to_string(),
            enabled_at: 1,
            recovery_codes: vec!["a".to_string()],
            keys: Vec::new(),
        };
        let reseal = MfaChange::Reseal {
            from: "v1:old".to_string(),
            to: "v2:k1:new".to_string(),
        };
        let after = reseal.apply(Some(&factor)).unwrap().unwrap();
        assert_eq!(after.totp_secret, "v2:k1:new");
        assert_eq!(after.recovery_codes, ["a"]);
        let enrolled_again = MfaDoc {
            totp_secret: "v2:k1:other".to_string(),
            ..factor
        };
        assert_eq!(
            reseal.apply(Some(&enrolled_again)),
            Ok(Some(enrolled_again.clone()))
        );
        assert_eq!(reseal.apply(None), Ok(None));
    }

    #[test]
    fn recovery_codes_are_used_once() {
        let factor = MfaDoc {
            totp_secret: "v1:sealed".to_string(),
            enabled_at: 1,
            recovery_codes: vec!["a".to_string(), "b".to_string()],
            keys: Vec::new(),
        };
        let used = MfaChange::UseRecoveryCode {
            code_hash: "a".to_string(),
        };
        let after = used.apply(Some(&factor)).unwrap().unwrap();
        assert_eq!(after.recovery_codes, ["b"]);
        assert!(used.apply(Some(&after)).is_err());
        assert!(used.apply(None).is_err());
        assert_eq!(MfaChange::Disable.apply(Some(&factor)), Ok(None));
        let renewed = MfaChange::NewRecoveryCodes {
            code_hashes: vec!["c".to_string()],
        }
        .apply(Some(&after))
        .unwrap()
        .unwrap();
        assert_eq!(
            (renewed.recovery_codes, renewed.totp_secret),
            (vec!["c".to_string()], "v1:sealed".to_string())
        );
        let id = AuditEvent::new_id(at(0), 0xabc);
        assert_eq!(id, "1800000000000-00000abc");
    }

    #[test]
    fn preferences_take_known_values_or_the_default() {
        let mut preferences = Preferences::default();
        assert!(preferences.validate().is_ok());
        preferences.theme = "dark".to_string();
        preferences.start_page = "attention".to_string();
        assert!(preferences.validate().is_ok());
        preferences.timezone = "Europe/Paris".to_string();
        assert!(preferences.validate().unwrap_err().starts_with("timezone"));
        let newer: Preferences =
            serde_json::from_str(r#"{"theme":"dark","dashboards":["x"]}"#).unwrap();
        assert_eq!(newer.theme, "dark");
    }

    #[test]
    fn display_preferences_are_checked() {
        let mut preferences = Preferences {
            start_page: "view:abc".to_string(),
            density: "compact".to_string(),
            ..Preferences::default()
        };
        preferences.columns.insert(
            "hosts".to_string(),
            vec!["id".to_string(), "label:env".to_string()],
        );
        assert!(preferences.validate().is_ok());
        assert_eq!(serde_json::to_string(&MapPrefs::default()).unwrap(), "{}");
        preferences.start_page = "view:".to_string();
        assert!(
            preferences
                .validate()
                .unwrap_err()
                .starts_with("start_page")
        );
        preferences.start_page = String::new();
        preferences
            .columns
            .insert("jobs".to_string(), vec!["label:1bad".to_string()]);
        assert!(
            preferences
                .validate()
                .unwrap_err()
                .starts_with("columns of jobs")
        );
        preferences.columns.remove("jobs");
        preferences.sidebar.pinned.push(Pinned {
            label: "x".to_string(),
            path: "https://evil".to_string(),
        });
        assert!(preferences.validate().unwrap_err().starts_with("sidebar"));
        preferences.sidebar.pinned.clear();
        preferences.map.label_keys = vec!["x".repeat(20_000)];
        assert!(preferences.validate().is_err());
    }

    fn event(state: JobState, t: i64) -> JobDoc {
        let mut e = LifecycleEvent::new("k", state, at(0), "o", "h", Mode::Apply);
        e.at = at(t);
        JobDoc::from_event(&e)
    }

    #[test]
    fn job_merge_is_commutative_and_forward_only() {
        let docs = [
            event(JobState::Pending, 0),
            event(JobState::Running, 1),
            event(JobState::Cancelling, 2),
            event(JobState::Cancelled, 4),
            event(JobState::Completed, 3),
        ];
        let forward = docs
            .iter()
            .skip(1)
            .fold(docs[0].clone(), |acc, d| acc.merge(d));
        let backward = docs
            .iter()
            .rev()
            .skip(1)
            .fold(docs[4].clone(), |acc, d| acc.merge(d));
        assert_eq!(forward, backward);
        // first terminal state recorded wins
        assert_eq!(forward.state, JobState::Completed);
        assert_eq!(forward.merge(&forward), forward);
        // a late CANCELLING never moves a terminal job back
        assert_eq!(
            forward.merge(&event(JobState::Cancelling, 9)).state,
            JobState::Completed
        );
    }

    #[test]
    fn host_merge_keeps_newest_state_and_retention_reset() {
        let mk = |t: i64, compliance: &str| {
            let mut doc = HostDoc::empty("h", at(t));
            doc.state = HostState {
                compliance: compliance.to_string(),
                items: vec![],
                error: None,
                notes: StateNotes::default(),
            };
            doc.state_at = Some(at(t));
            doc.last_assess = Some(ReportRef {
                id: format!("report:{t}"),
                month: month_of(at(t)),
                finished_at: at(t),
                cleared: false,
            });
            doc
        };
        let old = mk(0, "non_compliant");
        let new = mk(10, "compliant");
        assert_eq!(old.merge(&new), new.merge(&old));
        assert_eq!(old.merge(&new).state.compliance, "compliant");
        assert_eq!(old.merge(&new).first_seen, at(0));

        let mut reset = new.clone();
        assert!(reset.clear_month(&month_of(at(10))));
        assert_eq!(reset.state.compliance, "unknown");
        // the reset wins over the very report it cleared, in any order
        assert_eq!(reset.merge(&new), new.merge(&reset));
        assert_eq!(new.merge(&reset).state.compliance, "unknown");
        // but a newer report always wins
        assert_eq!(
            reset.merge(&mk(20, "compliant")).state.compliance,
            "compliant"
        );
    }

    #[test]
    fn months() {
        let nov = Utc.with_ymd_and_hms(2026, 11, 4, 0, 0, 0).unwrap();
        assert_eq!(month_of(nov), "202611");
        assert_eq!(month_offset(nov, -3), "202608");
        assert_eq!(month_offset(nov, 2), "202701");
        assert_eq!(jobs_db("202611"), "regency_jobs_202611");
    }

    #[test]
    fn catalog_item_json_is_flat() {
        let item = CatalogItem {
            body: CatalogBody::DesiredState(DesiredStateDef {
                source_id: "git1".into(),
                name: "web".into(),
                state: DesiredState::new().into(),
            }),
            revision: "abc".into(),
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["type"], "desired_state");
        assert_eq!(json["revision"], "abc");
        assert_eq!(item.doc_id(), "desired_state:git1:web");
        let stored: Stored<CatalogItem> =
            serde_json::from_value(serde_json::json!({"_id": "x", "_rev": "1-a", "type": "desired_state",
                "source_id": "git1", "name": "web", "state": {"Attributes": []}, "revision": "abc"}))
            .unwrap();
        assert_eq!(stored.doc.source_id(), "git1");
    }

    #[test]
    fn assignments_select_and_stack() {
        let old: AssignmentDef = serde_json::from_value(serde_json::json!({
            "source_id": "ui", "name": "web", "selector": "{role=\"web\"}",
            "desired_state": "ui/nginx"}))
        .unwrap();
        assert_eq!(old.desired_states, ["ui/nginx"]);
        assert_eq!(old.priority, 0);
        let new = serde_json::to_value(&old).unwrap();
        assert_eq!(new["desired_states"], serde_json::json!(["ui/nginx"]));
        assert_eq!(new["selector"], "{role=\"web\"}");
        // former shapes (an inventory, D26/D27) are unreadable
        assert!(
            serde_json::from_value::<AssignmentDef>(serde_json::json!({
                "source_id": "ui", "name": "web", "inventory": "ui/web",
                "desired_states": ["ui/nginx"]}))
            .is_err()
        );
        let mut other = old.clone();
        other.source_id = "git".into();
        assert!(old.ambiguous_with(&other));
        assert!(ambiguity_message(&old, &other).contains("priority"));
        other.priority = 10;
        assert!(!old.ambiguous_with(&other));
        assert!(!old.ambiguous_with(&old));
        let mut twice = old.clone();
        twice.desired_states.push("ui/nginx".into());
        assert!(twice.validate().is_err());
    }
}

#[cfg(test)]
mod d28_tests {
    use super::*;

    #[test]
    fn repositories_compare_without_noise() {
        let head = SourceHeadDoc {
            source_id: "infra".into(),
            repo: "https://github.com/Org/infra.git".into(),
            branch: "main".into(),
            revision: "abc".into(),
            at: Utc::now(),
        };
        assert!(head.serves("git@github.com:org/infra", "main"));
        assert!(head.serves("https://bot:x@github.com/org/infra/", "main"));
        assert!(!head.serves("https://github.com/org/infra", "dev"));
        assert!(!head.serves("https://github.com/org/other", "main"));
        assert!(!head.serves("", "main"));
    }
}

#[cfg(test)]
mod revocation_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deny_lists_are_written_as_the_endpoint_compares_them() {
        assert!(normalize_revocation("retention_months", &json!(3)).is_none());
        let hosts = normalize_revocation(
            REVOKED_HOSTS_KEY,
            &json!([" web-02 ", "", "db-01", "web-02"]),
        );
        assert_eq!(hosts, Some(Ok(json!(["db-01", "web-02"]))));
        let serials = normalize_revocation(REVOKED_SERIALS_KEY, &json!(["0x1A:2B", "7f 00"]));
        assert_eq!(serials, Some(Ok(json!(["1a2b", "7f00"]))));
        let hex = "ab".repeat(32);
        let colons = vec!["AB"; 32].join(":");
        let fps = normalize_revocation(
            REVOKED_FINGERPRINTS_KEY,
            &json!([hex, format!("SHA256:{colons}")]),
        );
        assert_eq!(fps, Some(Ok(json!([colons]))));
        assert!(matches!(
            normalize_revocation(REVOKED_SERIALS_KEY, &json!(["zz"])),
            Some(Err(_))
        ));
        assert!(matches!(
            normalize_revocation(REVOKED_FINGERPRINTS_KEY, &json!(["ABCD"])),
            Some(Err(_))
        ));
        assert!(matches!(
            normalize_revocation(REVOKED_HOSTS_KEY, &json!("web-02")),
            Some(Err(_))
        ));
        assert!(matches!(
            normalize_revocation(REVOKED_HOSTS_KEY, &json!([1])),
            Some(Err(_))
        ));
    }
}

#[cfg(test)]
mod d30_tests {
    use super::*;
    use chrono::TimeZone;

    fn report(assignment: &str, t: i64, compliance: &str, month: &str) -> HostDoc {
        let at = Utc.timestamp_opt(t, 0).unwrap();
        let mut doc = HostDoc::empty("h", at);
        doc.state.compliance = compliance.into();
        doc.state_at = Some(at);
        doc.assignments.insert(
            assignment.into(),
            AssignmentState {
                state: HostState {
                    compliance: compliance.into(),
                    items: Vec::new(),
                    error: None,
                    notes: StateNotes::default(),
                },
                at,
                revision: Some(format!("{assignment}@{t}")),
                mode: Mode::Assess,
                report: ReportRef {
                    id: format!("report:{assignment}:{t}"),
                    month: month.into(),
                    finished_at: at,
                    cleared: false,
                },
                cleared: false,
            },
        );
        doc
    }

    #[test]
    fn states_per_assignment_merge_independently() {
        let web_old = report("s/web", 10, "non_compliant", "202611");
        let base = report("s/base", 20, "compliant", "202611");
        let web_new = report("s/web", 30, "remediated", "202611");
        let merged = web_old.merge(&base).merge(&web_new);
        assert_eq!(merged, web_new.merge(&base).merge(&web_old), "commutative");
        assert_eq!(merged.assignments["s/web"].state.compliance, "remediated");
        assert_eq!(merged.assignments["s/base"].state.compliance, "compliant");
        // the host-level state stays the newest report
        assert_eq!(merged.state.compliance, "remediated");
        assert_eq!(merged.merge(&merged), merged, "idempotent");
    }

    #[test]
    fn retention_clears_states_of_the_month() {
        let mut doc = report("s/web", 10, "compliant", "202608").merge(&report(
            "s/base",
            20,
            "compliant",
            "202611",
        ));
        assert_eq!(
            doc.months(),
            BTreeSet::from(["202608".to_string(), "202611".to_string()])
        );
        assert!(doc.clear_month("202608"));
        assert_eq!(doc.assignments["s/web"].state.compliance, "unknown");
        assert!(doc.assignments["s/web"].cleared);
        assert_eq!(doc.assignments["s/base"].state.compliance, "compliant");
        assert!(!doc.clear_month("202608"), "already cleared");
        // a newer report of the assignment wins over the reset
        let again = doc.merge(&report("s/web", 40, "non_compliant", "202611"));
        assert_eq!(again.assignments["s/web"].state.compliance, "non_compliant");
    }

    /// A doc written before D30: its latest state is a whole-state check,
    /// nothing per assignment.
    fn before_d30(t: i64, compliance: &str) -> HostDoc {
        let at = Utc.timestamp_opt(t, 0).unwrap();
        let mut doc = HostDoc::empty("h", at);
        doc.state.compliance = compliance.into();
        doc.state_at = Some(at);
        doc.state_revision = Some("effective".into());
        doc.last_assess = Some(ReportRef {
            id: format!("report:whole:{t}"),
            month: "202611".into(),
            finished_at: at,
            cleared: false,
        });
        doc
    }

    #[test]
    fn a_whole_state_check_outlives_checks_of_one_assignment() {
        // upgrade: a doc from before D30, then one assignment checked alone
        let old = before_d30(10, "non_compliant");
        let web = report("s/web", 20, "compliant", "202611");
        let merged = old.merge(&web);
        assert_eq!(merged, web.merge(&old), "commutative");
        assert_eq!(merged.merge(&web), merged, "idempotent");
        assert_eq!(
            merged.state.compliance, "compliant",
            "latest state replaced"
        );
        let whole = &merged.assignments[WHOLE_STATE];
        assert_eq!(whole.state.compliance, "non_compliant");
        assert_eq!(whole.revision.as_deref(), Some("effective"));
        assert_eq!(whole.report.id, "report:whole:10");
        assert_eq!(merged.assignments["s/web"].state.compliance, "compliant");
        // a newer whole-state report (an older scheduler, rolling upgrade)
        // replaces it, and leaves the assignment's own state
        // (recorded by a recorder from 0.8.0 on: under WHOLE_STATE already)
        let newer = report(WHOLE_STATE, 30, "compliant", "202611");
        let merged = merged.merge(&newer);
        assert_eq!(merged.assignments[WHOLE_STATE].report.id, "report::30");
        assert_eq!(merged.assignments["s/web"].state.compliance, "compliant");
    }

    #[test]
    fn catalog_states_per_engine() {
        let embedded: CatalogState = serde_json::from_str(r#"{"Attributes": []}"#).unwrap();
        assert_eq!(embedded.engine(), EngineKind::Embedded);
        assert_eq!(
            serde_json::to_value(&embedded).unwrap(),
            serde_json::json!({"Attributes": []})
        );
        let yaml = "!Ansible\nRole: nginx\nVars: { port: 8080 }\n";
        let ansible: CatalogState = yaml_serde::from_str(yaml).unwrap();
        let CatalogState::Ansible(state) = &ansible else {
            panic!("not Ansible");
        };
        assert_eq!(state.role, "nginx");
        assert_eq!(state.vars["port"], 8080);
        let json = serde_json::to_value(&ansible).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"Ansible": {"Role": "nginx", "Vars": {"port": 8080}}})
        );
        let back: CatalogState = serde_json::from_value(json).unwrap();
        assert_eq!(back.as_ansible(), Some(state));
        // a whole run is not a catalog state
        assert!(
            serde_json::from_str::<CatalogState>(
                r#"{"Ansible": {"Source": {"Repo": "r", "Revision": "x"}, "Stack": []}}"#
            )
            .is_err()
        );
        let item = CatalogItem {
            body: CatalogBody::DesiredState(DesiredStateDef {
                source_id: "s".into(),
                name: "web".into(),
                state: yaml_serde::from_str("!Ansible\nRole: ''\n").unwrap(),
            }),
            revision: "1".into(),
        };
        assert!(item.validate().is_err(), "a role is required");
    }

    #[test]
    fn host_definitions_default_to_embedded() {
        let def: HostDef = serde_json::from_value(serde_json::json!({
            "source_id": "s", "host_id": "h",
            "builder": serde_json::to_value(ManagedHostBuilder::new("h", "h:22", None)).unwrap(),
        }))
        .unwrap();
        assert_eq!(def.engine, EngineKind::Embedded);
        assert!(serde_json::to_value(&def).unwrap().get("engine").is_none());
        let def = HostDef {
            engine: EngineKind::Ansible,
            ..def
        };
        assert_eq!(serde_json::to_value(&def).unwrap()["engine"], "Ansible");
    }
}
