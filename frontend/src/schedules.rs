//! Schedules page: CRUD on the schedules (D3, D16, D23). A schedule
//! runs an assignment's hosts (Assess or Apply) on a fixed interval or a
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

/// One extra run of `schedule` now: its assignment, mode and pool.
fn run_now(session: Session, schedule: api::Schedule) {
    let label = job_label(schedule.mode);
    let apply = schedule.mode == api::Mode::Apply as i32;
    let id = schedule.schedule_id.clone();
    let text = format!(
        "{label} the hosts of assignment {} once now, as schedule {id} would? Its recurrence is unchanged.",
        schedule.assignment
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
            selector: Some(api::HostSelector {
                assignments: vec![schedule.assignment.clone()],
                ..Default::default()
            }),
            mode: schedule.mode,
            pool: schedule.pool.clone(),
            ad_hoc_yaml: String::new(),
            confirm_concurrent: false,
            confirm_paused: false,
            reason: String::new(),
            waves: schedule.waves.clone().filter(|_| apply),
            runbook: None,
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
}

impl ScheduleForm {
    fn new(assignment: String) -> Self {
        Self {
            schedule_id: String::new(),
            existing: false,
            cron: false,
            on_change: false,
            every: "1h".into(),
            expression: "0 3 * * *".into(),
            timezone: "UTC".into(),
            assignment,
            mode: api::Mode::Assess as i32,
            pool: String::new(),
            enabled: true,
        }
    }

    fn from_schedule(schedule: &api::Schedule) -> Self {
        let mut form = Self::new(schedule.assignment.clone());
        form.schedule_id = schedule.schedule_id.clone();
        form.existing = true;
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
        form
    }

    /// The schedule to send; api checks the rest (cron syntax, timezone,
    /// assignment).
    fn to_schedule(&self) -> Result<api::Schedule, String> {
        let schedule_id = self.schedule_id.trim();
        if schedule_id.is_empty() || schedule_id.contains(['/', ':']) {
            return Err("name must be non-empty, without '/' or ':'".into());
        }
        if self.assignment.is_empty() {
            return Err("pick an assignment".into());
        }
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
            assignment: self.assignment.clone(),
            mode: self.mode,
            pool: self.pool.trim().to_string(),
            enabled: self.enabled,
            ..Default::default()
        })
    }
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

