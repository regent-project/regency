//! D49: the compliance report (Administration → Compliance report,
//! `/config/compliance`) and the compliance trend strips of hosts and
//! assignments.

use std::collections::{BTreeMap, BTreeSet};

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::Session;
use crate::client::api;
use crate::client::{authed, client};
use crate::live::{LastRun, attribute_report, failure_reason, report_label};
use crate::pages::{link_state, severity};
use crate::picker::MultiPicker;
use crate::selectorinput::SelectorInput;
use crate::ux;

const TREND_DAYS: u32 = 30;
/// Failures listed at once (each reads its job's log).
const FAILURES_PAGE: usize = 20;

/// `YYYY-MM-DD` of today minus `days` (UTC).
fn day_before(days: i64) -> String {
    let now = crate::clock::now() - days as f64 * 86_400_000.0;
    let date = js_sys::Date::new(&now.into());
    date.to_iso_string()
        .as_string()
        .unwrap_or_default()
        .chars()
        .take(10)
        .collect()
}

#[component]
pub fn EvidenceExport() -> impl IntoView {
    let session = expect_context::<Session>();
    let from = RwSignal::new(day_before(30));
    let to = RwSignal::new(day_before(0));
    let selector = RwSignal::new(String::new());
    let assignments = RwSignal::new(Vec::<String>::new());
    let hosts = crate::catalog::hosts_to_filter(session);
    let known = crate::catalog::assignments_to_pick(session);
    let busy = RwSignal::new(false);
    let message = RwSignal::new(None::<(bool, String)>);
    let export = move |format: &'static str| {
        let request = api::ExportEvidenceRequest {
            from: from.get_untracked(),
            to: to.get_untracked(),
            selector: Some(api::HostSelector {
                assignments: assignments.get_untracked(),
                selector: selector.get_untracked().trim().to_string(),
                ..Default::default()
            }),
            format: format.to_string(),
        };
        busy.set(true);
        spawn_local(async move {
            match client()
                .export_evidence(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let response = response.into_inner();
                    ux::download(
                        &response.filename,
                        &response.content_type,
                        &response.content,
                    );
                    let text = if response.partial {
                        format!(
                            "{} host–assignment pairs; partial: a read limit was reached (narrow the period or the hosts)",
                            response.pairs
                        )
                    } else {
                        format!("{} host–assignment pairs", response.pairs)
                    };
                    let _ = message.try_set(Some((!response.partial, text)));
                }
                Err(status) => {
                    session.check(&status);
                    let _ = message.try_set(Some((false, status.message().to_string())));
                }
            }
            let _ = busy.try_set(false);
        });
    };
    view! {
        <ux::PageHead title="Compliance report" />
        {move || message.get().map(|(ok, text)| view! { <p class=if ok { "ok" } else { "error" }>{text}</p> })}
        <div class="card form">
            <ux::Step n=1 title="Period">
            <div class="step-fields">
                <label>"From (UTC)"<input type="date" prop:value=move || from.get() on:input=move |ev| from.set(event_target_value(&ev)) /></label>
                <label>"To (UTC)"<input type="date" prop:value=move || to.get() on:input=move |ev| to.set(event_target_value(&ev)) /></label>
            </div>
            </ux::Step>
            <ux::Step n=2 title="Hosts">
                <SelectorInput selector=Signal::derive(move || selector.get()) hosts=hosts placeholder="every host"
                    set_selector=Callback::new(move |text: String| selector.set(text)) />
            </ux::Step>
            <ux::Step n=3 title="Assignments">
                <MultiPicker values=assignments set=Callback::new(move |list| assignments.set(list)) known
                    label="Add an assignment" none="No other assignment" every="every assignment" />
            </ux::Step>
            <div class="toolbar">
                <button class="primary" disabled=move || busy.get() on:click=move |_| export("html")>"Download report (HTML)"</button>
                <button disabled=move || busy.get() on:click=move |_| export("csv")>"Download CSV"</button>
                {move || busy.get().then(|| view! { <span class="muted">"Reading the history…"</span> })}
            </div>
        </div>
    }
}

