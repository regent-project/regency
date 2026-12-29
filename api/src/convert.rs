//! Model ↔ API messages.

use regencylib::assignment::Effective;
use regencylib::model::{CatalogState, HostDoc, JobDoc, ReportDoc, Schedule};
use regencylib::proto as api;
use regencylib::recurrence::Recurrence;
use regencylib::runbooks::{RunbookVersion, ScriptVersion};
use regencylib::selector::HostSelector;
use regent_sdk::Attribute;
use regent_sdk::state::DesiredState;
use regent_sdk::task::Mode;
use tonic::Status;

pub fn selector_from(message: api::HostSelectorView<'_>) -> HostSelector {
    HostSelector {
        hosts: message.hosts().iter().map(|h| h.to_string()).collect(),
        assignments: message
            .assignments()
            .iter()
            .map(|i| i.to_string())
            .collect(),
        labels: message
            .labels()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        selector: None,
    }
}

/// [`selector_from`], with its label selector (refused when unreadable).
pub fn selector_checked(message: api::HostSelectorView<'_>) -> Result<HostSelector, Status> {
    let mut selector = selector_from(message);
    let text = message.selector().to_string();
    if !text.trim().is_empty() {
        selector.selector = Some(
            regencylib::labels::LabelSelector::parse(&text)
                .map_err(|e| Status::invalid_argument(format!("selector: {e}")))?,
        );
    }
    Ok(selector)
}

/// D64: a runbook run's call, its runbook known (once fleet-wide) and its
/// inputs fitting the runbook's declarations.
pub fn runbook_call_from(
    run: api::RunbookRunView<'_>,
    runbooks: &regencylib::runbooks::Runbooks,
) -> Result<regent_sdk::RunbookCall, Status> {
    let given = runbook_call_as_given(run)?;
    let inputs = resolve_runbook_inputs(&given, runbooks)?;
    Ok(regent_sdk::RunbookCall {
        name: given.name,
        inputs,
    })
}

/// The call as the client wrote it: a schedule keeps it so, its runbook's
/// defaults applying at each fire time (D65).
pub fn runbook_call_as_given(
    run: api::RunbookRunView<'_>,
) -> Result<regent_sdk::RunbookCall, Status> {
    let name = run.name().to_string();
    if name.is_empty() {
        return Err(Status::invalid_argument("the runbook has no name"));
    }
    let json = run.inputs_json().to_string();
    let inputs = if json.trim().is_empty() {
        Default::default()
    } else {
        serde_json::from_str(&json)
            .map_err(|e| Status::invalid_argument(format!("runbook inputs (JSON): {e}")))?
    };
    Ok(regent_sdk::RunbookCall { name, inputs })
}

pub fn resolve_runbook_inputs(
    call: &regent_sdk::RunbookCall,
    runbooks: &regencylib::runbooks::Runbooks,
) -> Result<std::collections::BTreeMap<String, regent_sdk::runbook::InputValue>, Status> {
    let runbook = runbooks
        .get(&call.name)
        .map_err(Status::failed_precondition)?;
    runbook
        .resolve_inputs(&call.inputs)
        .map_err(|e| Status::invalid_argument(e.to_string()))
}

pub fn runbook_run_to(call: &regent_sdk::RunbookCall) -> api::RunbookRun {
    let mut message = api::RunbookRun::new();
    message.set_name(call.name.as_str());
    if !call.inputs.is_empty() {
        message.set_inputs_json(serde_json::to_string(&call.inputs).unwrap_or_default());
    }
    message
}

pub fn mode_from(kind: api::Mode) -> Result<Mode, Status> {
    match kind {
        api::Mode::Assess => Ok(Mode::Assess),
        api::Mode::Apply => Ok(Mode::Apply),
        _ => Err(Status::invalid_argument("job must be ASSESS or APPLY")),
    }
}

pub fn mode_to(job: Mode) -> api::Mode {
    match job {
        Mode::Assess => api::Mode::Assess,
        Mode::Apply => api::Mode::Apply,
    }
}

