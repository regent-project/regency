//! "Needs attention" (UX review A1): the hosts a technician acts on first
//! thing in the morning, one row each with every reason and links to the
//! host and its assignments. Fed by the app-wide host feed plus the defined
//! hosts that never ran (catalog), like the Hosts page.

use std::collections::BTreeMap;

use leptos::prelude::*;
use leptos_router::hooks::{use_navigate, use_query_map};

use crate::client::api;
use crate::pages::{badge, host_state};

/// Why a host needs attention, worst first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Reason {
    Failed,
    NonCompliant,
    Conflict,
    Definitions,
    Certificate,
    Drift,
    Behind,
    Cancelled,
    Outdated,
    Partial,
    NeverRun,
    /// D63: an attribute not remediated: its runbook runs `From: Runner`
    /// and no runner took part (a regops pass).
    NeedsRunner,
}

impl Reason {
    pub const ALL: [Reason; 12] = [
        Reason::Failed,
        Reason::NonCompliant,
        Reason::Conflict,
        Reason::Definitions,
        Reason::Certificate,
        Reason::Drift,
        Reason::Behind,
        Reason::Cancelled,
        Reason::Outdated,
        Reason::Partial,
        Reason::NeverRun,
        Reason::NeedsRunner,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Reason::Failed => "failed",
            Reason::NonCompliant => "non_compliant",
            Reason::Conflict => "invalid",
            Reason::Definitions => "conflicting_definitions",
            Reason::Certificate => "certificate_pending",
            Reason::Drift => "drift",
            Reason::Behind => "behind",
            Reason::Cancelled => "cancelled",
            Reason::Outdated => "outdated",
            Reason::Partial => "partially_assessed",
            Reason::NeverRun => "never_run",
            Reason::NeedsRunner => "needs_runner",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Reason::Failed => "Failed / error",
            Reason::NonCompliant => "Not compliant",
            Reason::Conflict => "Assignments in conflict",
            Reason::Definitions => "Conflicting definitions",
            Reason::Certificate => "Certificate pending",
            Reason::Drift => "Drift from its assignments",
            Reason::Behind => "Repository behind",
            Reason::Cancelled => "Last check cancelled",
            Reason::Outdated => "Checked against an older state",
            Reason::Partial => "Partially assessed",
            Reason::NeverRun => "Never run",
            Reason::NeedsRunner => "Needs a runner",
        }
    }

    /// The badge class (`style.css`) showing it.
    fn tone(self) -> &'static str {
        match self {
            Reason::Failed | Reason::NonCompliant => "error",
            Reason::Conflict | Reason::Definitions | Reason::Certificate | Reason::Cancelled => {
                "invalid"
            }
            Reason::Drift | Reason::Behind => "repo-behind",
            Reason::Outdated => "outdated",
            Reason::Partial => "partially_assessed",
            Reason::NeverRun => "never_run",
            Reason::NeedsRunner => "invalid",
        }
    }

    fn what_to_do(self) -> &'static str {
        match self {
            Reason::Failed => "The last job failed: open its log on the host page",
            Reason::NonCompliant => "Its last check found differences: Apply to fix them",
            Reason::Conflict => {
                "Two assignments set the same thing differently: no task runs until fixed"
            }
            Reason::Definitions => {
                "Two sources define it differently: no task runs until they agree"
            }
            Reason::Certificate => "Its agent waits for its certificate to be approved (host page)",
            Reason::Drift => {
                "Its agent applies a state different from its assignments' (host page)"
            }
            Reason::Behind => "Its agent has not pulled the Git source's latest commit",
            Reason::Cancelled => "Its last check was cancelled: Assess it again",
            Reason::Outdated => "Its assignment changed since its last check: Assess it again",
            Reason::Partial => "Some Ansible tasks could not be checked (check mode)",
            Reason::NeverRun => "Defined but never checked: Assess it",
            Reason::NeedsRunner => {
                "A runbook runs From: Runner but its agent applied alone: run the Apply from regency, or change the runbook"
            }
        }
    }
}

