//! Message formats on RabbitMQ (D2, D6, D7, D10).
//!
//! | Exchange / stream | Format | Type |
//! |---|---|---|
//! | `regency.tasks` | JSON | [`TaskEnvelope`] (tasks stay JSON, D6) |
//! | `regency.reports` | protobuf | [`crate::proto::ReportEnvelope`] |
//! | `regency.lifecycle` | JSON | [`LifecycleEvent`] |
//! | `regency.commands` | JSON | [`Command`] |
//! | stream `regency.control` | JSON | [`CancelRequest`], [`PauseNotice`] (D45) |
//!
//! Every message carries `schema_version`; a reader refuses a higher major
//! version than it knows (it is dead-lettered and the services are upgraded).

use chrono::{DateTime, TimeZone, Utc};
use protobuf::{Parse, Serialize as _};
use regent_sdk::engine::EngineKind;
use regent_sdk::task::{Mode, RegentTask, RegentTaskReport};
use serde::{Deserialize, Serialize};

use crate::model::{CatalogItem, PolicyDoc, ProfileDoc, Schedule, UserDoc};
use crate::runbooks::{RunbookVersion, ScriptVersion};
use crate::selector::HostSelector;

/// Current version of every regency message layout.
pub const SCHEMA_VERSION: u32 = 1;

/// Message (de)serialization error.
#[derive(Debug, thiserror::Error)]
pub enum MessageError {
    #[error("invalid JSON message: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid protobuf message: {0}")]
    Proto(String),
    #[error("unsupported schema_version {0} (this build knows {SCHEMA_VERSION})")]
    Version(u32),
    #[error("task serialized by regent-sdk {0}, this build has {sdk}", sdk = regent_sdk::VERSION)]
    Sdk(String),
    #[error("task header does not match its task")]
    Header,
}

fn check_version(version: u32) -> Result<(), MessageError> {
    if version == 0 || version > SCHEMA_VERSION {
        Err(MessageError::Version(version))
    } else {
        Ok(())
    }
}

/// `origin` of regops passes (D10).
pub const ORIGIN_REGOPS: &str = "regops";

/// What every reader of a task can decode without the SDK (D20): the job's
/// identity and the regent-sdk version that serialized the task. Readers with
/// another SDK (independent releases) use it to record the job instead of
/// misreading the task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskHeader {
    pub schema_version: u32,
    /// `regent_sdk::VERSION` of the producer: the task's serde layout.
    pub sdk_version: String,
    /// The task's idempotency key (= job id, D7).
    pub job_id: String,
    pub host_id: String,
    pub mode: Mode,
    /// Job creation time (D8): scheduler's time for `run`, slot start for
    /// schedules.
    pub created_at: DateTime<Utc>,
    /// Command id or schedule id (D10).
    pub origin: String,
    /// Revision of the host's effective desired state the task runs (D23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_revision: Option<String>,
    /// An ad hoc raw attribute (D23): its report never sets the host state.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ad_hoc: bool,
    /// D30: the assignment whose final state the task runs (`state_revision`
    /// is then its revision); `None` for ad hoc attributes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<String>,
    /// D33: the engine running the task (embedded in tasks of earlier
    /// versions), readable by a runner without decoding the task.
    #[serde(default = "crate::model::embedded")]
    pub engine: EngineKind,
    /// D34: a REPL command (raw ones are [`crate::repl::RawTaskEnvelope`]s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repl: Option<crate::repl::ReplInfo>,
    /// D45: run even if the host is paused (an Apply confirmed by its
    /// issuer).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignore_pause: bool,
    /// D64: the runbook a runbook task runs on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runbook: Option<String>,
    /// D66: versions of the runbooks an Apply may run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runbooks: Vec<RunbookVersion>,
    /// D51: how the runner reaches the host.
    #[serde(default, skip_serializing_if = "Route::is_direct")]
    pub route: Route,
}

/// D51: how a runner reaches a task's host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    /// Itself, over SSH / SSHOQ / localhost.
    #[default]
    Direct,
    /// Through the agent gateway holding the host's agent channel.
    Agent,
}

impl Route {
    pub fn is_direct(&self) -> bool {
        *self == Route::Direct
    }
}

impl TaskHeader {
    /// D45: whether a pause of the host stops this task (regular Applies;
    /// REPL commands are a person at work on the host).
    pub fn pausable(&self) -> bool {
        self.mode == Mode::Apply && self.repl.is_none() && !self.ignore_pause
    }
}

impl TaskHeader {
    /// Decode only the header of a task message (any SDK version).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MessageError> {
        let header: Self = serde_json::from_slice(bytes)?;
        check_version(header.schema_version)?;
        Ok(header)
    }

    /// Whether this build can read the task (same SDK serde layout).
    pub fn same_sdk(&self) -> bool {
        self.sdk_version == regent_sdk::VERSION
    }
}

/// A task on `regency.tasks` (JSON): [`TaskHeader`] fields plus the task.
#[derive(Clone, Serialize, Deserialize)]
pub struct TaskEnvelope {
    #[serde(flatten)]
    pub header: TaskHeader,
    pub task: RegentTask,
}

impl TaskEnvelope {
    pub fn new(task: RegentTask, created_at: DateTime<Utc>, origin: impl Into<String>) -> Self {
        Self {
            header: TaskHeader {
                schema_version: SCHEMA_VERSION,
                sdk_version: regent_sdk::VERSION.to_string(),
                job_id: task.idempotency_key().to_string(),
                host_id: task.host_id().to_string(),
                mode: task.mode(),
                created_at,
                origin: origin.into(),
                state_revision: None,
                ad_hoc: false,
                assignment: None,
                engine: task.engine(),
                repl: None,
                ignore_pause: false,
                runbook: task.runbook_run().map(|call| call.name.clone()),
                runbooks: Vec::new(),
                route: Route::Direct,
            },
            task,
        }
    }

    /// D45
    pub fn ignoring_pause(mut self, ignore: bool) -> Self {
        self.header.ignore_pause = ignore;
        self
    }

    /// D66: nothing runs in an Assess, so it names no version.
    pub fn with_runbook_versions(mut self, versions: Vec<RunbookVersion>) -> Self {
        if self.header.mode == Mode::Apply {
            self.header.runbooks = versions;
        }
        self
    }

    /// D34: a REPL command (ad hoc: never a host's state).
    pub fn repl(mut self, info: crate::repl::ReplInfo) -> Self {
        self.header.ad_hoc = true;
        self.header.assignment = None;
        self.header.state_revision = None;
        self.header.repl = Some(info);
        self
    }

    /// D51: reach the host through its agent channel.
    pub fn routed(mut self, route: Route) -> Self {
        self.header.route = route;
        self
    }