pub fn ms(at: chrono::DateTime<chrono::Utc>) -> i64 {
    at.timestamp_millis()
}

/// What the catalog says about a host (D11, D23).
pub struct HostMeta {
    pub labels: Vec<(String, String)>,
    pub conflicting: bool,
    pub effective: Effective,
    /// D30: the current revision of each assignment selecting the host.
    pub revisions: Vec<(String, Option<String>)>,
    /// D28: an agent-based host's repository freshness and drift.
    pub agent: Option<AgentMeta>,
    /// D33: the host's engine (`engine` label) and the assignments of
    /// another engine selecting it.
    pub engine: String,
    pub incompatible: Vec<String>,
    /// D45
    pub pause: Option<regencylib::model::HostPause>,
}

/// D28: how an agent-based host's state source compares with regency's.
pub struct AgentMeta {
    /// `up_to_date`, `behind` or `unknown`
    pub repo_status: &'static str,
    pub repo_head: String,
    pub repo_source: String,
    pub drift: Option<String>,
}

pub fn host_summary(doc: &HostDoc, meta: &HostMeta) -> api::HostSummary {
    let HostMeta {
        labels,
        conflicting,
        effective,
        revisions,
        agent,
        engine,
        incompatible,
        pause,
    } = meta;
    let mut summary = api::HostSummary::new();
    summary.set_host_id(doc.host_id.as_str());
    summary.set_compliance(doc.state.compliance.as_str());
    summary.set_state_at(doc.state_at.map(ms).unwrap_or(0));
    summary.set_first_seen(ms(doc.first_seen));
    summary.set_last_seen(ms(doc.last_seen));
    summary.set_error(doc.state.error.clone().unwrap_or_default());
    summary.set_notes(notes_to(&doc.state.notes));
    for (assignment, counts) in &doc.remediations {
        for (attribute, count) in counts.history.iter() {
            let mut entry = api::RemediationCount::new();
            entry.set_assignment(assignment.as_str());
            entry.set_attribute(attribute.as_str());
            entry.set_failures(count.failures);
            entry.set_since(count.since.timestamp_millis());
            summary.remediations_mut().push(entry);
        }
    }
    summary.set_items_json(serde_json::to_string(&doc.state.items).unwrap_or_default());
    if let Some(r) = &doc.last_assess {
        summary.set_last_assess_job(r.id.trim_start_matches("report:"));
    }
    if let Some(r) = &doc.last_apply {
        summary.set_last_apply_job(r.id.trim_start_matches("report:"));
    }
    // D24: the newest of the two, for its run log
    let newest = [&doc.last_assess, &doc.last_apply]
        .into_iter()
        .flatten()
        .filter(|r| !r.cleared)
        .max_by_key(|r| r.finished_at);
    if let Some(r) = newest {
        summary.set_last_job(r.id.trim_start_matches("report:"));
        summary.set_last_job_month(r.month.as_str());
    }
    for fingerprint in &doc.certs.pending {
        summary
            .pending_fingerprints_mut()
            .push(fingerprint.as_str());
    }
    if let Some((fingerprint, _)) = &doc.certs.pinned {
        summary.set_pinned_fingerprint(fingerprint.as_str());
    }
    for (k, v) in labels {
        summary.labels_mut().insert(k.as_str(), v.as_str());
    }
    summary.set_conflicting(*conflicting);
    summary.set_engine(engine.as_str());
    for assignment in incompatible {
        summary
            .incompatible_assignments_mut()
            .push(assignment.as_str());
    }
    // D29: every assignment selecting the host, in schedule
    for assignment in effective.assignments() {
        summary.assignments_mut().push(assignment.as_str());
    }
    summary.set_effective_revision(effective.revision().unwrap_or_default());
    summary.set_state_revision(doc.state_revision.as_deref().unwrap_or_default());
    if let Effective::Invalid { layers: _, reason } = effective {
        summary.set_assignment_error(reason.as_str());
    }
    for (assignment, revision) in revisions {
        summary.assignment_states_mut().push(assignment_status(
            doc,
            assignment,
            revision.as_deref(),
            effective,
        ));
    }
    if let Some(pause) = pause {
        summary.set_pause(pause_info(pause));
    }
    if let Some(report) = &doc.agent {
        summary.set_agent(report.agent.as_str());
        summary.set_agent_version(report.agent_version.as_str());
        summary.set_agent_repo(report.repo.as_str());
        summary.set_agent_branch(report.branch.as_str());
        summary.set_agent_path(report.path.as_str());
        summary.set_agent_revision(report.revision.as_str());
    }
    if let Some(channel) = &doc.channel {
        summary.set_agent_channel(channel_text(channel));
    }
    if let Some(agent) = agent {
        summary.set_repo_status(agent.repo_status);
        summary.set_repo_head(agent.repo_head.as_str());
        summary.set_repo_source(agent.repo_source.as_str());
        if let Some(drift) = &agent.drift {
            summary.set_state_drift(drift.as_str());
        }
    }
    summary
}

