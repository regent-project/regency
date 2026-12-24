//! D59: Apply in waves. A rollout applies its hosts in successive waves
//! (Ansible's `serial` + `max_fail_percentage`), stopping by itself when a
//! wave fails too much. Design: `design/waves.md`.
//!
//! The scheduler owning the rollout's shard drives it and publishes
//! [`RolloutEvent`]s on `regency.lifecycle` (routing key `rollout`);
//! recorder merges them, forward-only, into `rollout:{id}` docs of the
//! monthly jobs database ([`RolloutDoc::apply`]). [`progress`] is the one
//! place deciding what comes next, used by the driver and by api.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::labels::LabelSelector;
use crate::messages::{JobState, RunCommand};
use crate::model::JobDoc;

/// Routing key of rollout events on `regency.lifecycle`.
pub const ROUTING_KEY: &str = "rollout";

pub fn rollout_doc_id(rollout_id: &str) -> String {
    format!("rollout:{rollout_id}")
}

/// A wave size or a failure threshold: a count, or a percentage of the
/// rollout's hosts (sizes) or of the wave's hosts (threshold). Written `5`
/// or `"25%"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveSize {
    Count(u32),
    Percent(u8),
}

impl WaveSize {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if let Some(percent) = text.strip_suffix('%') {
            let value: u8 = percent
                .trim()
                .parse()
                .map_err(|_| format!("{text}: not a percentage"))?;
            if value == 0 || value > 100 {
                return Err(format!("{text}: a percentage from 1 to 100"));
            }
            return Ok(Self::Percent(value));
        }
        text.parse()
            .map(Self::Count)
            .map_err(|_| format!("{text}: a count or a percentage (25%)"))
    }

    /// Of `total` hosts: percentages rounded down, at least 1.
    pub fn of(self, total: usize) -> usize {
        match self {
            Self::Count(count) => count as usize,
            Self::Percent(percent) => (total * percent as usize / 100).max(1),
        }
    }

    /// Failure threshold of a wave of `total` hosts (a percentage rounds
    /// down, 0 allowed).
    fn threshold(self, total: usize) -> usize {
        match self {
            Self::Count(count) => count as usize,
            Self::Percent(percent) => total * percent as usize / 100,
        }
    }
}

impl fmt::Display for WaveSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Count(count) => write!(f, "{count}"),
            Self::Percent(percent) => write!(f, "{percent}%"),
        }
    }
}

impl Serialize for WaveSize {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Count(count) => serializer.serialize_u32(*count),
            Self::Percent(_) => serializer.serialize_str(&self.to_string()),
        }
    }
}

impl<'de> Deserialize<'de> for WaveSize {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Count(u32),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Count(count) => Ok(Self::Count(count)),
            Raw::Text(text) => Self::parse(&text).map_err(serde::de::Error::custom),
        }
    }
}

/// Between waves: nothing, a delay, or someone pressing *Continue*.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pause {
    #[default]
    None,
    Seconds(u64),
    Manual,
}

impl Pause {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        match text.to_lowercase().as_str() {
            "" | "none" | "0" => Ok(Self::None),
            "manual" => Ok(Self::Manual),
            _ => crate::recurrence::parse_duration(text)
                .map(Self::Seconds)
                .ok_or_else(|| format!("{text}: none, a duration (10m) or Manual")),
        }
    }
}

impl fmt::Display for Pause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => write!(f, "none"),
            Self::Manual => write!(f, "Manual"),
            Self::Seconds(seconds) => write!(f, "{}", duration_text(*seconds)),
        }
    }
}

