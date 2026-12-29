//! Desired states and assignments of the catalog (D11, D23), and the
//! explorer of a host's effective desired state (host page and map's right
//! panel).

use std::collections::BTreeSet;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::Value;

use crate::Session;
use crate::client::api;
use crate::client::{authed, client, command_id, format_ms};
use crate::live::{LastRun, failure_reason, finished_mark, report_label, static_lines};
use crate::pages::spawn_scoped;

/// A desired state to display: a final state (D27) with the blame of
/// each attribute and the suspected conflicts.
#[derive(Clone, PartialEq, Default)]
pub struct StateEntry {
    pub reference: String,
    pub revision: String,
    /// The `DesiredState`'s attributes (regent-sdk serde JSON).
    pub attributes: Vec<Value>,
    /// The desired state each attribute comes from.
    pub origins: Vec<String>,
    /// The earlier states each attribute overrides (same Name), oldest
    /// first.
    pub overrides: Vec<Vec<String>>,
    /// The assignment each attribute comes from (D29; empty for a stack
    /// composed alone).
    pub assignments: Vec<String>,
    /// Later assignments declaring the same attribute, applied once (D29).
    pub also_in: Vec<Vec<String>>,
    /// Suspected conflicts: message, positions of the attributes involved.
    pub warnings: Vec<(String, Vec<usize>)>,
}

impl StateEntry {
    /// From the parts of a `GetEffectiveState` / `ComposeStates` reply.
    pub fn composed(
        state_json: &str,
        revision: &str,
        blame: &[api::AttributeBlame],
        warnings: &[api::CompositionWarning],
    ) -> Option<Self> {
        if state_json.is_empty() {
            return None;
        }
        let value: Value = serde_json::from_str(state_json).ok()?;
        Some(Self {
            reference: String::new(),
            revision: revision.to_string(),
            attributes: value["Attributes"].as_array().cloned().unwrap_or_default(),
            origins: blame.iter().map(|b| b.origin.clone()).collect(),
            overrides: blame.iter().map(|b| b.overrides.clone()).collect(),
            assignments: blame.iter().map(|b| b.assignment.clone()).collect(),
            also_in: blame.iter().map(|b| b.also_in.clone()).collect(),
            warnings: warnings
                .iter()
                .map(|w| {
                    (
                        w.message.clone(),
                        w.attributes.iter().map(|&i| i as usize).collect(),
                    )
                })
                .collect(),
        })
    }
}

/// An assignment of the catalog (D23, D27, D29): the hosts its label
/// selector matches + a stack of desired states (base first, last wins).
#[derive(Clone, Debug, PartialEq)]
pub struct AssignmentEntry {
    /// `{source_id}/{name}`
    pub reference: String,
    pub source_id: String,
    pub name: String,
    pub desired_states: Vec<String>,
    /// The hosts it runs (its own reference, D29).
    pub selector: api::HostSelector,
    /// Its label selector, as text.
    pub hosts: String,
    pub priority: i32,
    pub revision: String,
}

impl AssignmentEntry {
    pub fn from_catalog(entry: &api::CatalogEntry) -> Option<Self> {
        let item: Value = serde_json::from_str(&entry.item_json).ok()?;
        if item["type"] != "assignment" {
            return None;
        }
        let source_id = item["source_id"].as_str()?.to_string();
        let name = item["name"].as_str()?.to_string();
        let reference = format!("{source_id}/{name}");
        Some(Self {
            selector: api::HostSelector {
                assignments: vec![reference.clone()],
                ..Default::default()
            },
            reference,
            source_id,
            name,
            desired_states: stack_of(&item),
            hosts: item["selector"].as_str().unwrap_or_default().to_string(),
            priority: item["priority"].as_i64().unwrap_or(0) as i32,
            revision: item["revision"].as_str().unwrap_or_default().to_string(),
        })
    }
}