fn channel_text(channel: &regencylib::model::AgentChannel) -> &'static str {
    match (channel.accepts_tasks, channel.accepts_raw) {
        (true, true) => "tasks, raw",
        (true, false) => "tasks",
        (false, true) => "raw",
        (false, false) => "none",
    }
}

/// D45
pub fn pause_info(pause: &regencylib::model::HostPause) -> api::HostPauseInfo {
    let mut info = api::HostPauseInfo::new();
    info.set_reason(pause.reason.as_str());
    info.set_by(pause.by.as_str());
    info.set_since(ms(pause.since));
    info.set_until(pause.until.map(ms).unwrap_or(0));
    info
}

/// D30: a host's state for one assignment: from the newest job of that
/// assignment, else from an older job that checked the whole effective state
/// while it is unchanged (before D30), else unknown.
pub fn assignment_status(
    doc: &HostDoc,
    assignment: &str,
    revision: Option<&str>,
    effective: &Effective,
) -> api::AssignmentStatus {
    let mut status = api::AssignmentStatus::new();
    status.set_assignment(assignment);
    status.set_revision(revision.unwrap_or_default());
    if let Some(own) = doc.assignments.get(assignment) {
        status.set_compliance(own.state.compliance.as_str());
        status.set_error(own.state.error.clone().unwrap_or_default());
        status.set_notes(notes_to(&own.state.notes));
        if !own.cleared {
            status.set_state_at(ms(own.at));
            status.set_state_revision(own.revision.as_deref().unwrap_or_default());
            status.set_job_id(own.report.id.trim_start_matches("report:"));
            status.set_job_month(own.report.month.as_str());
        }
        return status;
    }
    // the newest check of the whole effective state (reports without
    // assignment), while that state is still the current one
    if let Some(whole) = doc.assignments.get(regencylib::model::WHOLE_STATE) {
        if !whole.cleared
            && effective.revision().is_some()
            && whole.revision.as_deref() == effective.revision()
        {
            status.set_compliance(whole.state.compliance.as_str());
            status.set_error(whole.state.error.clone().unwrap_or_default());
            status.set_state_at(ms(whole.at));
            // checked in full: up to date for this assignment
            status.set_state_revision(revision.unwrap_or_default());
            status.set_job_id(whole.report.id.trim_start_matches("report:"));
            status.set_job_month(whole.report.month.as_str());
        } else {
            status.set_compliance("unknown");
        }
        return status;
    }
    // a doc from before D30: its latest state is a whole-state check
    let whole = doc.assignments.is_empty()
        && effective.revision().is_some()
        && doc.state_revision.as_deref() == effective.revision()
        && !doc.state_cleared
        && doc.state_at.is_some();
    if whole {
        status.set_compliance(doc.state.compliance.as_str());
        status.set_error(doc.state.error.clone().unwrap_or_default());
        status.set_state_at(doc.state_at.map(ms).unwrap_or(0));
        // checked in full: up to date for this assignment
        status.set_state_revision(revision.unwrap_or_default());
        let newest = [&doc.last_assess, &doc.last_apply]
            .into_iter()
            .flatten()
            .find(|r| Some(r.finished_at) == doc.state_at);
        if let Some(r) = newest {
            status.set_job_id(r.id.trim_start_matches("report:"));
            status.set_job_month(r.month.as_str());
        }
    } else {
        status.set_compliance("unknown");
    }
    status
}