fn recurrence_text(schedule: &api::Schedule) -> String {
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

/// Next fire time of an interval schedule (D3 slots aligned on the epoch), in
/// ms; cron schedules are computed by the scheduler only.
fn next_fire_ms(schedule: &api::Schedule, now_ms: f64) -> Option<i64> {
    match schedule.recurrence {
        Some(api::schedule::Recurrence::EverySeconds(seconds)) if seconds > 0 => {
            let now = (now_ms / 1000.0) as u64;
            Some(((now / seconds + 1) * seconds * 1000) as i64)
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
        match job.compliance.as_str() {
            "compliant" | "remediated" => entry.ok += 1,
            "non_compliant" | "failed" | "error" => entry.bad += 1,
            _ => {}
        }
        entry.last = entry.last.max(job.created_at);
    }
    recent
}

fn load_schedules(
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
                let _ = into.try_set(schedules);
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
            .map(|_| "deletion accepted".to_string());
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
    let error = RwSignal::new(None::<String>);
    let message: Message = RwSignal::new(None);
    let reload = move || load_schedules(session, schedules, error);
    reload();
    load_catalog_with(session, "assignment", assignments, error);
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
    let now = RwSignal::new(js_sys::Date::now());
    if let Ok(handle) = set_interval_with_handle(
        move || {
            let _ = now.try_set(js_sys::Date::now());
        },
        Duration::from_secs(10),
    ) {
        on_cleanup(move || handle.clear());
    }

    let form = RwSignal::new(None::<ScheduleForm>);
    let waves = RwSignal::new(crate::waves::WavesForm::new());
    let save = move || {
        let Some(current) = form.get_untracked() else {
            return;
        };
        let apply = current.mode == api::Mode::Apply as i32;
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

    view! {
        <h1>"Schedules " <span class="muted">"(recurring Assess / Apply of an assignment's hosts)"</span></h1>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <div class="toolbar">
            <button class="primary"
                on:click=move |_| {
                    waves.set(crate::waves::WavesForm::new());
                    form.set(Some(ScheduleForm::new(assignment_refs().first().cloned().unwrap_or_default())));
                }>
                "New Schedules"
            </button>
            <button on:click=move |_| reload()>"Refresh list"</button>
        </div>
        <Show when=move || form.get().is_some()>
            <div class="card form">
                <h2>{move || if form.with(|f| f.as_ref().is_some_and(|f| f.existing)) { "Edit Schedules" } else { "New Schedules" }}</h2>
                <label>"Name"
                    <input prop:value=read(|f| f.schedule_id.clone()) placeholder="web-assess"
                        prop:disabled=move || form.with(|f| f.as_ref().is_some_and(|f| f.existing))
                        on:input=edit(|f, v| f.schedule_id = v) />
                </label>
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
                <label>"Job"
                    <select on:change=edit(|f, v| f.mode = if v == "apply" { api::Mode::Apply as i32 } else { api::Mode::Assess as i32 })>
                        <option value="assess" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.mode != api::Mode::Apply as i32))>"Assess"</option>
                        <option value="apply" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.mode == api::Mode::Apply as i32))>"Apply"</option>
                    </select>
                </label>
                <label>"Recurrence"
                    <select on:change=edit(|f, v| { f.cron = v == "cron"; f.on_change = v == "change"; })>
                        <option value="every" selected=move || form.with(|f| f.as_ref().is_some_and(|f| !f.cron && !f.on_change))>"Fixed interval"</option>
                        <option value="cron" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.cron))>"Cron expression"</option>
                        <option value="change" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.on_change))
                            title="Runs once each time the assignment changes: a new commit of its desired states or content, or an edit here">"On each change"</option>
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
                <Show when=move || form.with(|f| f.as_ref().is_some_and(|f| f.mode == api::Mode::Apply as i32))>
                    <crate::waves::WavesFields form=waves />
                </Show>
                <label>"Runner pool"
                    <input prop:value=read(|f| f.pool.clone()) placeholder="empty: each host's own pool"
                        on:input=edit(|f, v| f.pool = v) />
                </label>
                <label>"Enabled "
                    <input type="checkbox" prop:checked=move || form.with(|f| f.as_ref().is_some_and(|f| f.enabled))
                        on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.enabled = on }); } />
                </label>
                <p class="muted">"Missed runs are never replayed: after downtime, only the current slot runs."</p>
                <div class="toolbar">
                    <button class="primary" on:click=move |_| save()>"Save"</button>
                    <button on:click=move |_| form.set(None)>"Cancel"</button>
                </div>
            </div>
        </Show>
        <table>
            <thead><tr>
                <th>"Name"</th><th>"Recurrence"</th><th>"Assignment"</th><th>"Mode"</th><th>"Pool"</th>
                <th>"State"</th><th>"Next run"</th><th title="Jobs of the last hour">"Last hour"</th><th>"Author"</th><th></th>
            </tr></thead>
            <tbody>
                <For each=move || schedules.get() key=|o| (o.schedule_id.clone(), o.rev.clone()) let:schedule>
                    {
                        let schedule_id = schedule.schedule_id.clone();
                        let (toggle, to_edit, to_delete, to_run) = (schedule.clone(), schedule.clone(), schedule_id.clone(), schedule.clone());
                        let enabled = schedule.enabled;
                        let from_git = schedule.source.clone();
                        let next = {
                            let schedule = schedule.clone();
                            move || match (enabled, next_fire_ms(&schedule, now.get())) {
                                (false, _) => "—".to_string(),
                                (true, Some(ms)) => format_ms(ms),
                                (true, None) => "per cron".to_string(),
                            }
                        };
                        let activity = {
                            let schedule_id = schedule_id.clone();
                            move || match recent.with(|r| r.get(&schedule_id).copied()) {
                                None => view! { <span class="muted">"no job"</span> }.into_any(),
                                Some(r) => view! {
                                    <span title=format!("last created {}", format_ms(r.last))>
                                        {format!("{} job(s)", r.jobs)}
                                        {(r.ok > 0).then(|| view! { " " <span class="badge compliant">{r.ok}</span> })}
                                        {(r.bad > 0).then(|| view! { " " <span class="badge non_compliant">{r.bad}</span> })}
                                    </span>
                                }.into_any(),
                            }
                        };
                        view! {
                            <tr>
                                <td><b>{schedule_id.clone()}</b></td>
                                <td><code>{recurrence_text(&schedule)}</code></td>
                                <td>{schedule.assignment.clone()}</td>
                                <td>{job_label(schedule.mode)}</td>
                                <td class="muted">{if schedule.pool.is_empty() { "host's".to_string() } else { schedule.pool.clone() }}</td>
                                <td>{if enabled {
                                    view! { <span class="badge compliant">"Enabled"</span> }.into_any()
                                } else {
                                    view! { <span class="badge unknown">"Disabled"</span> }.into_any()
                                }}</td>
                                <td><span class="ts">{next}</span></td>
                                <td>{activity}</td>
                                <td class="muted">{schedule.author.clone()}</td>
                                <td>
                                    <button title="Run it once now, besides its recurrence (marked “run now” in the jobs' origin)"
                                        on:click=move |_| run_now(session, to_run.clone())>"Run now"</button>
                                    {if from_git.is_empty() {
                                        view! {
                                    <button on:click=move |_| set_enabled(toggle.clone(), !enabled)>
                                        {if enabled { "Disable" } else { "Enable" }}
                                    </button>
                                    <button on:click=move |_| {
                                        message.set(None);
                                        waves.set(crate::waves::WavesForm::from_plan(to_edit.waves.as_ref()));
                                        form.set(Some(ScheduleForm::from_schedule(&to_edit)))
                                    }>"Edit"</button>
                                    <button on:click=move |_| {
                                        let schedule_id = to_delete.clone();
                                        crate::ux::confirm_then(
                                            Ask::danger("Delete this schedule?", format!("Delete the schedule {schedule_id}? Jobs already queued still run."), "Delete"),
                                            move || remove(session, message, schedule_id, reload),
                                        );
                                    }>"Delete"</button>
                                        }.into_any()
                                    } else {
                                        view! { <span class="badge unknown" title="Defined in the Git source's schedules/ folder: edited there">{format!("Git: {from_git}")}</span> }.into_any()
                                    }}
                                </td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
        <Show when=move || schedules.with(Vec::is_empty) && error.with(Option::is_none)>
            <p class="muted">"No Schedules yet."</p>
        </Show>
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
        };
        let form = ScheduleForm::from_schedule(&schedule);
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
        assert!(ScheduleForm::from_schedule(&on_change).on_change);
        assert_eq!(recurrence_text(&on_change), "on each change");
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