impl Serialize for Pause {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Pause {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// `5400` → `1h30m`.
pub fn duration_text(seconds: u64) -> String {
    let mut text = String::new();
    let mut rest = seconds;
    for (unit, size) in [("d", 86_400), ("h", 3600), ("m", 60), ("s", 1)] {
        if rest >= size {
            text.push_str(&format!("{}{unit}", rest / size));
            rest %= size;
        }
    }
    if text.is_empty() {
        "0s".to_string()
    } else {
        text
    }
}

fn default_true() -> bool {
    true
}
fn default_wave_timeout() -> u64 {
    3600
}
fn is_true(value: &bool) -> bool {
    *value
}
fn is_default_timeout(value: &u64) -> bool {
    *value == default_wave_timeout()
}
fn zero_failures() -> WaveSize {
    WaveSize::Count(0)
}
fn is_zero_failures(value: &WaveSize) -> bool {
    *value == WaveSize::Count(0)
}
fn is_no_pause(value: &Pause) -> bool {
    *value == Pause::None
}

/// How a rollout goes (D59). Its serde form is the YAML of Git schedules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct WavePlan {
    /// The last size repeats until every host is done.
    pub sizes: Vec<WaveSize>,
    /// The rollout stops when a wave has more failed hosts than this.
    #[serde(default = "zero_failures", skip_serializing_if = "is_zero_failures")]
    pub max_failures: WaveSize,
    #[serde(default, skip_serializing_if = "is_no_pause")]
    pub pause: Pause,
    /// An Apply leaving the host non-compliant counts as failed.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub non_compliant_is_failure: bool,
    /// Unfinished hosts of a wave this old count as failed.
    #[serde(
        default = "default_wave_timeout",
        skip_serializing_if = "is_default_timeout",
        rename = "WaveTimeout"
    )]
    pub wave_timeout_sec: u64,
    /// These hosts come first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<LabelSelector>,
}

impl WavePlan {
    /// A plan from its text form, e.g. `1, 5, 25%`.
    pub fn with_sizes(text: &str) -> Result<Self, String> {
        let sizes = text
            .split(',')
            .filter(|part| !part.trim().is_empty())
            .map(WaveSize::parse)
            .collect::<Result<Vec<_>, _>>()?;
        let plan = Self {
            sizes,
            max_failures: zero_failures(),
            pause: Pause::None,
            non_compliant_is_failure: true,
            wave_timeout_sec: default_wave_timeout(),
            first: None,
        };
        plan.validate()?;
        Ok(plan)
    }

    pub fn sizes_text(&self) -> String {
        self.sizes
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.sizes.is_empty() {
            return Err("waves need at least one size".to_string());
        }
        if self.sizes.contains(&WaveSize::Count(0)) {
            return Err("a wave size of 0 would never end".to_string());
        }
        if self.wave_timeout_sec == 0 {
            return Err("WaveTimeout must be positive".to_string());
        }
        Ok(())
    }

    /// The waves' sizes for `total` hosts.
    pub fn waves(&self, total: usize) -> Vec<usize> {
        let mut waves = Vec::new();
        let mut left = total;
        let mut index = 0;
        while left > 0 {
            let size = self.sizes[index.min(self.sizes.len() - 1)]
                .of(total)
                .clamp(1, left);
            waves.push(size);
            left -= size;
            index += 1;
        }
        waves
    }

    /// The hosts in rollout order: those `First` selects, then the others,
    /// each part by host id.
    pub fn order(&self, hosts: impl IntoIterator<Item = (String, bool)>) -> Vec<String> {
        let (mut first, mut rest): (Vec<_>, Vec<_>) =
            hosts.into_iter().partition(|(_, first)| *first);
        first.sort();
        rest.sort();
        first
            .into_iter()
            .chain(rest)
            .map(|(host, _)| host)
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RolloutState {
    Running,
    Paused,
    Waiting,
    Stopped,
    Completed,
}

impl RolloutState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "RUNNING",
            Self::Paused => "PAUSED",
            Self::Waiting => "WAITING",
            Self::Stopped => "STOPPED",
            Self::Completed => "COMPLETED",
        }
    }

    pub fn active(self) -> bool {
        matches!(self, Self::Running | Self::Paused | Self::Waiting)
    }
}

/// What a rollout runs in each wave.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum RolloutBody {
    /// A `run` command (keys `run:{command}:{host}:{assignment}`).
    Run {
        command_id: String,
        issued_at: DateTime<Utc>,
        run: RunCommand,
    },
    /// A schedule's fire time (keys `rec:…:{host}` or `chg:…:{host}`).
    Schedule {
        schedule_id: String,
        /// The schedule `_rev` and slot (D3), or the assignment revision
        /// (D50 `chg:`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rev: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
    },
}