/// An ad hoc state from YAML (D23): one attribute, a list of attributes,
/// or a whole desired state.
/// D23 + D33: an ad hoc state as written by hand: an Ansible role
/// (`!Ansible {Role, Vars, Content}`) or attributes ([`ad_hoc_from_yaml`]).
pub fn ad_hoc_state_from_yaml(yaml: &str) -> Result<CatalogState, String> {
    let shape: yaml_serde::Value = yaml_serde::from_str(yaml).map_err(|e| e.to_string())?;
    let ansible = match &shape {
        yaml_serde::Value::Tagged(tagged) => tagged.tag == "Ansible",
        other => other.get("Ansible").is_some(),
    };
    if ansible {
        let state: CatalogState = yaml_serde::from_str(yaml).map_err(|e| e.to_string())?;
        if let CatalogState::Ansible(role) = &state {
            role.validate()?;
        }
        return Ok(state);
    }
    ad_hoc_from_yaml(yaml).map(CatalogState::Embedded)
}

pub fn ad_hoc_from_yaml(yaml: &str) -> Result<DesiredState, String> {
    // the error reported is the one of the form the YAML looks like
    let shape: yaml_serde::Value = yaml_serde::from_str(yaml).map_err(|e| e.to_string())?;
    let attributes = if shape.is_sequence() {
        yaml_serde::from_str::<Vec<Attribute>>(yaml).map_err(|e| e.to_string())?
    } else if shape.get("Attributes").is_some() {
        yaml_serde::from_str::<DesiredState>(yaml)
            .map_err(|e| e.to_string())?
            .attributes
    } else {
        vec![yaml_serde::from_str::<Attribute>(yaml).map_err(|e| e.to_string())?]
    };
    Ok(DesiredState { attributes })
}