    /// What the task checks (D23, D30): an assignment's final state at its
    /// revision, or an ad hoc attribute or runbook run (`None`).
    pub fn checking(mut self, checked: Option<(String, String)>) -> Self {
        self.header.ad_hoc = checked.is_none();
        let (assignment, revision) = checked.unzip();
        self.header.assignment = assignment;
        self.header.state_revision = revision;
        self
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, MessageError> {
        Ok(serde_json::to_vec(self)?)
    }

    /// Decode a task; refuses one serialized by another regent-sdk version
    /// ([`MessageError::Sdk`]: decode its [`TaskHeader`] instead).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MessageError> {
        let header = TaskHeader::from_bytes(bytes)?;
        if !header.same_sdk() {
            return Err(MessageError::Sdk(header.sdk_version));
        }
        let envelope: Self = serde_json::from_slice(bytes)?;
        if envelope.header.job_id != envelope.task.idempotency_key()
            || envelope.header.host_id != envelope.task.host_id()
            || envelope.header.mode != envelope.task.mode()
            || envelope.header.engine != envelope.task.engine()
        {
            return Err(MessageError::Header);
        }
        Ok(envelope)
    }
}

/// Routing key of a report on `regency.reports` (D4).
pub fn report_routing_key(job: Mode) -> &'static str {
    match job {
        Mode::Assess => "assess",
        Mode::Apply => "apply",
    }
}

/// Build a report envelope from the SDK's protobuf bytes of a result.
pub fn report_envelope(
    result_bytes: Vec<u8>,
    reporter_bytes: Vec<u8>,
    created_at: DateTime<Utc>,
    origin: &str,
    publisher: &str,
) -> crate::proto::ReportEnvelope {
    let mut envelope = crate::proto::ReportEnvelope::new();
    envelope.set_schema_version(SCHEMA_VERSION);
    envelope.set_created_at_ms(created_at.timestamp_millis());
    envelope.set_origin(origin);
    envelope.set_report(result_bytes);
    envelope.set_reporter(reporter_bytes);
    envelope.set_publisher(publisher);
    envelope
}

/// Copy what a task checked (D23) into its report envelope.
pub fn set_checked(envelope: &mut crate::proto::ReportEnvelope, header: &TaskHeader) {
    if let Some(revision) = &header.state_revision {
        envelope.set_state_revision(revision.as_str());
    }
    if let Some(assignment) = &header.assignment {
        envelope.set_assignment(assignment.as_str());
    }
    envelope.set_ad_hoc(header.ad_hoc);
    if let Some(repl) = &header.repl {
        envelope.set_repl(repl_to_proto(repl));
    }
    if let Some(runbook) = &header.runbook {
        envelope.set_runbook(runbook.as_str());
    }
    for version in &header.runbooks {
        envelope.runbooks_mut().push(version_to_proto(version));
    }
}

