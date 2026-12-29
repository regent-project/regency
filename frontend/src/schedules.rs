//! Schedules page: CRUD on the schedules (D3, D16, D23). A schedule
//! runs an assignment's hosts (Assess or Apply), or a runbook on an
//! assignment's hosts or a label selection (D65), on a fixed interval or a
//! cron expression. Writes are `schedule.upsert` / `schedule.delete` commands
//! (D10): api checks the schedule (recurrence, assignment), recorder applies
//! it, so the list is reloaded a moment after a change.

use std::collections::BTreeMap;
use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::Session;
use crate::client::{api, authed, client, command_id, format_ms};
use crate::config::{Entry, load_catalog_with, message_view, report, str_of};
use crate::desired::job_label;
use crate::feeds::Feeds;
use crate::runbooks::{InputField, input_fields, input_fields_with, inputs_json};
use crate::ux::Ask;

/// Command ids of "Run now" (A10): `ui-now-<schedule>-<time>-<random>`, so
/// its jobs' origin names the schedule.
const RUN_NOW: &str = "ui-now-";

/// The schedule a job's origin was a "Run now" of.
pub fn run_now_schedule(origin: &str) -> Option<&str> {
    let rest = origin.strip_prefix(RUN_NOW)?;
    let (rest, _random) = rest.rsplit_once('-')?;
    let (schedule, _time) = rest.rsplit_once('-')?;
    Some(schedule)
}

/// What a schedule runs: `Assess`, `Apply` or `Runbook <name>`.
fn work_text(schedule: &api::Schedule) -> String {
    match &schedule.runbook {
        Some(run) => format!("Runbook {}", run.name),
        None => job_label(schedule.mode).to_string(),
    }
}

fn work(schedule: &api::Schedule) -> AnyView {
    match &schedule.runbook {
        Some(run) => view! { "Runbook " {crate::links::runbook(&run.name)} }.into_any(),
        None => work_text(schedule).into_any(),
    }
}

fn targets(schedule: &api::Schedule) -> AnyView {
    if schedule.label_selector.is_empty() {
        crate::links::assignment(&schedule.assignment)
    } else {
        crate::links::selector(&schedule.label_selector)
    }
}

/// The hosts of a schedule, in words.
fn targets_text(schedule: &api::Schedule) -> String {
    if schedule.label_selector.is_empty() {
        format!("assignment {}", schedule.assignment)
    } else {
        format!("labels {}", schedule.label_selector)
    }
}

/// One extra run of `schedule` now: its hosts, work and pool.
fn run_now(session: Session, schedule: api::Schedule) {
    let label = work_text(&schedule);
    let apply = schedule.mode == api::Mode::Apply as i32;
    let id = schedule.schedule_id.clone();
    let text = format!(
        "{label} on the hosts of {} once now, as schedule {id} would? Its recurrence is unchanged.",
        targets_text(&schedule)
    );
    let ask = if apply {
        Ask::danger(
            format!("Run {id} now?"),
            format!("{text} Apply changes these hosts."),
            "Apply now",
        )
    } else {
        Ask::plain(format!("Run {id} now?"), text, "Assess now")
    };
    crate::ux::confirm_then(ask, move || {
        // no `:` in command ids: they are parts of job keys
        let safe: String = id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let request = api::RunNowRequest {
            command_id: command_id(&format!("now-{safe}")),
            selector: Some(if schedule.label_selector.is_empty() {
                api::HostSelector {
                    assignments: vec![schedule.assignment.clone()],
                    ..Default::default()
                }
            } else {
                api::HostSelector {
                    selector: schedule.label_selector.clone(),
                    ..Default::default()
                }
            }),
            mode: schedule.mode,
            pool: schedule.pool.clone(),
            ad_hoc_yaml: String::new(),
            confirm_concurrent: false,
            confirm_paused: false,
            reason: String::new(),
            waves: schedule.waves.clone().filter(|_| apply),
            runbook: schedule.runbook.clone(),
        };
        spawn_local(async move {
            match crate::team::run_now(session, request).await {
                Ok(_) => crate::ux::toast(format!("{label} of {id} accepted: see the Jobs page")),
                Err(status) => {
                    session.check(&status);
                    crate::ux::toast_error(format!("Run now refused: {}", status.message()));
                }
            }
        });
    });
}

/// How long recorder usually needs to apply a schedule command.
const RELOAD_AFTER: Duration = Duration::from_millis(1200);

type Message = RwSignal<Option<(bool, String)>>;