/// The desired states of an assignment item, base first (D27; a document
/// written before it has one `desired_state`).
pub fn stack_of(item: &Value) -> Vec<String> {
    match item["desired_states"].as_array() {
        Some(list) if !list.is_empty() => list
            .iter()
            .filter_map(|s| s.as_str().map(str::to_string))
            .collect(),
        _ => item["desired_state"]
            .as_str()
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
    }
}

pub fn describe_selector(selector: &api::HostSelector) -> String {
    let mut parts = Vec::new();
    if !selector.hosts.is_empty() {
        parts.push(format!("hosts {}", selector.hosts.join(", ")));
    }
    if !selector.assignments.is_empty() {
        parts.push(format!("assignments {}", selector.assignments.join(", ")));
    }
    if !selector.selector.is_empty() {
        parts.push(format!("hosts {}", selector.selector));
    }
    if !selector.labels.is_empty() {
        let mut labels: Vec<String> = selector
            .labels
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        labels.sort();
        parts.push(format!("labels {}", labels.join(", ")));
    }
    parts.join(" · ")
}

/// What a map group stands for: the hosts its Assess / Apply run on.
#[derive(Clone, Debug, PartialEq)]
pub enum GroupTarget {
    /// An assignment (D23) and its host selector.
    Assignment(String, api::HostSelector),
}

impl GroupTarget {
    pub fn selector(&self) -> api::HostSelector {
        match self {
            GroupTarget::Assignment(_, selector) => selector.clone(),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            GroupTarget::Assignment(reference, _) => format!("assignment {reference}"),
        }
    }
}

pub fn job_label(job: i32) -> &'static str {
    if job == api::Mode::Apply as i32 {
        "Apply"
    } else {
        "Assess"
    }
}

/// D63: the runbook remediating an attribute (`Remediate: !Runbook`), or
/// its liveness' (`OnFailure: !Runbook`).
pub fn runbook_of(attribute: &Value) -> Option<String> {
    let remediate = attribute["Remediate"]["Runbook"]["Name"].as_str();
    let liveness = attribute["Detail"]
        .as_object()
        .and_then(|detail| detail.values().next())
        .and_then(|inner| inner["Liveness"]["OnFailure"]["Runbook"]["Name"].as_str());
    remediate.or(liveness).map(str::to_string)
}

/// D63: how an Apply treats an attribute beyond its built-in remediation,
/// in words (empty when it is all defaults).
pub fn remediation_notes(attribute: &Value) -> Vec<String> {
    let mut notes = Vec::new();
    if let Some(runbook) = runbook_of(attribute) {
        notes.push(format!("remediated by runbook {runbook}"));
    }
    match attribute["RemediationLimit"].as_u64() {
        Some(0) => notes.push("no remediation limit".to_string()),
        Some(limit) => notes.push(format!("remediation limit: {limit}")),
        None => {}
    }
    if attribute["Recheck"].as_bool() == Some(false) {
        notes.push("no re-check after remediation".to_string());
    }
    let inner = attribute["Detail"]
        .as_object()
        .and_then(|detail| detail.values().next())
        .cloned()
        .unwrap_or(Value::Null);
    for (key, verb) in [("RestartOn", "restarted"), ("ReloadOn", "reloaded")] {
        let names: Vec<&str> = inner[key]
            .as_array()
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !names.is_empty() {
            notes.push(format!("{verb} when {} is remediated", names.join(" or ")));
        }
    }
    if let Some(liveness) = inner["Liveness"].as_object() {
        notes.push(liveness_text(liveness));
    }
    if let Some(retries) = attribute["Retries"].as_u64().filter(|r| *r > 0) {
        let delay = attribute["Delay"]
            .as_str()
            .map(|d| format!(", {d} apart"))
            .unwrap_or_default();
        notes.push(format!("{retries} retries{delay}"));
    }
    notes
}