/// One wave as it went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaveRecord {
    pub hosts: Vec<String>,
    pub started_at: DateTime<Utc>,
    /// Hosts of the wave not run, with why (no longer selected, paused…).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skipped: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<WaveCounts>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaveCounts {
    pub ok: usize,
    pub failed: usize,
    pub skipped: usize,
    pub running: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Stop,
    StopAndCancel,
    Continue,
    Resume,
}

impl ControlAction {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "stop" => Self::Stop,
            "stop_and_cancel" => Self::StopAndCancel,
            "continue" => Self::Continue,
            "resume" => Self::Resume,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::StopAndCancel => "stop_and_cancel",
            Self::Continue => "continue",
            Self::Resume => "resume",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRecord {
    pub action: ControlAction,
    pub by: String,
    pub at: DateTime<Utc>,
    /// The wave count when it was given: a Continue lets wave `waves` start,
    /// a Resume accepts the failures of the waves before it.
    pub waves: usize,
}

/// `rollout:{id}` in the jobs database of `created_at`'s month.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RolloutDoc {
    #[serde(rename = "type")]
    pub kind: String,
    pub rollout_id: String,
    /// The run's command id, or the schedule id (shard key, D3).
    pub origin: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub author_groups: BTreeSet<String>,
    pub created_at: DateTime<Utc>,
    pub plan: WavePlan,
    /// Fixed at the start, in rollout order.
    pub hosts: Vec<String>,
    pub body: RolloutBody,
    /// Prefix of its jobs' doc ids (`job:run:{command}:`).
    pub job_prefix: String,
    pub state: RolloutState,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waves: Vec<WaveRecord>,
    /// A timed pause ends then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<ControlRecord>,
    /// Set as the doc is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

impl RolloutDoc {
    /// Waves whose failures someone accepted with *Resume*.
    pub fn accepted_through(&self) -> usize {
        self.controls
            .iter()
            .filter(|c| c.action == ControlAction::Resume)
            .map(|c| c.waves)
            .max()
            .unwrap_or(0)
    }

    /// A *Continue* given once wave `index` could start.
    pub fn continued(&self, index: usize) -> bool {
        self.controls
            .iter()
            .any(|c| c.action == ControlAction::Continue && c.waves == index)
    }

    pub fn stopped_by_user(&self) -> bool {
        self.controls.iter().any(|c| {
            matches!(c.action, ControlAction::Stop | ControlAction::StopAndCancel)
                && !self
                    .controls
                    .iter()
                    .any(|r| r.action == ControlAction::Resume && r.at > c.at)
        })
    }

    /// The hosts of the next waves, as the plan cuts them.
    pub fn planned_waves(&self) -> Vec<Vec<String>> {
        let mut planned = Vec::new();
        let mut at = 0;
        for size in self.plan.waves(self.hosts.len()) {
            planned.push(self.hosts[at..at + size].to_vec());
            at += size;
        }
        planned
    }

    /// Merge an event: forward-only (waves only grow, the first host list
    /// wins, `COMPLETED` is final, a stop holds until a Resume).
    pub fn apply(&mut self, event: &RolloutEvent) {
        if self.state == RolloutState::Completed {
            return;
        }
        match event {
            RolloutEvent::Started(_) => {}
            RolloutEvent::WaveStarted {
                rollout_id: _,
                created_at: _,
                index,
                wave,
            } => {
                if *index == self.waves.len() && self.state != RolloutState::Stopped {
                    self.waves.push(wave.clone());
                    self.state = RolloutState::Running;
                    self.reason.clear();
                    self.paused_until = None;
                }
            }
            RolloutEvent::WaveEnded {
                rollout_id: _,
                created_at: _,
                index,
                at,
                counts,
            } => {
                if let Some(wave) = self.waves.get_mut(*index)
                    && wave.ended_at.is_none()
                {
                    wave.ended_at = Some(*at);
                    wave.counts = Some(*counts);
                }
            }
            RolloutEvent::State {
                rollout_id: _,
                created_at: _,
                waves,
                state,
                reason,
                paused_until,
            } => {
                // a decision taken on fewer waves than recorded is stale
                if *waves < self.waves.len() {
                    return;
                }
                if self.state == RolloutState::Stopped && *state != RolloutState::Stopped {
                    return;
                }
                self.state = *state;
                self.reason = reason.clone();
                self.paused_until = *paused_until;
            }
        }
    }

