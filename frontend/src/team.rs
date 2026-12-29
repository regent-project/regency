//! D38: collaborative teamwork in the web client: the activity stream
//! (Activity page, masthead presence), Apply approvals during a change
//! freeze, comments on hosts / jobs / assignments, saved views and
//! notification subscriptions. Also `run_now`, the one way pages start a
//! run: it asks before an Apply concurrent with someone else's and says
//! when an Apply waits for approval.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::Session;
use crate::client::{api, authed, client, command_id};
use crate::icons::Icon;
use crate::pages::{next_batch, spawn_scoped};
use crate::ux;

const RETRY_MS: u64 = 5_000;
const APPROVALS_POLL: Duration = Duration::from_secs(30);
/// api's prefix of a refused concurrent Apply.
const CONCURRENT_PREFIX: &str = "concurrent apply: ";
/// D45: api's prefix of a refused Apply on paused hosts.
const PAUSED_PREFIX: &str = "host paused: ";

/// `User::"alice"` → `alice`; other principals with their kind.
pub fn who(principal: &str) -> String {
    match principal.split_once("::") {
        Some(("User", name)) => name.trim_matches('"').to_string(),
        Some((kind, name)) => format!("{} ({kind})", name.trim_matches('"')),
        None => principal.to_string(),
    }
}

/// The styled confirmation as a future: `true` if confirmed.
pub async fn confirm(ask: ux::Ask) -> bool {
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    ux::confirm_then(ask, move || {
        let _ = tx.send(());
    });
    rx.await.is_ok()
}

/// Start a run. An Apply on hosts where someone else's Apply is in
/// progress, or on paused hosts (D45), is confirmed first; during a change freeze the answer says the
/// Apply waits for approval (a toast says so too).
pub async fn run_now(
    session: Session,
    mut request: api::RunNowRequest,
) -> Result<tonic::Response<api::Accepted>, tonic::Status> {
    let mut answer = client()
        .run_now(authed(request.clone(), &session.token()))
        .await;
    // each confirmation once: concurrent Applies, paused hosts (D45)
    for _ in 0..2 {
        let Err(status) = &answer else { break };
        if status.code() != tonic::Code::FailedPrecondition {
            break;
        }
        let ask = if let Some(who) = status.message().strip_prefix(CONCURRENT_PREFIX)
            && !request.confirm_concurrent
        {
            request.confirm_concurrent = true;
            ux::Ask::danger(
                "Another Apply is in progress",
                format!("Apply already in progress on: {who}. Apply anyway?"),
                "Apply anyway",
            )
        } else if let Some(hosts) = status.message().strip_prefix(PAUSED_PREFIX)
            && !request.confirm_paused
        {
            request.confirm_paused = true;
            ux::Ask::danger(
                "Apply is paused on some hosts",
                format!(
                    "Paused: {hosts}. Someone paused Apply there (e.g. an emergency fix). Apply on them anyway?"
                ),
                "Apply anyway",
            )
        } else {
            break;
        };
        if !confirm(ask).await {
            return Err(tonic::Status::cancelled("not confirmed"));
        }
        answer = client()
            .run_now(authed(request.clone(), &session.token()))
            .await;
    }
    if let Ok(response) = &answer
        && response.get_ref().pending_approval
    {
        ux::toast("Your Apply waits for someone's approval (Activity → Approvals)");
        if let Some(team) = use_context::<Team>() {
            load_approvals(session, team);
        }
    }
    if let Err(status) = &answer
        && ux::ticket_required(status)
    {
        ux::toast_error(
            "This change needs a ticket: set it with “+ Ticket” at the top, then try again",
        );
    }
    answer
}

// ---------------------------------------------------------------- context

#[derive(Clone, Copy)]
pub struct Team {
    pub activity: RwSignal<BTreeMap<String, api::ActivityEntry>>,
    /// The activity stream is readable (Cedar `activity.read`).
    pub allowed: RwSignal<bool>,
    pub approvals: RwSignal<Vec<api::Approval>>,
    pub freeze: RwSignal<Option<api::ChangeFreeze>>,
    /// Comments on hosts, by host id (oldest first): the map's badges and
    /// hover tips, the Hosts table.
    pub notes: RwSignal<HashMap<String, Vec<api::Comment>>>,
}

impl Team {
    pub fn new() -> Self {
        Self {
            activity: RwSignal::new(BTreeMap::new()),
            allowed: RwSignal::new(true),
            approvals: RwSignal::new(Vec::new()),
            freeze: RwSignal::new(None),
            notes: RwSignal::new(HashMap::new()),
        }
    }
}

pub fn load_approvals(session: Session, team: Team) {
    spawn_local(async move {
        let request = api::ListApprovalsRequest {
            include_closed: true,
        };
        match client()
            .list_approvals(authed(request, &session.token()))
            .await
        {
            Ok(response) => {
                let response = response.into_inner();
                let _ = team.approvals.try_set(response.approvals);
                let _ = team.freeze.try_set(response.freeze.filter(|f| f.active));
            }
            Err(status) => session.check(&status),
        }
    });
}

/// Every readable comment on a host, into `team.notes`.
pub fn load_notes(session: Session, team: Team) {
    spawn_local(async move {
        let request = api::ListCommentsRequest {
            targets: Vec::new(),
            target_prefix: "host:".to_string(),
        };
        match client()
            .list_comments(authed(request, &session.token()))
            .await
        {
            Ok(response) => {
                let mut notes: HashMap<String, Vec<api::Comment>> = HashMap::new();
                for comment in response.into_inner().comments {
                    if let Some(host) = comment.target.strip_prefix("host:") {
                        notes.entry(host.to_string()).or_default().push(comment);
                    }
                }
                if team.notes.with_untracked(|n| *n != notes) {
                    let _ = team.notes.try_set(notes);
                }
            }
            Err(status) => session.check(&status),
        }
    });
}

