//! D51: agent-based hosts that take their desired state from regency and
//! take work through their agent channel (`regent.v1.Reporting`'s
//! `WatchDesiredState` and `Channel`, opened by the host).
//!
//! Between runners and the agent gateway, work and answers travel on
//! RabbitMQ (`regency.agents` routed by host id, `regency.agents.replies` by
//! runner instance) as the SDK's own protobuf messages
//! (`GatewayMessage`, `AgentMessage`), with the AMQP headers below.

use chrono::{DateTime, Utc};
use regent_sdk::engine::EngineState;
use regent_sdk::proto::{AgentMessage, DesiredStateUpdate, GatewayMessage};
use regent_sdk::runbook::Runbook;
use regent_sdk::task::RegentTask;

use crate::assignment::{Assignments, Effective};
use crate::hashing::stable_hash;
use crate::labels::HostLabels;
use crate::messages::TaskHeader;
use crate::model::HostPause;

/// AMQP header: the host a message is for (runner → gateway) or from.
pub const HEADER_HOST: &str = "host_id";
/// AMQP header on a `RunTask` (runner → gateway): the task's [`TaskHeader`]
/// (JSON), so the agent gateway can fill the report envelope of the task's
/// report as a runner would (origin, creation time, assignment, REPL).
pub const HEADER_TASK: &str = "task_header";

/// One host's desired state as regency sends it (D51 §1).
#[derive(Debug, Clone)]
pub struct HostStateUpdate {
    /// Hash of everything below: the host is up to date when it holds it.
    pub effective_revision: String,
    /// (assignment, revision, final state, the runbooks it calls), by
    /// assignment.
    pub assignments: Vec<(String, String, EngineState, Vec<Runbook>)>,
    pub pause: Option<HostPause>,
    pub run_log_max_bytes: u64,
}

impl HostStateUpdate {
    /// What `labels` select, or why nothing is sent (D29: the host keeps its
    /// last state until its assignments are fixed).
    pub fn of(
        assignments: &Assignments,
        labels: &HostLabels,
        pause: Option<HostPause>,
        run_log_max_bytes: u64,
    ) -> Result<Self, String> {
        Self::of_with(assignments, labels, pause, run_log_max_bytes, |reference| {
            assignments.final_state(reference)
        })
    }

    /// [`Self::of`] with final states from `final_state` (a cache: they are
    /// the same for every host, D30).
    pub fn of_with(
        assignments: &Assignments,
        labels: &HostLabels,
        pause: Option<HostPause>,
        run_log_max_bytes: u64,
        final_state: impl Fn(&str) -> Result<(EngineState, String), String>,
    ) -> Result<Self, String> {
        let effective = assignments.effective(labels);
        let references = match &effective {
            Effective::Ready {
                layers: _,
                state: _,
                revision: _,
            } => effective.assignments(),
            Effective::Unassigned => Vec::new(),
            Effective::Invalid { layers: _, reason } => return Err(reason.clone()),
        };
        let mut states = Vec::new();
        for reference in references {
            let (state, revision) = final_state(&reference)?;
            // D64: the runbooks are part of the revision already
            let runbooks = assignments
                .runbooks()
                .for_state(&state)?
                .into_iter()
                .map(Runbook::without_documentation)
                .collect();
            states.push((reference, revision, state, runbooks));
        }
        let pause = pause.filter(|p| p.is_active(Utc::now()));
        let mut fingerprint: Vec<String> = states
            .iter()
            .map(|(reference, revision, _, _)| format!("{reference}@{revision}"))
            .collect();
        if let Some(pause) = &pause {
            fingerprint.push(format!(
                "pause:{}:{}:{}",
                pause.reason,
                pause.by,
                pause.until.map_or(0, |u| u.timestamp())
            ));
        }
        fingerprint.push(format!("run_log:{run_log_max_bytes}"));
        Ok(Self {
            effective_revision: format!("{:016x}", stable_hash(&fingerprint.join("\n"))),
            assignments: states,
            pause,
            run_log_max_bytes,
        })
    }