    /// Merge a user's control (recorder, `rollout.control`).
    pub fn control(&mut self, record: ControlRecord) -> Result<(), String> {
        match record.action {
            ControlAction::Stop | ControlAction::StopAndCancel => {
                if !self.state.active() {
                    return Err(format!("the rollout is already {}", self.state.as_str()));
                }
                self.state = RolloutState::Stopped;
                self.reason = format!("stopped by {}", record.by);
                self.paused_until = None;
            }
            ControlAction::Continue => {
                if !matches!(self.state, RolloutState::Paused | RolloutState::Waiting) {
                    return Err("only a paused or waiting rollout continues".to_string());
                }
            }
            ControlAction::Resume => {
                if self.state != RolloutState::Stopped {
                    return Err("only a stopped rollout resumes".to_string());
                }
                if self.waves.len() >= self.planned_waves().len()
                    && self.waves.iter().all(|w| w.ended_at.is_some())
                {
                    return Err("every wave already ran".to_string());
                }
                self.state = RolloutState::Running;
                self.reason.clear();
            }
        }
        self.controls.push(record);
        Ok(())
    }
}

/// Published by the driving scheduler on `regency.lifecycle`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RolloutEvent {
    /// The doc as it starts (the first one recorded wins).
    Started(Box<RolloutDoc>),
    WaveStarted {
        rollout_id: String,
        created_at: DateTime<Utc>,
        index: usize,
        wave: WaveRecord,
    },
    WaveEnded {
        rollout_id: String,
        created_at: DateTime<Utc>,
        index: usize,
        at: DateTime<Utc>,
        counts: WaveCounts,
    },
    /// A state decided after `waves` waves started.
    State {
        rollout_id: String,
        created_at: DateTime<Utc>,
        waves: usize,
        state: RolloutState,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        paused_until: Option<DateTime<Utc>>,
    },
}

impl RolloutEvent {
    pub fn rollout_id(&self) -> &str {
        match self {
            Self::Started(doc) => &doc.rollout_id,
            Self::WaveStarted {
                rollout_id,
                created_at: _,
                index: _,
                wave: _,
            }
            | Self::WaveEnded {
                rollout_id,
                created_at: _,
                index: _,
                at: _,
                counts: _,
            }
            | Self::State {
                rollout_id,
                created_at: _,
                waves: _,
                state: _,
                reason: _,
                paused_until: _,
            } => rollout_id,
        }
    }

    pub fn created_at(&self) -> DateTime<Utc> {
        match self {
            Self::Started(doc) => doc.created_at,
            Self::WaveStarted {
                rollout_id: _,
                created_at,
                index: _,
                wave: _,
            }
            | Self::WaveEnded {
                rollout_id: _,
                created_at,
                index: _,
                at: _,
                counts: _,
            }
            | Self::State {
                rollout_id: _,
                created_at,
                waves: _,
                state: _,
                reason: _,
                paused_until: _,
            } => *created_at,
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("rollout event serializes")
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| e.to_string())
    }
}

/// A host's outcome in its wave (design section 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOutcome {
    Ok,
    Failed,
    Skipped,
    Running,
}

/// One job's outcome.
pub fn classify(job: &JobDoc, non_compliant_is_failure: bool) -> HostOutcome {
    match job.state {
        JobState::Expired | JobState::Failed => HostOutcome::Failed,
        JobState::Cancelled => HostOutcome::Skipped,
        JobState::Completed => match job.result.as_ref().map(|r| r.compliance.as_str()) {
            Some("compliant" | "remediated") => HostOutcome::Ok,
            Some("non_compliant" | "partially_assessed") if !non_compliant_is_failure => {
                HostOutcome::Ok
            }
            _ => HostOutcome::Failed,
        },
        JobState::Pending | JobState::Running | JobState::Cancelling => HostOutcome::Running,
    }
}