/// States whose hosts need action: the masthead links them here.
pub fn needs_attention(state: &str) -> bool {
    matches!(
        state,
        "non_compliant"
            | "failed"
            | "error"
            | "invalid"
            | "cancelled"
            | "outdated"
            | "partially_assessed"
            | "never_run"
    )
}

/// Every reason a host needs attention (none: it is fine).
pub fn reasons(host: &api::HostSummary) -> Vec<Reason> {
    let mut reasons = Vec::new();
    match host_state(host) {
        "failed" | "error" => reasons.push(Reason::Failed),
        "non_compliant" => reasons.push(Reason::NonCompliant),
        "invalid" => reasons.push(Reason::Conflict),
        "cancelled" => reasons.push(Reason::Cancelled),
        "outdated" => reasons.push(Reason::Outdated),
        "partially_assessed" => reasons.push(Reason::Partial),
        "never_run" => reasons.push(Reason::NeverRun),
        _ => {}
    }
    if host.conflicting {
        reasons.push(Reason::Definitions);
    }
    if !host.pending_fingerprints.is_empty() {
        reasons.push(Reason::Certificate);
    }
    if !host.state_drift.is_empty() {
        reasons.push(Reason::Drift);
    }
    if host.repo_status == "behind" {
        reasons.push(Reason::Behind);
    }
    if host.notes.as_ref().is_some_and(|n| !n.refused.is_empty()) {
        reasons.push(Reason::NeedsRunner);
    }
    reasons.sort();
    reasons
}

/// The reason a `?state=` from the masthead stands for.
fn reason_of_state(state: &str) -> Option<Reason> {
    Some(match state {
        "failed" | "error" => Reason::Failed,
        "non_compliant" => Reason::NonCompliant,
        "invalid" => Reason::Conflict,
        "cancelled" => Reason::Cancelled,
        "outdated" => Reason::Outdated,
        "partially_assessed" => Reason::Partial,
        "never_run" => Reason::NeverRun,
        other => return Reason::ALL.into_iter().find(|r| r.key() == other),
    })
}