/// Follows the activity stream and the approvals while mounted.
#[component]
pub fn TeamRunner() -> impl IntoView {
    let session = expect_context::<Session>();
    let team = expect_context::<Team>();
    let generation = RwSignal::new(0u32);
    load_approvals(session, team);
    load_notes(session, team);
    if let Ok(handle) = set_interval_with_handle(
        move || {
            load_approvals(session, team);
            load_notes(session, team);
        },
        APPROVALS_POLL,
    ) {
        on_cleanup(move || handle.clear());
    }
    // someone commented (the activity stream says so): read the notes again
    let comment_events = Memo::new(move |_| {
        team.activity.with(|a| {
            a.values()
                .filter(|e| e.action.starts_with("comment."))
                .map(|e| e.id.clone())
                .max()
        })
    });
    Effect::new(move |previous: Option<Option<String>>| {
        let latest = comment_events.get();
        if previous.is_some_and(|p| p != latest) {
            // the entry is published before recorder writes the comment
            set_timeout(
                move || load_notes(session, team),
                Duration::from_millis(1000),
            );
        }
        latest
    });
    move || {
        generation.track();
        untrack(|| {
            spawn_scoped(async move {
                let request = api::WatchActivityRequest { since_hours: 24 };
                let mut stream = match client()
                    .watch_activity(authed(request, &session.token()))
                    .await
                {
                    Ok(response) => response.into_inner(),
                    Err(status) => {
                        session.check(&status);
                        if status.code() == tonic::Code::PermissionDenied {
                            let _ = team.allowed.try_set(false);
                        } else {
                            retry(generation);
                        }
                        return;
                    }
                };
                let _ = team.activity.try_set(BTreeMap::new());
                loop {
                    let (batch, end) = next_batch(&mut stream).await;
                    let entries: Vec<api::ActivityEntry> = batch
                        .into_iter()
                        .filter_map(|m| match m.event {
                            Some(api::activity_event::Event::Upsert(entry)) => Some(entry),
                            _ => None,
                        })
                        .collect();
                    if !entries.is_empty() {
                        let _ = team.activity.try_update(|map| {
                            for entry in entries {
                                map.insert(entry.id.clone(), entry);
                            }
                            // the last day only
                            let horizon = crate::clock::now() as i64 - 24 * 3_600_000;
                            map.retain(|_, e| e.at >= horizon);
                        });
                    }
                    if let Some(end) = end {
                        if let Err(status) = end {
                            session.check(&status);
                        }
                        retry(generation);
                        return;
                    }
                }
            });
        });
    }
}

fn retry(generation: RwSignal<u32>) {
    set_timeout(
        move || {
            let _ = generation.try_update(|g| *g += 1);
        },
        Duration::from_millis(RETRY_MS),
    );
}

fn mode_label(mode: i32) -> &'static str {
    if mode == api::Mode::Apply as i32 {
        "Apply"
    } else if mode == api::Mode::Assess as i32 {
        "Assess"
    } else {
        ""
    }
}

/// "ran Apply on assignments web", "commented on host web-01"…
fn what(entry: &api::ActivityEntry) -> String {
    let target = entry.target.as_str();
    match entry.action.as_str() {
        "run" => {
            let on = target
                .split_once(": ")
                .map(|(_, rest)| rest)
                .unwrap_or(target);
            match mode_label(entry.mode) {
                "" if target.starts_with("repl") => format!("REPL on {on}"),
                "" => format!("ad hoc run on {on}"),
                mode => format!("{mode} on {on}"),
            }
        }
        "approval.request" => format!("asked approval to {target}"),
        "approval.decide" => format!("decided on approval {target}"),
        "cancel" => format!("cancelled {target}"),
        "comment.upsert" => format!("commented on {}", target.replacen(':', " ", 1)),
        "comment.delete" => "deleted a comment".to_string(),
        "settings.set" => "changed the change freeze".to_string(),
        "schedule.upsert" => format!("saved schedule {target}"),
        "schedule.delete" => format!("deleted schedule {target}"),
        "catalog.upsert" => format!("saved {}", target.replacen(':', " ", 1)),
        "catalog.delete" => format!("deleted {}", target.replacen(':', " ", 1)),
        "host.delete" => format!("deleted host {target}"),
        "host.approve_cert" => format!("approved the certificate of {target}"),
        "source.refresh" => format!("refreshed source {target}"),
        other => format!("{other} {target}"),
    }
}

/// [`what`], what it names being links.
fn what_linked(entry: &api::ActivityEntry) -> AnyView {
    let target = entry.target.as_str();
    let text = what(entry);
    let linked = || crate::links::target(&entry.action, target);
    if entry.action == "run" {
        let on = target
            .split_once(": ")
            .map(|(_, rest)| rest)
            .unwrap_or(target);
        let (before, after) = match target.split_once(": ") {
            Some((what, _)) if what.starts_with("runbook ") => ("", crate::links::run(target)),
            _ => (
                text.strip_suffix(on).unwrap_or_default(),
                crate::links::selection(on).into_any(),
            ),
        };
        return view! { {before.to_string()} {after} }.into_any();
    }
    let shown = match entry.action.as_str() {
        "comment.upsert" | "catalog.upsert" | "catalog.delete" => target.replacen(':', " ", 1),
        _ => target.to_string(),
    };
    match text.strip_suffix(shown.as_str()) {
        Some(before) => view! { {before.to_string()} {linked()} }.into_any(),
        None => text.into_any(),
    }
}

fn progress(entry: &api::ActivityEntry) -> String {
    if entry.jobs.is_empty() {
        return String::new();
    }
    let total: u32 = entry.jobs.values().sum();
    let done: u32 = ["COMPLETED", "CANCELLED", "EXPIRED", "FAILED"]
        .iter()
        .filter_map(|s| entry.jobs.get(*s))
        .sum();
    let failed = entry.jobs.get("FAILED").copied().unwrap_or(0);
    if failed > 0 {
        format!("{done}/{total} jobs, {failed} failed")
    } else {
        format!("{done}/{total} jobs")
    }
}

/// Masthead: change freeze, runs in progress (who does what) and approvals
/// waiting for the user.
#[component]
pub fn Presence() -> impl IntoView {
    let team = expect_context::<Team>();
    let running = Memo::new(move |_| {
        team.activity.with(|a| {
            let mut list: Vec<api::ActivityEntry> =
                a.values().filter(|e| e.in_progress).cloned().collect();
            list.sort_by_key(|e| std::cmp::Reverse(e.at));
            list
        })
    });
    let to_decide = Memo::new(move |_| {
        team.approvals
            .with(|a| a.iter().filter(|a| a.can_decide).count())
    });
    view! {
        {move || team.freeze.get().map(|f| {
            let until = if f.until > 0 {
                format!(" until {}", crate::client::format_ms(f.until * 1000))
            } else {
                String::new()
            };
            view! {
                <a href="/approvals" class="presence freeze"
                    title=format!("Change freeze{until}: {} (by {}). Applies need someone's approval.", f.reason, who(&f.by))>
                    <Icon name="lock" />" Change freeze"
                </a>
            }
        })}
        <Show when=move || { to_decide.get() > 0 && crate::prefs::masthead_shows("approvals") }>
            <a href="/approvals" class="presence approvals" title="Applies waiting for your approval">
                {move || format!("{} to approve", to_decide.get())}
            </a>
        </Show>
        <Show when=move || !running.with(Vec::is_empty) && crate::prefs::masthead_shows("activity")>
            <a href="/activity" class="presence running">
                <span class="presence-dot"></span>
                <span class="presence-text">
                    {move || {
                        let list = running.get();
                        match list.as_slice() {
                            [one] => format!("{}: {}", who(&one.principal), what(one)),
                            many => format!("{} runs in progress", many.len()),
                        }
                    }}
                </span>
                <span class="presence-tip" role="tooltip">
                    {move || running.get().into_iter().take(8).map(|e| view! {
                        <span class="presence-line"><b>{who(&e.principal)}</b>" "{what(&e)}<span class="muted">" · "{progress(&e)}</span></span>
                    }).collect_view()}
                </span>
            </a>
        </Show>
    }
}