/// A strip of the last [`TREND_DAYS`] days of a host's or an assignment's
/// compliance: one bar per day, the share of its (host, assignment) pairs
/// that ended the day compliant. A click on a day sets `day`, whose failures
/// [`ComplianceFailures`] lists.
#[component]
pub fn ComplianceTrend(
    #[prop(optional, into)] host_id: String,
    #[prop(optional, into)] assignment: String,
    day: RwSignal<Option<String>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let points = RwSignal::new(None::<Result<Vec<api::ComplianceDayCount>, String>>);
    let request = api::GetComplianceHistoryRequest {
        host_id,
        assignment,
        days: TREND_DAYS,
        failing_on: String::new(),
    };
    spawn_local(async move {
        let result = match client()
            .get_compliance_history(authed(request, &session.token()))
            .await
        {
            Ok(response) => Ok(response.into_inner().days),
            Err(status) => {
                session.check(&status);
                Err(status.message().to_string())
            }
        };
        let _ = points.try_set(Some(result));
    });
    move || match points.get() {
        None => view! { <span class="muted small">"…"</span> }.into_any(),
        Some(Err(e)) => view! { <span class="muted small">{e}</span> }.into_any(),
        Some(Ok(days)) if days.iter().all(|d| d.good + d.bad == 0) => {
            view! { <span class="muted small">"No history yet"</span> }.into_any()
        }
        Some(Ok(days)) => {
            let known: u32 = days.iter().map(|d| d.good + d.bad).sum();
            let good: u32 = days.iter().map(|d| d.good).sum();
            let last_bad = days.iter().rev().find(|d| d.bad > 0).map(|d| d.day.clone());
            let bars = days
                .into_iter()
                .map(|d| {
                    let total = d.good + d.bad;
                    let (class, height) = if total == 0 {
                        ("trend-bar none", 4.0)
                    } else if d.bad == 0 {
                        ("trend-bar good", 24.0)
                    } else {
                        (
                            "trend-bar bad",
                            6.0 + 18.0 * f64::from(d.bad) / f64::from(total),
                        )
                    };
                    let title = format!("{}: {} compliant, {} not", d.day, d.good, d.bad);
                    let (this, clicked) = (d.day.clone(), d.day);
                    view! {
                        <button type="button" class="trend-day" title=title.clone() aria-label=title
                            class:selected=move || day.with(|day| day.as_ref() == Some(&this))
                            disabled=d.bad == 0
                            on:click=move |_| day.update(|day| {
                                *day = (day.as_ref() != Some(&clicked)).then(|| clicked.clone());
                            })>
                            <span class=class style=format!("height:{height}px")></span>
                        </button>
                    }
                })
                .collect::<Vec<_>>();
            view! {
                <div class="trend">
                    <div class="trend-bars">{bars}</div>
                    <span class="muted small">{format!("{:.0} % compliant", f64::from(good) * 100.0 / f64::from(known.max(1)))}</span>
                    {last_bad.map(|last_bad| view! {
                        <button type="button" class="small" title="What failed on the latest day not compliant; click a day for another one"
                            on:click=move |_| day.update(|day| {
                                *day = day.is_none().then(|| last_bad.clone());
                            })>{move || if day.with(Option::is_some) { "Hide" } else { "Why?" }}</button>
                    })}
                </div>
            }
            .into_any()
        }
    }
}

/// What failed in one attribute (or Ansible step) of a run: its name, how, and
/// the reason its check gave.
#[derive(Clone, PartialEq, Debug)]
struct Culprit {
    name: String,
    how: String,
    reason: Option<String>,
}