/// D63: a `Liveness` in words: which probes must answer, and what follows
/// a failure.
fn liveness_text(liveness: &serde_json::Map<String, Value>) -> String {
    let count = |key: &str| {
        liveness
            .get(key)
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    };
    let probes = if count("AllOf") > 0 {
        format!("all of {} probes", count("AllOf"))
    } else if count("Of") > 0 {
        let min = liveness
            .get("MinSuccess")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        format!("{min} of {} probes", count("Of"))
    } else {
        format!("any of {} probes", count("AnyOf"))
    };
    let on_failure = match liveness.get("OnFailure") {
        Some(Value::String(action)) => action.to_lowercase(),
        Some(Value::Object(action)) => match action.get("Runbook") {
            Some(runbook) => format!("runbook {}", runbook["Name"].as_str().unwrap_or_default()),
            None => action
                .keys()
                .next()
                .cloned()
                .unwrap_or_default()
                .to_lowercase(),
        },
        _ => "restart".to_string(),
    };
    let timeout = liveness
        .get("Timeout")
        .and_then(Value::as_str)
        .map(|t| format!(" within {t}"))
        .unwrap_or_default();
    format!("liveness: {probes}{timeout}, else {on_failure}")
}

/// Attribute type (the `Detail` variant) and its user-defined name.
pub fn attribute_title(attribute: &Value) -> (String, Option<String>) {
    let detail = &attribute["Detail"];
    let kind = match detail {
        Value::Object(map) => map.keys().next().cloned(),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
    .unwrap_or_else(|| "Attribute".into());
    let name = attribute["Name"]
        .as_str()
        .filter(|n| !n.trim().is_empty())
        .map(str::to_string);
    (kind, name)
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some("~".into()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if s.is_empty() => Some("\"\"".into()),
        Value::String(s) if !s.contains('\n') => Some(s.clone()),
        Value::Array(a) if a.is_empty() => Some("[]".into()),
        Value::Object(o) if o.is_empty() => Some("{}".into()),
        _ => None,
    }
}

/// YAML-like rendering of a JSON value (read-only display, nulls skipped).
pub fn yamlish(value: &Value) -> String {
    fn walk(value: &Value, indent: usize, out: &mut String) {
        let pad = " ".repeat(indent);
        match value {
            Value::Object(map) => {
                for (key, item) in map.iter().filter(|(_, v)| !v.is_null()) {
                    entry(&format!("{pad}{key}:"), item, indent, out);
                }
            }
            Value::Array(items) => {
                for item in items {
                    entry(&format!("{pad}-"), item, indent, out);
                }
            }
            other => {
                out.push_str(&pad);
                out.push_str(&scalar(other).unwrap_or_default());
                out.push('\n');
            }
        }
    }
    fn entry(head: &str, item: &Value, indent: usize, out: &mut String) {
        out.push_str(head);
        if let Some(s) = scalar(item) {
            out.push(' ');
            out.push_str(&s);
            out.push('\n');
        } else if let Value::String(s) = item {
            out.push_str(" |\n");
            for line in s.lines() {
                out.push_str(&" ".repeat(indent + 2));
                out.push_str(line);
                out.push('\n');
            }
        } else {
            out.push('\n');
            walk(item, indent + 2, out);
        }
    }
    let mut out = String::new();
    walk(value, 0, &mut out);
    out
}

/// Assess or Apply a host now, against every assignment selecting it.
pub fn run_host(session: Session, host_id: String, mode: api::Mode) {
    if mode != api::Mode::Apply {
        return send_run(session, host_id, mode);
    }
    let ask = crate::ux::Ask::danger(
        format!("Apply {host_id}?"),
        "Apply changes this host to match its assignments.",
        "Apply",
    );
    crate::ux::confirm_then(ask, move || send_run(session, host_id, mode));
}

fn send_run(session: Session, host_id: String, mode: api::Mode) {
    spawn_local(async move {
        let label = job_label(mode as i32);
        let request = api::RunNowRequest {
            command_id: command_id("run"),
            selector: Some(api::HostSelector {
                hosts: vec![host_id.clone()],
                ..Default::default()
            }),
            mode: mode as i32,
            pool: String::new(),
            ad_hoc_yaml: String::new(),
            confirm_concurrent: false,
            confirm_paused: false,
            reason: String::new(),
            waves: None,
            runbook: None,
        };
        match crate::team::run_now(session, request).await {
            Ok(_) => crate::ux::toast(format!("{label} of {host_id} accepted")),
            Err(status) => {
                session.check(&status);
                crate::ux::toast_error(format!("{label} refused: {}", status.message()));
            }
        }
    });
}

/// A host's effective desired state (D23, D27): its assignment and the
/// stack of desired states (base first), Assess / Apply now with it, and
/// its attributes with the state each one comes from.
#[component]
pub fn HostStateExplorer(
    #[prop(into)] host: Signal<Option<api::HostSummary>>,
    /// Colour the attributes with the host's last finished job (its log).
    #[prop(optional)]
    with_last_run: bool,
    /// Without the Assess / Apply buttons: the page has its own.
    #[prop(optional)]
    without_actions: bool,
) -> impl IntoView {
    let session = expect_context::<Session>();
    // reload when the host or its effective state changes
    let key = Memo::new(move |_| {
        host.with(|h| {
            h.as_ref().map(|h| {
                (
                    h.host_id.clone(),
                    h.effective_revision.clone(),
                    h.assignments.clone(),
                )
            })
        })
    });
    let effective = RwSignal::new(None::<api::GetEffectiveStateResponse>);
    let load_error = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        let Some((host_id, _, _)) = key.get() else {
            effective.set(None);
            return;
        };
        spawn_scoped(async move {
            let request = api::GetEffectiveStateRequest { host_id };
            match client()
                .get_effective_state(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let _ = effective.try_set(Some(response.into_inner()));
                    let _ = load_error.try_set(None);
                }
                Err(status) => {
                    session.check(&status);
                    let _ = load_error.try_set(Some(status.message().to_string()));
                }
            }
        });
    });
    let state = Signal::derive(move || {
        effective.with(|e| {
            let e = e.as_ref()?;
            StateEntry::composed(&e.state_json, &e.revision, &e.blame, &e.warnings)
        })
    });
    // the last finished job (D24 log), reloaded when another one finishes
    let last_job = Memo::new(move |_| {
        host.with(|h| {
            h.as_ref()
                .filter(|h| with_last_run && !h.last_job.is_empty())
                .map(|h| (h.last_job.clone(), h.last_job_month.clone(), h.state_at))
        })
    });
    // None: loading or no job; Some(Err): a note instead of colours
    let last_run = RwSignal::new(None::<Result<LastRun, String>>);
    Effect::new(move |_| {
        let Some((job_id, month, at)) = last_job.get() else {
            last_run.set(None);
            return;
        };
        spawn_scoped(async move {
            let request = api::GetRunLogRequest { job_id, month };
            let result = match client()
                .get_run_log(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let log = response.into_inner();
                    let job = log.entries.first().map(|e| e.mode).unwrap_or_default();
                    if log.found {
                        Ok(LastRun::from_log(job, at, &log))
                    } else {
                        Err("The last job kept no log: results per attribute unknown.".to_string())
                    }
                }
                Err(status) => {
                    session.check(&status);
                    Err(status.message().to_string())
                }
            };
            let _ = last_run.try_set(Some(result));
        });
    });
    let run_ok = Signal::derive(move || {
        last_run.with(|r| r.as_ref().and_then(|r| r.as_ref().ok()).cloned())
    });
    let last_head = move || {
        if !with_last_run {
            return None;
        }
        let compliance = host.with(|h| h.as_ref().map(|h| h.compliance.clone()));
        Some(match (last_job.get(), last_run.get()) {
            (None, _) => view! { <p class="muted">"No finished job"</p> }.into_any(),
            (Some(_), None) => view! { <p class="muted">"Loading the last job…"</p> }.into_any(),
            (Some(_), Some(Err(note))) => view! { <p class="muted">{note}</p> }.into_any(),
            (Some(_), Some(Ok(run))) => view! {
                <div class="live-head">
                    {finished_mark()}
                    <b>{job_label(run.job)}</b>
                    {compliance.map(crate::pages::badge)}
                    <span class="muted">{format!("finished {}", format_ms(run.finished_at))}</span>
                </div>
                {run.warnings.iter().map(|w| view! { <p class="warn">{w.clone()}</p> }).collect::<Vec<_>>()}
                {(!run.general.is_empty()).then(|| static_lines(&run.general))}
                {(!run.steps.is_empty()).then(|| static_lines(&run.steps))}
            }.into_any(),
        })
    };
    // D33: an Ansible host: one run per assignment
    let ansible =
        move || effective.with(|e| e.as_ref().map(|e| e.ansible.clone()).unwrap_or_default());
    let runnable = move || state.with(Option::is_some) || !ansible().is_empty();
    let run = move |mode: api::Mode| {
        if let Some((host_id, _, _)) = key.get_untracked() {
            run_host(session, host_id, mode);
        }
    };
    // D29: every assignment selecting the host, in order, with its stack
    let layers = move || {
        effective.with(|e| {
            let Some(e) = e.as_ref() else {
                return Vec::new();
            };
            let mut groups: Vec<(String, i32, Vec<String>)> = Vec::new();
            for l in &e.layers {
                match groups.last_mut() {
                    Some((a, _, states)) if *a == l.assignment => states.push(l.desired_state.clone()),
                    _ => groups.push((l.assignment.clone(), l.priority, vec![l.desired_state.clone()])),
                }
            }
            groups
                .into_iter()
                .map(|(assignment, priority, states)| view! {
                    <li><b>{crate::links::assignment(&assignment)}</b> <span class="muted small">{format!(" priority {priority}")}</span>
                        ": " {crate::links::joined(&states, " → ", crate::links::state)}</li>
                })
                .collect::<Vec<_>>()
        })
    };
    let unassigned = move || effective.with(|e| e.as_ref().is_some_and(|e| e.layers.is_empty()));
    let error = move || {
        effective.with(|e| {
            e.as_ref()
                .map(|e| e.error.clone())
                .filter(|e| !e.is_empty())
        })
    };

    view! {
        {(!without_actions).then(|| view! {
            <div class="toolbar">
                <button disabled=move || !runnable() on:click=move |_| run(api::Mode::Assess)>"Assess"</button>
                <button class="primary apply" disabled=move || !runnable() on:click=move |_| run(api::Mode::Apply)>{move || session.apply_label()}</button>
            </div>
        })}
        {move || load_error.get().map(|e| view! { <p class="error">{e}</p> })}
        <Show when=move || unassigned() && error().is_none()>
            <p class="muted">"No assignment selects this host"</p>
        </Show>
        <ol class="layers" title="In the order they are applied">{layers}</ol>
        {move || error().map(|e| view! { <p class="error">{e}</p> })}
        {last_head}
        <Show when=move || state.with(Option::is_some)>
            <DesiredStateView state=state last_run=run_ok />
        </Show>
        {move || ansible().into_iter().map(|composition| view! { <AnsibleView composition /> }).collect::<Vec<_>>()}
        {move || waived_view(effective.with(|e| e.as_ref().map(|e| e.waived.clone()).unwrap_or_default()))}
    }
}