// ---------------------------------------------------------------- pages

/// `/activity`: what people did to the fleet in the last day.
#[component]
pub fn ActivityPage() -> impl IntoView {
    let team = expect_context::<Team>();
    let person = RwSignal::new(String::new());
    let only_running = RwSignal::new(false);
    let shown = Memo::new(move |_| {
        let person = person.get().to_lowercase();
        let only_running = only_running.get();
        team.activity.with(|a| {
            let mut list: Vec<api::ActivityEntry> = a
                .values()
                .filter(|e| !only_running || e.in_progress)
                .filter(|e| person.is_empty() || e.principal.to_lowercase().contains(&person))
                .cloned()
                .collect();
            list.sort_by_key(|e| std::cmp::Reverse(e.id.clone()));
            list
        })
    });
    view! {
        <ux::PageHead title="Activity, last 24 hours">
                <input type="search" placeholder="Who" prop:value=move || person.get()
                    on:input=move |ev| person.set(event_target_value(&ev)) />
                <label class="check"><input type="checkbox" prop:checked=move || only_running.get()
                    on:change=move |ev| only_running.set(event_target_checked(&ev)) />"In progress only"</label>
        </ux::PageHead>
        <Show when=move || team.allowed.get()
            fallback=|| view! { <p class="muted">"You may not read the activity"</p> }>
            <table class="table">
                <thead><tr><th>"When"</th><th>"Who"</th><th>"What"</th><th>"Progress"</th></tr></thead>
                <tbody>
                    {move || shown.get().into_iter().map(|e| {
                        let jobs = crate::links::jobs_url(&e.command_id);
                        let failed = e.jobs.get("FAILED").copied().unwrap_or(0);
                        let failed_jobs = crate::links::jobs_in_state_url(&e.command_id, "FAILED");
                        view! {
                            <tr class:in-progress=e.in_progress>
                                <td>{ux::when(e.at)}</td>
                                <td>{crate::links::who(&e.principal)}</td>
                                <td>{what_linked(&e)}
                                    {(!e.detail.is_empty()).then(|| view! { <span class="muted small">" — "{e.detail.clone()}</span> })}
                                </td>
                                <td>
                                    {e.in_progress.then(|| view! { <span class="badge running">"In progress"</span>" " })}
                                    <a href=jobs title="Its jobs">{progress(&e)}</a>
                                    {(failed > 0).then(|| view! { " " <a class="badge failed" href=failed_jobs title="Its failed jobs">{format!("{failed} failed")}</a> })}
                                </td>
                            </tr>
                        }
                    }).collect_view()}
                </tbody>
            </table>
            <Show when=move || shown.with(Vec::is_empty)>
                <p class="muted">"Nothing yet"</p>
            </Show>
        </Show>
    }
}

fn freeze_until_ms(text: &str) -> Option<i64> {
    if text.trim().is_empty() {
        return None;
    }
    let date = js_sys::Date::new(&js_sys::wasm_bindgen::JsValue::from_str(text));
    let ms = date.get_time();
    (!ms.is_nan()).then_some(ms as i64)
}