/// Input of the attribute builder (D23 ad hoc): YAML as written by hand,
/// or the builder's JSON.
pub enum AttributesInput<'a> {
    Yaml(&'a str),
    Json(&'a str),
}

/// Attributes in both forms, read and written by the SDK: `(yaml, json)`,
/// each a list of attributes. JSON is a list or a single attribute.
pub fn convert_attributes(input: AttributesInput) -> Result<(String, String), String> {
    let attributes: Vec<Attribute> = match input {
        AttributesInput::Yaml(yaml) => ad_hoc_from_yaml(yaml)?.attributes,
        AttributesInput::Json(json) => match serde_json::from_str::<Vec<Attribute>>(json) {
            Ok(list) => list,
            Err(list_error) => match serde_json::from_str::<Attribute>(json) {
                Ok(one) => vec![one],
                Err(_) => return Err(list_error.to_string()),
            },
        },
    };
    let yaml = yaml_serde::to_string(&attributes).map_err(|e| e.to_string())?;
    let json = serde_json::to_string(&attributes).map_err(|e| e.to_string())?;
    Ok((yaml, json))
}

pub fn job_summary(doc: &JobDoc) -> api::JobSummary {
    let mut summary = api::JobSummary::new();
    summary.set_job_id(doc.job_id.as_str());
    summary.set_host_id(doc.host_id.as_str());
    summary.set_mode(mode_to(doc.mode));
    summary.set_origin(doc.origin.as_str());
    summary.set_state(doc.state.as_str());
    summary.set_created_at(ms(doc.created_at));
    summary.set_updated_at(doc.states.values().max().copied().map(ms).unwrap_or(0));
    if let Some(result) = &doc.result {
        summary.set_compliance(result.compliance.as_str());
        summary.set_error(result.error.clone().unwrap_or_default());
        summary.set_notes(notes_to(&result.notes));
    }
    if let Some(report) = &doc.report {
        summary.set_report_month(report.month.as_str());
    }
    summary.set_states_json(serde_json::to_string(&doc.states).unwrap_or_default());
    if let Some(repl) = &doc.repl {
        summary.set_repl(crate::repl::info_to(repl));
    }
    summary.set_terminal_refused(doc.terminal_refused);
    summary.set_runbook(doc.runbook.clone().unwrap_or_default());
    for version in &doc.runbooks {
        summary.runbooks_mut().push(runbook_version_to(version));
    }
    summary
}

pub fn runbook_version_to(version: &RunbookVersion) -> api::RunbookVersion {
    let mut out = api::RunbookVersion::new();
    out.set_name(version.name.as_str());
    out.set_revision(version.revision.as_str());
    for script in &version.scripts {
        out.scripts_mut().push(script_version_to(script));
    }
    out
}

pub fn script_version_to(script: &ScriptVersion) -> api::ScriptVersion {
    let mut out = api::ScriptVersion::new();
    out.set_source(script.source.as_str());
    out.set_ref(script.r#ref.as_deref().unwrap_or_default());
    out.set_entrypoint(script.entrypoint.as_str());
    out.set_commit(script.commit.as_str());
    out
}

pub fn linked_file_to(
    path: &str,
    file: &regent_sdk::runbook::ScriptFile,
) -> Result<api::LinkedFile, String> {
    let bytes = file.bytes().map_err(|e| e.to_string())?;
    let mut out = api::LinkedFile::new();
    out.set_path(path);
    out.set_size(bytes.len() as u64);
    out.set_executable(file.is_executable());
    match std::str::from_utf8(&bytes) {
        Ok(text) => out.set_text(text),
        Err(_) => out.set_binary(true),
    }
    Ok(out)
}

/// D63 notes of a state.
pub fn notes_to(notes: &regencylib::model::StateNotes) -> api::StateNotes {
    let regencylib::model::StateNotes {
        limit_reached,
        refused,
        runbooks,
        runbook,
        remediated,
    } = notes;
    let mut out = api::StateNotes::new();
    for name in limit_reached {
        out.limit_reached_mut().push(name.as_str());
    }
    for name in refused {
        out.refused_mut().push(name.as_str());
    }
    for name in runbooks {
        out.runbooks_mut().push(name.as_str());
    }
    out.set_runbook(runbook.as_deref().unwrap_or_default());
    for name in remediated {
        out.remediated_mut().push(name.as_str());
    }
    out
}

pub fn report_summary(doc: &ReportDoc, month: &str) -> api::ReportSummary {
    let mut summary = api::ReportSummary::new();
    summary.set_job_id(doc.job_id.as_str());
    summary.set_host_id(doc.host_id.as_str());
    summary.set_mode(mode_to(doc.mode));
    summary.set_origin(doc.origin.as_str());
    summary.set_started_at(ms(doc.started_at));
    summary.set_finished_at(ms(doc.finished_at));
    summary.set_compliance(doc.state.compliance.as_str());
    summary.set_error(doc.state.error.clone().unwrap_or_default());
    summary.set_notes(notes_to(&doc.state.notes));
    summary.set_month(month);
    summary.set_ad_hoc(doc.ad_hoc);
    summary.set_state_revision(doc.state_revision.as_deref().unwrap_or_default());
    if let Some(run_log) = &doc.run_log {
        summary.set_run_log(crate::live::run_log_info(run_log));
    }
    summary
}

pub fn schedule_to(schedule: &Schedule, rev: &str) -> api::Schedule {
    let mut message = api::Schedule::new();
    message.set_schedule_id(schedule.schedule_id.as_str());
    match &schedule.recurrence {
        Recurrence::Every { seconds } => message.set_every_seconds(*seconds),
        Recurrence::Cron {
            expression,
            timezone,
        } => {
            let mut cron = api::CronRecurrence::new();
            cron.set_expression(expression.as_str());
            cron.set_timezone(timezone.as_str());
            message.set_cron(cron);
        }
        Recurrence::OnChange => message.set_on_change(true),
    }
    message.set_assignment(schedule.assignment.as_str());
    message.set_mode(mode_to(schedule.mode));
    message.set_pool(schedule.pool.clone().unwrap_or_default());
    message.set_enabled(schedule.enabled);
    message.set_author(schedule.author.as_str());
    message.set_rev(rev);
    message.set_source(schedule.source.clone().unwrap_or_default());
    if let Some(plan) = &schedule.waves {
        message.set_waves(wave_plan_to(plan));
    }
    if let Some(selector) = &schedule.selector {
        message.set_label_selector(selector.to_string());
    }
    if let Some(call) = &schedule.runbook {
        message.set_runbook(runbook_run_to(call));
    }
    if schedule.enabled
        && let Ok(next) = schedule.recurrence.next_fire(chrono::Utc::now())
    {
        message.set_next_fire(next.timestamp_millis());
    }
    message
}

/// D59
pub fn wave_plan_to(plan: &regencylib::rollout::WavePlan) -> api::WavePlan {
    use regencylib::rollout::Pause;
    let mut message = api::WavePlan::new();
    for size in &plan.sizes {
        message.sizes_mut().push(size.to_string().as_str());
    }
    message.set_max_failures(plan.max_failures.to_string());
    match plan.pause {
        Pause::None => {}
        Pause::Seconds(seconds) => message.set_pause_sec(seconds),
        Pause::Manual => message.set_pause_manual(true),
    }
    message.set_non_compliant_is_ok(!plan.non_compliant_is_failure);
    message.set_wave_timeout_sec(plan.wave_timeout_sec);
    if let Some(first) = &plan.first {
        message.set_first(first.to_string());
    }
    message
}

/// D59: a plan from the API (checked).
pub fn wave_plan_from(
    message: api::WavePlanView<'_>,
) -> Result<regencylib::rollout::WavePlan, Status> {
    use regencylib::rollout::{Pause, WavePlan, WaveSize};
    let invalid = |e: String| Status::invalid_argument(format!("waves: {e}"));
    let sizes = message
        .sizes()
        .iter()
        .map(|size| WaveSize::parse(&size.to_string()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(invalid)?;
    let max_failures = match message.max_failures().to_string().trim() {
        "" => WaveSize::Count(0),
        text => WaveSize::parse(text).map_err(invalid)?,
    };
    let first = match message.first().to_string().trim() {
        "" => None,
        text => Some(
            regencylib::labels::LabelSelector::parse(text)
                .map_err(|e| invalid(format!("first: {e}")))?,
        ),
    };
    let plan = WavePlan {
        sizes,
        max_failures,
        pause: if message.pause_manual() {
            Pause::Manual
        } else if message.pause_sec() > 0 {
            Pause::Seconds(message.pause_sec())
        } else {
            Pause::None
        },
        non_compliant_is_failure: !message.non_compliant_is_ok(),
        wave_timeout_sec: if message.wave_timeout_sec() == 0 {
            3600
        } else {
            message.wave_timeout_sec()
        },
        first,
    };
    plan.validate().map_err(invalid)?;
    Ok(plan)
}

/// D59: a rollout, with `live` counts for its current wave.
pub fn rollout_to(
    doc: &regencylib::rollout::RolloutDoc,
    live: Option<regencylib::rollout::WaveCounts>,
) -> api::Rollout {
    use regencylib::rollout::RolloutBody;
    let mut message = api::Rollout::new();
    message.set_rollout_id(doc.rollout_id.as_str());
    message.set_origin(doc.origin.as_str());
    message.set_author(doc.author.as_str());
    message.set_created_at(doc.created_at.timestamp_millis());
    message.set_plan(wave_plan_to(&doc.plan));
    message.set_state(doc.state.as_str());
    message.set_reason(doc.reason.as_str());
    message.set_paused_until(
        doc.paused_until
            .map(|at| at.timestamp_millis())
            .unwrap_or_default(),
    );
    let planned = doc.planned_waves();
    message.set_planned_waves(planned.len() as u32);
    message.set_hosts(doc.hosts.len() as u32);
    if let Some(next) = planned.get(doc.waves.len()) {
        for host in next {
            message.next_hosts_mut().push(host.as_str());
        }
    }
    match &doc.body {
        RolloutBody::Schedule {
            schedule_id,
            rev: _,
            slot: _,
            revision: _,
        } => message.set_schedule_id(schedule_id.as_str()),
        RolloutBody::Run {
            command_id: _,
            issued_at: _,
            run,
        } => {
            for assignment in &run.selector.assignments {
                message.assignments_mut().push(assignment.as_str());
            }
        }
    }
    let last = doc.waves.len().saturating_sub(1);
    for (index, wave) in doc.waves.iter().enumerate() {
        let mut item = api::Wave::new();
        for host in &wave.hosts {
            item.hosts_mut().push(host.as_str());
        }
        item.set_started_at(wave.started_at.timestamp_millis());
        item.set_ended_at(
            wave.ended_at
                .map(|at| at.timestamp_millis())
                .unwrap_or_default(),
        );
        let counts = wave
            .counts
            .or(if index == last { live } else { None })
            .unwrap_or_default();
        item.set_ok(counts.ok as u32);
        item.set_failed(counts.failed as u32);
        item.set_skipped(counts.skipped as u32);
        item.set_running(counts.running as u32);
        for (host, why) in &wave.skipped {
            item.skipped_hosts_mut().insert(host.as_str(), why.as_str());
        }
        message.waves_mut().push(item);
    }
    message
}

/// Schedule from the API; `author` is set by the caller (never from the client).
pub fn schedule_from(
    message: api::ScheduleView<'_>,
    author: String,
    author_groups: Vec<String>,
) -> Result<Schedule, Status> {
    use api::schedule::RecurrenceOneof;
    let recurrence = match message.recurrence() {
        RecurrenceOneof::EverySeconds(seconds) => Recurrence::Every { seconds },
        RecurrenceOneof::OnChange(_) => Recurrence::OnChange,
        RecurrenceOneof::Cron(cron) => Recurrence::Cron {
            expression: cron.expression().to_string(),
            timezone: if cron.timezone().is_empty() {
                "UTC".to_string()
            } else {
                cron.timezone().to_string()
            },
        },
        _ => {
            return Err(Status::invalid_argument(
                "schedule needs every_seconds or cron",
            ));
        }
    };
    let pool = message.pool().to_string();
    let selector = message.label_selector().to_string();
    Ok(Schedule {
        schedule_id: message.schedule_id().to_string(),
        recurrence,
        assignment: message.assignment().to_string(),
        selector: if selector.trim().is_empty() {
            None
        } else {
            Some(
                selector
                    .parse()
                    .map_err(|e| Status::invalid_argument(format!("label_selector: {e}")))?,
            )
        },
        runbook: if message.has_runbook() {
            Some(runbook_call_as_given(message.runbook())?)
        } else {
            None
        },
        mode: mode_from(message.mode())?,
        pool: (!pool.is_empty()).then_some(pool),
        author,
        author_groups,
        enabled: message.enabled(),
        source: None,
        waves: if message.has_waves() {
            Some(wave_plan_from(message.waves())?)
        } else {
            None
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_convert_both_ways() {
        let yaml = "Name: motd\nBecome: !None\nDetail: !LineInFile\n  FilePath: /etc/motd\n  State: !Present\n    Create: true\n  Line: !Raw hello\n";
        let (list_yaml, json) = convert_attributes(AttributesInput::Yaml(yaml)).unwrap();
        assert!(list_yaml.starts_with("- Name: motd"), "{list_yaml}");
        assert!(list_yaml.contains("!LineInFile"));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value[0]["Detail"]["LineInFile"]["FilePath"], "/etc/motd");
        // and back: the builder's JSON gives the same YAML
        let (again, _) = convert_attributes(AttributesInput::Json(&json)).unwrap();
        assert_eq!(again, list_yaml);
        // a single JSON attribute is accepted too
        let one = value[0].to_string();
        assert!(convert_attributes(AttributesInput::Json(&one)).is_ok());
        assert!(convert_attributes(AttributesInput::Yaml("Detail: !Nope {}")).is_err());
        // a list reports the list's error, not a single attribute's
        let error = convert_attributes(AttributesInput::Yaml("- Name: x\n  Detail: !Nope {}\n"))
            .unwrap_err();
        assert!(!error.contains("expected struct Attribute"), "{error}");
    }

    /// D30 upgrade: a whole-state check counts for an assignment never
    /// checked alone, even once another assignment was, while the effective
    /// revision is unchanged.
    #[test]
    fn whole_state_check_counts_while_current() {
        use chrono::TimeZone;
        use regencylib::model::{AssignmentState, HostState, ReportRef, WHOLE_STATE};
        let state = |compliance: &str, t: i64, revision: &str, id: &str| AssignmentState {
            state: HostState {
                compliance: compliance.into(),
                items: Vec::new(),
                error: None,
                notes: regencylib::model::StateNotes::default(),
            },
            at: chrono::Utc.timestamp_opt(t, 0).unwrap(),
            revision: Some(revision.into()),
            mode: regent_sdk::task::Mode::Assess,
            report: ReportRef {
                id: format!("report:{id}"),
                month: "202611".into(),
                finished_at: chrono::Utc.timestamp_opt(t, 0).unwrap(),
                cleared: false,
            },
            cleared: false,
        };
        let mut doc = HostDoc::empty("h", chrono::Utc.timestamp_opt(1, 0).unwrap());
        doc.assignments.insert(
            WHOLE_STATE.into(),
            state("non_compliant", 10, "eff-1", "whole"),
        );
        doc.assignments
            .insert("s/web".into(), state("compliant", 20, "web-1", "web"));
        let ready = |revision: &str| Effective::Ready {
            layers: Vec::new(),
            state: regencylib::assignment::EffectiveState::Embedded(
                regencylib::assignment::Composition {
                    state: DesiredState::new(),
                    blame: Vec::new(),
                    warnings: Vec::new(),
                    waived: Vec::new(),
                },
            ),
            revision: revision.into(),
        };
        // never checked alone: the whole-state check
        let edge = assignment_status(&doc, "s/edge", Some("edge-1"), &ready("eff-1"));
        assert_eq!(edge.compliance(), "non_compliant");
        assert_eq!(edge.job_id(), "whole");
        assert_eq!(edge.state_revision(), "edge-1", "up to date");
        // its own check wins
        let web = assignment_status(&doc, "s/web", Some("web-1"), &ready("eff-1"));
        assert_eq!(web.compliance(), "compliant");
        // the effective state changed since: not checked
        let edge = assignment_status(&doc, "s/edge", Some("edge-2"), &ready("eff-2"));
        assert_eq!(edge.compliance(), "unknown");
    }

    #[test]
    fn ad_hoc_ansible_or_attributes() {
        let state = ad_hoc_state_from_yaml("!Ansible\nRole: nginx\nContent: git1\n").unwrap();
        let role = state.as_ansible().expect("Ansible");
        assert_eq!(
            (role.role.as_str(), role.content.as_deref()),
            ("nginx", Some("git1"))
        );
        assert!(ad_hoc_state_from_yaml("Ansible:\n  Role: ''\n").is_err());
        let attributes =
            ad_hoc_state_from_yaml("Name: motd\nBecome: !None\nDetail: !Debug\n  Msg: hi\n")
                .unwrap();
        assert_eq!(
            attributes.as_embedded().map(|s| s.attributes.len()),
            Some(1)
        );
    }
}