/// The form of a new or edited schedule.
#[derive(Clone, Debug, PartialEq)]
struct ScheduleForm {
    schedule_id: String,
    /// Editing an existing schedule: its id is fixed.
    existing: bool,
    /// Defined by a Git source.
    read_only: bool,
    cron: bool,
    /// D50: fires once per revision of the assignment (then `cron` is false).
    on_change: bool,
    every: String,
    expression: String,
    timezone: String,
    assignment: String,
    mode: i32,
    pool: String,
    enabled: bool,
    /// D65: the runbook it runs (empty: the assignment's desired states).
    runbook: String,
    inputs: Vec<InputField>,
    /// D65: a runbook schedule's hosts by labels instead of an assignment.
    by_labels: bool,
    selector: String,
}

impl ScheduleForm {
    fn new(assignment: String) -> Self {
        Self {
            schedule_id: String::new(),
            existing: false,
            read_only: false,
            cron: false,
            on_change: false,
            every: "1h".into(),
            expression: "0 3 * * *".into(),
            timezone: "UTC".into(),
            assignment,
            mode: api::Mode::Assess as i32,
            pool: String::new(),
            enabled: true,
            runbook: String::new(),
            inputs: Vec::new(),
            by_labels: false,
            selector: String::new(),
        }
    }

    /// `runbooks`: the catalog's, for the inputs a runbook declares.
    fn from_schedule(schedule: &api::Schedule, runbooks: &[Entry]) -> Self {
        let mut form = Self::new(schedule.assignment.clone());
        form.schedule_id = schedule.schedule_id.clone();
        form.existing = true;
        form.read_only = !schedule.source.is_empty();
        match &schedule.recurrence {
            Some(api::schedule::Recurrence::EverySeconds(seconds)) => {
                form.every = format_duration(*seconds)
            }
            Some(api::schedule::Recurrence::Cron(cron)) => {
                form.cron = true;
                form.expression = cron.expression.clone();
                form.timezone = cron.timezone.clone();
            }
            Some(api::schedule::Recurrence::OnChange(_)) => form.on_change = true,
            None => {}
        }
        form.mode = schedule.mode;
        form.pool = schedule.pool.clone();
        form.enabled = schedule.enabled;
        if let Some(run) = &schedule.runbook {
            form.runbook = run.name.clone();
            form.inputs = runbook_item(runbooks, &run.name)
                .map(|item| input_fields_with(item, &run.inputs_json))
                .unwrap_or_default();
        }
        if !schedule.label_selector.is_empty() {
            form.by_labels = true;
            form.selector = schedule.label_selector.clone();
        }
        form
    }

    /// Runs `name` (empty: the assignment's states again).
    fn pick_runbook(&mut self, name: String, runbooks: &[Entry]) {
        self.inputs = runbook_item(runbooks, &name)
            .map(input_fields)
            .unwrap_or_default();
        if name.is_empty() {
            self.by_labels = false;
        } else {
            self.mode = api::Mode::Apply as i32;
        }
        self.runbook = name;
    }

    /// The schedule to send; api checks the rest (cron syntax, timezone,
    /// assignment).
    fn to_schedule(&self) -> Result<api::Schedule, String> {
        let schedule_id = self.schedule_id.trim();
        if schedule_id.is_empty() || schedule_id.contains(['/', ':']) {
            return Err("name must be non-empty, without '/' or ':'".into());
        }
        let by_labels = self.by_labels && !self.runbook.is_empty();
        if by_labels && self.selector.trim().is_empty() {
            return Err("pick its hosts by their labels, or All hosts".into());
        }
        if !by_labels && self.assignment.is_empty() {
            return Err("pick an assignment".into());
        }
        if by_labels && self.on_change {
            return Err("“On each change” follows an assignment: pick one".into());
        }
        let runbook = if self.runbook.is_empty() {
            None
        } else {
            Some(api::RunbookRun {
                name: self.runbook.clone(),
                inputs_json: inputs_json(&self.inputs)?,
            })
        };
        let recurrence = if self.on_change {
            api::schedule::Recurrence::OnChange(true)
        } else if self.cron {
            if self.expression.trim().is_empty() {
                return Err("cron expression is required".into());
            }
            api::schedule::Recurrence::Cron(api::CronRecurrence {
                expression: self.expression.trim().to_string(),
                timezone: self.timezone.trim().to_string(),
            })
        } else {
            api::schedule::Recurrence::EverySeconds(parse_duration(&self.every)?)
        };
        Ok(api::Schedule {
            schedule_id: schedule_id.to_string(),
            recurrence: Some(recurrence),
            assignment: if by_labels {
                String::new()
            } else {
                self.assignment.clone()
            },
            label_selector: if by_labels {
                self.selector.trim().to_string()
            } else {
                String::new()
            },
            mode: if runbook.is_some() {
                api::Mode::Apply as i32
            } else {
                self.mode
            },
            runbook,
            pool: self.pool.trim().to_string(),
            enabled: self.enabled,
            ..Default::default()
        })
    }
}