fn version_to_proto(version: &RunbookVersion) -> crate::proto::RunbookVersion {
    let mut proto = crate::proto::RunbookVersion::new();
    proto.set_name(version.name.as_str());
    proto.set_revision(version.revision.as_str());
    for script in &version.scripts {
        let mut entry = crate::proto::ScriptVersion::new();
        entry.set_source(script.source.as_str());
        entry.set_ref(script.r#ref.as_deref().unwrap_or_default());
        entry.set_entrypoint(script.entrypoint.as_str());
        entry.set_commit(script.commit.as_str());
        proto.scripts_mut().push(entry);
    }
    proto
}

fn versions_from_proto(envelope: &crate::proto::ReportEnvelope) -> Vec<RunbookVersion> {
    envelope
        .runbooks()
        .iter()
        .map(|version| RunbookVersion {
            name: version.name().to_string(),
            revision: version.revision().to_string(),
            scripts: version
                .scripts()
                .iter()
                .map(|script| ScriptVersion {
                    source: script.source().to_string(),
                    r#ref: Some(script.r#ref().to_string()).filter(|r| !r.is_empty()),
                    entrypoint: script.entrypoint().to_string(),
                    commit: script.commit().to_string(),
                })
                .collect(),
        })
        .collect()
}

fn repl_to_proto(info: &crate::repl::ReplInfo) -> crate::proto::ReplInfo {
    let mut proto = crate::proto::ReplInfo::new();
    proto.set_session_id(info.session_id.as_str());
    proto.set_kind(info.kind.as_str());
    proto.set_input(info.input.as_str());
    if let Some(cwd) = &info.cwd {
        proto.set_cwd(cwd.as_str());
    }
    proto.set_principal(info.principal.as_str());
    proto.set_timeout_sec(info.timeout_sec);
    proto
}

fn repl_from_proto(envelope: &crate::proto::ReportEnvelope) -> Option<crate::repl::ReplInfo> {
    if !envelope.has_repl() {
        return None;
    }
    let repl = envelope.repl();
    Some(crate::repl::ReplInfo {
        session_id: repl.session_id().to_string(),
        // a kind unknown to this reader (newer sender) reads as raw
        kind: crate::repl::ReplKind::parse(&repl.kind().to_string())
            .unwrap_or(crate::repl::ReplKind::Raw),
        input: repl.input().to_string(),
        cwd: Some(repl.cwd().to_string()).filter(|cwd| !cwd.is_empty()),
        principal: repl.principal().to_string(),
        timeout_sec: repl.timeout_sec(),
    })
}

/// D34: the report envelope of a raw REPL command (no `RegentTaskReport`:
/// `raw_result` and the output instead).
pub fn raw_report_envelope(
    header: &TaskHeader,
    result: &regent_sdk::RawResult,
    output: &crate::repl::Output,
    publisher: &str,
) -> Result<crate::proto::ReportEnvelope, MessageError> {
    let mut envelope = report_envelope(
        Vec::new(),
        Vec::new(),
        header.created_at,
        &header.origin,
        publisher,
    );
    set_checked(&mut envelope, header);
    envelope.set_job_id(header.job_id.as_str());
    envelope.set_raw_result(
        result
            .to_proto_bytes()
            .map_err(|e| MessageError::Proto(e.to_string()))?,
    );
    envelope.set_output(output.bytes.clone());
    envelope.set_output_truncated(output.truncated);
    Ok(envelope)
}

/// A decoded raw REPL report (D34).
pub struct DecodedRaw {
    pub job_id: String,
    pub created_at: DateTime<Utc>,
    pub origin: String,
    pub publisher: String,
    pub result: regent_sdk::RawResult,
    pub result_bytes: Vec<u8>,
    pub output: Vec<u8>,
    pub output_truncated: bool,
    pub repl: crate::repl::ReplInfo,
}

/// Any report on `regency.reports`.
#[allow(clippy::large_enum_variant)] // one per delivery, moved once
pub enum Decoded {
    Task(DecodedReport),
    Raw(DecodedRaw),
}

/// Decode a report envelope, task or raw (D34).
pub fn decode_any(bytes: &[u8]) -> Result<Decoded, MessageError> {
    let envelope = crate::proto::ReportEnvelope::parse(bytes)
        .map_err(|e| MessageError::Proto(format!("{e:?}")))?;
    if envelope.raw_result().is_empty() {
        return decode_report(bytes).map(Decoded::Task);
    }
    check_version(envelope.schema_version())?;
    let result_bytes = envelope.raw_result().to_vec();
    let result = regent_sdk::RawResult::from_proto_bytes(&result_bytes)
        .map_err(|e| MessageError::Proto(e.to_string()))?;
    let repl = repl_from_proto(&envelope)
        .ok_or_else(|| MessageError::Proto("raw report without its REPL block".to_string()))?;
    Ok(Decoded::Raw(DecodedRaw {
        job_id: envelope.job_id().to_string(),
        created_at: millis_to_datetime(envelope.created_at_ms()),
        origin: envelope.origin().to_string(),
        publisher: envelope.publisher().to_string(),
        result,
        result_bytes,
        output: envelope.output().to_vec(),
        output_truncated: envelope.output_truncated(),
        repl,
    }))
}

pub fn encode_report(envelope: &crate::proto::ReportEnvelope) -> Result<Vec<u8>, MessageError> {
    envelope
        .serialize()
        .map_err(|e| MessageError::Proto(format!("{e:?}")))
}

/// A decoded report: the envelope fields, the SDK result as Rust types, and
/// the original result bytes (kept as the CouchDB attachment, D8).
pub struct DecodedReport {
    pub created_at: DateTime<Utc>,
    pub origin: String,
    pub publisher: String,
    pub result: RegentTaskReport,
    pub result_bytes: Vec<u8>,
    pub reporter_bytes: Vec<u8>,
    /// Revision of the effective desired state checked (D23), if known.
    pub state_revision: Option<String>,
    pub ad_hoc: bool,
    /// D30: the assignment checked, if the job checked one.
    pub assignment: Option<String>,
    /// regent-sdk `RunLog` bytes (D24), if the producer kept the run's log.
    pub run_log_bytes: Option<Vec<u8>>,
    /// D34: a REPL command's report.
    pub repl: Option<crate::repl::ReplInfo>,
    /// D64: a runbook run's report (its runbook).
    pub runbook: Option<String>,
    pub runbooks: Vec<RunbookVersion>,
}

/// Attach a run's log (regent-sdk `RunLog`, D24) to its report envelope.
pub fn set_run_log(
    envelope: &mut crate::proto::ReportEnvelope,
    run_log: &regent_sdk::hosts::live::RunLog,
) -> Result<(), MessageError> {
    if run_log.updates().is_empty() && !run_log.is_truncated() {
        return Ok(());
    }
    let bytes = run_log
        .to_proto_bytes()
        .map_err(|e| MessageError::Proto(e.to_string()))?;
    envelope.set_run_log(bytes);
    Ok(())
}

pub fn decode_report(bytes: &[u8]) -> Result<DecodedReport, MessageError> {
    let envelope = crate::proto::ReportEnvelope::parse(bytes)
        .map_err(|e| MessageError::Proto(format!("{e:?}")))?;
    check_version(envelope.schema_version())?;
    let result_bytes = envelope.report().to_vec();
    let result = RegentTaskReport::from_proto_bytes(&result_bytes)
        .map_err(|e| MessageError::Proto(e.to_string()))?;
    Ok(DecodedReport {
        created_at: millis_to_datetime(envelope.created_at_ms()),
        origin: envelope.origin().to_string(),
        publisher: envelope.publisher().to_string(),
        result,
        result_bytes,
        reporter_bytes: envelope.reporter().to_vec(),
        state_revision: Some(envelope.state_revision().to_string()).filter(|r| !r.is_empty()),
        ad_hoc: envelope.ad_hoc(),
        assignment: Some(envelope.assignment().to_string()).filter(|a| !a.is_empty()),
        run_log_bytes: Some(envelope.run_log().to_vec()).filter(|b| !b.is_empty()),
        repl: repl_from_proto(&envelope),
        runbook: Some(envelope.runbook().to_string()).filter(|r| !r.is_empty()),
        runbooks: versions_from_proto(&envelope),
    })
}

pub fn millis_to_datetime(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(Utc::now)
}

/// Job lifecycle state (D7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JobState {
    Pending,
    Running,
    Cancelling,
    Completed,
    Cancelled,
    Expired,
    Failed,
}

impl JobState {
    /// Forward-only rank (D7).
    pub fn rank(self) -> u8 {
        match self {
            JobState::Pending => 0,
            JobState::Running => 1,
            JobState::Cancelling => 2,
            JobState::Completed | JobState::Cancelled | JobState::Expired | JobState::Failed => 3,
        }
    }

    pub fn is_terminal(self) -> bool {
        self.rank() == 3
    }

    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Pending => "PENDING",
            JobState::Running => "RUNNING",
            JobState::Cancelling => "CANCELLING",
            JobState::Completed => "COMPLETED",
            JobState::Cancelled => "CANCELLED",
            JobState::Expired => "EXPIRED",
            JobState::Failed => "FAILED",
        }
    }
}

/// An event on `regency.lifecycle` (JSON), routing key = state in lowercase.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LifecycleEvent {
    pub schema_version: u32,
    /// Job id = the task's idempotency key (D7).
    pub job_id: String,
    pub state: JobState,
    /// When the event happened.
    pub at: DateTime<Utc>,
    /// Copied from the job (D8).
    pub created_at: DateTime<Utc>,
    pub origin: String,
    pub host_id: String,
    pub mode: Mode,
    /// Free text: who cancelled, dead-letter reason, runner instance…
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    /// D34: copied from a REPL job's task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repl: Option<crate::repl::ReplInfo>,
    /// D64: copied from a runbook run's task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runbook: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runbooks: Vec<RunbookVersion>,
}

impl LifecycleEvent {
    pub fn new(
        envelope_job_id: &str,
        state: JobState,
        created_at: DateTime<Utc>,
        origin: &str,
        host_id: &str,
        job: Mode,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            job_id: envelope_job_id.to_string(),
            state,
            at: Utc::now(),
            created_at,
            origin: origin.to_string(),
            host_id: host_id.to_string(),
            mode: job,
            details: None,
            repl: None,
            runbook: None,
            runbooks: Vec::new(),
        }
    }

    /// The event for a queued task.
    pub fn for_task(header: &TaskHeader, state: JobState) -> Self {
        let mut event = Self::new(
            &header.job_id,
            state,
            header.created_at,
            &header.origin,
            &header.host_id,
            header.mode,
        );
        event.repl = header.repl.clone();
        event.runbook = header.runbook.clone();
        event.runbooks = header.runbooks.clone();
        event
    }

    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        self.details = Some(details.into());
        self
    }

    pub fn routing_key(&self) -> String {
        self.state.as_str().to_ascii_lowercase()
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, MessageError> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MessageError> {
        let event: Self = serde_json::from_slice(bytes)?;
        check_version(event.schema_version)?;
        Ok(event)
    }
}