/// D49: the rules the host's assignments leave out, with their reasons.
fn waived_view(waived: Vec<api::WaivedRule>) -> Option<impl IntoView> {
    (!waived.is_empty()).then(|| {
        let rows = waived
            .into_iter()
            .map(|w| {
                let from = if w.origin.is_empty() {
                    view! { <span class="warn" title="This exception leaves nothing out">"no such attribute"</span> }.into_any()
                } else {
                    view! { <span class="muted small">"from " {crate::links::state(&w.origin)}</span> }.into_any()
                };
                view! {
                    <tr><td><code>{w.rule}</code> " " <span class="badge muted">"left out"</span></td>
                        <td>{w.reason}</td><td class="small">{crate::links::assignment(&w.assignment)}</td><td>{from}</td></tr>
                }
            })
            .collect::<Vec<_>>();
        view! {
            <h4 title="Excluded by their assignment: neither assessed nor applied on this host">"Exceptions"</h4>
            <table class="vars"><thead><tr><th>"Rule"</th><th>"Reason"</th><th>"Assignment"</th><th></th></tr></thead>
                <tbody>{rows}</tbody></table>
        }
    })
}

/// D33: the final state of an Ansible stack: its roles in run order and its
/// merged vars, each with the desired state it comes from.
#[component]
pub fn AnsibleView(composition: api::AnsibleComposition) -> impl IntoView {
    let vars: serde_json::Map<String, Value> =
        serde_json::from_str(&composition.vars_json).unwrap_or_default();
    let blame_text = |blame: Option<&api::AttributeBlame>| {
        blame
            .map(|b| {
                let over = (!b.overrides.is_empty()).then(|| {
                    view! { ", overriding " {crate::links::joined(&b.overrides, ", ", crate::links::state)} }
                });
                view! { "from " {crate::links::state(&b.origin)} {over} }
            })
    };
    let roles = composition
        .roles
        .iter()
        .map(|role| {
            let from = blame_text(role.blame.as_ref());
            view! { <li><code>{role.role.clone()}</code> " " <span class="muted small">{from}</span></li> }
        })
        .collect::<Vec<_>>();
    let rows = vars
        .iter()
        .map(|(key, value)| {
            let from = blame_text(composition.var_blame.get(key));
            let shown = match value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            view! {
                <tr><td><code>{key.clone()}</code></td><td><code>{crate::map::truncate(&shown, 200)}</code></td>
                    <td class="muted small">{from}</td></tr>
            }
        })
        .collect::<Vec<_>>();
    let warnings = composition
        .warnings
        .iter()
        .map(|w| view! { <p class="warn">{w.message.clone()}</p> })
        .collect::<Vec<_>>();
    let title = if composition.assignment.is_empty() {
        "Ansible".into_any()
    } else {
        view! { "Ansible run of " {crate::links::assignment(&composition.assignment)} }.into_any()
    };
    let no_vars = rows.is_empty();
    view! {
        <div class="ansible-state">
            <h4>{crate::pages::engine_badge("ansible")} " " {title}
                <span class="muted small">" · roles from " {crate::links::source(&composition.content)}</span></h4>
            {warnings}
            <ol class="roles" title="Roles, in run order">{roles}</ol>
            {if no_vars {
                view! { <p class="muted small">"No vars."</p> }.into_any()
            } else {
                view! {
                    <table class="vars"><thead><tr><th>"Var"</th><th>"Value"</th><th>"Set by"</th></tr></thead>
                        <tbody>{rows}</tbody></table>
                }.into_any()
            }}
        </div>
    }
}