/// `/approvals`: the change freeze and the Applies waiting for approval.
#[component]
pub fn ApprovalsPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let team = expect_context::<Team>();
    load_approvals(session, team);
    let reason = RwSignal::new(String::new());
    let until = RwSignal::new(String::new());
    let set_freeze = move |value: String, done: &'static str| {
        spawn_local(async move {
            let request = api::SetSettingsRequest {
                command_id: command_id("freeze"),
                key: "change_freeze".to_string(),
                value_json: value,
            };
            match client()
                .set_settings(authed(request, &session.token()))
                .await
            {
                Ok(_) => {
                    ux::toast(done);
                    set_timeout(
                        move || load_approvals(session, team),
                        Duration::from_millis(1500),
                    );
                }
                Err(status) => {
                    session.check(&status);
                    ux::toast_error(format!("Not changed: {}", status.message()));
                }
            }
        });
    };
    let freezing = RwSignal::new(false);
    let start_freeze = move |_| {
        let text = reason.get_untracked();
        if text.trim().is_empty() {
            ux::toast_error("Say why (the reason is shown to everyone)");
            return;
        }
        let until = freeze_until_ms(&until.get_untracked()).map(|ms| ms / 1000);
        let value = serde_json::json!({ "reason": text.trim(), "until": until }).to_string();
        ux::confirm_then(
            ux::Ask::plain(
                "Start a change freeze?",
                "Every Apply will wait for someone else's approval. Schedules keep running.",
                "Start the freeze",
            ),
            move || {
                set_freeze(value, "Change freeze started");
                freezing.set(false);
            },
        );
    };
    let decide = move |approval: api::Approval, decision: &'static str| {
        let label = match decision {
            "approve" => "Approve",
            "reject" => "Reject",
            _ => "Withdraw",
        };
        let ask = if decision == "approve" {
            ux::Ask::danger(
                format!(
                    "Approve this Apply on {}?",
                    ux::count(approval.hosts.len(), "host")
                ),
                format!(
                    "{} asked to {}. It runs at once once approved.",
                    who(&approval.requested_by),
                    approval.summary
                ),
                label,
            )
        } else {
            ux::Ask::plain(
                format!("{label} this request?"),
                approval.summary.clone(),
                label,
            )
        };
        ux::confirm_then(ask, move || {
            spawn_local(async move {
                let request = api::DecideApprovalRequest {
                    command_id: command_id("approval"),
                    approval_id: approval.approval_id.clone(),
                    decision: decision.to_string(),
                    note: String::new(),
                };
                match client()
                    .decide_approval(authed(request, &session.token()))
                    .await
                {
                    Ok(_) => {
                        ux::toast(format!("{label}: done"));
                        set_timeout(
                            move || load_approvals(session, team),
                            Duration::from_millis(1500),
                        );
                    }
                    Err(status) => {
                        session.check(&status);
                        ux::toast_error(format!("{label} refused: {}", status.message()));
                    }
                }
            });
        });
    };
    view! {
        <ux::PageHead title="Approvals">
            <Show when=move || team.freeze.with(Option::is_none)>
                <button on:click=move |_| freezing.set(true)>"Start a change freeze"</button>
            </Show>
        </ux::PageHead>
        {move || team.freeze.get().map(|f| view! {
            <div class="pause-banner"><Icon name="lock" />
                <span>{format!("Change freeze: {}", f.reason)}
                    <span class="muted">{format!(" — by {}", who(&f.by))}
                    {(f.until > 0).then(|| format!(", until {}", crate::client::format_ms(f.until * 1000)))}</span></span>
                <span class="spacer"></span>
                <button on:click=move |_| set_freeze("null".to_string(), "Change freeze lifted")>"Lift"</button>
            </div>
        })}
        <Show when=move || freezing.get()>
            <ux::Modal title="Change freeze" on_close=move |()| freezing.set(false)>
            <div class="form">
                <label>"Reason"<input type="text" placeholder="end-of-year release" prop:value=move || reason.get()
                    on:input=move |ev| reason.set(event_target_value(&ev)) /></label>
                <label>"Until (optional)"<input type="datetime-local" prop:value=move || until.get()
                    on:input=move |ev| until.set(event_target_value(&ev)) /></label>
                <div class="toolbar">
                    <button class="primary" on:click=start_freeze>"Start"</button>
                    <button on:click=move |_| freezing.set(false)>"Cancel"</button>
                </div>
            </div>
            </ux::Modal>
        </Show>
            <table class="table">
                <thead><tr><th>"Asked"</th><th>"By"</th><th>"What"</th><th>"Hosts"</th><th>"Status"</th><th></th></tr></thead>
                <tbody>
                    {move || team.approvals.get().into_iter().map(|a| {
                        let (approve, reject, withdraw) = (a.clone(), a.clone(), a.clone());
                        let open = a.status == "pending";
                        let hosts = a.hosts.len();
                        let host_list = a.hosts.iter().take(30).cloned().collect::<Vec<_>>().join(", ");
                        view! {
                            <tr>
                                <td>{ux::when(a.requested_at)}</td>
                                <td>{crate::links::who(&a.requested_by)}</td>
                                <td>{crate::links::run(&a.summary)}
                                    {(!a.reason.is_empty()).then(|| view! { <div class="muted small">{format!("Why: {}", a.reason)}</div> })}
                                    {(!a.note.is_empty()).then(|| view! { <div class="muted small">{format!("Note: {}", a.note)}</div> })}
                                    {a.runbooks.iter().filter(|r| !r.definition_yaml.is_empty()).map(|r| view! {
                                        <details>
                                            <summary class="small">{format!("Runbook {}", r.name)}
                                                {r.changed.then(|| view! { <span class="muted">" (edited since; this version runs)"</span> })}
                                            </summary>
                                            {r.version.as_ref().map(|v| crate::scripts::versions_view(std::slice::from_ref(v)))}
                                            <crate::guide::DocumentationView doc=crate::guide::Documentation::of_yaml(&r.definition_yaml) />
                                            <pre>{r.definition_yaml.clone()}</pre>
                                        </details>
                                    }).collect_view()}
                                </td>
                                <td title=host_list><a href=crate::links::hosts_url(&crate::links::selector_of_hosts(&a.hosts))>{hosts}</a></td>
                                <td><span class=format!("badge {}", status_class(&a.status))>{capitalized(&a.status)}</span>
                                    {(!a.decided_by.is_empty()).then(|| view! { <span class="muted small">" by " {crate::links::who(&a.decided_by)}</span> })}
                                </td>
                                <td class="actions">
                                    {(open && a.can_decide).then(|| view! {
                                        <button class="primary apply" on:click=move |_| decide(approve.clone(), "approve")>"Approve"</button>
                                        <button on:click=move |_| decide(reject.clone(), "reject")>"Reject"</button>
                                    })}
                                    {(open && a.mine).then(|| view! {
                                        <button on:click=move |_| decide(withdraw.clone(), "withdraw")>"Withdraw"</button>
                                    })}
                                </td>
                            </tr>
                        }
                    }).collect_view()}
                </tbody>
            </table>
            <Show when=move || team.approvals.with(Vec::is_empty)>
                <p class="muted">"No request in the last 7 days"</p>
            </Show>
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn status_class(status: &str) -> &'static str {
    match status {
        "pending" => "running",
        "approved" => "compliant",
        "rejected" => "non_compliant",
        _ => "unknown",
    }
}

// ---------------------------------------------------------------- comments

/// Comments on `target` (`host:<id>`, `job:<id>`, `assignment:<src>/<name>`),
/// oldest first, with a box to add one.
#[component]
pub fn Comments(
    #[prop(into)] target: String,
    /// A job comment's host.
    #[prop(optional, into)]
    host_id: String,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let comments = RwSignal::new(Vec::<api::Comment>::new());
    let text = RwSignal::new(String::new());
    let editing = RwSignal::new(None::<String>);
    let target = StoredValue::new(target);
    let host_id = StoredValue::new(host_id);
    let load = move || {
        let request = api::ListCommentsRequest {
            targets: vec![target.get_value()],
            target_prefix: String::new(),
        };
        spawn_local(async move {
            match client()
                .list_comments(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    ux::set_if_changed(comments, response.into_inner().comments);
                }
                Err(status) => session.check(&status),
            }
        });
    };
    load();
    // the write goes through recorder: read again a moment later
    let team = use_context::<Team>();
    let reload_soon = move || {
        set_timeout(load, Duration::from_millis(700));
        set_timeout(load, Duration::from_millis(2500));
        if let Some(team) = team {
            set_timeout(
                move || load_notes(session, team),
                Duration::from_millis(1500),
            );
        }
    };
    let post = move |_| {
        let body = text.get_untracked();
        if body.trim().is_empty() {
            return;
        }
        let comment_id = editing
            .get_untracked()
            .unwrap_or_else(|| command_id("c").trim_start_matches("ui-").to_string());
        let request = api::UpsertCommentRequest {
            command_id: command_id("comment"),
            comment_id,
            target: target.get_value(),
            text: body,
            host_id: host_id.get_value(),
        };
        spawn_local(async move {
            match client()
                .upsert_comment(authed(request, &session.token()))
                .await
            {
                Ok(_) => {
                    text.set(String::new());
                    editing.set(None);
                    reload_soon();
                }
                Err(status) => {
                    session.check(&status);
                    ux::toast_error(format!("Comment not saved: {}", status.message()));
                }
            }
        });
    };
    let delete = move |comment_id: String| {
        ux::confirm_then(
            ux::Ask::danger("Delete this comment?", "", "Delete"),
            move || {
                let request = api::DeleteCommentRequest {
                    command_id: command_id("comment-delete"),
                    comment_id,
                };
                spawn_local(async move {
                    match client()
                        .delete_comment(authed(request, &session.token()))
                        .await
                    {
                        Ok(_) => reload_soon(),
                        Err(status) => {
                            session.check(&status);
                            ux::toast_error(format!("Not deleted: {}", status.message()));
                        }
                    }
                });
            },
        );
    };
    view! {
        <div class="comments">
            {move || comments.get().into_iter().map(|c| {
                let (edit_id, edit_text, delete_id) = (c.comment_id.clone(), c.text.clone(), c.comment_id.clone());
                view! {
                    <div class="comment">
                        <div class="comment-head">
                            <b>{crate::links::who(&c.author)}</b>" "<span class="muted small">{ux::when(c.at)}
                                {(c.edited_at > 0).then_some(" (edited)")}</span>
                            <span class="spacer"></span>
                            {c.mine.then(|| view! {
                                <button class="link small" on:click=move |_| {
                                    editing.set(Some(edit_id.clone()));
                                    text.set(edit_text.clone());
                                }>"Edit"</button>
                            })}
                            {c.can_delete.then(|| view! {
                                <button class="link small" on:click=move |_| delete(delete_id.clone())>"Delete"</button>
                            })}
                        </div>
                        <p class="comment-text">{c.text.clone()}</p>
                    </div>
                }
            }).collect_view()}
            <textarea rows="1" aria-label="Comment" prop:value=move || text.get()
                on:input=move |ev| text.set(event_target_value(&ev))></textarea>
            <div class="toolbar" class:hidden=move || text.with(|t| t.trim().is_empty()) && editing.with(Option::is_none)>
                <button class="small primary" on:click=post>{move || if editing.get().is_some() { "Save" } else { "Comment" }}</button>
                <Show when=move || editing.get().is_some()>
                    <button class="small" on:click=move |_| { editing.set(None); text.set(String::new()); }>"Cancel"</button>
                </Show>
            </div>
        </div>
    }
}