/// A cancel request on the stream `regency.control` (JSON).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelRequest {
    pub schema_version: u32,
    pub job_id: String,
    pub requested_at: DateTime<Utc>,
    pub requested_by: String,
}

impl CancelRequest {
    pub fn new(job_id: &str, requested_by: &str) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            job_id: job_id.to_string(),
            requested_at: Utc::now(),
            requested_by: requested_by.to_string(),
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, MessageError> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MessageError> {
        let request: Self = serde_json::from_slice(bytes)?;
        check_version(request.schema_version)?;
        Ok(request)
    }
}

/// D45: a host paused or resumed, on the stream `regency.control` next to
/// the cancel requests, so runners skip the Applies already queued for it
/// (the scheduler builds no new ones).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PauseNotice {
    pub schema_version: u32,
    pub host_id: String,
    pub at: DateTime<Utc>,
    /// `None`: resumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause: Option<crate::model::HostPause>,
}

impl PauseNotice {
    pub fn new(host_id: &str, pause: Option<crate::model::HostPause>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            host_id: host_id.to_string(),
            at: Utc::now(),
            pause,
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, MessageError> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MessageError> {
        let notice: Self = serde_json::from_slice(bytes)?;
        check_version(notice.schema_version)?;
        Ok(notice)
    }
}

/// `run` command body (D10, D16).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunCommand {
    pub selector: HostSelector,
    /// `None`: every selected host runs its effective desired state (D23).
    /// `Some`: an ad hoc raw state (hand-written attributes, or an Ansible
    /// role naming its Git source, D33), run as is; its reports are history
    /// only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ad_hoc: Option<crate::model::CatalogState>,
    pub mode: Mode,
    /// Runner pool override (D16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// D34: a REPL command (then `ad_hoc` is unused).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repl: Option<crate::repl::ReplRequest>,
    /// D45: an Apply confirmed on paused hosts runs there anyway.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignore_pause: bool,
    /// D59: the hosts are applied in waves (a rollout, id = command id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waves: Option<crate::rollout::WavePlan>,
    /// D59: the issuer's groups, for the rollout's checks before each wave.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub author_groups: Vec<String>,
    /// D64: run this runbook on every selected host (an Apply under the
    /// exclusive lock, history only; then `ad_hoc` is unused).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runbook: Option<regent_sdk::RunbookCall>,
    /// D66: the runbooks named by `runbook` or `ad_hoc`, as they were when
    /// api accepted the run: an approved run uses the version its approver
    /// saw. Empty from an older api (up to 0.22.0).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runbooks: Vec<regent_sdk::Runbook>,
    /// D66: versions of `runbooks`, same order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runbook_versions: Vec<RunbookVersion>,
}

impl RunCommand {
    /// e.g. `apply: assignments web; hosts web-01` (audit log, D37).
    pub fn command_target(&self) -> String {
        let HostSelector {
            hosts,
            assignments,
            labels,
            selector,
        } = &self.selector;
        let mut parts = Vec::new();
        let join = |set: &std::collections::BTreeSet<String>| {
            set.iter().map(String::as_str).collect::<Vec<_>>().join(",")
        };
        if !assignments.is_empty() {
            parts.push(format!("assignments {}", join(assignments)));
        }
        if !hosts.is_empty() {
            parts.push(format!("hosts {}", join(hosts)));
        }
        if !labels.is_empty() {
            let pairs: Vec<String> = labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
            parts.push(format!("labels {}", pairs.join(",")));
        }
        if let Some(selector) = selector {
            parts.push(format!("selector {selector}"));
        }
        let runbook;
        let what = if self.repl.is_some() {
            "repl"
        } else if let Some(call) = &self.runbook {
            runbook = format!("runbook {}", call.name);
            runbook.as_str()
        } else if self.ad_hoc.is_some() {
            "ad hoc"
        } else {
            match self.mode {
                Mode::Assess => "assess",
                Mode::Apply => "apply",
            }
        };
        format!("{what}: {}", parts.join("; "))
    }
}

/// D63: the body of `host.reset_remediations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetRemediations {
    pub host_id: String,
    /// `None`: every assignment of the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<String>,
    /// `None`: every attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    /// When api accepted it: Applies started before it lose to it.
    pub at: DateTime<Utc>,
}

impl ResetRemediations {
    /// e.g. `web-01 git/web "app answers"` (audit log).
    pub fn target(&self) -> String {
        let mut target = self.host_id.clone();
        if let Some(assignment) = &self.assignment {
            target.push(' ');
            target.push_str(assignment);
        }
        if let Some(attribute) = &self.attribute {
            target.push_str(&format!(" {attribute:?}"));
        }
        target
    }
}

/// D58: the body of `catalog.labels`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogLabels {
    pub status: crate::model::CollectorStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<crate::model::CollectedLabels>,
    /// Host ids no longer labelled by the source.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