#[component]
pub fn Attention() -> impl IntoView {
    let crate::feeds::Feeds {
        hosts: live_hosts,
        ready,
        error,
        ..
    } = expect_context::<crate::feeds::Feeds>();
    let session = expect_context::<crate::Session>();
    let hostdefs = RwSignal::new(Vec::<crate::config::Entry>::new());
    let assignment_docs = RwSignal::new(Vec::<crate::config::Entry>::new());
    let reload_catalog = move || {
        crate::config::load_catalog_with(session, "hostdef", hostdefs, RwSignal::new(None));
        crate::config::load_catalog_with(
            session,
            "assignment",
            assignment_docs,
            RwSignal::new(None),
        );
    };
    reload_catalog();
    let refresh = set_interval_with_handle(reload_catalog, std::time::Duration::from_secs(30)).ok();
    on_cleanup(move || {
        if let Some(handle) = refresh {
            handle.clear();
        }
    });
    // every host needing attention with its reasons, worst first
    let rows = Memo::new(move |_| {
        live_hosts.with(|live| {
            hostdefs.with(|defs| {
                assignment_docs.with(|a| {
                    let all = crate::hostdefs::with_never_run(live, defs, a);
                    let mut rows: Vec<(Vec<Reason>, api::HostSummary)> = all
                        .into_values()
                        .filter_map(|h| {
                            let r = reasons(&h);
                            (!r.is_empty()).then_some((r, h))
                        })
                        .collect();
                    rows.sort_by(|(ra, ha), (rb, hb)| {
                        ra.first()
                            .cmp(&rb.first())
                            .then(hb.state_at.cmp(&ha.state_at))
                            .then(ha.host_id.cmp(&hb.host_id))
                    });
                    rows
                })
            })
        })
    });
    let counts = Memo::new(move |_| {
        let mut counts: BTreeMap<Reason, usize> = BTreeMap::new();
        rows.with(|rows| {
            for (reasons, _) in rows {
                for r in reasons {
                    *counts.entry(*r).or_default() += 1;
                }
            }
        });
        counts
    });
    let query = use_query_map();
    let shown = Memo::new(move |_| {
        query.with(|q| {
            q.get("state")
                .or_else(|| q.get("reason"))
                .and_then(|s| reason_of_state(&s))
        })
    });
    let navigate = use_navigate();
    let visible = move || {
        let shown = shown.get();
        rows.with(|rows| {
            rows.iter()
                .filter(|(r, _)| shown.is_none_or(|s| r.contains(&s)))
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let (limit, set_limit) = signal(ATTENTION_PAGE);
    Effect::new(move |_| set_limit.set(crate::columns::page_size("attention", ATTENTION_PAGE)));
    let label_keys = Signal::derive(move || {
        rows.with(|rows| {
            rows.iter()
                .flat_map(|(_, h)| h.labels.keys().cloned())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        })
    });
    view! {
        <crate::ux::PageHead title="Needs attention" />
        <Show when=move || error.get().is_some()>
            <p class="error">{move || error.get()}</p>
        </Show>
        <div class="toolbar reason-filters">
            <button class:active=move || shown.get().is_none()
                on:click={
                    let navigate = navigate.clone();
                    move |_| navigate("/attention", Default::default())
                }>
                {move || format!("All ({})", rows.with(Vec::len))}
            </button>
            {move || counts.get().into_iter().map(|(reason, n)| {
                let navigate = navigate.clone();
                view! {
                    <button class:active=move || shown.get() == Some(reason) title=reason.what_to_do()
                        on:click=move |_| navigate(&format!("/attention?reason={}", reason.key()), Default::default())>
                        <span class=format!("badge {}", reason.tone())>{reason.label()}</span>
                        " " <b>{n}</b>
                    </button>
                }
            }).collect_view()}
            <span class="spacer"></span>
            <crate::columns::ColumnsMenu table="attention" all=ATTENTION_COLUMNS default_page=ATTENTION_PAGE label_keys=label_keys />
        </div>
        {move || {
            if !ready.get() {
                return view! { <p class="muted">"Loading…"</p> }.into_any();
            }
            let list = visible();
            if list.is_empty() {
                return view! {
                    <div class="card empty-state">
                        <p><b>"Nothing needs attention"</b></p>
                        <p><a href="/hosts">"All hosts"</a></p>
                    </div>
                }.into_any();
            }
            let total = list.len();
            let shown_rows: Vec<_> = list.into_iter().take(limit.get()).collect();
            let n = shown_rows.len();
            let columns = crate::columns::shown("attention", ATTENTION_COLUMNS);
            let head = columns.iter().map(|id| view! { <th>{crate::columns::header(ATTENTION_COLUMNS, id)}</th> }).collect_view();
            view! {
                <table class="attention">
                    <thead><tr>{head}<th></th></tr></thead>
                    <tbody>
                        {shown_rows.into_iter().map(|(reasons, host)| {
                            let href = crate::links::host_url(&host.host_id);
                            let (assess, apply) = (host.host_id.clone(), host.host_id.clone());
                            // D29: no task is built until its assignments or definitions agree
                            let runnable = !host.assignments.is_empty()
                                && !reasons.iter().any(|r| matches!(r, Reason::Conflict | Reason::Definitions));
                            let map = format!("/?host={}", js_sys::encode_uri_component(&host.host_id));
                            view! {
                                <tr>
                                    {columns.iter().map(|column| match column.as_str() {
                                        "host" => view! {
                                            <td><a href=href.clone()>{host.host_id.clone()}</a>
                                                // D38: the team's latest note, before the reasons
                                                <crate::team::NoteMark host_id=host.host_id.clone() />
                                            </td>
                                        }.into_any(),
                                        "why" => view! {
                                            <td class="reasons">
                                                {reasons.iter().map(|r| view! {
                                                    <span class=format!("badge {}", r.tone()) title=r.what_to_do()>{r.label()}</span>
                                                }).collect_view()}
                                                {(!host.error.is_empty()).then(|| view! { <div class="muted small">{host.error.clone()}</div> })}
                                                {(!host.assignment_error.is_empty()).then(|| view! { <div class="muted small">{host.assignment_error.clone()}</div> })}
                                                {(!host.state_drift.is_empty()).then(|| view! { <div class="muted small">{format!("drift: {}", host.state_drift)}</div> })}
                                            </td>
                                        }.into_any(),
                                        "state" => view! { <td>{badge(host_state(&host).to_string())}</td> }.into_any(),
                                        "assignments" => view! {
                                            <td>
                                                {if host.assignments.is_empty() {
                                                    view! { <span class="muted">"—"</span> }.into_any()
                                                } else {
                                                    crate::links::joined(&host.assignments, ", ", crate::links::assignment).into_any()
                                                }}
                                            </td>
                                        }.into_any(),
                                        "report" => view! { <td>{crate::ux::when(host.state_at)}</td> }.into_any(),
                                        "seen" => view! { <td>{crate::ux::when(host.last_seen)}</td> }.into_any(),
                                        "labels" => view! { <td>{crate::links::labels(&host.labels)}</td> }.into_any(),
                                        other => {
                                            let value = crate::columns::label_key(other)
                                                .and_then(|k| host.labels.get(k).cloned())
                                                .unwrap_or_default();
                                            view! { <td>{value}</td> }.into_any()
                                        }
                                    }).collect_view()}
                                    <td class="actions">
                                        <button disabled=!runnable on:click=move |_| crate::desired::run_host(session, assess.clone(), api::Mode::Assess)>"Assess"</button>
                                        <button class="primary apply" disabled=!runnable on:click=move |_| crate::desired::run_host(session, apply.clone(), api::Mode::Apply)>{move || session.apply_label()}</button>
                                        <a class="button" href=map>"Map"</a>
                                    </td>
                                </tr>
                            }
                        }).collect_view()}
                    </tbody>
                </table>
                <TableFoot shown=n total=total more=Callback::new(move |()| set_limit.update(|l| *l += crate::columns::page_size("attention", ATTENTION_PAGE))) />
            }.into_any()
        }}
    }
}

const ATTENTION_PAGE: usize = 200;

/// D57: the Needs attention table's columns.
const ATTENTION_COLUMNS: &[crate::columns::Column] = &[
    crate::columns::Column {
        id: "host",
        label: "Host",
        sort: None,
        default: true,
        fixed: true,
    },
    crate::pages::column("why", "Why", None, true),
    crate::pages::column("state", "State", None, false),
    crate::pages::column("assignments", "Assignments", None, true),
    crate::pages::column("report", "Last report", None, true),
    crate::pages::column("seen", "Last seen", None, false),
    crate::pages::column("labels", "Labels", None, false),
];

/// Below a table showing part of a list: "Showing N of M" and a button for
/// more (UX review A3 / B7: nothing is truncated silently).
#[component]
pub fn TableFoot(shown: usize, total: usize, more: Callback<()>) -> impl IntoView {
    (shown < total).then(|| {
        view! {
            <div class="table-foot">
                <span class="muted">{format!("Showing {shown} of {total}")}</span>
                <button class="small" on:click=move |_| more.run(())>"Show more"</button>
            </div>
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(compliance: &str) -> api::HostSummary {
        api::HostSummary {
            host_id: "web-01".into(),
            compliance: compliance.into(),
            assignments: vec!["git/web".into()],
            ..Default::default()
        }
    }

    #[test]
    fn compliant_hosts_need_nothing() {
        assert!(reasons(&host("compliant")).is_empty());
    }

    #[test]
    fn every_reason_is_listed_worst_first() {
        let mut h = host("non_compliant");
        h.pending_fingerprints = vec!["AB".into()];
        h.conflicting = true;
        h.notes = Some(api::StateNotes {
            refused: vec!["pool".into()],
            ..Default::default()
        });
        assert_eq!(
            reasons(&h),
            [
                Reason::NonCompliant,
                Reason::Definitions,
                Reason::Certificate,
                Reason::NeedsRunner
            ]
        );
    }

    #[test]
    fn masthead_states_map_to_reasons() {
        assert_eq!(reason_of_state("error"), Some(Reason::Failed));
        assert_eq!(reason_of_state("drift"), Some(Reason::Drift));
        assert_eq!(reason_of_state("compliant"), None);
        assert!(needs_attention("never_run"));
        assert!(!needs_attention("compliant"));
    }
}