    pub fn to_proto(&self) -> Result<DesiredStateUpdate, String> {
        let mut update = DesiredStateUpdate::new();
        update.set_effective_revision(self.effective_revision.as_str());
        for (reference, revision, state, runbooks) in &self.assignments {
            let mut assignment = regent_sdk::proto::AssignmentState::new();
            assignment.set_assignment(reference.as_str());
            assignment.set_revision(revision.as_str());
            assignment
                .set_engine_state_json(serde_json::to_string(state).map_err(|e| e.to_string())?);
            if !runbooks.is_empty() {
                assignment
                    .set_runbooks_json(serde_json::to_string(runbooks).map_err(|e| e.to_string())?);
            }
            update.assignments_mut().push(assignment);
        }
        if let Some(pause) = &self.pause {
            let mut proto = regent_sdk::proto::Pause::new();
            proto.set_reason(pause.reason.as_str());
            proto.set_by(pause.by.as_str());
            proto.set_until(pause.until.map_or(0, |u| u.timestamp()));
            update.set_pause(proto);
        }
        update.set_run_log_max_bytes(self.run_log_max_bytes);
        Ok(update)
    }
}

/// The `RunTask` of a task for an agent-based host, with the runbooks it
/// needs (D64).
pub fn run_task(
    header: &TaskHeader,
    regent_task: &RegentTask,
    live: bool,
    run_log_max_bytes: u64,
) -> Result<GatewayMessage, String> {
    let mut task = regent_sdk::proto::RunTask::new();
    task.set_key(header.job_id.as_str());
    task.set_mode(match header.mode {
        regent_sdk::task::Mode::Assess => "Assess",
        regent_sdk::task::Mode::Apply => "Apply",
    });
    if let Some(assignment) = &header.assignment {
        task.set_assignment(assignment.as_str());
    }
    if let Some(revision) = &header.state_revision {
        task.set_revision(revision.as_str());
    }
    match regent_task.runbook_run() {
        Some(call) => {
            task.set_runbook_json(serde_json::to_string(call).map_err(|e| e.to_string())?)
        }
        None => task.set_engine_state_json(
            serde_json::to_string(regent_task.state()).map_err(|e| e.to_string())?,
        ),
    }
    if !regent_task.runbooks().is_empty() {
        task.set_runbooks_json(
            serde_json::to_string(regent_task.runbooks()).map_err(|e| e.to_string())?,
        );
    }
    if let Some(history) = remediation_history_json(regent_task)? {
        task.set_remediation_history_json(history);
    }
    task.set_created_at(header.created_at.timestamp_millis());
    task.set_ad_hoc(header.ad_hoc);
    task.set_repl(header.repl.is_some());
    task.set_live(live);
    task.set_run_log_max_bytes(run_log_max_bytes);
    let mut message = GatewayMessage::new();
    message.set_run_task(task);
    Ok(message)
}

/// The task's remediation counts (D63), sent to the agent so it uses
/// regency's instead of its own (D65). `RegentTask` has no getter for them:
/// read from its serde form (same SDK on both sides, D20).
fn remediation_history_json(regent_task: &RegentTask) -> Result<Option<String>, String> {
    let value = serde_json::to_value(regent_task).map_err(|e| e.to_string())?;
    match value.get("remediation_history") {
        Some(history) if !history.is_null() => serde_json::to_string(history)
            .map(Some)
            .map_err(|e| e.to_string()),
        Some(_) | None => Ok(None),
    }
}

/// The runner's answer to an agent's `RunnerRunbook` (D65).
pub fn runner_runbook_done(
    key: &str,
    request_id: u64,
    report: &regent_sdk::runbook::RunbookReport,
) -> Result<GatewayMessage, String> {
    let mut done = regent_sdk::proto::RunnerRunbookDone::new();
    done.set_key(key);
    done.set_request_id(request_id);
    done.set_report_json(serde_json::to_string(report).map_err(|e| e.to_string())?);
    let mut message = GatewayMessage::new();
    message.set_runner_runbook_done(done);
    Ok(message)
}