/// A host's outcome from all its jobs of the wave: failed if one failed,
/// running while one runs, skipped if all were skipped.
pub fn host_outcome(jobs: &[&JobDoc], non_compliant_is_failure: bool) -> HostOutcome {
    let outcomes: Vec<HostOutcome> = jobs
        .iter()
        .map(|job| classify(job, non_compliant_is_failure))
        .collect();
    if outcomes.contains(&HostOutcome::Failed) {
        HostOutcome::Failed
    } else if outcomes.contains(&HostOutcome::Running) {
        HostOutcome::Running
    } else if !outcomes.is_empty() && outcomes.iter().all(|o| *o == HostOutcome::Skipped) {
        HostOutcome::Skipped
    } else if outcomes.is_empty() {
        HostOutcome::Running
    } else {
        HostOutcome::Ok
    }
}

/// The counts of a wave from its jobs (by host), with unfinished hosts
/// counted as failed once the wave is older than its timeout.
pub fn wave_counts(
    doc: &RolloutDoc,
    wave: &WaveRecord,
    jobs: &BTreeMap<String, Vec<JobDoc>>,
    now: DateTime<Utc>,
) -> WaveCounts {
    let timed_out = (now - wave.started_at).num_seconds() >= doc.plan.wave_timeout_sec as i64;
    let mut counts = WaveCounts {
        skipped: wave.skipped.len(),
        ..WaveCounts::default()
    };
    for host in wave.hosts.iter().filter(|h| !wave.skipped.contains_key(*h)) {
        let of_host: Vec<&JobDoc> = jobs
            .get(host)
            .map(|j| j.iter().collect())
            .unwrap_or_default();
        match host_outcome(&of_host, doc.plan.non_compliant_is_failure) {
            HostOutcome::Ok => counts.ok += 1,
            HostOutcome::Failed => counts.failed += 1,
            HostOutcome::Skipped => counts.skipped += 1,
            HostOutcome::Running if timed_out => counts.failed += 1,
            HostOutcome::Running => counts.running += 1,
        }
    }
    counts
}

/// What the driver does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Nothing for now (a wave runs, a pause lasts, the rollout is over).
    Wait,
    /// Record the end of wave `index`.
    EndWave { index: usize, counts: WaveCounts },
    /// Stop: a wave failed more than allowed.
    Stop { reason: String },
    /// A timed pause until then.
    Pause { until: DateTime<Utc> },
    /// Someone must press Continue.
    WaitForContinue { reason: String },
    /// Start wave `index` with these hosts.
    StartWave { index: usize, hosts: Vec<String> },
    /// Every wave ran.
    Complete,
}