/// Command bodies; the serde tag is the routing key on `regency.commands`.
#[allow(clippy::large_enum_variant)] // short-lived, serialized at once
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body")]
pub enum CommandBody {
    #[serde(rename = "run")]
    Run(RunCommand),
    #[serde(rename = "schedule.upsert")]
    ScheduleUpsert(Schedule),
    #[serde(rename = "schedule.delete")]
    ScheduleDelete { schedule_id: String },
    /// Sets one key of a settings document (D8), e.g. `retention_months`.
    #[serde(rename = "settings.set")]
    SettingsSet {
        key: String,
        value: serde_json::Value,
    },
    #[serde(rename = "host.delete")]
    HostDelete { host_id: String },
    /// A self-signed client certificate seen for the first time (D13).
    #[serde(rename = "host.cert_pending")]
    HostCertPending {
        host_id: String,
        fingerprint: String,
        /// Trust-on-first-use: pin at once.
        auto_approve: bool,
    },
    /// D51: a host opened its agent channel (from the agent gateway).
    #[serde(rename = "host.agent_channel")]
    HostAgentChannel(crate::model::AgentChannel),
    #[serde(rename = "host.approve_cert")]
    HostApproveCert {
        host_id: String,
        fingerprint: String,
    },
    /// D45: Apply paused on a host (replaces an earlier pause).
    #[serde(rename = "host.pause")]
    HostPause(crate::model::HostPause),
    #[serde(rename = "host.resume")]
    HostResume { host_id: String },
    /// D63: forget a host's remediation failure counts (all of them, an
    /// assignment's, or one attribute's), so that Apply remediates again.
    #[serde(rename = "host.reset_remediations")]
    HostResetRemediations(ResetRemediations),
    /// D65: an incoming webhook, created or replaced (its stats kept).
    #[serde(rename = "hook.upsert")]
    HookUpsert(crate::hooks::HookDef),
    #[serde(rename = "hook.delete")]
    HookDelete { hook_id: String },
    /// D65: a call was answered (best effort, unaudited).
    #[serde(rename = "hook.called")]
    HookCalled {
        hook_id: String,
        at: DateTime<Utc>,
        accepted: u64,
        ignored: u64,
        #[serde(default, skip_serializing_if = "crate::hooks::IgnoredBy::is_empty")]
        ignored_by: crate::hooks::IgnoredBy,
    },
    #[serde(rename = "catalog.upsert")]
    CatalogUpsert(CatalogItem),
    #[serde(rename = "catalog.delete")]
    CatalogDelete {
        doc_id: String,
        /// Source of the deleting party; Git items can only be deleted by
        /// their sourcesync (D11).
        source_id: String,
    },
    #[serde(rename = "source.refresh")]
    SourceRefresh { source_id: String },
    /// A Git source was synchronized at `revision` (D28: the head agent-based
    /// hosts using the same repository are compared with). Routed with the
    /// other `catalog.*` commands to recorder.
    #[serde(rename = "catalog.source_synced")]
    CatalogSourceSynced(crate::model::SourceHeadDoc),
    /// D58: a workload-manager source was read: the hosts whose labels
    /// changed (`removed`: no longer labelled) and its status. Routed with
    /// the other `catalog.*` commands to recorder; from sourcesync only.
    #[serde(rename = "catalog.labels")]
    CatalogLabels(CatalogLabels),
    #[serde(rename = "user.upsert")]
    UserUpsert(UserDoc),
    #[serde(rename = "user.delete")]
    UserDelete { name: String },
    /// D12: an API token created or revoked. Applied to the stored account,
    /// whatever else changed meanwhile (`user.upsert` keeps its tokens).
    #[serde(rename = "user.token_add")]
    UserTokenAdd {
        name: String,
        token: crate::model::TokenHash,
    },
    #[serde(rename = "user.token_revoke")]
    UserTokenRevoke { name: String, token_id: String },
    /// D53: a SCIM group, created or replaced (from api's SCIM endpoint).
    #[serde(rename = "user.scim_group")]
    UserScimGroup(crate::model::ScimGroupDoc),
    #[serde(rename = "user.scim_group_delete")]
    UserScimGroupDelete { id: String },
    /// D36: a local user's own password change (a hash; `None` keeps it)
    /// and the time before which its sessions end. Applied to the stored
    /// account, whatever else changed meanwhile.
    #[serde(rename = "user.credentials")]
    UserCredentials {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password_hash: Option<String>,
        sessions_after: i64,
    },
    /// D39: an API token was used (at the hour); applied as the latest use.
    #[serde(rename = "user.token_used")]
    UserTokenUsed {
        name: String,
        token_id: String,
        at: i64,
    },
    /// D59: Stop / Stop and cancel / Continue / Resume of a rollout,
    /// authorized by api; `created_at` names its month (D8).
    #[serde(rename = "rollout.control")]
    RolloutControl {
        rollout_id: String,
        created_at: DateTime<Utc>,
        action: crate::rollout::ControlAction,
    },
    /// D60: a session issued to `principal` (issuer: the principal).
    #[serde(rename = "user.session")]
    UserSession(crate::model::SessionDoc),
    /// D60: a session was used (at the hour).
    #[serde(rename = "user.session_used")]
    UserSessionUsed {
        principal: String,
        session_id: String,
        at: i64,
    },
    /// D60: a session ended by its owner (issuer: the principal).
    #[serde(rename = "user.session_revoke")]
    UserSessionRevoke {
        principal: String,
        session_id: String,
    },
    /// D36: a principal's own preferences.
    #[serde(rename = "user.profile")]
    UserProfile(ProfileDoc),
    /// D37: a local user's second factor, applied to the stored account.
    #[serde(rename = "user.mfa")]
    UserMfa {
        name: String,
        change: crate::model::MfaChange,
    },
    /// D37: one entry of the audit log (written by recorder).
    #[serde(rename = "audit.record")]
    AuditRecord(crate::model::AuditEvent),
    /// D38: a comment, created or edited by its author.
    #[serde(rename = "comment.upsert")]
    CommentUpsert(crate::collab::CommentDoc),
    /// D38: by its author, or by a moderator (authorized by api).
    #[serde(rename = "comment.delete")]
    CommentDelete { comment_id: String },
    /// D38: a saved view of the web client.
    #[serde(rename = "view.upsert")]
    ViewUpsert(crate::collab::SavedView),
    #[serde(rename = "view.delete")]
    ViewDelete { view_id: String },
    /// D38: a fleet-wide notification rule.
    #[serde(rename = "subscription.upsert")]
    SubscriptionUpsert(crate::collab::SubscriptionDoc),
    #[serde(rename = "subscription.delete")]
    SubscriptionDelete { subscription_id: String },
    /// D39: send a test message through a rule.
    #[serde(rename = "subscription.test")]
    SubscriptionTest { subscription_id: String },
    /// D38: an Apply asked during a change freeze, awaiting approval.
    #[serde(rename = "approval.request")]
    ApprovalRequest(Box<crate::collab::ApprovalDoc>),
    /// D38: approved, rejected or withdrawn (the first decision wins).
    #[serde(rename = "approval.decide")]
    ApprovalDecide {
        approval_id: String,
        decision: crate::collab::ApprovalDecision,
    },
    #[serde(rename = "policy.upsert")]
    PolicyUpsert(PolicyDoc),
    #[serde(rename = "policy.delete")]
    PolicyDelete { policy_id: String },
    /// Replaces a central configuration document (D21); empty `settings`
    /// deletes it.
    #[serde(rename = "config.set")]
    ConfigSet {
        service: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pool: Option<String>,
        settings: serde_json::Map<String, serde_json::Value>,
    },
}