fn runbook_item<'a>(runbooks: &'a [Entry], name: &str) -> Option<&'a serde_json::Value> {
    runbooks
        .iter()
        .map(|entry| &entry.item)
        .find(|item| str_of(&item["runbook"], "Name") == name)
}

/// `90`, `90s`, `15m`, `1h30m`, `1d` → seconds (> 0).
pub fn parse_duration(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let invalid = || format!("interval `{text}`: e.g. 300, 15m, 1h30m, 1d");
    if let Ok(seconds) = text.parse::<u64>() {
        return (seconds > 0).then_some(seconds).ok_or_else(invalid);
    }
    let mut total: u64 = 0;
    let mut number = String::new();
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3_600,
            'd' => 86_400,
            _ => return Err(invalid()),
        };
        let value: u64 = number.parse().map_err(|_| invalid())?;
        total = value
            .checked_mul(unit)
            .and_then(|v| total.checked_add(v))
            .ok_or_else(invalid)?;
        number.clear();
    }
    if !number.is_empty() || total == 0 {
        return Err(invalid());
    }
    Ok(total)
}

/// Seconds → `1h30m`, `15m`, `45s`, `1d`.
pub fn format_duration(seconds: u64) -> String {
    if seconds == 0 {
        return "0s".into();
    }
    let mut rest = seconds;
    let mut text = String::new();
    for (unit, size) in [("d", 86_400), ("h", 3_600), ("m", 60), ("s", 1)] {
        if rest >= size {
            text.push_str(&format!("{}{unit}", rest / size));
            rest %= size;
        }
    }
    text
}

pub(crate) fn recurrence_text(schedule: &api::Schedule) -> String {
    match &schedule.recurrence {
        Some(api::schedule::Recurrence::EverySeconds(seconds)) => {
            format!("every {}", format_duration(*seconds))
        }
        Some(api::schedule::Recurrence::Cron(cron)) => {
            let zone = if cron.timezone.is_empty() {
                "UTC"
            } else {
                &cron.timezone
            };
            format!("{} ({zone})", cron.expression)
        }
        Some(api::schedule::Recurrence::OnChange(_)) => "on each change".into(),
        None => "?".into(),
    }
}

/// Next fire time in ms: computed for an interval (D3 slots aligned on the
/// epoch), told by the api for a cron expression.
fn next_fire_ms(schedule: &api::Schedule, now_ms: f64) -> Option<i64> {
    match schedule.recurrence {
        Some(api::schedule::Recurrence::EverySeconds(seconds)) if seconds > 0 => {
            let now = (now_ms / 1000.0) as u64;
            Some(((now / seconds + 1) * seconds * 1000) as i64)
        }
        Some(api::schedule::Recurrence::Cron(_)) if schedule.next_fire > 0 => {
            Some(schedule.next_fire)
        }
        _ => None,
    }
}

/// A schedule's jobs of the last hour (the app-wide feed): count, how many
/// ended well / badly, latest creation time.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Recent {
    jobs: usize,
    ok: usize,
    bad: usize,
    last: i64,
}

fn recent_of(jobs: &BTreeMap<String, api::JobSummary>) -> BTreeMap<String, Recent> {
    let mut recent: BTreeMap<String, Recent> = BTreeMap::new();
    for job in jobs.values() {
        let entry = recent.entry(job.origin.clone()).or_default();
        entry.jobs += 1;
        if crate::pages::went_wrong(job) {
            entry.bad += 1;
        } else if matches!(job.compliance.as_str(), "compliant" | "remediated") {
            entry.ok += 1;
        }
        entry.last = entry.last.max(job.created_at);
    }
    recent
}

pub(crate) fn load_schedules(
    session: Session,
    into: RwSignal<Vec<api::Schedule>>,
    error: RwSignal<Option<String>>,
) {
    spawn_local(async move {
        match client()
            .list_schedules(authed(api::ListSchedulesRequest {}, &session.token()))
            .await
        {
            Ok(response) => {
                let mut schedules = response.into_inner().schedules;
                schedules.sort_by(|a, b| a.schedule_id.cmp(&b.schedule_id));
                crate::ux::set_if_changed(into, schedules);
                let _ = error.try_set(None);
            }
            Err(status) => {
                session.check(&status);
                let _ = error.try_set(Some(status.message().to_string()));
            }
        }
    });
}

fn upsert(
    session: Session,
    message: Message,
    schedule: api::Schedule,
    on_saved: impl Fn() + Send + Sync + 'static,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) {
    spawn_local(async move {
        let request = api::UpsertScheduleRequest {
            command_id: command_id("schedule"),
            schedule: Some(schedule),
        };
        let result = client()
            .upsert_schedule(authed(request, &session.token()))
            .await
            .map(|_| "accepted: the list updates in a moment".to_string());
        let ok = result.is_ok();
        report(message, session, result);
        if ok {
            on_saved();
            set_timeout(reload, RELOAD_AFTER);
        }
    });
}