/// The `RunRaw` of a raw REPL command for an agent-based host (D34): the
/// line already holds its working directory ([`crate::repl::line_in`]).
pub fn run_raw(
    key: &str,
    line: &str,
    options: &regent_sdk::hosts::raw::RawOptions,
    output_max_bytes: u64,
) -> GatewayMessage {
    let mut raw = regent_sdk::proto::RunRaw::new();
    raw.set_key(key);
    raw.set_command(line);
    raw.set_timeout_ms(u64::try_from(options.timeout.as_millis()).unwrap_or(u64::MAX));
    raw.set_output_max_bytes(output_max_bytes);
    raw.set_rows(u32::from(options.pty.rows));
    raw.set_cols(u32::from(options.pty.cols));
    let mut message = GatewayMessage::new();
    message.set_run_raw(raw);
    message
}

pub fn cancel(key: &str) -> GatewayMessage {
    let mut cancel = regent_sdk::proto::Cancel::new();
    cancel.set_key(key);
    let mut message = GatewayMessage::new();
    message.set_cancel(cancel);
    message
}

/// The work key an agent's answer is about (`None` for a `Hello`).
pub fn answer_key(message: &AgentMessage) -> Option<String> {
    if message.has_accepted() {
        Some(message.accepted().key().to_string())
    } else if message.has_refused() {
        Some(message.refused().key().to_string())
    } else if message.has_done() {
        Some(message.done().key().to_string())
    } else if message.has_raw_output() {
        Some(message.raw_output().key().to_string())
    } else if message.has_raw_done() {
        Some(message.raw_done().key().to_string())
    } else if message.has_runner_runbook() {
        Some(message.runner_runbook().key().to_string())
    } else {
        None
    }
}

/// The work key of a message for an agent.
pub fn work_key(message: &GatewayMessage) -> Option<String> {
    if message.has_run_task() {
        Some(message.run_task().key().to_string())
    } else if message.has_run_raw() {
        Some(message.run_raw().key().to_string())
    } else if message.has_cancel() {
        Some(message.cancel().key().to_string())
    } else if message.has_runner_runbook_done() {
        Some(message.runner_runbook_done().key().to_string())
    } else {
        None
    }
}

/// The agent gateway's answer for work whose host left it (its binding was
/// still there): the runner records it like an unroutable task.
pub fn not_connected(key: &str) -> AgentMessage {
    let mut refused = regent_sdk::proto::Refused::new();
    refused.set_key(key);
    refused.set_reason(regent_sdk::proto::refused::Reason::Unspecified);
    refused.set_message(NOT_CONNECTED);
    let mut message = AgentMessage::new();
    message.set_refused(refused);
    message
}

pub const NOT_CONNECTED: &str = "the host is not connected to the agent gateway";

pub fn encode<M: protobuf::Serialize>(message: &M) -> Result<Vec<u8>, String> {
    message.serialize().map_err(|e| format!("{e:?}"))
}

/// AMQP properties of a message for (or from) `host_id`; `reply_to`: the
/// runner instance to answer; `task`: the task's header (a `RunTask`).
pub fn properties(
    host_id: &str,
    reply_to: Option<&str>,
    task: Option<&TaskHeader>,
) -> Result<lapin::BasicProperties, String> {
    use lapin::types::{AMQPValue, FieldTable, LongString, ShortString};
    let mut headers = FieldTable::default();
    headers.insert(
        ShortString::from(HEADER_HOST),
        AMQPValue::LongString(LongString::from(host_id.as_bytes().to_vec())),
    );
    if let Some(task) = task {
        let json = serde_json::to_vec(task).map_err(|e| e.to_string())?;
        headers.insert(
            ShortString::from(HEADER_TASK),
            AMQPValue::LongString(LongString::from(json)),
        );
    }
    let mut properties = lapin::BasicProperties::default()
        .with_content_type(ShortString::from("application/x-protobuf"))
        .with_headers(headers);
    if let Some(reply_to) = reply_to {
        properties = properties.with_reply_to(ShortString::from(reply_to));
    }
    Ok(properties)
}