impl CommandBody {
    /// Routing key on `regency.commands` (D10).
    pub fn kind(&self) -> &'static str {
        match self {
            CommandBody::Run(_) => "run",
            CommandBody::ScheduleUpsert(_) => "schedule.upsert",
            CommandBody::ScheduleDelete { .. } => "schedule.delete",
            CommandBody::SettingsSet { .. } => "settings.set",
            CommandBody::HostDelete { .. } => "host.delete",
            CommandBody::HostCertPending { .. } => "host.cert_pending",
            CommandBody::HostApproveCert { .. } => "host.approve_cert",
            CommandBody::HostAgentChannel(_) => "host.agent_channel",
            CommandBody::HostPause(_) => "host.pause",
            CommandBody::HostResume { host_id: _ } => "host.resume",
            CommandBody::HostResetRemediations(_) => "host.reset_remediations",
            CommandBody::HookUpsert(_) => "hook.upsert",
            CommandBody::HookDelete { hook_id: _ } => "hook.delete",
            CommandBody::HookCalled {
                hook_id: _,
                at: _,
                accepted: _,
                ignored: _,
                ignored_by: _,
            } => "hook.called",
            CommandBody::CatalogUpsert(_) => "catalog.upsert",
            CommandBody::CatalogDelete { .. } => "catalog.delete",
            CommandBody::SourceRefresh { .. } => "source.refresh",
            CommandBody::CatalogSourceSynced(_) => "catalog.source_synced",
            CommandBody::CatalogLabels(_) => "catalog.labels",
            CommandBody::UserUpsert(_) => "user.upsert",
            CommandBody::UserTokenAdd { name: _, token: _ } => "user.token_add",
            CommandBody::UserTokenRevoke {
                name: _,
                token_id: _,
            } => "user.token_revoke",
            CommandBody::UserDelete { .. } => "user.delete",
            CommandBody::UserScimGroup(_) => "user.scim_group",
            CommandBody::UserScimGroupDelete { id: _ } => "user.scim_group_delete",
            CommandBody::UserCredentials {
                name: _,
                password_hash: _,
                sessions_after: _,
            } => "user.credentials",
            CommandBody::UserProfile(_) => "user.profile",
            CommandBody::UserSession(_) => "user.session",
            CommandBody::RolloutControl {
                rollout_id: _,
                created_at: _,
                action: _,
            } => "rollout.control",
            CommandBody::UserSessionUsed {
                principal: _,
                session_id: _,
                at: _,
            } => "user.session_used",
            CommandBody::UserSessionRevoke {
                principal: _,
                session_id: _,
            } => "user.session_revoke",
            CommandBody::UserTokenUsed {
                name: _,
                token_id: _,
                at: _,
            } => "user.token_used",
            CommandBody::UserMfa { name: _, change: _ } => "user.mfa",
            CommandBody::AuditRecord(_) => "audit.record",
            CommandBody::CommentUpsert(_) => "comment.upsert",
            CommandBody::CommentDelete { comment_id: _ } => "comment.delete",
            CommandBody::ViewUpsert(_) => "view.upsert",
            CommandBody::ViewDelete { view_id: _ } => "view.delete",
            CommandBody::SubscriptionUpsert(_) => "subscription.upsert",
            CommandBody::SubscriptionDelete { subscription_id: _ } => "subscription.delete",
            CommandBody::SubscriptionTest { subscription_id: _ } => "subscription.test",
            CommandBody::ApprovalRequest(_) => "approval.request",
            CommandBody::ApprovalDecide {
                approval_id: _,
                decision: _,
            } => "approval.decide",
            CommandBody::PolicyUpsert(_) => "policy.upsert",
            CommandBody::PolicyDelete { .. } => "policy.delete",
            CommandBody::ConfigSet { .. } => "config.set",
        }
    }
}

impl CommandBody {
    /// D44: commands that change the fleet or the configuration, refused
    /// without a ticket while `require_ticket` is set. REPL commands and
    /// Assess runs, personal settings, comments and views are not.
    pub fn needs_ticket(&self) -> bool {
        match self {
            CommandBody::Run(run) => run.mode == Mode::Apply && run.repl.is_none(),
            CommandBody::ApprovalRequest(approval) => approval.run.repl.is_none(),
            CommandBody::ScheduleUpsert(_)
            | CommandBody::ScheduleDelete { .. }
            | CommandBody::SettingsSet { .. }
            | CommandBody::HostDelete { .. }
            | CommandBody::HostApproveCert { .. }
            | CommandBody::HostPause(_)
            | CommandBody::HostResume { host_id: _ }
            | CommandBody::HostResetRemediations(_)
            | CommandBody::HookUpsert(_)
            | CommandBody::HookDelete { hook_id: _ }
            | CommandBody::CatalogUpsert(_)
            | CommandBody::CatalogDelete { .. }
            | CommandBody::UserUpsert(_)
            | CommandBody::UserTokenAdd { name: _, token: _ }
            | CommandBody::UserTokenRevoke {
                name: _,
                token_id: _,
            }
            | CommandBody::UserDelete { .. }
            | CommandBody::UserScimGroup(_)
            | CommandBody::UserScimGroupDelete { id: _ }
            | CommandBody::PolicyUpsert(_)
            | CommandBody::PolicyDelete { .. }
            | CommandBody::ConfigSet { .. } => true,
            _ => false,
        }
    }
}

impl CommandBody {
    /// What the command acts on, for the audit log (D37).
    pub fn target(&self) -> String {
        match self {
            CommandBody::Run(run) => run.command_target(),
            CommandBody::ScheduleUpsert(schedule) => schedule.schedule_id.clone(),
            CommandBody::ScheduleDelete { schedule_id } => schedule_id.clone(),
            CommandBody::SettingsSet { key, value: _ } => key.clone(),
            CommandBody::HostDelete { host_id } => host_id.clone(),
            CommandBody::HostCertPending {
                host_id,
                fingerprint: _,
                auto_approve: _,
            } => host_id.clone(),
            CommandBody::HostApproveCert {
                host_id,
                fingerprint: _,
            } => host_id.clone(),
            CommandBody::HostAgentChannel(channel) => channel.host_id.clone(),
            CommandBody::HostPause(pause) => pause.host_id.clone(),
            CommandBody::HostResume { host_id } => host_id.clone(),
            CommandBody::HostResetRemediations(reset) => reset.target(),
            CommandBody::HookUpsert(hook) => crate::hooks::hook_doc_id(&hook.hook_id),
            CommandBody::HookDelete { hook_id } => crate::hooks::hook_doc_id(hook_id),
            CommandBody::HookCalled {
                hook_id,
                at: _,
                accepted: _,
                ignored: _,
                ignored_by: _,
            } => crate::hooks::hook_doc_id(hook_id),
            CommandBody::CatalogUpsert(item) => item.doc_id(),
            CommandBody::CatalogDelete {
                doc_id,
                source_id: _,
            } => doc_id.clone(),
            CommandBody::SourceRefresh { source_id } => source_id.clone(),
            CommandBody::CatalogSourceSynced(head) => head.source_id.clone(),
            CommandBody::CatalogLabels(labels) => labels.status.source_id.clone(),
            CommandBody::UserUpsert(user) => user.name.clone(),
            CommandBody::UserTokenAdd { name, token } => format!("{name}.{}", token.token_id),
            CommandBody::UserTokenRevoke { name, token_id } => format!("{name}.{token_id}"),
            CommandBody::UserDelete { name } => name.clone(),
            CommandBody::UserScimGroup(group) => format!("scim_group:{}", group.id),
            CommandBody::UserScimGroupDelete { id } => format!("scim_group:{id}"),
            CommandBody::UserCredentials {
                name,
                password_hash: _,
                sessions_after: _,
            } => name.clone(),
            CommandBody::UserProfile(profile) => profile.principal.clone(),
            CommandBody::RolloutControl {
                rollout_id,
                created_at: _,
                action: _,
            } => rollout_id.clone(),
            CommandBody::UserSession(session) => {
                crate::model::session_doc_id(&session.principal, &session.id)
            }
            CommandBody::UserSessionUsed {
                principal,
                session_id,
                at: _,
            }
            | CommandBody::UserSessionRevoke {
                principal,
                session_id,
            } => crate::model::session_doc_id(principal, session_id),
            CommandBody::UserTokenUsed {
                name,
                token_id,
                at: _,
            } => format!("{name}.{token_id}"),
            CommandBody::UserMfa { name, change: _ } => name.clone(),
            CommandBody::AuditRecord(event) => event.target.clone(),
            CommandBody::CommentUpsert(comment) => comment.target.clone(),
            CommandBody::CommentDelete { comment_id } => comment_id.clone(),
            CommandBody::ViewUpsert(view) => view.name.clone(),
            CommandBody::ViewDelete { view_id } => view_id.clone(),
            CommandBody::SubscriptionUpsert(subscription) => subscription.name.clone(),
            CommandBody::SubscriptionDelete { subscription_id } => subscription_id.clone(),
            CommandBody::SubscriptionTest { subscription_id } => subscription_id.clone(),
            CommandBody::ApprovalRequest(approval) => approval.summary.clone(),
            CommandBody::ApprovalDecide {
                approval_id,
                decision: _,
            } => approval_id.clone(),
            CommandBody::PolicyUpsert(policy) => policy.policy_id.clone(),
            CommandBody::PolicyDelete { policy_id } => policy_id.clone(),
            CommandBody::ConfigSet {
                service,
                pool,
                settings: _,
            } => match pool {
                Some(pool) => format!("{service}:{pool}"),
                None => service.clone(),
            },
        }
    }
}