/// A host's comment count, its latest comment on hover (tables).
#[component]
pub fn NoteMark(host_id: String) -> impl IntoView {
    let team = expect_context::<Team>();
    move || {
        team.notes.with(|n| {
            let notes = n.get(&host_id)?;
            let last = notes.last()?;
            let title = format!("{}: {}", who(&last.author), last.text);
            let count = notes.len();
            Some(view! { " " <span class="note-mark" title=title><Icon name="info" />{count}</span> })
        })
    }
}

/// The latest comments on a host, short (map hover tip).
#[component]
pub fn HostNotes(host_id: String) -> impl IntoView {
    let team = expect_context::<Team>();
    move || {
        let notes = team
            .notes
            .with(|n| n.get(&host_id).cloned().unwrap_or_default());
        (!notes.is_empty()).then(|| {
            let total = notes.len();
            view! {
                <div class="tip-notes" role="note">
                    <div class="tip-notes-head"><Icon name="info" />
                        {if total == 1 { "1 comment".to_string() } else { format!("{total} comments") }}
                    </div>
                    {notes.iter().rev().take(3).map(|c| view! {
                        <div class="tip-note">
                            <b>{who(&c.author)}</b>" "<span class="muted small">{ux::when(c.at)}</span>
                            <p>{crate::map::truncate(&c.text, 280)}</p>
                        </div>
                    }).collect_view()}
                    {(total > 3).then(|| view! { <p class="muted small">"…"</p> })}
                </div>
            }
        })
    }
}

/// A job's comments in a dialog.
#[component]
pub fn JobCommentsDialog(job_id: String, host_id: String, on_close: Callback<()>) -> impl IntoView {
    view! {
        <ux::Modal title=format!("Comments on the job of {host_id}") on_close=on_close>
            <Comments target=format!("job:{job_id}") host_id=host_id.clone() />
        </ux::Modal>
    }
}

/// Number of comments per job id (Jobs page).
pub fn load_job_comment_counts(session: Session, counts: RwSignal<BTreeMap<String, usize>>) {
    spawn_local(async move {
        let request = api::ListCommentsRequest {
            targets: Vec::new(),
            target_prefix: "job:".to_string(),
        };
        if let Ok(response) = client()
            .list_comments(authed(request, &session.token()))
            .await
        {
            let mut map = BTreeMap::new();
            for c in response.into_inner().comments {
                if let Some(job) = c.target.strip_prefix("job:") {
                    *map.entry(job.to_string()).or_insert(0) += 1;
                }
            }
            let _ = counts.try_set(map);
        }
    });
}

// ---------------------------------------------------------------- saved views

/// D57: the user's default saved view of `page`.
pub fn default_view(page: &str) -> Option<String> {
    crate::prefs::read(|p| {
        p.default_views
            .iter()
            .find(|d| d.page == page)
            .map(|d| d.view_id.clone())
    })
    .flatten()
}