fn culprits(run: &LastRun) -> Vec<Culprit> {
    let attributes = run.attributes.values().filter_map(|(name, entries)| {
        let report = attribute_report(run.job, entries, run.cancelled);
        matches!(
            report,
            "non_compliant" | "fix_failed" | "cannot_fix" | "failed" | "limit_reached"
        )
        .then(|| Culprit {
            name: name.clone(),
            how: report_label(report).to_string(),
            reason: failure_reason(entries),
        })
    });
    let steps = run.steps.iter().filter_map(|step| {
        let how = match step.verdict.as_str() {
            "failed" => "Failed",
            "unreachable" => "Unreachable",
            "would_change" => "Not compliant",
            "skipped_in_check" => "Not checked",
            _ => return None,
        };
        Some(Culprit {
            name: step.attribute.clone(),
            how: how.to_string(),
            reason: None,
        })
    });
    attributes.chain(steps).collect()
}

/// The failures of the day picked on a [`ComplianceTrend`] (`day`): the hosts
/// of an assignment (or the assignments of a host) that ended it failing, each
/// with what its last check found.
#[component]
pub fn ComplianceFailures(
    #[prop(optional, into)] host_id: String,
    #[prop(optional, into)] assignment: String,
    day: RwSignal<Option<String>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let of_host = !host_id.is_empty();
    let failures =
        RwSignal::new(None::<(String, Result<api::GetComplianceHistoryResponse, String>)>);
    let limit = RwSignal::new(FAILURES_PAGE);
    Effect::new(move |_| {
        let Some(asked) = day.get() else {
            return;
        };
        limit.set(FAILURES_PAGE);
        let request = api::GetComplianceHistoryRequest {
            host_id: host_id.clone(),
            assignment: assignment.clone(),
            days: TREND_DAYS,
            failing_on: asked.clone(),
        };
        spawn_local(async move {
            let result = match client()
                .get_compliance_history(authed(request, &session.token()))
                .await
            {
                Ok(response) => Ok(response.into_inner()),
                Err(status) => {
                    session.check(&status);
                    Err(status.message().to_string())
                }
            };
            if day.try_with_untracked(|d| d.as_ref() == Some(&asked)) == Some(true) {
                let _ = failures.try_set(Some((asked, result)));
            }
        });
    });
    let listed = move || {
        let day = day.get()?;
        Some(failures.with(|f| match f {
            Some((of, Ok(response))) if *of == day => {
                let total = response.failing_total as usize;
                let what = if of_host { "assignment" } else { "host" };
                let known = response.failing.len();
                view! {
                    <p><b>{ux::count(total, what)}</b>" not compliant at the end of "{day}</p>
                    <ul class="failures">
                        <For each=move || failures.with(|f| match f {
                                Some((_, Ok(r))) => r.failing.iter().take(limit.get()).cloned().collect::<Vec<_>>(),
                                _ => Vec::new(),
                            })
                            key=|f| f.job_id.clone() let:failure>
                            <FailureRow failure of_host />
                        </For>
                    </ul>
                    {move || (known > limit.get()).then(|| view! {
                        <button type="button" class="small" on:click=move |_| limit.update(|l| *l += FAILURES_PAGE)>
                            {format!("Show more ({} left)", total - limit.get())}</button>
                    })}
                    {move || (known <= limit.get() && total > known).then(|| view! {
                        <p class="muted small">{format!("+{} more", total - known)}</p>
                    })}
                }
                .into_any()
            }
            Some((of, Err(e))) if *of == day => {
                view! { <p class="error">{e.clone()}</p> }.into_any()
            }
            _ => view! { <p class="muted">"…"</p> }.into_any(),
        }))
    };
    move || listed().map(|view| view! { <div class="trend-failures">{view}</div> })
}

/// Where an assignment stands: its compliant hosts, and those that are not.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Standing {
    /// Every host it selects, checked or not.
    pub hosts: BTreeSet<String>,
    pub good: usize,
    pub failing: Vec<api::ComplianceFailure>,
}