/// A command on `regency.commands` (JSON).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    pub schema_version: u32,
    /// Chosen by the client, reused on retry (D10).
    pub command_id: String,
    pub issued_at: DateTime<Utc>,
    /// Principal that issued it (`User::"alice"`, `service:sourcesync`…).
    pub issued_by: String,
    /// D44: change reference (e.g. a change number), free text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    #[serde(flatten)]
    pub body: CommandBody,
}

impl Command {
    pub fn new(
        command_id: impl Into<String>,
        issued_by: impl Into<String>,
        body: CommandBody,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            command_id: command_id.into(),
            issued_at: Utc::now(),
            issued_by: issued_by.into(),
            ticket: None,
            body,
        }
    }

    /// D44
    pub fn with_ticket(mut self, ticket: Option<String>) -> Self {
        self.ticket = ticket;
        self
    }

    pub fn routing_key(&self) -> &'static str {
        self.body.kind()
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, MessageError> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MessageError> {
        let command: Self = serde_json::from_slice(bytes)?;
        check_version(command.schema_version)?;
        Ok(command)
    }
}

/// Idempotency key of a `run` task (D10).
/// Idempotency key of a run task (D10): one per host and assignment (D30).
/// Ad hoc runs (no assignment) keep `run:{command_id}:{host_id}`.
pub fn run_key(command_id: &str, host_id: &str, assignment: Option<&str>) -> String {
    match assignment {
        Some(assignment) => format!("run:{command_id}:{host_id}:{assignment}"),
        None => format!("run:{command_id}:{host_id}"),
    }
}

/// Idempotency key of a recurring task (D3, D16): `slot` is the interval slot
/// number or the cron fire time (Unix seconds). One key per host, since an
/// schedule targets several hosts.
pub fn recurring_key(schedule_id: &str, rev: &str, slot: i64, host_id: &str) -> String {
    format!("rec:{schedule_id}:{rev}:{slot}:{host_id}")
}

/// D50: key of an on-change schedule's task, once per assignment revision.
pub fn change_key(schedule_id: &str, revision: &str, host_id: &str) -> String {
    format!("{}{host_id}", change_key_prefix(schedule_id, revision))
}

/// Every task of one on-change firing starts with this (`_all_docs` range).
pub fn change_key_prefix(schedule_id: &str, revision: &str) -> String {
    format!("chg:{schedule_id}:{revision}:")
}

#[cfg(test)]
mod tests {
    use super::*;
    use regent_sdk::DesiredState;
    use regent_sdk::hosts::managed_host::ManagedHostBuilder;
    use regent_sdk::state::compliance::ManagedHostStatus;

    #[test]
    fn job_state_ranks_are_forward_only() {
        assert!(JobState::Pending.rank() < JobState::Running.rank());
        assert!(JobState::Running.rank() < JobState::Cancelling.rank());
        assert!(JobState::Cancelling.rank() < JobState::Completed.rank());
        assert!(JobState::Expired.is_terminal());
        assert_eq!(
            serde_json::to_string(&JobState::Cancelling).unwrap(),
            "\"CANCELLING\""
        );
    }

    #[test]
    fn pauses_route_to_recorder_and_stop_regular_applies_only() {
        let pause = crate::model::HostPause {
            kind: crate::model::HostPause::KIND.to_string(),
            host_id: "web-01".to_string(),
            reason: "hotfix".to_string(),
            by: "User::\"alice\"".to_string(),
            since: Utc::now(),
            until: None,
        };
        let command = Command::new("c1", "User::\"alice\"", CommandBody::HostPause(pause));
        let back = Command::from_bytes(&command.to_bytes().unwrap()).unwrap();
        assert_eq!(back.routing_key(), "host.pause");
        assert_eq!(back.body.target(), "web-01");
        assert!(back.body.needs_ticket());
        assert!(crate::topology::RECORDER_COMMAND_KEYS.contains(&"host.*"));
        let task = |mode: Mode| {
            TaskEnvelope::new(
                RegentTask::from(
                    ManagedHostBuilder::new("web-01", "10.0.0.1:22", None),
                    DesiredState::new(),
                    mode,
                ),
                Utc::now(),
                "o",
            )
        };
        assert!(task(Mode::Apply).header.pausable());
        assert!(!task(Mode::Assess).header.pausable());
        assert!(!task(Mode::Apply).ignoring_pause(true).header.pausable());
        let header = TaskHeader::from_bytes(&task(Mode::Apply).to_bytes().unwrap()).unwrap();
        assert!(!header.ignore_pause, "absent from older tasks: false");
    }

    #[test]
    fn command_json_has_kind_and_body() {
        let command = Command::new(
            "c1",
            "User::\"alice\"",
            CommandBody::HostDelete {
                host_id: "web-01".to_string(),
            },
        );
        let json = serde_json::to_value(&command).unwrap();
        assert_eq!(json["kind"], "host.delete");
        assert_eq!(json["body"]["host_id"], "web-01");
        let back = Command::from_bytes(&command.to_bytes().unwrap()).unwrap();
        assert_eq!(back.routing_key(), "host.delete");
    }