/// The attributes of a desired state, one folded row each.
#[component]
pub fn DesiredStateView(
    #[prop(into)] state: Signal<Option<StateEntry>>,
    /// The host's last finished job: each attribute is coloured with its
    /// report there and shows its lines when unfolded.
    #[prop(optional, into)]
    last_run: Option<Signal<Option<LastRun>>>,
) -> impl IntoView {
    // positions of the unfolded attributes
    let expanded = RwSignal::new(BTreeSet::<usize>::new());
    move || match state.get() {
        None => view! { <p class="muted">"No desired state"</p> }.into_any(),
        Some(entry) => {
            let count = entry.attributes.len();
            let rows = entry
                .attributes
                .iter()
                .enumerate()
                .map(|(i, attribute)| {
                    let origin = entry.origins.get(i).cloned();
                    let overrides = entry.overrides.get(i).cloned().unwrap_or_default();
                    let from = entry.assignments.get(i).cloned().filter(|a| !a.is_empty());
                    let also_in = entry.also_in.get(i).cloned().unwrap_or_default();
                    let warned: Vec<String> = entry
                        .warnings
                        .iter()
                        .filter(|(_, at)| at.contains(&i))
                        .map(|(m, _)| m.clone())
                        .collect();
                    let (kind, name) = attribute_title(attribute);
                    let ran = last_run.and_then(|run| {
                        run.with(|run| {
                            run.as_ref()
                                .and_then(|run| run.attribute(i, name.as_deref().unwrap_or(&kind)))
                        })
                    });
                    let runbook = runbook_of(attribute);
                    let class = ran
                        .as_ref()
                        .map(|(report, _)| format!("run-{report}"))
                        .unwrap_or_default();
                    let detail = match &attribute["Detail"] {
                        Value::Object(map) if map.len() == 1 => {
                            map.values().next().cloned().unwrap_or_default()
                        }
                        other => other.clone(),
                    };
                    let mut extra = Vec::new();
                    if let Some(privilege) = scalar(&attribute["Become"])
                        .or_else(|| serde_json::to_string(&attribute["Become"]).ok())
                    {
                        extra.push(format!("privilege: {privilege}"));
                    }
                    if let Some(timeout) = attribute["Timeout"].as_str() {
                        extra.push(format!("timeout: {timeout}"));
                    }
                    extra.extend(remediation_notes(attribute));
                    let pill = ran.as_ref().map(|(report, _)| view! {
                        <span class=format!("run-pill run-{report}") title="Report in the last job">{report_label(report)}</span>
                    });
                    let reason = ran.as_ref().and_then(|(_, lines)| failure_reason(lines)).map(|reason| {
                        let title = reason.clone();
                        view! { <code class="attr-reason" title=title>{reason}</code> }
                    });
                    let last = ran.map(|(report, lines)| view! {
                        <div class="attr-last-run">
                            <span class="muted">"Last job: "</span>
                            <span class=format!("run-pill run-{report}")>{report_label(report)}</span>
                            {(!lines.is_empty()).then(|| static_lines(&lines))}
                        </div>
                    });
                    view! {
                        <li class=class>
                            <details prop:open=move || expanded.with(|e| e.contains(&i))
                                on:toggle=move |ev| {
                                    let open = event_target::<web_sys::Element>(&ev).has_attribute("open");
                                    if expanded.with_untracked(|e| e.contains(&i)) != open {
                                        expanded.update(|e| {
                                            if open { e.insert(i); } else { e.remove(&i); }
                                        });
                                    }
                                }>
                                <summary>
                                    <span class="index">{i + 1}</span>
                                    {runbook.map(|name| view! { <span class="step-kind" title="Remediated by this runbook">"runbook " {crate::links::runbook(&name)}</span> })}
                                    <span class="attr-type">{kind}</span>
                                    <span class="attr-name">{name.unwrap_or_default()}</span>
                                    {reason}
                                    {pill}
                                    {(!warned.is_empty()).then(|| view! { <span class="attr-warning" title=warned.join("\n")>"⚠"</span> })}
                                    {origin.map(|o| {
                                        let title = match &from {
                                            Some(a) => format!("Desired state this attribute comes from, in assignment {a}"),
                                            None => "Desired state this attribute comes from".to_string(),
                                        };
                                        view! { <span class="attr-origin" title=title>{crate::links::state(&o)}</span> }
                                    })}
                                    {(!also_in.is_empty()).then(|| view! {
                                        <span class="attr-overrides" title="Later assignments declaring the same attribute (same content): it is applied once">
                                            "also in " {crate::links::joined(&also_in, ", ", crate::links::assignment)}
                                        </span>
                                    })}
                                    {(!overrides.is_empty()).then(|| view! {
                                        <span class="attr-overrides" title="Earlier desired states whose attribute of the same Name this one replaces">
                                            "overrides " {crate::links::joined(&overrides, ", ", crate::links::state)}
                                        </span>
                                    })}
                                </summary>
                                <div class="attr-body">
                                    <span class="muted">{extra.join(" · ")}</span>
                                    <crate::code::CodeView text=yamlish(&detail) language="yaml" />
                                    {last}
                                </div>
                            </details>
                        </li>
                    }
                })
                .collect::<Vec<_>>();
            let warnings = entry
                .warnings
                .iter()
                .map(|(message, at)| {
                    let positions: Vec<String> = at.iter().map(|i| format!("#{}", i + 1)).collect();
                    view! { <li title=format!("Attributes {}", positions.join(", "))>{message.clone()}</li> }
                })
                .collect::<Vec<_>>();
            let has_warnings = !warnings.is_empty();
            let all_expanded =
                Memo::new(move |_| expanded.with(|e| (0..count).all(|i| e.contains(&i))));
            let summary = if entry.revision.is_empty() {
                format!("{count} attributes")
            } else {
                format!("{count} attributes, revision {}", entry.revision)
            };
            view! {
                {has_warnings.then(|| view! { <ul class="composition-warnings">{warnings}</ul> })}
                <div class="toolbar">
                    <span class="muted">{summary}</span>
                    {(count > 0).then(|| view! {
                        <button class="small" on:click=move |_| expanded.set(
                            if all_expanded.get_untracked() { BTreeSet::new() } else { (0..count).collect() }
                        )>{move || if all_expanded.get() { "Collapse all" } else { "Expand all" }}</button>
                    })}
                </div>
                {if count == 0 {
                    view! { <p class="muted">"No attributes"</p> }.into_any()
                } else {
                    view! { <ul class="attributes">{rows}</ul> }.into_any()
                }}
            }
            .into_any()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remediation_notes_say_what_differs() {
        let hung = json!({"Name": "app answers", "Become": "None",
            "Detail": {"HttpCheck": {"Url": "http://localhost/health"}},
            "Remediate": {"Runbook": {"Name": "recycle"}},
            "RemediationLimit": 5, "Recheck": false, "Retries": 2, "Delay": "10s"});
        assert_eq!(runbook_of(&hung).as_deref(), Some("recycle"));
        assert_eq!(
            remediation_notes(&hung),
            [
                "remediated by runbook recycle",
                "remediation limit: 5",
                "no re-check after remediation",
                "2 retries, 10s apart"
            ]
        );
        let pool = json!({"Detail": {"IisAppPool": {"Name": "app",
            "Liveness": {"OnFailure": {"Runbook": {"Name": "dump"}}}}}});
        assert_eq!(runbook_of(&pool).as_deref(), Some("dump"));
        assert!(remediation_notes(&json!({"Detail": {"Debug": {}}})).is_empty());
        let nginx = json!({"Detail": {"Service": {"Name": "nginx", "Enabled": true,
            "RestartOn": ["nginx-config"], "ReloadOn": ["vhosts", "certs"],
            "Liveness": {"AnyOf": [{"Http": {"Url": "http://localhost"}}], "Timeout": "30s"}}}});
        assert_eq!(
            remediation_notes(&nginx),
            [
                "restarted when nginx-config is remediated",
                "reloaded when vhosts or certs is remediated",
                "liveness: any of 1 probes within 30s, else restart"
            ]
        );
        let app = json!({"Detail": {"IisAppPool": {"Name": "app", "Liveness": {
            "Of": [{}, {}, {}], "MinSuccess": 1, "OnFailure": {"Runbook": {"Name": "dump"}}}}}});
        assert_eq!(
            remediation_notes(&app),
            [
                "remediated by runbook dump",
                "liveness: 1 of 3 probes, else runbook dump"
            ]
        );
    }
    use serde_json::json;

    #[test]
    fn titles() {
        let attribute = json!({"Name": "nginx", "Become": "None",
            "Detail": {"Apt": {"Package": "nginx", "State": "Present"}}, "Timeout": null});
        assert_eq!(
            attribute_title(&attribute),
            ("Apt".to_string(), Some("nginx".to_string()))
        );
        assert_eq!(
            attribute_title(&json!({"Name": null, "Detail": {"Ping": {}}})),
            ("Ping".to_string(), None)
        );
    }

    #[test]
    fn yaml_like() {
        let value = json!({"Package": "nginx", "Opt": null, "List": ["a", {"K": 1}],
            "Text": "l1\nl2", "Empty": []});
        assert_eq!(
            yamlish(&value),
            // in the document's order (serde_json's preserve_order)
            "Package: nginx\nList:\n  - a\n  -\n    K: 1\nText: |\n  l1\n  l2\nEmpty: []\n"
        );
    }
}