fn remove(
    session: Session,
    message: Message,
    schedule_id: String,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) {
    spawn_local(async move {
        let request = api::DeleteScheduleRequest {
            command_id: command_id("schedule-delete"),
            schedule_id,
        };
        let result = client()
            .delete_schedule(authed(request, &session.token()))
            .await
            .map(|_| "deleted".to_string());
        report(message, session, result);
        set_timeout(reload, RELOAD_AFTER);
    });
}

#[component]
pub fn Schedules() -> impl IntoView {
    let session = expect_context::<Session>();
    let feeds = expect_context::<Feeds>();
    let schedules = RwSignal::new(Vec::<api::Schedule>::new());
    let assignments = RwSignal::new(Vec::<Entry>::new());
    let runbooks = RwSignal::new(Vec::<Entry>::new());
    let hostdefs = RwSignal::new(Vec::<Entry>::new());
    let states = RwSignal::new(Vec::<Entry>::new());
    let error = RwSignal::new(None::<String>);
    let message: Message = RwSignal::new(None);
    let reload = move || load_schedules(session, schedules, error);
    crate::ux::keep_fresh(reload);
    load_catalog_with(session, "assignment", assignments, error);
    load_catalog_with(session, "runbook", runbooks, error);
    load_catalog_with(session, "hostdef", hostdefs, error);
    load_catalog_with(session, "desired_state", states, error);
    let runbook_names = move || {
        runbooks.with(|list| {
            let mut names: Vec<String> = list
                .iter()
                .map(|e| str_of(&e.item["runbook"], "Name"))
                .collect();
            names.sort();
            names.dedup();
            names
        })
    };
    let assignment_refs = move || {
        assignments.with(|list| {
            list.iter()
                .map(|e| {
                    format!(
                        "{}/{}",
                        str_of(&e.item, "source_id"),
                        str_of(&e.item, "name")
                    )
                })
                .collect::<Vec<_>>()
        })
    };
    let recent = Memo::new(move |_| feeds.jobs.with(recent_of));
    // "now" for the next fire times, refreshed every 10 s
    let now = RwSignal::new(crate::clock::now());
    if let Ok(handle) = set_interval_with_handle(
        move || {
            let _ = now.try_set(crate::clock::now());
        },
        Duration::from_secs(10),
    ) {
        on_cleanup(move || handle.clear());
    }

    let form = RwSignal::new(None::<ScheduleForm>);
    let hosts =
        crate::catalog::fleet_hosts(hostdefs, Signal::derive(move || form.with(Option::is_some)));
    let waves = RwSignal::new(crate::waves::WavesForm::new());
    let save = move || {
        let Some(current) = form.get_untracked() else {
            return;
        };
        let apply = current.mode == api::Mode::Apply as i32 && current.runbook.is_empty();
        let plan = if apply {
            waves.get_untracked().to_plan()
        } else {
            Ok(None)
        };
        match current.to_schedule().and_then(|schedule| {
            plan.map(|plan| api::Schedule {
                waves: plan,
                ..schedule
            })
        }) {
            Err(e) => message.set(Some((false, e))),
            Ok(schedule) => upsert(
                session,
                message,
                schedule,
                move || {
                    let _ = form.try_set(None);
                },
                reload,
            ),
        }
    };
    let open = move |schedule: &api::Schedule| {
        message.set(None);
        waves.set(crate::waves::WavesForm::from_plan(schedule.waves.as_ref()));
        form.set(Some(runbooks.with_untracked(|list| {
            ScheduleForm::from_schedule(schedule, list)
        })));
    };
    crate::links::open_from_url(
        "schedule",
        "",
        move |id| {
            // its form lists them
            if assignments.with(Vec::is_empty) && runbooks.with(Vec::is_empty) {
                return false;
            }
            let found = schedules.with(|s| s.iter().find(|s| s.schedule_id == id).cloned());
            let Some(schedule) = found else { return false };
            open(&schedule);
            true
        },
        move || form.with(Option::is_some),
        move || form.set(None),
    );
    let set_enabled = move |mut schedule: api::Schedule, enabled: bool| {
        schedule.enabled = enabled;
        schedule.author.clear();
        schedule.rev.clear();
        upsert(session, message, schedule, || {}, reload);
    };
    let edit = move |f: fn(&mut ScheduleForm, String)| {
        move |ev: leptos::ev::Event| {
            let value = event_target_value(&ev);
            form.update(|form| {
                if let Some(form) = form {
                    f(form, value)
                }
            });
        }
    };
    let read = move |f: fn(&ScheduleForm) -> String| {
        move || form.with(|form| form.as_ref().map(f).unwrap_or_default())
    };

    let by_labels = move || {
        form.with(|f| {
            f.as_ref()
                .is_some_and(|f| f.by_labels && !f.runbook.is_empty())
        })
    };
    // the assignment whose hosts it runs on, unless picked by labels
    let assignment = Memo::new(move |_| {
        let reference = form.with(|f| f.as_ref().map(|f| f.assignment.clone()))?;
        assignments.with(|list| {
            list.iter()
                .find(|e| crate::catalog::reference_of(e) == reference)
                .cloned()
        })
    });
    let host_selector = move || {
        if by_labels() {
            form.with(|f| f.as_ref().map(|f| f.selector.clone()))
        } else {
            assignment.with(|a| a.as_ref().map(|a| str_of(&a.item, "selector")))
        }
        .unwrap_or_default()
    };
    // a runbook runs whatever the host's engine
    let engine = move || {
        if form.with(|f| f.as_ref().is_none_or(|f| !f.runbook.is_empty())) {
            return None;
        }
        let stack = assignment.with(|a| a.as_ref().map(|a| crate::desired::stack_of(&a.item)))?;
        states.with(|list| crate::catalog::engine_of_stack(list, &stack))
    };
    let read_only = move || form.with(|f| f.as_ref().is_some_and(|f| f.read_only));
    let filter = RwSignal::new(String::new());
    crate::links::filter_from_url(filter);
    let visible = move || {
        let needle = filter.get();
        schedules
            .get()
            .into_iter()
            .filter(|s| {
                let text = format!(
                    "{} {} {} {}",
                    work_text(s),
                    targets_text(s),
                    s.source,
                    s.author
                );
                crate::links::kept(&needle, &s.schedule_id, &text)
            })
            .collect::<Vec<_>>()
    };
    let in_waves = move || {
        form.with(|f| {
            f.as_ref()
                .is_some_and(|f| f.mode == api::Mode::Apply as i32 && f.runbook.is_empty())
        })
    };
    let more_set = move || {
        let waves = waves.with(|w| w.on.then(|| format!("waves {}", w.sizes)));
        let pool = read(|f| f.pool.clone())();
        waves
            .filter(|_| in_waves())
            .into_iter()
            .chain((!pool.is_empty()).then(|| format!("pool {pool}")))
            .collect::<Vec<_>>()
    };

    view! {
        <crate::ux::PageHead title="Schedules">
            <crate::ux::ListFilter filter what="schedule" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || schedules.with(Vec::len)) />
            <button class="primary"
                on:click=move |_| {
                    waves.set(crate::waves::WavesForm::new());
                    form.set(Some(ScheduleForm::new(assignment_refs().first().cloned().unwrap_or_default())));
                }>
                "New schedule"
            </button>
        </crate::ux::PageHead>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <Show when=move || form.get().is_some()>
            <crate::ux::Modal size="full" message on_close=move |()| form.set(None)
                title=Signal::derive(move || match form.with(|f| f.as_ref().map(|f| (f.existing, f.read_only, f.schedule_id.clone()))) {
                    Some((true, true, id)) => format!("Schedule {id} (read-only)"),
                    Some((true, false, id)) => format!("Schedule {id}"),
                    _ => "New schedule".to_string(),
                })>
            <div class="form">
                <fieldset class="form" disabled=read_only>
                <crate::ux::Step n=1 title="What to run">
                <div class="step-fields">
                <label>"Name"
                    <input prop:value=read(|f| f.schedule_id.clone()) placeholder="web-assess"
                        prop:disabled=move || form.with(|f| f.as_ref().is_some_and(|f| f.existing))
                        on:input=edit(|f, v| f.schedule_id = v) />
                </label>
                <label>"Job"
                    <select on:change=move |ev| {
                        let value = event_target_value(&ev);
                        let first = runbook_names().first().cloned().unwrap_or_default();
                        runbooks.with_untracked(|list| form.update(|f| if let Some(f) = f {
                            match value.as_str() {
                                "runbook" => f.pick_runbook(first, list),
                                other => {
                                    f.pick_runbook(String::new(), list);
                                    f.mode = if other == "apply" { api::Mode::Apply as i32 } else { api::Mode::Assess as i32 };
                                }
                            }
                        }));
                    }>
                        <option value="assess" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.runbook.is_empty() && f.mode != api::Mode::Apply as i32))>"Assess"</option>
                        <option value="apply" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.runbook.is_empty() && f.mode == api::Mode::Apply as i32))>"Apply"</option>
                        <option value="runbook" disabled=move || runbooks.with(Vec::is_empty)
                            selected=move || form.with(|f| f.as_ref().is_some_and(|f| !f.runbook.is_empty()))>"Runbook"</option>
                    </select>
                </label>
                <Show when=move || form.with(|f| f.as_ref().is_some_and(|f| !f.runbook.is_empty()))>
                    <label>"Runbook"
                        <select on:change=move |ev| {
                            let name = event_target_value(&ev);
                            runbooks.with_untracked(|list| form.update(|f| if let Some(f) = f { f.pick_runbook(name, list) }));
                        }>
                            <For each=runbook_names key=|n| n.clone() let:name>
                                {
                                    let (value, text) = (name.clone(), name.clone());
                                    view! { <option value=value selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.runbook == name))>{text}</option> }
                                }
                            </For>
                        </select>
                    </label>
                </Show>
                <label class="check">
                    <input type="checkbox" prop:checked=move || form.with(|f| f.as_ref().is_some_and(|f| f.enabled))
                        on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.enabled = on }); } />
                    " Enabled"
                </label>
                </div>
                    {move || form.with(|f| f.as_ref().filter(|f| !f.inputs.is_empty()).map(|f| {
                    let fields = f.inputs.iter().enumerate().map(|(index, input)| view! {
                        <crate::runbooks::InputControl input=input.clone()
                            set=Callback::new(move |v| form.update(|f| if let Some(f) = f { f.inputs[index].value = v })) />
                    }).collect_view();
                    view! { <crate::runbooks::RunbookInputs runbook=f.runbook.clone()>{fields}</crate::runbooks::RunbookInputs> }
                }))}
                </crate::ux::Step>
                </fieldset>
                <div class="editor-grid">
                <fieldset class="column" disabled=read_only>
                <crate::ux::Step n=2 title="On which hosts">
                <div class="step-fields">
                <Show when=move || form.with(|f| f.as_ref().is_some_and(|f| !f.runbook.is_empty()))>
                    <label>"Selected"
                        <select on:change=move |ev| { let by_labels = event_target_value(&ev) == "labels"; form.update(|f| if let Some(f) = f { f.by_labels = by_labels }); }>
                            <option value="assignment" selected=move || form.with(|f| f.as_ref().is_some_and(|f| !f.by_labels))>"Of an assignment"</option>
                            <option value="labels" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.by_labels))>"By labels"</option>
                        </select>
                    </label>
                </Show>
                <Show when=move || !by_labels()>
                <label>"Assignment"
                    <select on:change=edit(|f, v| f.assignment = v)>
                        <For each=assignment_refs key=|r| r.clone() let:reference>
                            {
                                let (value, text) = (reference.clone(), reference.clone());
                                view! { <option value=value selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.assignment == reference))>{text}</option> }
                            }
                        </For>
                    </select>
                </label>
                </Show>
                </div>
                <Show when=by_labels>
                    <crate::selectorinput::SelectorInput
                        selector=Signal::derive(move || form.with(|f| f.as_ref().map(|f| f.selector.clone()).unwrap_or_default()))
                        set_selector=Callback::new(move |text: String| form.update(|f| if let Some(f) = f { f.selector = text }))
                        hosts=Signal::derive(move || hosts.get())
                        all_hosts=true />
                </Show>
                </crate::ux::Step>
                <crate::ux::Step n=3 title="When">
                <div class="step-fields">
                <label>"Recurrence"
                    <select on:change=edit(|f, v| { f.cron = v == "cron"; f.on_change = v == "change"; })>
                        <option value="every" selected=move || form.with(|f| f.as_ref().is_some_and(|f| !f.cron && !f.on_change))>"Fixed interval"</option>
                        <option value="cron" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.cron))>"Cron expression"</option>
                        <option value="change" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.on_change))>"On each change of the assignment"</option>
                    </select>
                </label>
                <Show when=move || form.with(|f| f.as_ref().is_none_or(|f| !f.on_change))>
                <Show when=move || form.with(|f| f.as_ref().is_some_and(|f| f.cron))
                    fallback=move || view! {
                        <label>"Every"
                            <input prop:value=read(|f| f.every.clone()) placeholder="15m, 1h30m, 1d or seconds"
                                on:input=edit(|f, v| f.every = v) />
                        </label>
                    }>
                    <label>"Cron expression"
                        <input prop:value=read(|f| f.expression.clone()) placeholder="minute hour day month weekday, e.g. */15 * * * *"
                            on:input=edit(|f, v| f.expression = v) />
                    </label>
                    <label>"Timezone"
                        <input prop:value=read(|f| f.timezone.clone()) placeholder="UTC, Europe/Paris…"
                            on:input=edit(|f, v| f.timezone = v) />
                    </label>
                </Show>
                </Show>
                </div>
                </crate::ux::Step>
                <crate::ux::Folded set=Signal::derive(more_set)>
                <Show when=in_waves>
                    <crate::waves::WavesFields form=waves hosts=Signal::derive(move || hosts.get()) />
                </Show>
                <div class="field">
                    <span class="field-label">"Runner pool " {crate::ux::docs_link("operations/hosts.html#runner-pools")}</span>
                    <crate::picker::PoolSelect every="each host's own" value=Signal::derive(read(|f| f.pool.clone()))
                        set=move |pool: String| form.update(|f| if let Some(f) = f { f.pool = pool }) />
                </div>
                </crate::ux::Folded>
                </fieldset>
                <div class="column">
                    <crate::labelpicker::MatchingHosts picked=true hosts=hosts
                        selector=Signal::derive(host_selector) engine=Signal::derive(engine) />
                </div>
                </div>
                <div class="toolbar">
                    <Show when=move || !read_only()>
                        <button class="primary" on:click=move |_| save()>"Save"</button>
                    </Show>
                    <button on:click=move |_| form.set(None)>{move || if read_only() { "Close" } else { "Cancel" }}</button>
                </div>
            </div>
            </crate::ux::Modal>
        </Show>
        <table class="dense">
            <thead><tr>
                <th>"Schedule"</th><th>"Source"</th><th>"Runs"</th><th>"Hosts"</th><th>"Recurrence"</th>
                <th>"State"</th><th>"Next run"</th><th>"Jobs, last hour"</th><th>"By"</th><th></th>
            </tr></thead>
            <tbody>
                <For each=visible key=|o| (o.schedule_id.clone(), o.rev.clone()) let:schedule>
                    {
                        let schedule_id = schedule.schedule_id.clone();
                        let git = !schedule.source.is_empty();
                        let (toggle, to_edit, to_delete, to_run) = (schedule.clone(), schedule.clone(), schedule_id.clone(), schedule.clone());
                        let enabled = schedule.enabled;
                        // the row outlives the reloads telling the next cron run
                        let next = Memo::new({
                            let schedule_id = schedule_id.clone();
                            move |_| schedules.with(|list| list.iter()
                                .find(|s| enabled && s.schedule_id == schedule_id)
                                .and_then(|s| next_fire_ms(s, now.get())))
                        });
                        let activity = {
                            let schedule_id = schedule_id.clone();
                            move || match recent.with(|r| r.get(&schedule_id).copied()) {
                                None => ().into_any(),
                                Some(r) => view! {
                                    <a href=crate::links::jobs_url(&schedule_id) title=format!("last created {}", format_ms(r.last))>
                                        {r.jobs}
                                        {(r.ok > 0).then(|| view! { " " <span class="badge compliant">{r.ok}</span> })}
                                    </a>
                                    {(r.bad > 0).then(|| view! { " " <a class="badge non_compliant" title="What went wrong"
                                        href=crate::links::jobs_in_state_url(&schedule_id, crate::pages::WENT_WRONG)>{r.bad}</a> })}
                                }.into_any(),
                            }
                        };
                        view! {
                            <tr>
                                <td>{crate::links::schedule(&schedule_id)}</td>
                                <td class="nowrap">{crate::links::defined_by(&schedule.source)}</td>
                                <td>{work(&schedule)}
                                    {(!schedule.pool.is_empty()).then(|| view! { <div class="muted small">{format!("pool {}", schedule.pool)}</div> })}</td>
                                <td>{targets(&schedule)}</td>
                                <td class="nowrap"><code>{recurrence_text(&schedule)}</code></td>
                                <td>{crate::ux::enabled_badge(enabled)}</td>
                                <td class="nowrap">{move || match next.get() {
                                    Some(ms) => crate::ux::when(ms).into_any(),
                                    None => "—".into_any(),
                                }}</td>
                                <td>{activity}</td>
                                <td>{crate::links::who(&schedule.author)}</td>
                                <td class="actions"><div class="row-buttons">
                                    <button on:click=move |_| run_now(session, to_run.clone())>"Run now"</button>
                                    {(!git).then(|| view! {
                                    <button on:click=move |_| open(&to_edit)>"Edit"</button>
                                    <button on:click=move |_| set_enabled(toggle.clone(), !enabled)>
                                        {if enabled { "Disable" } else { "Enable" }}
                                    </button>
                                    <button class="danger" on:click=move |_| {
                                        let schedule_id = to_delete.clone();
                                        crate::ux::confirm_then(
                                            Ask::danger("Delete this schedule?", format!("Delete the schedule {schedule_id}? Jobs already queued still run."), "Delete"),
                                            move || remove(session, message, schedule_id, reload),
                                        );
                                    }>"Delete"</button>
                                    })}
                                </div></td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
        <crate::ux::EmptyList what="schedule" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || schedules.with(Vec::len)) error />
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_now_origins_name_their_schedule() {
        assert_eq!(
            run_now_schedule("ui-now-nightly-apply-1765000000000-0a1b2c3d"),
            Some("nightly-apply")
        );
        assert_eq!(run_now_schedule("ui-run-1765000000000-0a1b2c3d"), None);
        assert_eq!(run_now_schedule("nightly"), None);
    }

    #[test]
    fn durations_both_ways() {
        assert_eq!(parse_duration("300"), Ok(300));
        assert_eq!(parse_duration("15m"), Ok(900));
        assert_eq!(parse_duration("1h30m"), Ok(5_400));
        assert_eq!(parse_duration(" 1d "), Ok(86_400));
        assert!(parse_duration("0").is_err());
        assert!(parse_duration("10x").is_err());
        assert!(parse_duration("1h30").is_err());
        assert!(parse_duration("").is_err());
        assert_eq!(format_duration(5_400), "1h30m");
        assert_eq!(format_duration(600), "10m");
        assert_eq!(format_duration(90_061), "1d1h1m1s");
    }

    #[test]
    fn form_round_trips_a_schedule() {
        let schedule = api::Schedule {
            schedule_id: "web-assess".into(),
            recurrence: Some(api::schedule::Recurrence::Cron(api::CronRecurrence {
                expression: "*/15 * * * *".into(),
                timezone: "Europe/Paris".into(),
            })),
            assignment: "ui/web".into(),
            mode: api::Mode::Apply as i32,
            pool: "dmz".into(),
            enabled: false,
            author: "admin".into(),
            rev: "3-abc".into(),
            source: String::new(),
            waves: None,
            label_selector: String::new(),
            runbook: None,
            next_fire: 1_765_000_000_000,
        };
        assert_eq!(next_fire_ms(&schedule, 0.0), Some(1_765_000_000_000));
        let form = ScheduleForm::from_schedule(&schedule, &[]);
        assert!(form.existing && form.cron);
        let back = form.to_schedule().unwrap();
        assert_eq!(back.recurrence, schedule.recurrence);
        assert_eq!(
            (back.mode, back.enabled, back.pool.as_str()),
            (schedule.mode, false, "dmz")
        );
        // author and revision are the api's
        assert!(back.author.is_empty() && back.rev.is_empty());

        let mut form = ScheduleForm::new("ui/web".into());
        form.schedule_id = "a:b".into();
        assert!(form.to_schedule().is_err());
        form.schedule_id = "nightly".into();
        form.every = "1h".into();
        assert_eq!(
            form.to_schedule().unwrap().recurrence,
            Some(api::schedule::Recurrence::EverySeconds(3_600))
        );
        form.on_change = true;
        let on_change = form.to_schedule().unwrap();
        assert_eq!(
            on_change.recurrence,
            Some(api::schedule::Recurrence::OnChange(true))
        );
        assert!(ScheduleForm::from_schedule(&on_change, &[]).on_change);
        assert_eq!(recurrence_text(&on_change), "on each change");
    }

    #[test]
    fn runbook_schedules_by_labels() {
        let runbooks = [Entry {
            doc_id: "runbook:ui:purge".into(),
            item: serde_json::json!({
                "source_id": "ui",
                "runbook": { "Name": "purge", "From": "Host",
                    "Inputs": { "Days": { "Type": "Number", "Default": 7 } } }
            }),
        }];
        let mut form = ScheduleForm::new("ui/web".into());
        form.schedule_id = "purge-logs".into();
        form.pick_runbook("purge".into(), &runbooks);
        form.by_labels = true;
        assert!(form.to_schedule().is_err(), "labels needed");
        form.selector = r#"{role="web"}"#.into();
        form.inputs[0].value = "3".into();
        let schedule = form.to_schedule().unwrap();
        assert!(schedule.assignment.is_empty());
        assert_eq!(schedule.label_selector, r#"{role="web"}"#);
        assert_eq!(schedule.mode, api::Mode::Apply as i32);
        let run = schedule.runbook.clone().unwrap();
        assert_eq!(run.name, "purge");
        assert_eq!(run.inputs_json, r#"{"Days":3.0}"#);
        assert_eq!(work_text(&schedule), "Runbook purge");
        let back = ScheduleForm::from_schedule(&schedule, &runbooks);
        assert!(back.by_labels);
        assert_eq!(back.inputs[0].value, "3");
        // back to the assignment's states: no runbook, no labels
        form.pick_runbook(String::new(), &runbooks);
        let plain = form.to_schedule().unwrap();
        assert!(plain.runbook.is_none() && plain.label_selector.is_empty());
        assert_eq!(plain.assignment, "ui/web");
    }

    #[test]
    fn interval_schedules_fire_on_slots() {
        let schedule = api::Schedule {
            recurrence: Some(api::schedule::Recurrence::EverySeconds(600)),
            ..Default::default()
        };
        assert_eq!(next_fire_ms(&schedule, 1_000_000.0), Some(1_200_000));
        let cron = api::Schedule {
            recurrence: Some(api::schedule::Recurrence::Cron(Default::default())),
            ..Default::default()
        };
        assert_eq!(next_fire_ms(&cron, 0.0), None);
    }
}