    #[test]
    fn self_service_commands_share_the_user_binding() {
        let profile = Command::new(
            "c2",
            "User::\"alice\"",
            CommandBody::UserProfile(ProfileDoc {
                principal: "User::\"alice\"".to_string(),
                preferences: crate::model::Preferences {
                    theme: "dark".to_string(),
                    timestamps: String::new(),
                    timezone: "utc".to_string(),
                    ..crate::model::Preferences::default()
                },
            }),
        );
        let json = serde_json::to_value(&profile).unwrap();
        assert_eq!(json["kind"], "user.profile");
        assert_eq!(
            json["body"]["preferences"],
            serde_json::json!({"theme": "dark", "timezone": "utc"})
        );
        let credentials = Command::new(
            "c3",
            "User::\"alice\"",
            CommandBody::UserCredentials {
                name: "alice".to_string(),
                password_hash: None,
                sessions_after: 1_800_000_000,
            },
        );
        let back = Command::from_bytes(&credentials.to_bytes().unwrap()).unwrap();
        assert_eq!(back.routing_key(), "user.credentials");
        // recorder's queue binds `user.*` (D10): no topology change
        assert!(crate::topology::RECORDER_COMMAND_KEYS.contains(&"user.*"));
    }

    #[test]
    fn audit_and_mfa_commands_reach_recorder() {
        let at = Utc::now();
        let event = crate::model::AuditEvent {
            id: crate::model::AuditEvent::new_id(at, 7),
            at,
            principal: "User::\"alice\"".to_string(),
            via: "password".to_string(),
            action: "login".to_string(),
            target: String::new(),
            outcome: crate::model::AuditOutcome::Denied,
            detail: "invalid username or password".to_string(),
            address: "10.0.0.1".to_string(),
            command_id: String::new(),
            before: None,
            after: None,
            kind: String::new(),
            ticket: String::new(),
        };
        let command = Command::new("audit:1", "service:api", CommandBody::AuditRecord(event));
        let back = Command::from_bytes(&command.to_bytes().unwrap()).unwrap();
        assert_eq!(back.routing_key(), "audit.record");
        let mfa = Command::new(
            "c4",
            "User::\"alice\"",
            CommandBody::UserMfa {
                name: "alice".to_string(),
                change: crate::model::MfaChange::Disable,
            },
        );
        assert_eq!(mfa.body.target(), "alice");
        let json = serde_json::to_value(&mfa).unwrap();
        assert_eq!(json["body"]["change"], "disable");
        let keys = crate::topology::RECORDER_COMMAND_KEYS;
        assert!(keys.contains(&"user.*") && keys.contains(&"audit.*"));
    }

    #[test]
    fn task_envelope_roundtrips() {
        let builder = ManagedHostBuilder::new("web-01", "10.0.0.1:22", None);
        let task = RegentTask::from(builder, DesiredState::new(), Mode::Assess)
            .with_idempotency_key("run:c1:web-01");
        let envelope = TaskEnvelope::new(task, Utc::now(), "c1");
        let back = TaskEnvelope::from_bytes(&envelope.to_bytes().unwrap()).unwrap();
        assert_eq!(back.task.idempotency_key(), "run:c1:web-01");
        assert_eq!(back.header.origin, "c1");
        assert_eq!(back.header.job_id, "run:c1:web-01");
        assert_eq!(back.header.sdk_version, regent_sdk::VERSION);
    }

    #[test]
    fn task_from_another_sdk_is_refused_but_its_header_reads() {
        let builder = ManagedHostBuilder::new("web-01", "10.0.0.1:22", None);
        let task = RegentTask::from(builder, DesiredState::new(), Mode::Apply)
            .with_idempotency_key("run:c1:web-01");
        let mut json = serde_json::to_value(TaskEnvelope::new(task, Utc::now(), "c1")).unwrap();
        json["sdk_version"] = "0.0.1".into();
        json["task"] = serde_json::json!({"layout": "unknown to this SDK"});
        let bytes = serde_json::to_vec(&json).unwrap();
        assert!(matches!(
            TaskEnvelope::from_bytes(&bytes),
            Err(MessageError::Sdk(v)) if v == "0.0.1"
        ));
        let header = TaskHeader::from_bytes(&bytes).unwrap();
        assert_eq!(header.job_id, "run:c1:web-01");
        assert_eq!(header.host_id, "web-01");
        assert_eq!(header.mode, Mode::Apply);
    }

    #[test]
    fn task_header_must_match_its_task() {
        let builder = ManagedHostBuilder::new("web-01", "10.0.0.1:22", None);
        let task = RegentTask::from(builder, DesiredState::new(), Mode::Assess);
        let mut json = serde_json::to_value(TaskEnvelope::new(task, Utc::now(), "c1")).unwrap();
        json["host_id"] = "db-01".into();
        let bytes = serde_json::to_vec(&json).unwrap();
        assert!(matches!(
            TaskEnvelope::from_bytes(&bytes),
            Err(MessageError::Header)
        ));
    }

    #[test]
    fn report_envelope_roundtrips_with_original_bytes() {
        let now = Utc::now();
        let result = RegentTaskReport::from(
            "k".to_string(),
            "web-01".to_string(),
            Mode::Assess,
            now,
            now,
            Ok(ManagedHostStatus::compliant()),
        );
        let mut bytes = result.to_proto_bytes().unwrap();
        // an unknown field from a newer regent-sdk must survive
        bytes.extend_from_slice(&[0xba, 0x3e, 3, b'n', b'e', b'w']);
        let mut envelope =
            report_envelope(bytes.clone(), Vec::new(), now, "regops", "agent-gateway/a");
        let versions = vec![RunbookVersion {
            name: "purge".to_string(),
            revision: "r1".to_string(),
            scripts: vec![ScriptVersion {
                source: "tools".to_string(),
                r#ref: Some("v1".to_string()),
                entrypoint: "purge.sh".to_string(),
                commit: "c1".to_string(),
            }],
        }];
        let task = regent_sdk::task::RegentTask::from(
            regent_sdk::hosts::managed_host::ManagedHostBuilder::new("web-01", "localhost", None),
            regent_sdk::DesiredState::new(),
            Mode::Apply,
        );
        let task = TaskEnvelope::new(task, now, "run").with_runbook_versions(versions.clone());
        set_checked(&mut envelope, &task.header);
        let decoded = decode_report(&encode_report(&envelope).unwrap()).unwrap();
        assert_eq!(decoded.runbooks, versions);
        assert_eq!(decoded.result_bytes, bytes);
        assert_eq!(decoded.result.host_id(), "web-01");
        assert_eq!(decoded.origin, "regops");
        assert_eq!(
            decoded.created_at.timestamp_millis(),
            now.timestamp_millis()
        );
    }

    #[test]
    fn newer_schema_is_refused() {
        let raw = br#"{"schema_version":99,"job_id":"k","requested_at":"2026-01-01T00:00:00Z","requested_by":"x"}"#;
        assert!(matches!(
            CancelRequest::from_bytes(raw),
            Err(MessageError::Version(99))
        ));
    }
}