/// Saved views of a page: pick one to open it, save the current filters.
#[component]
pub fn SavedViews(
    page: &'static str,
    /// The page's URL path (`/hosts`).
    path: &'static str,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let location = leptos_router::hooks::use_location();
    let views = RwSignal::new(Vec::<api::SavedView>::new());
    let open = RwSignal::new(false);
    let name = RwSignal::new(String::new());
    let scope = RwSignal::new("private".to_string());
    let load = move || {
        spawn_local(async move {
            let request = api::ListViewsRequest {
                page: page.to_string(),
            };
            if let Ok(response) = client().list_views(authed(request, &session.token())).await {
                let _ = views.try_set(response.into_inner().views);
            }
        });
    };
    load();
    // D57: open the page on the user's default view when it was opened
    // without a query (read now: the map writes its view in the URL at once)
    let opened_bare = location.search.get_untracked().is_empty();
    let defaulted = StoredValue::new(false);
    let navigate = leptos_router::hooks::use_navigate();
    let here = location.clone();
    Effect::new(move |_| {
        if defaulted.get_value() || !crate::prefs::loaded() {
            return;
        }
        let Some(default_id) = default_view(page) else {
            defaulted.set_value(true);
            return;
        };
        let list = views.get();
        if list.is_empty() {
            return;
        }
        defaulted.set_value(true);
        if !opened_bare {
            return;
        }
        if let Some(view) = list.iter().find(|v| v.view_id == default_id) {
            navigate(
                &crate::links::keeping_item(&crate::prefs::view_href(view), &here),
                leptos_router::NavigateOptions {
                    replace: true,
                    ..Default::default()
                },
            );
        }
    });
    let save = move |_| {
        let title = name.get_untracked();
        if title.trim().is_empty() {
            ux::toast_error("Name the view");
            return;
        }
        let query = location.search.get_untracked();
        let view_id = command_id("v").trim_start_matches("ui-").to_string();
        let request = api::UpsertViewRequest {
            command_id: command_id("view"),
            view: Some(api::SavedView {
                view_id,
                name: title.trim().to_string(),
                page: page.to_string(),
                query,
                scope: scope.get_untracked(),
                ..Default::default()
            }),
        };
        spawn_local(async move {
            match client()
                .upsert_view(authed(request, &session.token()))
                .await
            {
                Ok(_) => {
                    ux::toast("View saved");
                    name.set(String::new());
                    set_timeout(load, Duration::from_millis(1000));
                }
                Err(status) => {
                    session.check(&status);
                    ux::toast_error(format!("View not saved: {}", status.message()));
                }
            }
        });
    };
    let delete = move |view: api::SavedView| {
        ux::confirm_then(
            ux::Ask::danger(format!("Delete the view \"{}\"?", view.name), "", "Delete"),
            move || {
                let request = api::DeleteViewRequest {
                    command_id: command_id("view-delete"),
                    view_id: view.view_id.clone(),
                };
                spawn_local(async move {
                    match client()
                        .delete_view(authed(request, &session.token()))
                        .await
                    {
                        Ok(_) => set_timeout(load, Duration::from_millis(1000)),
                        Err(status) => {
                            ux::toast_error(format!("Not deleted: {}", status.message()))
                        }
                    }
                });
            },
        );
    };
    view! {
        <span class="saved-views">
            <button class="small" on:click=move |_| open.update(|o| *o = !*o) title="Saved filters">
                <Icon name="bookmark" />" Views"
            </button>
            <Show when=move || open.get()>
                <div class="popover saved-views-menu">
                    {move || {
                        let list = views.get();
                        if list.is_empty() {
                            view! { <p class="muted small">"No saved view"</p> }.into_any()
                        } else {
                            list.into_iter().map(|v| {
                                let href = if v.query.is_empty() { path.to_string() } else { format!("{path}?{}", v.query) };
                                let removable = v.clone();
                                let (default_id, pin_href, pin_name) = (v.view_id.clone(), href.clone(), v.name.clone());
                                let is_default = {
                                    let id = v.view_id.clone();
                                    move || crate::prefs::read(|p| p.default_views.iter().any(|d| d.page == page && d.view_id == id)).unwrap_or(false)
                                };
                                let shared = match v.scope.as_str() {
                                    "private" => String::new(),
                                    "everyone" => "everyone".to_string(),
                                    group => group.trim_start_matches("group:").to_string(),
                                };
                                view! {
                                    <div class="saved-view">
                                        <a href=href on:click=move |_| open.set(false)>{v.name.clone()}</a>
                                        {(!shared.is_empty()).then(|| view! { <span class="badge unknown small" title="Shared with">{shared}</span> })}
                                        {(!v.mine).then(|| view! { <span class="muted small">{format!(" by {}", who(&v.owner))}</span> })}
                                        <span class="spacer"></span>
                                        <button class="link small" class:active=is_default.clone()
                                            title="Open this page on this view"
                                            on:click=move |_| {
                                                let id = default_id.clone();
                                                crate::prefs::change(session, move |p| {
                                                    let was = p.default_views.iter().any(|d| d.page == page && d.view_id == id);
                                                    p.default_views.retain(|d| d.page != page);
                                                    if !was {
                                                        p.default_views.push(api::DefaultView { page: page.to_string(), view_id: id });
                                                    }
                                                });
                                            }>{
                                                let is_default = is_default.clone();
                                                move || if is_default() { "★ Default" } else { "Make default" }
                                            }</button>
                                        <button class="link small" title="Pin to the sidebar"
                                            on:click=move |_| crate::sidebar::pin(session, pin_href.clone(), pin_name.clone())>"Pin"</button>
                                        {v.mine.then(|| view! { <button class="link small" on:click=move |_| delete(removable.clone())>"Delete"</button> })}
                                    </div>
                                }
                            }).collect_view().into_any()
                        }
                    }}
                    <hr />
                    <label>"Save the current filters as"
                        <input type="text" placeholder="e.g. web-prod fleet" prop:value=move || name.get()
                            on:input=move |ev| name.set(event_target_value(&ev)) />
                    </label>
                    <label>"Shared with"
                        <select on:change=move |ev| scope.set(event_target_value(&ev))>
                            <option value="private" selected=move || scope.get() == "private">"Only me"</option>
                            <option value="everyone" selected=move || scope.get() == "everyone">"Everyone"</option>
                        </select>
                    </label>
                    <label>"or a group"
                        <input type="text" placeholder="e.g. ops" on:change=move |ev| {
                            let group = event_target_value(&ev);
                            scope.set(if group.trim().is_empty() { "private".to_string() } else { format!("group:{}", group.trim()) });
                        } />
                    </label>
                    <div class="toolbar"><button class="small primary" on:click=save>"Save view"</button></div>
                </div>
            </Show>
        </span>
    }
}

// ---------------------------------------------------------------- notifications

const EVENTS: [(&str, &str); 15] = [
    ("job_failed", "A job failed"),
    ("host_non_compliant", "A host became non-compliant"),
    ("host_failed", "A host failed (error)"),
    ("host_offline", "An agent stopped reporting"),
    ("cert_pending", "A certificate awaits approval"),
    ("apply_started", "An Apply started"),
    ("approval_requested", "An Apply awaits approval"),
    ("host_paused", "Apply was paused on a host"),
    ("pause_expired", "A host's pause expired"),
    ("rollout_stopped", "A rollout stopped"),
    ("rollout_waiting", "A rollout waits for Continue"),
    ("rollout_completed", "A rollout completed"),
    ("host_remediated", "An Apply remediated a host"),
    (
        "remediation_limit_reached",
        "An attribute reached its remediation limit",
    ),
    (
        "misconfigured_remediation",
        "A runbook needed a runner (regops pass)",
    ),
];

fn event_label(event: &str) -> &str {
    EVENTS
        .iter()
        .find(|(key, _)| *key == event)
        .map_or(event, |(_, label)| label)
}