/// The next step of an active rollout. `frozen`: a change freeze holds new
/// waves (run rollouts without `freeze.bypass`).
pub fn progress(
    doc: &RolloutDoc,
    jobs: &BTreeMap<String, Vec<JobDoc>>,
    now: DateTime<Utc>,
    frozen: Option<&str>,
) -> Next {
    if !doc.state.active() {
        return Next::Wait;
    }
    let planned = doc.planned_waves();
    if let Some((index, wave)) = doc.waves.iter().enumerate().next_back() {
        match wave.counts {
            None => {
                let counts = wave_counts(doc, wave, jobs, now);
                if counts.running > 0 {
                    return Next::Wait;
                }
                return Next::EndWave { index, counts };
            }
            Some(counts) => {
                let allowed = doc
                    .plan
                    .max_failures
                    .threshold(wave.hosts.len() - wave.skipped.len());
                if counts.failed > allowed && index + 1 > doc.accepted_through() {
                    return Next::Stop {
                        reason: format!(
                            "wave {} failed on {} of {} hosts (at most {} allowed)",
                            index + 1,
                            counts.failed,
                            wave.hosts.len(),
                            allowed
                        ),
                    };
                }
            }
        }
        if doc.waves.len() >= planned.len() {
            return Next::Complete;
        }
        let next = doc.waves.len();
        let ended = wave.ended_at.unwrap_or(wave.started_at);
        match doc.plan.pause {
            Pause::None => {}
            Pause::Seconds(seconds) => {
                let until = ended + chrono::Duration::seconds(seconds as i64);
                if now < until && !doc.continued(next) {
                    if doc.state == RolloutState::Paused && doc.paused_until == Some(until) {
                        return Next::Wait;
                    }
                    return Next::Pause { until };
                }
            }
            Pause::Manual => {
                if !doc.continued(next) {
                    if doc.state == RolloutState::Waiting {
                        return Next::Wait;
                    }
                    return Next::WaitForContinue {
                        reason: format!("waiting for Continue before wave {}", next + 1),
                    };
                }
            }
        }
    }
    let index = doc.waves.len();
    if index >= planned.len() {
        return Next::Complete;
    }
    if let Some(freeze) = frozen {
        if doc.state == RolloutState::Waiting && doc.reason.starts_with("change freeze") {
            return Next::Wait;
        }
        return Next::WaitForContinue {
            reason: format!("change freeze: {freeze}"),
        };
    }
    Next::StartWave {
        index,
        hosts: planned[index].clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::HostState;
    use regent_sdk::task::Mode;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + seconds, 0).unwrap()
    }

    fn doc(hosts: usize, plan: &str) -> RolloutDoc {
        RolloutDoc {
            kind: "rollout".to_string(),
            rollout_id: "c1".to_string(),
            origin: "c1".to_string(),
            author: "User::\"alice\"".to_string(),
            author_groups: BTreeSet::new(),
            created_at: at(0),
            plan: WavePlan::with_sizes(plan).unwrap(),
            hosts: (0..hosts).map(|i| format!("h{i:02}")).collect(),
            body: RolloutBody::Schedule {
                schedule_id: "s".to_string(),
                rev: None,
                slot: None,
                revision: Some("r".to_string()),
            },
            job_prefix: "job:chg:s:r:".to_string(),
            state: RolloutState::Running,
            reason: String::new(),
            waves: Vec::new(),
            paused_until: None,
            controls: Vec::new(),
            updated_at: None,
        }
    }

    fn job(host: &str, state: JobState, compliance: Option<&str>) -> JobDoc {
        JobDoc {
            kind: "job".to_string(),
            job_id: format!("chg:s:r:{host}"),
            host_id: host.to_string(),
            mode: Mode::Apply,
            origin: "s".to_string(),
            created_at: at(0),
            state,
            states: BTreeMap::new(),
            report: None,
            result: compliance.map(|c| HostState {
                compliance: c.to_string(),
                items: Vec::new(),
                error: None,
                notes: crate::model::StateNotes::default(),
            }),
            details: BTreeMap::new(),
            repl: None,
            terminal_refused: false,
            runbook: None,
            runbooks: Vec::new(),
        }
    }

    fn start(doc: &mut RolloutDoc, now: DateTime<Utc>) -> Vec<String> {
        let Next::StartWave { index, hosts } = progress(doc, &BTreeMap::new(), now, None) else {
            panic!("a wave starts");
        };
        doc.apply(&RolloutEvent::WaveStarted {
            rollout_id: doc.rollout_id.clone(),
            created_at: doc.created_at,
            index,
            wave: WaveRecord {
                hosts: hosts.clone(),
                started_at: now,
                skipped: BTreeMap::new(),
                ended_at: None,
                counts: None,
            },
        });
        hosts
    }

    fn end(doc: &mut RolloutDoc, jobs: &BTreeMap<String, Vec<JobDoc>>, now: DateTime<Utc>) {
        let Next::EndWave { index, counts } = progress(doc, jobs, now, None) else {
            panic!("the wave ends");
        };
        doc.apply(&RolloutEvent::WaveEnded {
            rollout_id: doc.rollout_id.clone(),
            created_at: doc.created_at,
            index,
            at: now,
            counts,
        });
    }

    fn all_ok(hosts: &[String]) -> BTreeMap<String, Vec<JobDoc>> {
        hosts
            .iter()
            .map(|h| {
                (
                    h.clone(),
                    vec![job(h, JobState::Completed, Some("remediated"))],
                )
            })
            .collect()
    }

    #[test]
    fn sizes_repeat_their_last_one_and_percentages_round_down() {
        let plan = WavePlan::with_sizes("1, 5, 25%").unwrap();
        assert_eq!(plan.waves(50), vec![1, 5, 12, 12, 12, 8]);
        assert_eq!(plan.waves(3), vec![1, 2]);
        assert_eq!(
            WavePlan::with_sizes("1, 100%").unwrap().waves(10),
            vec![1, 9]
        );
        assert_eq!(
            WavePlan::with_sizes("10%").unwrap().waves(4),
            vec![1, 1, 1, 1]
        );
        assert_eq!(plan.sizes_text(), "1, 5, 25%");
        assert!(WavePlan::with_sizes("0").is_err());
        assert!(WavePlan::with_sizes("").is_err());
        assert!(WaveSize::parse("120%").is_err());
    }

    #[test]
    fn the_plan_reads_as_the_yaml_of_git_schedules() {
        let plan: WavePlan = yaml_serde::from_str(
            "Sizes: [1, 5, 25%]\nMaxFailures: 10%\nPause: 10m\nNonCompliantIsFailure: false\nFirst: '{canary=\"true\"}'\n",
        )
        .unwrap();
        assert_eq!(plan.max_failures, WaveSize::Percent(10));
        assert_eq!(plan.pause, Pause::Seconds(600));
        assert!(!plan.non_compliant_is_failure);
        assert_eq!(plan.wave_timeout_sec, 3600);
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["Sizes"], serde_json::json!([1, 5, "25%"]));
        assert_eq!(json["Pause"], "10m");
        let back: WavePlan = serde_json::from_value(json).unwrap();
        assert_eq!(back, plan);
        assert_eq!(Pause::parse("manual").unwrap(), Pause::Manual);
        assert_eq!(duration_text(5400), "1h30m");
    }

    #[test]
    fn canaries_come_first_then_host_ids() {
        let plan = WavePlan::with_sizes("1").unwrap();
        let order = plan.order([
            ("web-02".to_string(), false),
            ("web-09".to_string(), true),
            ("web-01".to_string(), false),
            ("web-03".to_string(), true),
        ]);
        assert_eq!(order, ["web-03", "web-09", "web-01", "web-02"]);
    }

    #[test]
    fn a_rollout_goes_wave_by_wave_and_completes() {
        let mut doc = doc(6, "1, 50%");
        let first = start(&mut doc, at(1));
        assert_eq!(first, ["h00"]);
        assert_eq!(progress(&doc, &BTreeMap::new(), at(2), None), Next::Wait);
        end(&mut doc, &all_ok(&first), at(3));
        let second = start(&mut doc, at(4));
        assert_eq!(second, ["h01", "h02", "h03"]);
        end(&mut doc, &all_ok(&second), at(5));
        let third = start(&mut doc, at(6));
        assert_eq!(third, ["h04", "h05"]);
        end(&mut doc, &all_ok(&third), at(7));
        assert_eq!(
            progress(&doc, &BTreeMap::new(), at(8), None),
            Next::Complete
        );
    }

    #[test]
    fn failures_over_the_threshold_stop_until_resumed() {
        let mut doc = doc(4, "2");
        let first = start(&mut doc, at(1));
        let mut jobs = all_ok(&first);
        jobs.insert(
            first[1].clone(),
            vec![job(&first[1], JobState::Completed, Some("non_compliant"))],
        );
        end(&mut doc, &jobs, at(2));
        let Next::Stop { reason } = progress(&doc, &jobs, at(3), None) else {
            panic!("stops");
        };
        assert!(reason.contains("1 of 2"), "{reason}");
        doc.apply(&RolloutEvent::State {
            rollout_id: doc.rollout_id.clone(),
            created_at: doc.created_at,
            waves: 1,
            state: RolloutState::Stopped,
            reason,
            paused_until: None,
        });
        // a late Running from a stale driver does not undo the stop
        doc.apply(&RolloutEvent::State {
            rollout_id: doc.rollout_id.clone(),
            created_at: doc.created_at,
            waves: 1,
            state: RolloutState::Paused,
            reason: String::new(),
            paused_until: None,
        });
        assert_eq!(doc.state, RolloutState::Stopped);
        doc.control(ControlRecord {
            action: ControlAction::Resume,
            by: "User::\"bob\"".to_string(),
            at: at(4),
            waves: 1,
        })
        .unwrap();
        let second = start(&mut doc, at(5));
        assert_eq!(second, ["h02", "h03"]);
    }

    #[test]
    fn a_non_compliant_apply_is_ok_when_the_plan_says_so_and_timeouts_fail() {
        let mut doc = doc(2, "2");
        doc.plan.non_compliant_is_failure = false;
        let hosts = start(&mut doc, at(0));
        let jobs = BTreeMap::from([
            (
                hosts[0].clone(),
                vec![job(&hosts[0], JobState::Completed, Some("non_compliant"))],
            ),
            (
                hosts[1].clone(),
                vec![job(&hosts[1], JobState::Running, None)],
            ),
        ]);
        assert_eq!(progress(&doc, &jobs, at(10), None), Next::Wait);
        let Next::EndWave { index: _, counts } = progress(&doc, &jobs, at(3600), None) else {
            panic!("the wave times out");
        };
        assert_eq!((counts.ok, counts.failed), (1, 1));
        // cancelled jobs are skipped, not failed
        let cancelled = job("h", JobState::Cancelled, None);
        assert_eq!(host_outcome(&[&cancelled], true), HostOutcome::Skipped);
    }

    #[test]
    fn pauses_wait_for_their_time_or_a_continue_and_freezes_hold_new_waves() {
        let mut doc = doc(3, "1");
        doc.plan.pause = Pause::Manual;
        let first = start(&mut doc, at(0));
        end(&mut doc, &all_ok(&first), at(1));
        let jobs = all_ok(&first);
        assert!(matches!(
            progress(&doc, &jobs, at(2), None),
            Next::WaitForContinue { reason: _ }
        ));
        doc.state = RolloutState::Waiting;
        assert_eq!(progress(&doc, &jobs, at(2), None), Next::Wait);
        doc.control(ControlRecord {
            action: ControlAction::Continue,
            by: "User::\"bob\"".to_string(),
            at: at(3),
            waves: 1,
        })
        .unwrap();
        doc.state = RolloutState::Running;
        assert!(matches!(
            progress(&doc, &jobs, at(4), Some("release")),
            Next::WaitForContinue { reason } if reason.starts_with("change freeze")
        ));
        assert!(matches!(
            progress(&doc, &jobs, at(4), None),
            Next::StartWave { index: 1, hosts: _ }
        ));

        let mut timed = self::doc(2, "1");
        timed.plan.pause = Pause::Seconds(60);
        let first = start(&mut timed, at(0));
        end(&mut timed, &all_ok(&first), at(10));
        assert_eq!(
            progress(&timed, &all_ok(&first), at(20), None),
            Next::Pause { until: at(70) }
        );
        assert!(matches!(
            progress(&timed, &all_ok(&first), at(70), None),
            Next::StartWave { index: 1, hosts: _ }
        ));
    }

    #[test]
    fn controls_follow_the_state() {
        let mut doc = doc(2, "1");
        let stop = |action| ControlRecord {
            action,
            by: "User::\"bob\"".to_string(),
            at: at(1),
            waves: 0,
        };
        assert!(doc.control(stop(ControlAction::Continue)).is_err());
        doc.control(stop(ControlAction::Stop)).unwrap();
        assert_eq!(doc.state, RolloutState::Stopped);
        assert!(doc.stopped_by_user());
        assert!(doc.control(stop(ControlAction::Stop)).is_err());
        let event = RolloutEvent::Started(Box::new(doc.clone()));
        let back = RolloutEvent::from_bytes(&event.to_bytes()).unwrap();
        assert_eq!(back.to_bytes(), event.to_bytes());
        assert_eq!(back.rollout_id(), "c1");
    }
}