/// Each assignment's [`Standing`], from the live hosts (D30: a host's state
/// for that assignment only).
pub fn standings(hosts: &BTreeMap<String, api::HostSummary>) -> BTreeMap<String, Standing> {
    let mut all: BTreeMap<String, Standing> = BTreeMap::new();
    for host in hosts.values() {
        for status in &host.assignment_states {
            let state = link_state(host, status);
            let entry = all.entry(status.assignment.clone()).or_default();
            entry.hosts.insert(host.host_id.clone());
            match severity(state) {
                1 => entry.good += 1,
                4 => {
                    // an agent-based host's pass counts for each assignment
                    let (job_id, checked_at) = if status.job_id.is_empty() {
                        (host.last_job.clone(), host.state_at)
                    } else {
                        (status.job_id.clone(), status.state_at)
                    };
                    entry.failing.push(api::ComplianceFailure {
                        host_id: host.host_id.clone(),
                        assignment: status.assignment.clone(),
                        job_id,
                        // read from its report
                        mode: api::Mode::Unspecified as i32,
                        checked_at,
                        compliance: state.to_string(),
                    });
                }
                _ => {}
            }
        }
    }
    all
}

/// The hosts not compliant with an assignment now, each with why.
#[component]
pub fn FailingNow(hosts: Vec<api::ComplianceFailure>) -> impl IntoView {
    let total = hosts.len();
    let hosts = StoredValue::new(hosts);
    let limit = RwSignal::new(FAILURES_PAGE);
    view! {
        <div class="trend-failures">
            <ul class="failures">
                <For each=move || hosts.with_value(|h| h.iter().take(limit.get()).cloned().collect::<Vec<_>>())
                    key=|f| f.host_id.clone() let:failure>
                    <FailureRow failure of_host=false />
                </For>
            </ul>
            {move || (total > limit.get()).then(|| view! {
                <button type="button" class="small" on:click=move |_| limit.update(|l| *l += FAILURES_PAGE)>
                    {format!("Show more ({} left)", total - limit.get())}</button>
            })}
        </div>
    }
}