/// D38: the fleet's notification rules.
#[component]
pub fn Notifications() -> impl IntoView {
    let session = expect_context::<Session>();
    let data = RwSignal::new(None::<api::ListSubscriptionsResponse>);
    let error = RwSignal::new(None::<String>);
    let editing = RwSignal::new(None::<api::Subscription>);
    let load = move || {
        spawn_local(async move {
            match client()
                .list_subscriptions(authed(api::ListSubscriptionsRequest {}, &session.token()))
                .await
            {
                Ok(response) => {
                    let _ = error.try_set(None);
                    ux::set_if_changed(data, Some(response.into_inner()));
                }
                Err(status) => {
                    session.check(&status);
                    let _ = error.try_set(Some(status.message().to_string()));
                }
            }
        });
    };
    ux::keep_fresh(load);
    let new_rule = move |_| {
        editing.set(Some(api::Subscription {
            subscription_id: command_id("s").trim_start_matches("ui-").to_string(),
            events: vec!["job_failed".to_string(), "host_failed".to_string()],
            enabled: true,
            ..Default::default()
        }))
    };
    let delete = move |s: api::Subscription| {
        ux::confirm_then(
            ux::Ask::danger(format!("Delete \"{}\"?", s.name), "", "Delete"),
            move || {
                let request = api::DeleteSubscriptionRequest {
                    command_id: command_id("subscription-delete"),
                    subscription_id: s.subscription_id.clone(),
                };
                spawn_local(async move {
                    match client()
                        .delete_subscription(authed(request, &session.token()))
                        .await
                    {
                        Ok(_) => set_timeout(load, Duration::from_millis(1000)),
                        Err(status) => {
                            ux::toast_error(format!("Not deleted: {}", status.message()))
                        }
                    }
                });
            },
        );
    };
    let test = move |s: api::Subscription| {
        let request = api::TestSubscriptionRequest {
            command_id: command_id("subscription-test"),
            subscription_id: s.subscription_id.clone(),
        };
        spawn_local(async move {
            match client()
                .test_subscription(authed(request, &session.token()))
                .await
            {
                Ok(_) => ux::toast(format!("Test message of \"{}\" on its way", s.name)),
                Err(status) => ux::toast_error(format!("Not sent: {}", status.message())),
            }
        });
    };
    let set_enabled = move |s: api::Subscription, enabled: bool| {
        let request = api::UpsertSubscriptionRequest {
            command_id: command_id("subscription"),
            subscription: Some(api::Subscription { enabled, ..s }),
        };
        spawn_local(async move {
            match client()
                .upsert_subscription(authed(request, &session.token()))
                .await
            {
                Ok(_) => {
                    ux::toast("Rule saved");
                    set_timeout(load, Duration::from_millis(1000));
                }
                Err(status) => {
                    session.check(&status);
                    ux::toast_error(format!("Not saved: {}", status.message()));
                }
            }
        });
    };
    let filter = RwSignal::new(String::new());
    crate::links::filter_from_url(filter);
    let total = move || data.with(|d| d.as_ref().map_or(0, |d| d.subscriptions.len()));
    let visible = move || {
        let needle = filter.get();
        data.with(|d| {
            d.as_ref()
                .map(|d| d.subscriptions.clone())
                .unwrap_or_default()
        })
        .into_iter()
        .filter(|s| {
            let events: Vec<&str> = s.events.iter().map(|e| event_label(e)).collect();
            let mut text = vec![s.selector.clone(), events.join(" ")];
            text.extend(
                [&s.assignments, &s.attributes, &s.email, &s.channels].map(|l| l.join(" ")),
            );
            crate::links::kept(&needle, &s.name, &text.join(" "))
        })
        .collect::<Vec<_>>()
    };
    crate::links::open_from_url(
        "notification rule",
        "",
        move |name| {
            let found = data.with(|d| {
                d.as_ref()
                    .and_then(|d| d.subscriptions.iter().find(|s| s.name == name).cloned())
            });
            let ok = found.is_some();
            if ok {
                editing.set(found);
            }
            ok
        },
        move || editing.with(Option::is_some),
        move || editing.set(None),
    );
    view! {
        <ux::PageHead title="Notifications">
            <ux::ListFilter filter what="rule" shown=Signal::derive(move || visible().len()) total=Signal::derive(total) />
            <button class="primary" on:click=new_rule>"New rule"</button>
        </ux::PageHead>
        {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
        {move || data.get().map(|d| {
            let warning = if !d.notifier_running {
                Some("No notifier is running: nothing is sent.")
            } else if d.channels.is_empty() && !d.email_available {
                Some("The notifier has no e-mail or channel configured.")
            } else {
                None
            };
            warning.map(|w| view! { <p class="warn">{w}</p> })
        })}
                            <table class="table">
                                <thead><tr><th>"Name"</th><th>"Events"</th><th>"Hosts"</th><th>"To"</th><th>"State"</th><th>"Changed"</th><th></th></tr></thead>
                                <tbody>
                                    {move || visible().into_iter().map(|s| {
                                        let (edit, remove, tried, toggled) = (s.clone(), s.clone(), s.clone(), s.clone());
                                        let enabled = s.enabled;
                                        let events: Vec<&str> = s.events.iter().map(|e| event_label(e)).collect();
                                        let to: Vec<String> = s.email.iter().chain(s.channels.iter()).cloned().collect();
                                        let mut hosts: Vec<AnyView> = Vec::new();
                                        if !s.selector.is_empty() {
                                            hosts.push(crate::links::selector(&s.selector));
                                        }
                                        if !s.assignments.is_empty() {
                                            hosts.push(view! { "assignments " {crate::links::joined(&s.assignments, ", ", crate::links::assignment)} }.into_any());
                                        }
                                        if !s.attributes.is_empty() {
                                            hosts.push(format!("remediated {}", s.attributes.join(", ")).into_any());
                                        }
                                        if hosts.is_empty() {
                                            hosts.push("every host".into_any());
                                        }
                                        let hosts = hosts.into_iter().map(|part| view! { <div>{part}</div> }).collect_view();
                                        view! {
                                            <tr>
                                                <td><a href=crate::links::notification_url(&s.name)>{s.name.clone()}</a></td>
                                                <td class="small">{events.join(", ")}</td>
                                                <td class="small code">{hosts}</td>
                                                <td class="small">{to.join(", ")}</td>
                                                <td>{ux::enabled_badge(enabled)}</td>
                                                <td class="small muted">{ux::when(s.updated_at)}" · "{crate::links::who(&s.updated_by)}</td>
                                                <td class="actions"><div class="row-buttons">
                                                    <button on:click=move |_| editing.set(Some(edit.clone()))>"Edit"</button>
                                                    <button title="Sends a test message now" on:click=move |_| test(tried.clone())>"Test"</button>
                                                    <button on:click=move |_| set_enabled(toggled.clone(), !enabled)>{if enabled { "Disable" } else { "Enable" }}</button>
                                                    <button class="danger" on:click=move |_| delete(remove.clone())>"Delete"</button>
                                                </div></td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                </tbody>
                            </table>
        <ux::EmptyList what="rule" shown=Signal::derive(move || visible().len()) total=Signal::derive(total) error />
        {move || editing.get().map(|s| {
            let options = data.get_untracked().unwrap_or_default();
            view! { <SubscriptionForm subscription=s options=options
                on_done=Callback::new(move |saved: bool| {
                    editing.set(None);
                    if saved { set_timeout(load, Duration::from_millis(1000)); }
                }) /> }
        })}
    }
}

#[component]
fn SubscriptionForm(
    subscription: api::Subscription,
    options: api::ListSubscriptionsResponse,
    on_done: Callback<bool>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let name = RwSignal::new(subscription.name.clone());
    let events = RwSignal::new(subscription.events.clone());
    let selector = RwSignal::new(subscription.selector.clone());
    let assignments = RwSignal::new(subscription.assignments.clone());
    let hosts = crate::catalog::hosts_to_filter(session);
    let known = crate::catalog::assignments_to_pick(session);
    // the picked assignments' hosts; none picked: every host
    let watched = Memo::new(move |_| {
        let picked = assignments.get();
        if picked.is_empty() {
            return hosts.get();
        }
        let selectors: Vec<crate::labels::LabelSelector> = known.with(|known| {
            known
                .iter()
                .filter(|(reference, _)| picked.contains(reference))
                .filter_map(|(_, selector)| crate::labels::LabelSelector::parse(selector).ok())
                .collect()
        });
        hosts.with(|hosts| {
            hosts
                .iter()
                .filter(|(_, labels)| selectors.iter().any(|s| s.matches(labels)))
                .cloned()
                .collect()
        })
    });
    let attributes = RwSignal::new(subscription.attributes.clone());
    let known_attributes = crate::catalog::attributes_to_pick(session);
    let email = RwSignal::new(subscription.email.clone());
    // those the other rules write to
    let known_email: BTreeSet<String> = options
        .subscriptions
        .iter()
        .flat_map(|s| s.email.iter().cloned())
        .collect();
    let known_email = StoredValue::new(
        known_email
            .into_iter()
            .map(|address| (address, String::new()))
            .collect::<Vec<_>>(),
    );
    let channels = RwSignal::new(subscription.channels.clone());
    let enabled = RwSignal::new(subscription.enabled);
    let id = subscription.subscription_id.clone();
    let title = if id.is_empty() || subscription.name.is_empty() {
        "New rule".to_string()
    } else {
        format!("Rule {}", subscription.name)
    };
    let save = move |_| {
        let request = api::UpsertSubscriptionRequest {
            command_id: command_id("subscription"),
            subscription: Some(api::Subscription {
                subscription_id: id.clone(),
                name: name.get_untracked(),
                events: events.get_untracked(),
                selector: selector.get_untracked(),
                assignments: assignments.get_untracked(),
                attributes: attributes.get_untracked(),
                email: email.get_untracked(),
                channels: channels.get_untracked(),
                enabled: enabled.get_untracked(),
                ..Default::default()
            }),
        };
        spawn_local(async move {
            match client()
                .upsert_subscription(authed(request, &session.token()))
                .await
            {
                Ok(_) => {
                    ux::toast("Rule saved");
                    on_done.run(true);
                }
                Err(status) => {
                    session.check(&status);
                    ux::toast_error(format!("Not saved: {}", status.message()));
                }
            }
        });
    };
    let toggle = |list: RwSignal<Vec<String>>, value: String, on: bool| {
        list.update(|l| {
            l.retain(|v| *v != value);
            if on {
                l.push(value);
            }
        })
    };
    let about_remediations = move || events.with(|e| e.iter().any(|e| e == "host_remediated"));
    let more_set = move || {
        let attributes = attributes.get();
        [selector.get(), assignments.get().join(", ")]
            .into_iter()
            .chain(about_remediations().then(|| attributes.join(", ")))
            .filter(|text| !text.is_empty() && text != "{}")
            .collect::<Vec<_>>()
    };
    view! {
        <ux::Modal size="full" title=title on_close=move |()| on_done.run(false)>
            <form class="form subscription" on:submit=|ev| ev.prevent_default()>
                <ux::Step n=1 title="Rule">
                <div class="step-fields">
                <label>"Name"<input type="text" prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev)) /></label>
                <label class="check"><input type="checkbox" prop:checked=move || enabled.get()
                    on:change=move |ev| enabled.set(event_target_checked(&ev)) />"Enabled"</label>
                </div>
                </ux::Step>
                <div class="editor-grid">
                <div class="column">
                <ux::Step n=2 title="Tell me when">
                <div class="events">
                    {EVENTS.iter().map(|(key, label)| {
                        let key = key.to_string();
                        let checked = key.clone();
                        view! { <label class="check"><input type="checkbox"
                            prop:checked=move || events.with(|e| e.contains(&checked))
                            on:change=move |ev| toggle(events, key.clone(), event_target_checked(&ev)) />{*label}</label> }
                    }).collect_view()}
                </div>
                </ux::Step>
                <ux::Step n=3 title="Send to">
                <div class="field"><span class="field-label">"E-mail"</span>
                    <crate::picker::MultiPicker values=email set=Callback::new(move |list| email.set(list))
                        known=Signal::derive(move || known_email.get_value()) free=true disabled=!options.email_available
                        label="Add an address" none="Type an address"
                        every=if options.email_available { "me@example.com" } else { "not configured on the notifier" } />
                </div>
                <div class="field"><span class="field-label">"Channels"</span><div class="channels">
                    {if options.channels.is_empty() {
                        view! { <p class="muted small">"None configured"</p> }.into_any()
                    } else {
                        options.channels.iter().map(|c| {
                            let (c1, c2) = (c.clone(), c.clone());
                            view! { <label class="check"><input type="checkbox"
                                prop:checked=move || channels.with(|l| l.contains(&c1))
                                on:change=move |ev| toggle(channels, c2.clone(), event_target_checked(&ev)) />{c.clone()}</label> }
                        }).collect_view().into_any()
                    }}
                </div></div>
                </ux::Step>
                <ux::Folded set=Signal::derive(more_set)>
                <div class="field"><span class="field-label">"Hosts"</span>
                    <crate::selectorinput::SelectorInput selector=Signal::derive(move || selector.get()) hosts=hosts placeholder="every host"
                        set_selector=Callback::new(move |text: String| selector.set(text)) />
                </div>
                <div class="field"><span class="field-label">"Assignments"</span>
                    <crate::picker::MultiPicker values=assignments set=Callback::new(move |list| assignments.set(list)) known
                        label="Add an assignment" none="No other assignment" every="every assignment" />
                </div>
                <Show when=about_remediations>
                    <div class="field"><span class="field-label">"Remediated attributes"</span>
                        <crate::picker::MultiPicker values=attributes set=Callback::new(move |list| attributes.set(list))
                            known=known_attributes free=true label="Add an attribute" none="No other attribute" every="every attribute" />
                    </div>
                </Show>
                </ux::Folded>
                </div>
                <div class="column">
                    <crate::labelpicker::MatchingHosts selector=selector hosts=watched
                        total=Signal::derive(move || Some(hosts.with(Vec::len))) />
                </div>
                </div>
                <div class="toolbar">
                    <button type="button" class="primary" on:click=save>"Save"</button>
                    <button type="button" on:click=move |_| on_done.run(false)>"Cancel"</button>
                </div>
            </form>
        </ux::Modal>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_reads_like_a_sentence() {
        let entry = api::ActivityEntry {
            action: "run".into(),
            target: "apply: assignments web".into(),
            mode: api::Mode::Apply as i32,
            jobs: [("COMPLETED".to_string(), 3), ("RUNNING".to_string(), 1)].into(),
            ..Default::default()
        };
        assert_eq!(what(&entry), "Apply on assignments web");
        assert_eq!(progress(&entry), "3/4 jobs");
        assert_eq!(who("User::\"alice\""), "alice");
    }
}
