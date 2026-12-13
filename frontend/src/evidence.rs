//! D49: the compliance evidence export (Administration → Evidence,
//! `/config/evidence`) and the compliance trend strips of hosts and
//! assignments.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::Session;
use crate::client::api;
use crate::client::{authed, client};
use crate::ux;

/// `YYYY-MM-DD` of today minus `days` (UTC).
fn day_before(days: i64) -> String {
    let now = js_sys::Date::now() - days as f64 * 86_400_000.0;
    let date = js_sys::Date::new(&now.into());
    date.to_iso_string()
        .as_string()
        .unwrap_or_default()
        .chars()
        .take(10)
        .collect()
}

/// `web, db` → `["web", "db"]`; each must be `source/name`.
fn assignments_of(text: &str) -> Result<Vec<String>, String> {
    text.split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| match a.split_once('/') {
            Some((s, n)) if !s.is_empty() && !n.is_empty() => Ok(a.to_string()),
            _ => Err(format!("assignment {a:?}: write source/name")),
        })
        .collect()
}

#[component]
pub fn EvidenceExport() -> impl IntoView {
    let session = expect_context::<Session>();
    let from = RwSignal::new(day_before(30));
    let to = RwSignal::new(day_before(0));
    let selector = RwSignal::new(String::new());
    let assignments = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let message = RwSignal::new(None::<(bool, String)>);
    let export = move |format: &'static str| {
        let list = match assignments_of(&assignments.get_untracked()) {
            Ok(list) => list,
            Err(e) => {
                message.set(Some((false, e)));
                return;
            }
        };
        let request = api::ExportEvidenceRequest {
            from: from.get_untracked(),
            to: to.get_untracked(),
            selector: Some(api::HostSelector {
                assignments: list,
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
        <h1>"Compliance evidence"</h1>
        <p class="muted">"For auditors: compliance of each host against each of its assignments over a period (days compliant, non-compliance episodes and time to remediate), the waivers and paused hosts, and who changed what (audit log, with change references). Built from the compliance history ("<a href="/config/settings">"kept apart from jobs"</a>")."</p>
        {move || message.get().map(|(ok, text)| view! { <p class=if ok { "ok" } else { "error" }>{text}</p> })}
        <div class="card form">
            <div class="form-row">
                <label>"From (UTC)"<input type="date" prop:value=move || from.get() on:input=move |ev| from.set(event_target_value(&ev)) /></label>
                <label>"To (UTC)"<input type="date" prop:value=move || to.get() on:input=move |ev| to.set(event_target_value(&ev)) /></label>
            </div>
            <label title="Loki-style label selector; empty = every host you may read">"Hosts"
                <input placeholder="{env=\"prod\"}" prop:value=move || selector.get() on:input=move |ev| selector.set(event_target_value(&ev)) />
            </label>
            <label title="Only these assignments; empty = every assignment">"Assignments (source/name, comma separated)"
                <input placeholder="git/baseline, git/web" prop:value=move || assignments.get() on:input=move |ev| assignments.set(event_target_value(&ev)) />
            </label>
            <div class="toolbar">
                <button class="primary" disabled=move || busy.get() on:click=move |_| export("html")
                    title="A page to read or print to PDF from the browser">"Download report (HTML)"</button>
                <button disabled=move || busy.get() on:click=move |_| export("csv")>"Download CSV"</button>
                {move || busy.get().then(|| view! { <span class="muted">"Reading the history…"</span> })}
            </div>
        </div>
    }
}

/// A strip of the last `days` days of a host's or an assignment's
/// compliance: one bar per day, the share of its (host, assignment) pairs
/// that ended the day compliant.
#[component]
pub fn ComplianceTrend(
    #[prop(optional, into)] host_id: String,
    #[prop(optional, into)] assignment: String,
    #[prop(default = 30)] days: u32,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let points = RwSignal::new(None::<Result<Vec<api::ComplianceDayCount>, String>>);
    let request = api::GetComplianceHistoryRequest {
        host_id,
        assignment,
        days,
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
            view! { <span class="muted small">"No compliance history yet."</span> }.into_any()
        }
        Some(Ok(days)) => {
            let known: u32 = days.iter().map(|d| d.good + d.bad).sum();
            let good: u32 = days.iter().map(|d| d.good).sum();
            let bars = days
                .into_iter()
                .map(|d| {
                    let total = d.good + d.bad;
                    let (class, height) = if total == 0 {
                        ("trend-bar none", 4.0)
                    } else if d.bad == 0 {
                        ("trend-bar good", 24.0)
                    } else {
                        ("trend-bar bad", 6.0 + 18.0 * f64::from(d.bad) / f64::from(total))
                    };
                    let title = format!("{}: {} compliant, {} not", d.day, d.good, d.bad);
                    view! { <span class=class title=title style=format!("height:{height}px")></span> }
                })
                .collect::<Vec<_>>();
            view! {
                <div class="trend">
                    <div class="trend-bars">{bars}</div>
                    <span class="muted small">{format!("{:.0} % of known days compliant", f64::from(good) * 100.0 / f64::from(known.max(1)))}</span>
                </div>
            }
            .into_any()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignments_are_references() {
        assert_eq!(
            assignments_of(" git/web, ui/db ,").unwrap(),
            ["git/web", "ui/db"]
        );
        assert!(assignments_of("web").is_err());
    }
}