/// One failure: where, since which check, and the attributes to blame (from
/// the job's log, or its error); its button unfolds the whole log.
#[component]
fn FailureRow(failure: api::ComplianceFailure, of_host: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    let found = RwSignal::new(None::<Result<Vec<Culprit>, String>>);
    let open = RwSignal::new(false);
    let api::ComplianceFailure {
        host_id,
        assignment,
        job_id,
        mode,
        checked_at,
        compliance,
    } = failure;
    let read = job_id.clone();
    let mode = RwSignal::new(mode);
    spawn_local(async move {
        if mode.get_untracked() == api::Mode::Unspecified as i32 {
            let request = api::GetReportRequest {
                job_id: read.clone(),
                month: String::new(),
            };
            if let Ok(report) = client().get_report(authed(request, &session.token())).await {
                let summary = report.into_inner().summary.unwrap_or_default();
                let _ = mode.try_set(summary.mode);
            }
        }
        let Some(mode) = mode.try_get_untracked() else {
            return;
        };
        let request = api::GetRunLogRequest {
            job_id: read.clone(),
            month: String::new(),
        };
        if let Ok(log) = client()
            .get_run_log(authed(request, &session.token()))
            .await
        {
            let list = culprits(&LastRun::from_log(mode, checked_at, &log.into_inner()));
            if !list.is_empty() {
                let _ = found.try_set(Some(Ok(list)));
                return;
            }
        }
        // failed before any attribute (unreachable host…), or no log kept
        let request = api::GetReportRequest {
            job_id: read,
            month: String::new(),
        };
        let why = match client().get_report(authed(request, &session.token())).await {
            Ok(report) => report.into_inner().summary.unwrap_or_default().error,
            Err(status) if status.code() == tonic::Code::NotFound => {
                "This job is no longer kept (retention): only its result is known".to_string()
            }
            Err(status) => {
                session.check(&status);
                status.message().to_string()
            }
        };
        let _ = found.try_set(Some(Err(why)));
    });
    let subject = if of_host {
        crate::links::assignment(&assignment)
    } else {
        crate::links::host(&host_id)
    };
    view! {
        <li>
            <div class="failure-head">
                <b>{subject}</b>
                {crate::pages::badge(compliance)}
                <span class="muted small">{move || Some(mode.get()).filter(|m| *m != api::Mode::Unspecified as i32).map(crate::desired::job_label)} " " {ux::when(checked_at)}</span>
                <span class="spacer"></span>
                <button type="button" class="small" on:click=move |_| open.update(|o| *o = !*o)>
                    {move || if open.get() { "Hide log" } else { "Log" }}</button>
            </div>
            {move || found.get().map(|found| match found {
                Ok(list) => view! {
                    <ul class="culprits">
                        {list.into_iter().map(|c| view! {
                            <li><span class="attr-name">{c.name}</span>
                                " " <span class="muted small">{c.how}</span>
                                {c.reason.map(|reason| view! { " " <code>{reason}</code> })}</li>
                        }).collect_view()}
                    </ul>
                }.into_any(),
                Err(why) => view! { <p class="muted small">{why}</p> }.into_any(),
            })}
            {move || open.get().then(|| view! {
                <crate::live::RunLogView job_id=job_id.clone() month=String::new() finished_at=checked_at />
            })}
        </li>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_assignment_stands_where_its_own_checks_do() {
        let status =
            |assignment: &str, compliance: &str, job: &str, checked: &str| api::AssignmentStatus {
                assignment: assignment.into(),
                compliance: compliance.into(),
                job_id: job.into(),
                state_revision: checked.into(),
                revision: "r1".into(),
                ..Default::default()
            };
        let hosts = [
            api::HostSummary {
                host_id: "web-01".into(),
                assignment_states: vec![
                    status("ui/base", "compliant", "j1", "r1"),
                    status("ui/web", "non_compliant", "j2", "r1"),
                ],
                ..Default::default()
            },
            // checked against an earlier version: neither
            api::HostSummary {
                host_id: "web-02".into(),
                assignment_states: vec![status("ui/web", "non_compliant", "j3", "r0")],
                ..Default::default()
            },
            // its agent's pass counts, whatever the assignment
            api::HostSummary {
                host_id: "edge-01".into(),
                agent: "regops".into(),
                compliance: "failed".into(),
                last_job: "pass".into(),
                assignment_states: vec![status("ui/base", "unknown", "", "")],
                ..Default::default()
            },
        ]
        .map(|h| (h.host_id.clone(), h))
        .into();
        let all = standings(&hosts);
        let of = |assignment: &str| {
            let standing = &all[assignment];
            let failing: Vec<_> = standing
                .failing
                .iter()
                .map(|f| (f.host_id.as_str(), f.job_id.as_str()))
                .collect();
            (standing.good, failing)
        };
        assert_eq!(all["ui/web"].hosts.len(), 2);
        assert_eq!(of("ui/base"), (1, vec![("edge-01", "pass")]));
        assert_eq!(of("ui/web"), (0, vec![("web-01", "j2")]));
    }

    #[test]
    fn culprits_are_what_did_not_match() {
        let assessed = |index: i64, name: &str, verdict: &str, text: &str| api::LiveEntry {
            kind: "attribute_assessed".into(),
            attribute_index: index,
            attribute: name.into(),
            verdict: verdict.into(),
            text: text.into(),
            ..Default::default()
        };
        let step = |name: &str, verdict: &str| api::LiveEntry {
            kind: "step_finished".into(),
            attribute_index: -1,
            attribute: name.into(),
            verdict: verdict.into(),
            ..Default::default()
        };
        let log = api::GetRunLogResponse {
            found: true,
            info: None,
            entries: vec![
                assessed(0, "banner", "compliant", ""),
                assessed(1, "ssh", "non_compliant", ""),
                assessed(2, "app", "failed", "no such file"),
                step("web : config", "would_change"),
                step("web : packages", "ok"),
            ],
        };
        let run = LastRun::from_log(api::Mode::Assess as i32, 0, &log);
        let found: Vec<(String, Option<String>)> = culprits(&run)
            .into_iter()
            .map(|c| (c.name, c.reason))
            .collect();
        assert_eq!(
            found,
            [
                ("ssh".to_string(), None),
                ("app".to_string(), Some("no such file".to_string())),
                ("web : config".to_string(), None),
            ]
        );
    }
}