/// A header of [`properties`].
pub fn header(properties: &lapin::BasicProperties, name: &str) -> Option<Vec<u8>> {
    match properties.headers().as_ref()?.inner().get(name)? {
        lapin::types::AMQPValue::LongString(value) => Some(value.as_bytes().to_vec()),
        _ => None,
    }
}

/// Origin (D10) of a job from its key (`run:{command}:…`,
/// `rec:{schedule}:…`, `chg:{schedule}:…`, `repl:{session}:…`), for a
/// report whose task header the agent gateway does not hold (another replica sent
/// the task); `None` for an agent's own pass.
pub fn origin_of_key(key: &str) -> Option<&str> {
    let (prefix, rest) = key.split_once(':')?;
    match prefix {
        "run" | "rec" | "chg" | "repl" => rest.split(':').next(),
        _ => None,
    }
}

/// Job creation time of a `RunTask` (Unix ms).
pub fn created_at(ms: i64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms).filter(|_| ms > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{Route, SCHEMA_VERSION};
    use regent_sdk::task::Mode;

    #[test]
    fn a_task_travels_as_its_state_and_ids() {
        let header = TaskHeader {
            schema_version: SCHEMA_VERSION,
            sdk_version: regent_sdk::VERSION.to_string(),
            job_id: "run:c1:web-01:git/web".to_string(),
            host_id: "web-01".to_string(),
            mode: Mode::Apply,
            created_at: Utc::now(),
            origin: "c1".to_string(),
            state_revision: Some("r1".to_string()),
            ad_hoc: false,
            assignment: Some("git/web".to_string()),
            engine: regent_sdk::engine::EngineKind::Embedded,
            repl: None,
            ignore_pause: false,
            runbook: None,
            runbooks: Vec::new(),
            route: Route::Agent,
        };
        let builder = regent_sdk::ManagedHostBuilder::new("web-01", "localhost", None);
        let state = EngineState::Embedded(regent_sdk::DesiredState::new());
        let task = RegentTask::from(builder.clone(), state.clone(), Mode::Apply);
        let message = run_task(&header, &task, true, 1024).unwrap();
        assert_eq!(work_key(&message).as_deref(), Some("run:c1:web-01:git/web"));
        let task = message.run_task();
        assert_eq!(task.mode(), "Apply");
        assert_eq!(task.assignment(), "git/web");
        assert_eq!(task.revision(), "r1");
        assert!(task.live());
        let back: EngineState =
            serde_json::from_str(&task.engine_state_json().to_string()).unwrap();
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&state).unwrap()
        );
        assert_eq!(
            created_at(task.created_at()).map(|t| t.timestamp_millis()),
            Some(header.created_at.timestamp_millis())
        );
        assert_eq!(work_key(&cancel("k")).as_deref(), Some("k"));
        assert!(task.runbooks_json().is_empty());

        // D64: a runbook run carries its call and its runbook
        let runbook = Runbook::from_yaml(
            "Name: recycle\nFrom: Host\nActions:\n  - Detail: !Command { Cmd: 'true' }\n",
        )
        .unwrap();
        let task = RegentTask::runbook(
            builder,
            regent_sdk::RunbookCall::new("recycle"),
            vec![runbook],
        );
        let message = run_task(&header, &task, false, 0).unwrap();
        let task = message.run_task();
        assert!(task.engine_state_json().is_empty());
        let call: regent_sdk::RunbookCall =
            serde_json::from_str(&task.runbook_json().to_string()).unwrap();
        assert_eq!(call.name, "recycle");
        let runbooks: Vec<Runbook> =
            serde_json::from_str(&task.runbooks_json().to_string()).unwrap();
        assert_eq!(runbooks[0].name, "recycle");
        assert!(task.remediation_history_json().is_empty());
    }

    #[test]
    fn an_apply_carries_regencys_remediation_counts() {
        let header = TaskHeader {
            schema_version: SCHEMA_VERSION,
            sdk_version: regent_sdk::VERSION.to_string(),
            job_id: "rec:s1:r1:7:web-01".to_string(),
            host_id: "web-01".to_string(),
            mode: Mode::Apply,
            created_at: Utc::now(),
            origin: "s1".to_string(),
            state_revision: Some("r1".to_string()),
            ad_hoc: false,
            assignment: Some("git/web".to_string()),
            engine: regent_sdk::engine::EngineKind::Embedded,
            repl: None,
            ignore_pause: false,
            runbook: None,
            runbooks: Vec::new(),
            route: Route::Agent,
        };
        let mut history = regent_sdk::runbook::RemediationHistory::new();
        history.failed("app-pool-alive", Utc::now());
        let task = RegentTask::from(
            regent_sdk::ManagedHostBuilder::new("web-01", "localhost", None),
            EngineState::Embedded(regent_sdk::DesiredState::new()),
            Mode::Apply,
        )
        .with_remediation_history(history.clone());
        let message = run_task(&header, &task, false, 0).unwrap();
        let sent: regent_sdk::runbook::RemediationHistory =
            serde_json::from_str(&message.run_task().remediation_history_json().to_string())
                .unwrap();
        assert_eq!(
            sent.get("app-pool-alive").map(|c| c.failures),
            history.get("app-pool-alive").map(|c| c.failures)
        );
    }

    #[test]
    fn a_runner_runbook_and_its_answer_name_their_task() {
        let mut request = regent_sdk::proto::RunnerRunbook::new();
        request.set_key("run:c1:web-01:git/web");
        request.set_request_id(3);
        let mut asked = AgentMessage::new();
        asked.set_runner_runbook(request);
        assert_eq!(answer_key(&asked).as_deref(), Some("run:c1:web-01:git/web"));
        let report = regent_sdk::runbook::RunbookReport::refused(
            "purge",
            regent_sdk::runbook::RunFrom::Runner,
            regent_sdk::runbook::RunbookTrigger::Direct,
            "not in the task",
        );
        let done = runner_runbook_done("run:c1:web-01:git/web", 3, &report).unwrap();
        assert_eq!(work_key(&done).as_deref(), Some("run:c1:web-01:git/web"));
        assert_eq!(done.runner_runbook_done().request_id(), 3);
        let back: regent_sdk::runbook::RunbookReport =
            serde_json::from_str(&done.runner_runbook_done().report_json().to_string()).unwrap();
        assert_eq!(back.runbook, "purge");
    }

    #[test]
    fn a_raw_command_travels_with_its_limits_and_its_end_names_it() {
        let options = regent_sdk::hosts::raw::RawOptions {
            pty: regent_sdk::hosts::raw::PtySize {
                cols: 120,
                rows: 40,
            },
            timeout: std::time::Duration::from_secs(60),
            interrupt_grace: std::time::Duration::from_secs(5),
        };
        let message = run_raw("repl:s1:c1:web-01", "cd -- /etc && ls", &options, 4096);
        assert_eq!(work_key(&message).as_deref(), Some("repl:s1:c1:web-01"));
        let raw = message.run_raw();
        assert_eq!(raw.command().to_string(), "cd -- /etc && ls");
        assert_eq!(raw.timeout_ms(), 60_000);
        assert_eq!(raw.output_max_bytes(), 4096);
        assert_eq!((raw.cols(), raw.rows()), (120, 40));
        let mut done = regent_sdk::proto::RawDone::new();
        done.set_key("repl:s1:c1:web-01");
        let mut answer = AgentMessage::new();
        answer.set_raw_done(done);
        assert_eq!(answer_key(&answer).as_deref(), Some("repl:s1:c1:web-01"));
    }

    #[test]
    fn origins_come_from_job_keys() {
        assert_eq!(origin_of_key("run:c1:web-01:git/web"), Some("c1"));
        assert_eq!(origin_of_key("rec:s1:3-abc:1700:web-01"), Some("s1"));
        assert_eq!(origin_of_key("chg:s1:r:web-01"), Some("s1"));
        assert_eq!(origin_of_key("repl:sess:c:web-01"), Some("sess"));
        assert_eq!(origin_of_key("4f1c-random"), None);
    }
}
