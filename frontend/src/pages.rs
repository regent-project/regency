//! Pages: login, live hosts, host detail (with its desired state explorer),
//! live jobs.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::future::{AbortHandle, Abortable};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::{use_params_map, use_query_map};

use crate::Session;
use crate::client::api::{self, host_event, job_event};
use crate::client::{authed, client, command_id, format_ms, save_token};
use crate::desired::{HostStateExplorer, job_label};
use crate::labels::{HostLabels, LabelSelector};

/// Run `task` until the component is dropped.
pub fn spawn_scoped(task: impl std::future::Future<Output = ()> + 'static) {
    let (abort, registration) = AbortHandle::new_pair();
    on_cleanup(move || abort.abort());
    spawn_local(async move {
        let _ = Abortable::new(task, registration).await;
    });
}

/// What a host's colour means (D23, D30): the **worst** of its states per
/// assignment ([`link_state`]), or why there is none to trust:
/// `unassigned` (no assignment), `invalid` (assignments that cannot be
/// composed). Defined hosts without report have compliance `never_run`
/// (`hostdefs::never_run_hosts`).
pub fn host_state(host: &api::HostSummary) -> &str {
    // D28: an agent-based host checks its own state: its colour is its last
    // pass's, assigned or not
    if !host.agent.is_empty() {
        return &host.compliance;
    }
    if host.assignments.is_empty() {
        "unassigned"
    } else if !host.assignment_error.is_empty() {
        "invalid"
    } else if host.assignment_states.is_empty() {
        // a api from before D30: one state for the whole effective state
        if host.compliance != "unknown" && host.state_revision != host.effective_revision {
            "outdated"
        } else {
            &host.compliance
        }
    } else {
        host.assignment_states
            .iter()
            .map(|status| link_state(host, status))
            .fold(None, |worst: Option<&str>, state| match worst {
                Some(w) if severity(w) >= severity(state) => Some(w),
                _ => Some(state),
            })
            .unwrap_or("unknown")
    }
}

/// D30: a host's state for one of its assignments: its newest check of
/// that assignment, `outdated` when the assignment changed since. A
/// agent-based host's pass counts for each (D28).
pub fn link_state<'a>(host: &'a api::HostSummary, status: &'a api::AssignmentStatus) -> &'a str {
    if !host.agent.is_empty() {
        &host.compliance
    } else if !host.assignment_error.is_empty() {
        "invalid"
    } else if status.compliance != "unknown" && status.state_revision != status.revision {
        "outdated"
    } else {
        &status.compliance
    }
}

/// D30: the host's state for each of its assignments, one line each.
pub fn assignment_states(host: &api::HostSummary) -> impl IntoView + use<> {
    let lines: Vec<_> = host
        .assignment_states
        .iter()
        .map(|status| {
            let state = crate::map::map_state(link_state(host, status)).to_string();
            let when = if status.state_at > 0 {
                crate::ux::when(status.state_at).into_any()
            } else {
                "never checked".into_any()
            };
            view! {
                <li>
                    <span class="assignment-name">{status.assignment.clone()}</span>
                    " " {badge(state)} " "
                    <span class="ts muted">{when}</span>
                </li>
            }
        })
        .collect();
    (!lines.is_empty()).then(|| view! { <ul class="assignment-states">{lines}</ul> })
}

/// How bad a state is, for the worst of several (D30).
pub fn severity(state: &str) -> u8 {
    match state {
        "non_compliant" | "failed" | "error" => 4,
        "cancelled" | "invalid" => 3,
        "compliant" | "remediated" => 1,
        _ => 2,
    }
}

/// The host's assignments, lowest priority first, and why they fail.
pub fn assignments_line(host: &api::HostSummary) -> impl IntoView + use<> {
    let text = if host.assignments.is_empty() && !host.agent.is_empty() {
        "none: it applies its own Git state".to_string()
    } else if host.assignments.is_empty() {
        "none: nothing is checked on this host".to_string()
    } else {
        // D29: they add up
        host.assignments.join(" + ")
    };
    let error = host.assignment_error.clone();
    view! {
        <span>{text}</span>
        {(!error.is_empty()).then(|| view! { <div class="error">{error}</div> })}
    }
}

/// D28: an agent-based host's agent, where its desired state comes from and
/// how that compares with regency (`dt`/`dd` pairs of a host's `dl`).
/// A host's labels; D58's collected ones (slurm_*, pbs_*, k8s_*) and D48's
/// Ansible groups on their own lines, a stale state marked.
pub fn label_lines(labels: &std::collections::HashMap<String, String>) -> impl IntoView + use<> {
    let groups = labels
        .get(crate::labels::GROUP)
        .map(|g| g.replace(crate::labels::VALUES_SEPARATOR, ", "))
        .unwrap_or_default();
    let mut pairs: Vec<(&String, &String)> = labels
        .iter()
        .filter(|(k, _)| k.as_str() != crate::labels::GROUP)
        .collect();
    pairs.sort();
    let (collected, own): (Vec<_>, Vec<_>) = pairs
        .into_iter()
        .partition(|(k, _)| crate::labels::is_collected(k));
    let text = |pairs: &[(&String, &String)]| {
        pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let stale = collected
        .iter()
        .any(|(_, v)| v.as_str() == crate::labels::STALE);
    let collected_text = text(&collected);
    view! {
        <dt>"Labels"</dt><dd>{text(&own)}</dd>
        {(!groups.is_empty()).then(|| view! {
            <dt title="Its groups in its source's Ansible inventory, as the label group; set by regency, not editable">"Ansible groups"</dt>
            <dd>{groups}</dd>
        })}
        {(!collected.is_empty()).then(|| view! {
            <dt title="Read from the workload manager (Slurm, PBS, Kubernetes); set by regency, not editable">"Workload manager"</dt>
            <dd>{collected_text}
                {stale.then(|| view! { <span class="badge warn" title="The workload manager has not been read for a while: its state is unknown">" stale"</span> })}
            </dd>
        })}
    }
}

pub fn agent_lines(host: &api::HostSummary) -> impl IntoView + use<> {
    let agent_based = !host.agent.is_empty();
    let short = |sha: &str| sha.chars().take(10).collect::<String>();
    let source = [
        host.agent_repo.as_str(),
        host.agent_branch.as_str(),
        host.agent_path.as_str(),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    let (status, status_title) = match host.repo_status.as_str() {
        "up_to_date" => (
            "up to date",
            format!("Same commit as regency's Git source {}", host.repo_source),
        ),
        "behind" => (
            "behind",
            format!(
                "regency's Git source {} is at {}: the host has not pulled it yet",
                host.repo_source,
                short(&host.repo_head)
            ),
        ),
        _ => (
            "unknown",
            "No regency Git source on this repository and branch: its head is not known"
                .to_string(),
        ),
    };
    let revision = short(&host.agent_revision);
    let drift = host.state_drift.clone();
    let agent = format!("{} {}", host.agent, host.agent_version);
    let channel = match host.agent_channel.as_str() {
        "" => "—".to_string(),
        "none" => "connected, accepts no task".to_string(),
        accepts => format!("accepts {accepts}"),
    };
    agent_based.then(|| {
        view! {
            <dt>"Agent-based"</dt><dd>{agent}</dd>
            <dt>"Channel"</dt><dd title="Tasks reach this host through its agent's connection to the agent gateway">{channel}</dd>
            <dt>"Its state"</dt><dd>{if source.is_empty() { "—".to_string() } else { source }}</dd>
            <dt>"Commit"</dt><dd>
                {if revision.is_empty() { "—".to_string() } else { revision }} " "
                <span class=format!("badge repo-{}", host.repo_status) title=status_title>{status}</span>
            </dd>
            {(!drift.is_empty()).then(|| view! {
                <dt>"Drift"</dt><dd class="drift" title="Its Git desired state differs from its assignment's final state">{format!("⚠ {drift}")}</dd>
            })}
        }
    })
}

/// D33: an engine's badge (`embedded` / `ansible` label value): its first
/// letter in its logo's colours, its name as tooltip.
pub fn engine_badge(engine: &str) -> impl IntoView + use<> {
    let (class, letter, name) = match engine {
        "ansible" => ("engine-badge ansible", "A", "Ansible"),
        _ => ("engine-badge regent", "R", "Regent"),
    };
    view! { <span class=class title=name>{letter}</span> }
}

/// D33: a host's engine and the assignments of another engine selecting it
/// (`dt`/`dd` pairs of a host's `dl`).
pub fn engine_lines(host: &api::HostSummary) -> impl IntoView + use<> {
    let engine = engine_of(host).to_string();
    let name = if engine == "ansible" {
        "Ansible"
    } else {
        "Regent"
    };
    let incompatible = host.incompatible_assignments.join(", ");
    view! {
        <dt>"Engine"</dt><dd>{engine_badge(&engine)} " " {name}</dd>
        {(!incompatible.is_empty()).then(|| view! {
            <dt>"Other engine"</dt>
            <dd class="muted" title="selected by these assignments, bound to another engine: never run on this host">
                {format!("not run: {incompatible}")}
            </dd>
        })}
    }
}

pub fn badge(state: String) -> impl IntoView {
    let class = format!("badge {state}");
    view! { <span class=class>{humanize(&state)}</span> }
}

/// D46: a job "completed with failed actions" (its compliance is unchanged).
pub fn failed_actions_mark(names: &[String]) -> Option<impl IntoView + use<>> {
    (!names.is_empty()).then(|| {
        let title = format!(
            "Completed with failed actions: {} (compliance unchanged)",
            names.join(", ")
        );
        view! { <span class="badge failed-actions" title=title>"actions failed"</span> }
    })
}

/// A state as shown in a pill: `NOT_COMPLIANT` / `non_compliant` → `Not compliant`.
pub fn humanize(state: &str) -> String {
    let text = state.replace('_', " ").to_lowercase();
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => text,
    }
}

#[component]
pub fn Login() -> impl IntoView {
    let session = expect_context::<Session>();
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    // D37: the password was accepted, a second factor is asked for
    let ticket = RwSignal::new(None::<String>);
    // D53: request options when the account has security keys
    let key_options = RwSignal::new(String::new());
    let totp = RwSignal::new(false);
    let code = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let signed_in = move |response: api::LoginResponse| {
        if response.mfa_required {
            password.set(String::new());
            code.set(String::new());
            key_options.set(response.webauthn_options);
            totp.set(response.totp);
            ticket.set(Some(response.mfa_ticket));
            return;
        }
        let credential = crate::client::credential(&response);
        save_token(Some(&credential));
        session.set_pending(&response.pending_step);
        session.token.set(Some(credential));
    };
    let submit = move |assertion: Option<String>| {
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = match ticket.get_untracked() {
                Some(ticket) => {
                    client()
                        .login_mfa(crate::client::sign_in_request(api::LoginMfaRequest {
                            ticket,
                            code: if assertion.is_some() {
                                String::new()
                            } else {
                                code.get_untracked()
                            },
                            webauthn: assertion.unwrap_or_default(),
                        }))
                        .await
                }
                None => {
                    client()
                        .login(crate::client::sign_in_request(api::LoginRequest {
                            username: username.get_untracked(),
                            password: password.get_untracked(),
                        }))
                        .await
                }
            };
            match result {
                Ok(response) => signed_in(response.into_inner()),
                Err(status) => {
                    if status.code() == tonic::Code::Unauthenticated
                        && status.message().contains("password again")
                    {
                        ticket.set(None);
                    }
                    error.set(Some(status.message().to_string()));
                }
            }
            busy.set(false);
        });
    };
    let password_step = move || {
        view! {
            <h1>"Sign in"</h1>
            <p class="muted">"Enter your username and password to sign in."</p>
            <label>"Username"
                <input placeholder="Username" autocomplete="username"
                    prop:value=move || username.get() on:input=move |ev| username.set(event_target_value(&ev)) />
            </label>
            <label>"Password"
                <input placeholder="Password" type="password" autocomplete="current-password"
                    prop:value=move || password.get() on:input=move |ev| password.set(event_target_value(&ev)) />
            </label>
            <button class="primary" type="submit" disabled=move || busy.get()>"Sign in"</button>
        }
    };
    let use_key = move |_| {
        error.set(None);
        busy.set(true);
        spawn_local(async move {
            let options = key_options.get_untracked();
            match crate::webauthn::run(crate::webauthn::Ceremony::SignIn, &options).await {
                Ok(assertion) => submit(Some(assertion)),
                Err(e) => {
                    error.set(Some(format!("Security key: {e}")));
                    busy.set(false);
                }
            }
        });
    };
    let code_step = move || {
        let keys = !key_options.get().is_empty();
        let hint = match (keys, totp.get()) {
            (true, true) => {
                "Use your security key, or enter the 6-digit code from your authenticator app or one of your recovery codes."
            }
            (true, false) => "Use your security key, or enter one of your recovery codes.",
            _ => {
                "Enter the 6-digit code from your authenticator app, or one of your recovery codes."
            }
        };
        view! {
            <h1>"Two-factor authentication"</h1>
            <p class="muted">{hint}</p>
            {keys.then(|| view! {
                <button type="button" class="primary" disabled=move || busy.get() on:click=use_key>"Use a security key"</button>
            })}
            <label>"Code"
                <input placeholder="123456" autocomplete="one-time-code" inputmode="numeric" autofocus
                    prop:value=move || code.get() on:input=move |ev| code.set(event_target_value(&ev)) />
            </label>
            <button class:primary=move || key_options.get().is_empty() type="submit" disabled=move || busy.get() || code.get().trim().is_empty()>"Verify"</button>
            <button type="button" on:click=move |_| { ticket.set(None); error.set(None); }>"Back"</button>
        }
    };
    view! {
        <div class="login-page">
        <form class="login" on:submit=move |ev| { ev.prevent_default(); submit(None); }>
            <div class="login-brand"><img src="/regent-logo.png" alt="" /><span>"regency"</span></div>
            {move || if ticket.get().is_some() { code_step().into_any() } else { password_step().into_any() }}
            <Show when=move || error.get().is_some()>
                <p class="error">{move || error.get()}</p>
            </Show>
        </form>
        <aside class="login-aside">
            <div class="login-logo"><img src="/regent-logo.png" alt="" /></div>
            <div class="login-name">"regency"</div>
            <p>"Configuration management for your whole fleet"</p>
        </aside>
        </div>
    }
}

/// A Cedar principal (`User::"alice"`) as a name to show (`alice`).
fn display_name(principal: &str) -> String {
    match principal.split_once("::") {
        Some((_, name)) => name.trim_matches('"').to_string(),
        None => principal.to_string(),
    }
}

#[component]
pub fn WhoAmI() -> impl IntoView {
    let session = expect_context::<Session>();
    let principal = RwSignal::new(String::new());
    spawn_scoped(async move {
        match client()
            .who_am_i(authed(api::WhoAmIRequest {}, &session.token()))
            .await
        {
            Ok(me) => {
                let me = me.into_inner();
                session.set_pending(&me.pending_step);
                let _ = session.apply.try_set(me.apply);
                let _ = principal.try_set(me.principal);
            }
            Err(status) => session.check(&status),
        }
    });
    // avatar: the first letter of the name
    let initial = move || {
        display_name(&principal.get())
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
    };
    view! {
        <span class="avatar" aria-hidden="true">{initial}</span>
        <span class="user-name">{move || display_name(&principal.get())}</span>
    }
}

/// Live updates are applied in batches: the first message of a batch, then
/// whatever else arrives within this delay. Thousands of hosts (the initial
/// snapshot, a schedule firing on a whole assignment) then cost a few
/// signal updates instead of one per message.
const BATCH_MS: i32 = 150;

/// Resolves after `ms` milliseconds.
pub async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(window) = web_sys::window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

/// The next batch of a stream's messages (see [`BATCH_MS`]), and how the
/// stream ended if it did: `Some(Ok(()))` closed, `Some(Err(_))` failed.
pub(crate) async fn next_batch<T>(
    stream: &mut tonic::Streaming<T>,
) -> (Vec<T>, Option<Result<(), tonic::Status>>) {
    use futures::StreamExt;
    use futures::future::{Either, select};
    let mut batch = Vec::new();
    match stream.next().await {
        Some(Ok(message)) => batch.push(message),
        Some(Err(status)) => return (batch, Some(Err(status))),
        None => return (batch, Some(Ok(()))),
    }
    let mut timer = Box::pin(sleep_ms(BATCH_MS));
    loop {
        // `Streaming` keeps its state in itself: dropping `next()` loses nothing
        match select(stream.next(), timer.as_mut()).await {
            Either::Left((Some(Ok(message)), _)) => batch.push(message),
            Either::Left((Some(Err(status)), _)) => return (batch, Some(Err(status))),
            Either::Left((None, _)) => return (batch, Some(Ok(()))),
            Either::Right(_) => return (batch, None),
        }
    }
}

/// Follow WatchHosts into `hosts`.
pub fn watch_hosts(
    selector: api::HostSelector,
    hosts: RwSignal<BTreeMap<String, api::HostSummary>>,
    ready: RwSignal<bool>,
    error: RwSignal<Option<String>>,
) {
    let session = expect_context::<Session>();
    spawn_scoped(async move {
        let request = api::WatchHostsRequest {
            selector: Some(selector),
        };
        let mut stream = match client()
            .watch_hosts(authed(request, &session.token()))
            .await
        {
            Ok(response) => response.into_inner(),
            Err(status) => {
                session.check(&status);
                let _ = error.try_set(Some(status.message().to_string()));
                return;
            }
        };
        loop {
            let (batch, end) = next_batch(&mut stream).await;
            let mut snapshot_done = false;
            let changes: Vec<_> = batch
                .into_iter()
                .filter_map(|message| match message.event? {
                    host_event::Event::SnapshotDone(_) => {
                        snapshot_done = true;
                        None
                    }
                    event => Some(event),
                })
                .collect();
            if !changes.is_empty() {
                let _ = hosts.try_update(|map| {
                    for event in changes {
                        match event {
                            host_event::Event::Upsert(host) => {
                                map.insert(host.host_id.clone(), host);
                            }
                            host_event::Event::Removed(host_id) => {
                                map.remove(&host_id);
                            }
                            host_event::Event::SnapshotDone(_) => {}
                        }
                    }
                });
            }
            if snapshot_done {
                let _ = ready.try_set(true);
            }
            match end {
                None => {}
                Some(Ok(())) => {
                    let _ = error.try_set(Some(
                        "live view closed by the server, reload the page".into(),
                    ));
                    return;
                }
                Some(Err(status)) => {
                    session.check(&status);
                    let _ = error.try_set(Some(status.message().to_string()));
                    return;
                }
            }
        }
    });
}

#[component]
pub fn Hosts() -> impl IntoView {
    // every host: the app-wide feed (crate::feeds) ...
    let crate::feeds::Feeds {
        hosts: live_hosts,
        ready,
        error,
        ..
    } = expect_context::<crate::feeds::Feeds>();
    let session = expect_context::<Session>();
    // ... plus the defined ones that never ran (no host doc yet): one page
    // for hosts, observed or defined (host definitions: `crate::hostdefs`)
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
    // the catalog has no live feed: refreshed while the page is open
    let refresh = set_interval_with_handle(reload_catalog, std::time::Duration::from_secs(30)).ok();
    on_cleanup(move || {
        if let Some(handle) = refresh {
            handle.clear();
        }
    });
    let hosts = Memo::new(move |_| {
        live_hosts.with(|live| {
            hostdefs.with(|defs| {
                assignment_docs.with(|a| crate::hostdefs::with_never_run(live, defs, a))
            })
        })
    });
    let definitions =
        Memo::new(move |_| hostdefs.with(|d| crate::hostdefs::definitions_by_host(d)));
    // D25: the "Add a host" dialog
    let adding = RwSignal::new(false);

    // filters, all optional and combined (AND), all kept in the URL so a
    // filtered view can be shared (B8: `?q=`, `?state=`, `?assignment=`,
    // `?labels=`):
    // - plain search: words anywhere in the host's id, state, labels,
    //   assignments or error, no syntax;
    // - state (e.g. from the header's counts);
    // - assignment (`(unassigned)` for hosts without one);
    // - labels: a Loki-style selector (D26), as chips
    let query = use_query_map();
    let from_query = move |key: &str| query.with_untracked(|q| q.get(key)).unwrap_or_default();
    let search = RwSignal::new(from_query("q"));
    let state_filter = RwSignal::new(from_query("state"));
    let assignment = RwSignal::new(from_query("assignment"));
    let selector_text = RwSignal::new(from_query("labels"));
    let state = Memo::new(move |_| Some(state_filter.get()).filter(|s| !s.is_empty()));
    // the URL changed (a link, back / forward): follow it
    Effect::new(move |_| {
        let (q, st, a, l) = query.with(|q| {
            (
                q.get("q").unwrap_or_default(),
                q.get("state").unwrap_or_default(),
                q.get("assignment").unwrap_or_default(),
                q.get("labels").unwrap_or_default(),
            )
        });
        for (signal, value) in [
            (search, q),
            (state_filter, st),
            (assignment, a),
            (selector_text, l),
        ] {
            if signal.with_untracked(|v| *v != value) {
                signal.set(value);
            }
        }
    });
    let navigate = leptos_router::hooks::use_navigate();
    let location = leptos_router::hooks::use_location();
    // the filters changed: into the URL (replacing the entry, no history spam)
    Effect::new({
        let navigate = navigate.clone();
        move |_| {
            let url = hosts_url(&[
                ("q", search.get()),
                ("state", state_filter.get()),
                ("assignment", assignment.get()),
                ("labels", selector_text.get()),
            ]);
            // the router's search has no leading `?`
            let current = match location.search.get_untracked() {
                search if search.is_empty() => "/hosts".to_string(),
                search => format!("/hosts?{search}"),
            };
            if url != current && location.pathname.get_untracked() == "/hosts" {
                navigate(
                    &url,
                    leptos_router::NavigateOptions {
                        replace: true,
                        scroll: false,
                        ..Default::default()
                    },
                );
            }
        }
    });
    let selector = Memo::new(move |_| {
        selector_text.with(|text| {
            let text = text.trim();
            if text.is_empty() || text == "{}" {
                Ok(None)
            } else {
                LabelSelector::parse(text).map(Some)
            }
        })
    });
    // the sources defining each host, for the built-in `source` label
    let sources = Memo::new(move |_| {
        hostdefs.with(|defs| {
            let mut sources: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for def in defs {
                sources
                    .entry(crate::config::str_of(&def.item, "host_id"))
                    .or_default()
                    .push(crate::config::str_of(&def.item, "source_id"));
            }
            sources
        })
    });
    let labelled = Memo::new(move |_| {
        hosts.with(|hosts| {
            sources.with(|sources| {
                hosts
                    .values()
                    .map(|h| (h.host_id.clone(), labels_of(h, sources.get(&h.host_id))))
                    .collect::<Vec<_>>()
            })
        })
    });
    let assignment_names = Memo::new(move |_| {
        hosts.with(|hosts| {
            let mut names: Vec<String> = hosts
                .values()
                .flat_map(|h| h.assignments.iter().cloned())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            if hosts.values().any(|h| h.assignments.is_empty()) {
                names.push(UNASSIGNED.to_string());
            }
            names
        })
    });
    let state_counts = Memo::new(move |_| {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        hosts.with(|hosts| {
            for host in hosts.values() {
                *counts.entry(host_state(host).to_string()).or_default() += 1;
            }
        });
        counts.into_iter().collect::<Vec<_>>()
    });
    let filtering = move || {
        !search.with(|s| s.trim().is_empty())
            || state.with(Option::is_some)
            || !assignment.with(String::is_empty)
            || selector.with(|s| !matches!(s, Ok(None)))
    };
    let clear = move |_| {
        search.set(String::new());
        state_filter.set(String::new());
        assignment.set(String::new());
        selector_text.set(String::new());
    };

    // A3: sortable columns; D57: the user's default sort
    let sort = RwSignal::new(crate::ux::Sort::new("host", false));
    crate::columns::follow_default_sort("hosts", HOST_COLUMNS, sort);
    // every host the filters keep, in the table's order (paged below)
    let visible = Memo::new(move |_| {
        let words = search_words(&search.get());
        let state = state.get();
        let assignment = assignment.get();
        // an invalid selector filters nothing (its error is shown)
        let selector = selector.get().ok().flatten();
        let sort = sort.get();
        let mut list = sources.with(|sources| {
            hosts.with(|hosts| {
                hosts
                    .values()
                    .filter(|h| state.as_deref().is_none_or(|s| host_state(h) == s))
                    .filter(|h| match assignment.as_str() {
                        "" => true,
                        UNASSIGNED => h.assignments.is_empty(),
                        name => h.assignments.iter().any(|a| a == name),
                    })
                    .filter(|h| {
                        selector
                            .as_ref()
                            .is_none_or(|s| s.matches(&labels_of(h, sources.get(&h.host_id))))
                    })
                    .filter(|h| search_matches(h, &words))
                    .cloned()
                    .collect::<Vec<_>>()
            })
        });
        list.sort_by(|a, b| sort.apply(compare_hosts(sort.key, a, b)));
        list
    });
    // A3: a page of rows at a time, never silently
    let limit = RwSignal::new(PAGE);
    Effect::new(move |_| {
        visible.track();
        limit.set(crate::columns::page_size("hosts", PAGE));
    });
    // A4: hosts picked for a bulk Assess / Apply
    let picked = RwSignal::new(std::collections::BTreeSet::<String>::new());
    let all_picked = move || {
        visible.with(|v| !v.is_empty() && picked.with(|p| v.iter().all(|h| p.contains(&h.host_id))))
    };
    let run_picked = move |mode: api::Mode| {
        let ids: Vec<String> = picked.get_untracked().into_iter().collect();
        let n = ids.len();
        let label = job_label(mode as i32);
        let go = move || {
            spawn_local(async move {
                let request = api::RunNowRequest {
                    command_id: command_id("bulk"),
                    selector: Some(api::HostSelector {
                        hosts: ids,
                        ..Default::default()
                    }),
                    mode: mode as i32,
                    pool: String::new(),
                    ad_hoc_yaml: String::new(),
                    confirm_concurrent: false,
                    confirm_paused: false,
                    reason: String::new(),
                    waves: None,
                };
                match crate::team::run_now(session, request).await {
                    Ok(_) => {
                        crate::ux::toast(format!(
                            "{label} of {n} host(s) accepted: follow it on the Jobs page"
                        ));
                        let _ = picked.try_set(Default::default());
                    }
                    Err(status) => {
                        session.check(&status);
                        crate::ux::toast_error(format!("{label} refused: {}", status.message()));
                    }
                }
            });
        };
        let text = format!(
            "{label} the {n} selected host(s), each against every assignment selecting it?"
        );
        let ask = if mode == api::Mode::Apply {
            crate::ux::Ask::danger(
                format!("Apply {n} host(s)?"),
                format!("{text} Apply changes these hosts."),
                "Apply",
            )
        } else {
            crate::ux::Ask::plain(format!("Assess {n} host(s)?"), text, "Assess")
        };
        crate::ux::confirm_then(ask, go);
    };
    // A9: the filtered list, as shown (every page)
    let export = move |json: bool| {
        let defs = definitions.get_untracked();
        let rows = visible.get_untracked();
        let name = format!("regency-hosts-{}", crate::ux::today());
        if json {
            let list: Vec<serde_json::Value> = rows
                .iter()
                .map(|h| {
                    let (sources, addresses) = defs.get(&h.host_id).cloned().unwrap_or_default();
                    serde_json::json!({
                        "host": h.host_id,
                        "state": host_state(h),
                        "addresses": addresses,
                        "defined_by": sources,
                        "agent": h.agent,
                        "last_report": format_ms(h.state_at),
                        "last_seen": format_ms(h.last_seen),
                        "labels": h.labels.iter().collect::<BTreeMap<_, _>>(),
                        "assignments": h.assignments,
                        "error": h.error,
                    })
                })
                .collect();
            let text = serde_json::to_string_pretty(&list).unwrap_or_default();
            crate::ux::download(&format!("{name}.json"), "application/json", &text);
        } else {
            let mut text = crate::ux::csv_line(&[
                "host",
                "state",
                "addresses",
                "defined_by",
                "agent",
                "last_report",
                "last_seen",
                "labels",
                "assignments",
                "error",
            ]);
            for h in &rows {
                let (sources, addresses) = defs.get(&h.host_id).cloned().unwrap_or_default();
                let labels = h
                    .labels
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<BTreeSet<_>>();
                text.push_str(&crate::ux::csv_line(&[
                    h.host_id.clone(),
                    host_state(h).to_string(),
                    addresses.join(" "),
                    sources.join(" "),
                    h.agent.clone(),
                    format_ms(h.state_at),
                    format_ms(h.last_seen),
                    labels.into_iter().collect::<Vec<_>>().join(" "),
                    h.assignments.join(" "),
                    h.error.clone(),
                ]));
            }
            crate::ux::download(&format!("{name}.csv"), "text/csv", &text);
        }
    };
    let label_body = move || {
        view! {
            <crate::selectorinput::SelectorInput
                selector=Signal::derive(move || selector_text.get())
                set_selector=Callback::new(move |text: String| selector_text.set(text))
                hosts=Signal::derive(move || labelled.get()) />
        }
    };
    view! {
        <h1>"Hosts"</h1>
        <Show when=move || adding.get()>
            <crate::onboarding::AddHostDialog on_close=Callback::new(move |()| adding.set(false)) />
        </Show>
        <div class="card filters">
            <div class="filter-row">
                <label class="filter">"Search"
                    <input type="search" placeholder="Host, label, assignment…  ( / )" class="filter-search" data-search=""
                        prop:value=move || search.get() on:input=move |ev| search.set(event_target_value(&ev)) />
                </label>
                <label class="filter">"State"
                    <select on:change=move |ev| state_filter.set(event_target_value(&ev))>
                        <option value="" selected=move || state.with(Option::is_none)>"All states"</option>
                        {move || state_counts.get().into_iter().map(|(name, n)| {
                            let current = state.get().as_deref() == Some(name.as_str());
                            view! { <option value=name.clone() selected=current>{format!("{} ({n})", humanize(&name))}</option> }
                        }).collect::<Vec<_>>()}
                    </select>
                </label>
                <label class="filter">"Assignment"
                    <select on:change=move |ev| assignment.set(event_target_value(&ev))>
                        <option value="" selected=move || assignment.with(String::is_empty)>"All assignments"</option>
                        {move || assignment_names.get().into_iter().map(|name| {
                            let current = assignment.get() == name;
                            let text = if name == UNASSIGNED { "Unassigned".to_string() } else { name.clone() };
                            view! { <option value=name selected=current>{text}</option> }
                        }).collect::<Vec<_>>()}
                    </select>
                </label>
                <span class="spacer"></span>
                <button class="primary" on:click=move |_| adding.set(true)>"Add host"</button>
            </div>
            <div class="filter-labels">
                <div class="field-head">
                    <span class="field-label">"Labels (all filters must hold)"</span>
                </div>
                {label_body}
                {move || selector.get().err().map(|e| view! { <p class="error">{format!("Label selector: {e}")}</p> })}
            </div>
        </div>
        <div class="toolbar">
            <span class="muted">{move || if !ready.get() {
                "loading…".to_string()
            } else if filtering() {
                format!("{} of {} hosts, live", visible.with(Vec::len), hosts.with(|h| h.len()))
            } else {
                format!("{} hosts, live", hosts.with(|h| h.len()))
            }}</span>
            <span class="muted">{move || {
                let never = hosts.with(|h| h.values().filter(|h| h.compliance == "never_run").count());
                if never == 0 { String::new() } else { format!("({never} defined, never run)") }
            }}</span>
            <Show when=filtering>
                <button class="small" on:click=clear>"Clear filters"</button>
                <button class="small" title="Copy a link to this filtered view"
                    on:click=move |_| {
                        let href = web_sys::window().and_then(|w| w.location().href().ok()).unwrap_or_default();
                        crate::ux::copy_text(&href);
                    }>"Copy link"</button>
            </Show>
            // D38: named filters, the user's or the team's
            <crate::team::SavedViews page="hosts" path="/hosts" />
            <crate::columns::ColumnsMenu table="hosts" all=HOST_COLUMNS sort=sort default_page=PAGE
                label_keys=Signal::derive(move || labelled.with(|l| {
                    l.iter()
                        .flat_map(|(_, labels)| labels.iter().map(|(k, _)| k.clone()))
                        .filter(|k| k != "host")
                        .collect::<std::collections::BTreeSet<_>>()
                        .into_iter()
                        .collect::<Vec<_>>()
                })) />
            <span class="spacer"></span>
            <button class="small" title="The hosts shown (filters applied, every page), as CSV" on:click=move |_| export(false)>
                <crate::icons::Icon name="download" />" CSV"</button>
            <button class="small" title="The hosts shown (filters applied, every page), as JSON" on:click=move |_| export(true)>
                <crate::icons::Icon name="download" />" JSON"</button>
        </div>
        // A4: what to do with the picked hosts
        <Show when=move || picked.with(|p| !p.is_empty())>
            <div class="bulk-bar" role="toolbar" aria-label="Selected hosts">
                <b>{move || format!("{} selected", picked.with(|p| p.len()))}</b>
                <button title="Check the selected hosts against their assignments (read only)"
                    on:click=move |_| run_picked(api::Mode::Assess)>"Assess"</button>
                <button class="primary danger" title="Change the selected hosts to match their assignments"
                    on:click=move |_| run_picked(api::Mode::Apply)>{move || session.apply_label()}</button>
                <button class="small" on:click=move |_| picked.set(Default::default())>"Clear selection"</button>
            </div>
        </Show>
        <Show when=move || error.get().is_some()>
            <p class="error">{move || error.get()}</p>
        </Show>
        {move || {
        let columns_now = crate::columns::shown("hosts", HOST_COLUMNS);
        let head_columns = columns_now.clone();
        let columns_now = std::sync::Arc::new(columns_now);
        view! {
        <table class="hosts-table">
            <thead><tr>
                <th class="pick"><input type="checkbox" title="Select every host shown (all pages)"
                    prop:checked=all_picked
                    on:change=move |ev| {
                        let on = event_target_checked(&ev);
                        let ids: Vec<String> = visible.with_untracked(|v| v.iter().map(|h| h.host_id.clone()).collect());
                        picked.update(|p| for id in ids { if on { p.insert(id); } else { p.remove(&id); } });
                    } /></th>
                {head_columns.iter().map(|id| head_cell(HOST_COLUMNS, id, sort)).collect_view()}
            </tr></thead>
            <tbody>
                <For each=move || {
                    let defs = definitions.get();
                    let n = limit.get();
                    visible.with(|v| v.iter().take(n).cloned().map(|h| {
                        let def = defs.get(&h.host_id).cloned().unwrap_or_default();
                        (h, def)
                    }).collect::<Vec<_>>())
                } key=|(h, def)| (h.host_id.clone(), host_state(h).to_string(), h.state_at, h.last_seen, h.labels.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<BTreeMap<_, _>>(), h.assignments.clone(), h.conflicting, def.clone()) let:row>
                    {
                    let (host, (def_sources, addresses)) = row;
                    let cols = columns_now.clone();
                    let row_labels = sources.with_untracked(|s| labels_of(&host, s.get(&host.host_id)));
                    let agent = (!host.agent.is_empty()).then(|| host.agent.clone());
                    let undefined = def_sources.is_empty() && agent.is_none();
                    let id = host.host_id.clone();
                    let is_picked = Memo::new({
                        let id = id.clone();
                        move |_| picked.with(|p| p.contains(&id))
                    });
                    view! {
                    <tr class:picked=is_picked>
                        <td class="pick"><input type="checkbox" aria-label=format!("Select {id}") prop:checked=is_picked
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                let id = id.clone();
                                picked.update(|p| if on { p.insert(id); } else { p.remove(&id); });
                            } /></td>
                        {cols.iter().map(|column| match column.as_str() {
                            "host" => view! {
                                <td><a href=format!("/hosts/{}", host.host_id)>{host.host_id.clone()}</a>
                                    {host.conflicting.then(|| view! { " " <span class="badge error">"conflicting definitions"</span> })}
                                    {(!host.pending_fingerprints.is_empty()).then(|| view! { " " <span class="badge invalid">"certificate pending"</span> })}
                                    // D38: commented by the team (the latest note on hover)
                                    <crate::team::NoteMark host_id=host.host_id.clone() />
                                </td>
                            }.into_any(),
                            "state" => view! {
                                <td>{badge(host_state(&host).to_string())}
                                    {crate::pause::mark(host.pause.as_ref())}
                                    {(!host.error.is_empty()).then(|| view! { <div class="muted">{host.error.clone()}</div> })}</td>
                            }.into_any(),
                            "address" => view! { <td>{addresses.join(", ")}</td> }.into_any(),
                            "defined_by" => {
                                let agent = agent.clone();
                                view! {
                                    <td>{def_sources.join(", ")}
                                        {agent.map(|a| view! { " " <span class="badge" title="Reports by itself (agent-based host)">{a}</span> })}
                                        {undefined.then(|| view! { <span class="muted" title="Reports only: no definition tells runners how to reach it">"—"</span> })}
                                    </td>
                                }.into_any()
                            }
                            "report" => view! { <td>{crate::ux::when(host.state_at)}</td> }.into_any(),
                            "seen" => view! { <td>{crate::ux::when(host.last_seen)}</td> }.into_any(),
                            "labels" => view! { <td>{host.labels.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ")}</td> }.into_any(),
                            "assignments" => view! { <td>{host.assignments.join(", ")}</td> }.into_any(),
                            other => {
                                let values = crate::columns::label_key(other)
                                    .and_then(|key| row_labels.values_of(key).map(|v| v.iter().cloned().collect::<Vec<_>>().join(", ")))
                                    .unwrap_or_default();
                                view! { <td>{values}</td> }.into_any()
                            }
                        }).collect_view()}
                    </tr>
                    }
                    }
                </For>
            </tbody>
        </table>
        }
        }}
        {move || {
            let total = visible.with(Vec::len);
            let shown = total.min(limit.get());
            view! { <crate::attention::TableFoot shown=shown total=total more=Callback::new(move |()| limit.update(|l| *l += crate::columns::page_size("hosts", PAGE))) /> }
        }}
    }
}

/// Rows rendered at a time in long tables (A3), more on request.
const PAGE: usize = 200;

pub const fn column(
    id: &'static str,
    label: &'static str,
    sort: Option<&'static str>,
    default: bool,
) -> crate::columns::Column {
    crate::columns::Column {
        id,
        label,
        sort,
        default,
        fixed: false,
    }
}

/// D57: the Hosts table's columns.
pub const HOST_COLUMNS: &[crate::columns::Column] = &[
    crate::columns::Column {
        id: "host",
        label: "Host",
        sort: Some("host"),
        default: true,
        fixed: true,
    },
    column("state", "State", Some("state"), true),
    column("address", "Address", None, true),
    column("defined_by", "Defined by", None, true),
    column("report", "Last report", Some("report"), true),
    column("seen", "Last seen", Some("seen"), true),
    column("labels", "Labels", None, true),
    column("assignments", "Assignments", None, true),
];

/// A column header: sortable when the column sorts.
pub fn head_cell(
    all: &'static [crate::columns::Column],
    id: &str,
    sort: RwSignal<crate::ux::Sort>,
) -> AnyView {
    match all.iter().find(|c| c.id == id) {
        Some(crate::columns::Column {
            id: _,
            label,
            sort: Some(key),
            default: _,
            fixed: _,
        }) => view! { <crate::ux::SortTh key=*key label=*label sort=sort /> }.into_any(),
        Some(column) => view! { <th>{column.label}</th> }.into_any(),
        None => view! { <th title="Label">{crate::columns::header(all, id)}</th> }.into_any(),
    }
}

/// `/hosts?…` with the filters that are set.
fn hosts_url(params: &[(&str, String)]) -> String {
    page_url("/hosts", params)
}

pub(crate) fn page_url(path: &str, params: &[(&str, String)]) -> String {
    let query: Vec<String> = params
        .iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| format!("{k}={}", js_sys::encode_uri_component(v)))
        .collect();
    if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", query.join("&"))
    }
}

/// Two filters kept in the URL of `path` both ways (B8, saved views of D38):
/// the URL changing (link, back / forward, a saved view) sets them, they
/// changing replace the URL.
fn sync_query(path: &'static str, filters: [(&'static str, RwSignal<String>); 2]) {
    let query = use_query_map();
    Effect::new(move |_| {
        for (key, signal) in filters {
            let value = query.with(|q| q.get(key)).unwrap_or_default();
            if signal.with_untracked(|v| *v != value) {
                signal.set(value);
            }
        }
    });
    let navigate = leptos_router::hooks::use_navigate();
    let location = leptos_router::hooks::use_location();
    Effect::new(move |_| {
        let params: Vec<(&str, String)> = filters.iter().map(|(k, s)| (*k, s.get())).collect();
        let url = page_url(path, &params);
        let current = match location.search.get_untracked() {
            search if search.is_empty() => path.to_string(),
            search => format!("{path}?{search}"),
        };
        if url != current && location.pathname.get_untracked() == path {
            navigate(
                &url,
                leptos_router::NavigateOptions {
                    replace: true,
                    scroll: false,
                    ..Default::default()
                },
            );
        }
    });
}

/// The Hosts table's order for a column (`ux::Sort` keys); ties by host id.
fn compare_hosts(key: &str, a: &api::HostSummary, b: &api::HostSummary) -> std::cmp::Ordering {
    let by = match key {
        // worst first when ascending: what to look at
        "state" => severity(host_state(b))
            .cmp(&severity(host_state(a)))
            .then_with(|| host_state(a).cmp(host_state(b))),
        // newest first when ascending
        "report" => b.state_at.cmp(&a.state_at),
        "seen" => b.last_seen.cmp(&a.last_seen),
        _ => std::cmp::Ordering::Equal,
    };
    by.then_with(|| a.host_id.cmp(&b.host_id))
}

/// The Hosts page's choice for hosts without assignment.
const UNASSIGNED: &str = "(unassigned)";

/// A host's labels for label selectors (D26): its own (agent labels
/// included, D28), built-in `host` and `source` (its definitions' sources,
/// plus `regops` for a reporting agent).
pub(crate) fn labels_of(host: &api::HostSummary, sources: Option<&Vec<String>>) -> HostLabels {
    let labels: BTreeMap<String, String> = host
        .labels
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let agent = (!host.agent.is_empty()).then_some("regops");
    let sources = sources
        .into_iter()
        .flatten()
        .map(String::as_str)
        .chain(agent);
    HostLabels::new(&host.host_id, sources, engine_of(host), &labels)
}

/// D33: a host's engine label (`embedded` from an api that predates it).
pub fn engine_of(host: &api::HostSummary) -> &str {
    if host.engine.is_empty() {
        "embedded"
    } else {
        &host.engine
    }
}

/// The words of a plain search, lower case.
/// Label selector of the hosts whose id holds `word` (any case).
fn host_search_selector(word: &str) -> String {
    let pattern = format!("(?i).*{}.*", regex::escape(word));
    let quoted = pattern.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{{host=~\"{quoted}\"}}")
}

fn search_words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_lowercase).collect()
}

/// Plain search: every word appears (case-insensitive) in the host's id,
/// state, a label (`key=value`), an assignment or its error.
fn search_matches(host: &api::HostSummary, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let state = host_state(host);
    let mut haystack = format!(
        "{} {} {} {}",
        host.host_id,
        state,
        humanize(state),
        host.error
    );
    for (k, v) in &host.labels {
        haystack.push_str(&format!(" {k}={v}"));
    }
    for a in &host.assignments {
        haystack.push(' ');
        haystack.push_str(a);
    }
    let haystack = haystack.to_lowercase();
    words.iter().all(|w| haystack.contains(w.as_str()))
}

#[component]
pub fn HostPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let params = use_params_map();
    let host_id = params.read_untracked().get("id").unwrap_or_default();
    let repl_host = host_id.clone();
    let comment_host = host_id.clone();
    let hosts = RwSignal::new(BTreeMap::<String, api::HostSummary>::new());
    let ready = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    watch_hosts(
        api::HostSelector {
            hosts: vec![host_id.clone()],
            ..Default::default()
        },
        hosts,
        ready,
        error,
    );
    let summary = Memo::new({
        let host_id = host_id.clone();
        move |_| hosts.with(|hosts| hosts.get(&host_id).cloned())
    });

    // D24: the host's running jobs, live
    let host_jobs = RwSignal::new(BTreeMap::<String, api::JobSummary>::new());
    watch_jobs_of(
        Some(api::watch_jobs_request::Filter::Hosts(api::HostSelector {
            hosts: vec![host_id.clone()],
            ..Default::default()
        })),
        24,
        host_jobs,
        error,
    );
    let running = Signal::derive({
        let host_id = host_id.clone();
        move || host_jobs.with(|jobs| crate::live::running_jobs(jobs, &host_id))
    });
    // history rows whose log is open (D24)
    let logs_open = RwSignal::new(std::collections::BTreeSet::<String>::new());

    // history
    let reports = RwSignal::new(Vec::<api::ReportSummary>::new());
    // expanded history rows: job id -> its report (None while loading),
    // kept when collapsed so reopening needs no request
    let expanded = RwSignal::new(BTreeMap::<String, Option<String>>::new());
    let fetched = RwSignal::new(BTreeMap::<String, String>::new());
    let load_history = {
        let host_id = host_id.clone();
        move || {
            let host_id = host_id.clone();
            spawn_local(async move {
                let request = api::ListReportsRequest {
                    filter: Some(api::list_reports_request::Filter::HostId(host_id)),
                    page_size: 50,
                    page_token: String::new(),
                };
                match client()
                    .list_reports(authed(request, &session.token()))
                    .await
                {
                    Ok(response) => {
                        let _ = reports.try_set(response.into_inner().reports);
                    }
                    Err(status) => {
                        session.check(&status);
                        let _ = error.try_set(Some(status.message().to_string()));
                    }
                }
            });
        }
    };
    load_history();
    let toggle_report = move |job_id: String, month: String| {
        if expanded.with_untracked(|e| e.contains_key(&job_id)) {
            expanded.update(|e| {
                e.remove(&job_id);
            });
            return;
        }
        if let Some(json) = fetched.with_untracked(|f| f.get(&job_id).cloned()) {
            expanded.update(|e| {
                e.insert(job_id, Some(json));
            });
            return;
        }
        expanded.update(|e| {
            e.insert(job_id.clone(), None);
        });
        spawn_local(async move {
            let key = job_id.clone();
            match client()
                .get_report(authed(
                    api::GetReportRequest { job_id, month },
                    &session.token(),
                ))
                .await
            {
                Ok(response) => {
                    let json = response.into_inner().result_json;
                    let pretty = serde_json::from_str::<serde_json::Value>(&json)
                        .and_then(|v| serde_json::to_string_pretty(&v))
                        .unwrap_or(json);
                    let _ = fetched.try_update(|f| {
                        f.insert(key.clone(), pretty.clone());
                    });
                    // only if still open (the user may have collapsed it)
                    let _ = expanded.try_update(|e| {
                        if let Some(slot) = e.get_mut(&key) {
                            *slot = Some(pretty);
                        }
                    });
                }
                Err(status) => {
                    let _ = expanded.try_update(|e| {
                        e.remove(&key);
                    });
                    let _ = error.try_set(Some(status.message().to_string()));
                }
            }
        });
    };

    let message = RwSignal::new(None::<String>);
    let approve = {
        let host_id = host_id.clone();
        move |fingerprint: String| {
            let host_id = host_id.clone();
            spawn_local(async move {
                let request = api::ApproveCertificateRequest {
                    command_id: command_id("approve"),
                    host_id,
                    fingerprint,
                };
                let text = match client()
                    .approve_certificate(authed(request, &session.token()))
                    .await
                {
                    Ok(_) => {
                        crate::ux::toast("Certificate approval accepted");
                        "certificate approval accepted".to_string()
                    }
                    Err(status) => format!("refused: {}", status.message()),
                };
                let _ = message.try_set(Some(text));
            });
        }
    };
    // D8: manual deletion of the host and its jobs/reports
    let delete_host = {
        let host_id = host_id.clone();
        move || {
            let host_id = host_id.clone();
            let text = format!(
                "Delete {host_id} and all its jobs and reports? This cannot be undone. The host comes back if it reports again."
            );
            crate::ux::confirm_then(
                crate::ux::Ask::danger("Delete this host's data?", text, "Delete host data"),
                move || {
                    spawn_local(async move {
                        let request = api::DeleteHostRequest {
                            command_id: command_id("delete-host"),
                            host_id,
                        };
                        let text = match client()
                            .delete_host(authed(request, &session.token()))
                            .await
                        {
                            Ok(_) => {
                                crate::ux::toast("Deletion accepted");
                                "deletion accepted".to_string()
                            }
                            Err(status) => {
                                crate::ux::toast_error(format!(
                                    "Deletion refused: {}",
                                    status.message()
                                ));
                                format!("refused: {}", status.message())
                            }
                        };
                        let _ = message.try_set(Some(text));
                    });
                },
            );
        }
    };

    // a host defined in the catalog but never run has no host doc yet: its
    // effective state still comes from the catalog, so it can be assessed
    let explored = Signal::derive({
        let host_id = host_id.clone();
        move || {
            summary.get().or_else(|| {
                ready.get().then(|| api::HostSummary {
                    host_id: host_id.clone(),
                    ..Default::default()
                })
            })
        }
    });

    view! {
        <h1>{host_id.clone()}</h1>
        // D45: a pause is what matters first during an incident
        <crate::pause::HostPause host_id=host_id.clone()
            live=Signal::derive(move || summary.get().map(|host| host.pause)) />
        // D38: the team's notes first, before the host's state (handover)
        <section class="host-comments">
            <h2>"Comments"</h2>
            <crate::team::Comments target=format!("host:{comment_host}") />
        </section>
        <Show when=move || ready.get() && summary.with(Option::is_none)>
            <p class="muted">"No report yet for this host: it appears on the map after its first job."</p>
        </Show>
        <Show when=move || error.get().is_some()>
            <p class="error">{move || error.get()}</p>
        </Show>
        {move || summary.get().map(|host| {
            let approve = approve.clone();
            view! {
                <dl>
                    <dt>"State"</dt><dd>{badge(host_state(&host).to_string())} {failed_actions_mark(&host.failed_actions)} " " <span class="muted">{host.error.clone()}</span></dd>
                    <dt>"Assignments"</dt><dd>{assignments_line(&host)}{assignment_states(&host)}</dd>
                    <dt title="Each day of the last 30: compliant (tall green) or not, against its assignments">"Last 30 days"</dt>
                    <dd><crate::evidence::ComplianceTrend host_id=host.host_id.clone() /></dd>
                    {engine_lines(&host)}
                    {agent_lines(&host)}
                    <dt>"Last report"</dt><dd>{crate::ux::when(host.state_at)}</dd>
                    <dt>"First seen"</dt><dd>{crate::ux::when(host.first_seen)}</dd>
                    <dt>"Last seen"</dt><dd>{crate::ux::when(host.last_seen)}</dd>
                    {label_lines(&host.labels)}
                    <dt>"Certificate"</dt><dd>
                        {if host.pinned_fingerprint.is_empty() { "—".to_string() } else { format!("pinned {}", host.pinned_fingerprint) }}
                        {host.pending_fingerprints.iter().map(|fp| {
                            let fp = fp.clone();
                            let approve = approve.clone();
                            view! { <div>"pending " <code>{fp.clone()}</code> " "
                                <button on:click=move |_| approve(fp.clone())>"Approve"</button></div> }
                        }).collect::<Vec<_>>()}
                    </dd>
                </dl>
                <h2>"Remediations / actions"</h2>
                <pre>{serde_json::from_str::<serde_json::Value>(&host.items_json).and_then(|v| serde_json::to_string_pretty(&v)).unwrap_or_default()}</pre>
            }
        })}
        <crate::hostdefs::HostDefinitions host_id=host_id.clone() />
        <h2>"Live"</h2>
        <crate::live::HostLive running=running />
        <h2>"Effective desired state"</h2>
        <HostStateExplorer host=explored />
        <p class="muted">{move || message.get()}</p>

        <h2>"History " <button on:click=move |_| load_history()>"Refresh"</button></h2>
        <table>
            <thead><tr><th>"Finished"</th><th>"Job"</th><th>"Result"</th><th>"Origin"</th><th></th></tr></thead>
            <tbody>
                <For each=move || reports.get() key=|o| o.job_id.clone() let:report>
                    {
                        let (job_id, month) = (report.job_id.clone(), report.month.clone());
                        let toggle = toggle_report;
                        let open = Memo::new({
                            let job_id = job_id.clone();
                            move |_| expanded.with(|e| e.contains_key(&job_id))
                        });
                        let body = Memo::new({
                            let job_id = job_id.clone();
                            move |_| expanded.with(|e| e.get(&job_id).cloned().flatten())
                        });
                        let log_open = Memo::new({
                            let job_id = job_id.clone();
                            move |_| logs_open.with(|l| l.contains(&job_id))
                        });
                        let has_log = report.run_log.is_some();
                        let toggle_log = {
                            let job_id = job_id.clone();
                            move |_| logs_open.update(|l| {
                                if !l.remove(&job_id) {
                                    l.insert(job_id.clone());
                                }
                            })
                        };
                        let (log_job, log_month, finished_at) = (job_id.clone(), month.clone(), report.finished_at);
                        view! {
                            <tr class:expanded=open>
                                <td>{crate::ux::when(report.finished_at)}</td>
                                <td>{job_label(report.mode)} {report.ad_hoc.then(|| view! { <span class="tag" title="Ad hoc attribute: kept in history, does not set the host's state">"ad hoc"</span> })}</td>
                                <td>{badge(report.compliance.clone())} {failed_actions_mark(&report.failed_actions)} " " <span class="muted">{report.error.clone()}</span></td>
                                <td class="muted">{report.origin.clone()}</td>
                                <td><button aria-expanded=move || open.get().to_string() on:click=move |_| toggle(job_id.clone(), month.clone())>
                                    {move || if open.get() { "Hide" } else { "Details" }}</button>
                                    {has_log.then(|| view! {
                                        " " <button aria-expanded=move || log_open.get().to_string() on:click=toggle_log.clone()>
                                            {move || if log_open.get() { "Hide log" } else { "Log" }}</button>
                                    })}
                                    " " {crate::live::log_badge(report.run_log.as_ref())}</td>
                            </tr>
                            <Show when=move || log_open.get()>
                                <tr class="report-detail">
                                    <td colspan="5">
                                        <crate::live::RunLogView job_id=log_job.clone() month=log_month.clone() finished_at=finished_at />
                                    </td>
                                </tr>
                            </Show>
                            <Show when=move || open.get()>
                                <tr class="report-detail">
                                    <td colspan="5">
                                        {move || match body.get() {
                                            Some(json) => view! { <pre>{json}</pre> }.into_any(),
                                            None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                                        }}
                                    </td>
                                </tr>
                            </Show>
                        }
                    }
                </For>
            </tbody>
        </table>
        // D34: commands typed in REPL mode, apart from the jobs above
        <h2>"REPL history"</h2>
        <crate::repl::ReplHistory host_id=repl_host.clone() />
        // B9: destructive actions apart from the read-only history
        <section class="danger-zone">
            <h2>"Danger zone"</h2>
            <div class="danger-row">
                <div>
                    <b>"Delete host data"</b>
                    <p class="muted">"Removes this host, its jobs and its reports from regency. Its definitions stay; it comes back if it reports or is run again."</p>
                </div>
                <button class="danger" on:click=move |_| delete_host()>"Delete host data"</button>
            </div>
        </section>
    }
}

/// Follow WatchJobs (last `since_hours`) into `jobs`, and flash the hosts of
/// jobs only seen finished ([`Flashes`]).
pub fn watch_jobs(
    since_hours: u32,
    jobs: RwSignal<BTreeMap<String, api::JobSummary>>,
    flashes: RwSignal<Flashes>,
    error: RwSignal<Option<String>>,
) {
    follow_jobs(None, since_hours, jobs, Some(flashes), None, error)
}

/// Follow WatchJobs with a filter (job id, origin, hosts) into `jobs`.
pub fn watch_jobs_of(
    filter: Option<api::watch_jobs_request::Filter>,
    since_hours: u32,
    jobs: RwSignal<BTreeMap<String, api::JobSummary>>,
    error: RwSignal<Option<String>>,
) {
    follow_jobs(filter, since_hours, jobs, None, None, error)
}

/// [`watch_jobs_of`], telling in `truncated` whether the api left older jobs
/// of the period out.
pub fn watch_jobs_cut(
    filter: Option<api::watch_jobs_request::Filter>,
    since_hours: u32,
    jobs: RwSignal<BTreeMap<String, api::JobSummary>>,
    truncated: RwSignal<bool>,
    error: RwSignal<Option<String>>,
) {
    follow_jobs(filter, since_hours, jobs, None, Some(truncated), error)
}

/// Hosts drawn in the job colour for a moment although no job of theirs is
/// in progress: host id -> until when (ms since the epoch).
pub type Flashes = HashMap<String, f64>;

/// How long a host whose job was only seen finished stays in the job colour.
pub const FLASH_MS: f64 = 1_500.0;

/// Jobs that appeared in a batch already finished: their host was never
/// drawn as running (the job was quick, its PENDING / RUNNING updates were
/// merged by CouchDB's `_changes` or by the api for a slow client, or
/// fell in the same batch). Their hosts, to flash. Only jobs new after the
/// snapshot count; regops passes never have a running state (D7), they do
/// not flash.
fn finished_unseen(
    jobs: &mut BTreeMap<String, api::JobSummary>,
    upserts: Vec<(api::JobSummary, bool)>,
) -> Vec<String> {
    let fresh: Vec<String> = upserts
        .iter()
        .filter(|(job, live)| *live && !jobs.contains_key(&job.job_id))
        .map(|(job, _)| job.job_id.clone())
        .collect();
    for (job, _) in upserts {
        jobs.insert(job.job_id.clone(), job);
    }
    let mut hosts: Vec<String> = fresh
        .iter()
        .filter_map(|id| jobs.get(id))
        .filter(|job| !crate::live::is_running(&job.state) && job.origin != ORIGIN_REGOPS)
        .map(|job| job.host_id.clone())
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

/// `origin` of regops passes (regencylib's `messages::ORIGIN_REGOPS`).
const ORIGIN_REGOPS: &str = "regops";

fn follow_jobs(
    filter: Option<api::watch_jobs_request::Filter>,
    since_hours: u32,
    jobs: RwSignal<BTreeMap<String, api::JobSummary>>,
    flashes: Option<RwSignal<Flashes>>,
    truncated: Option<RwSignal<bool>>,
    error: RwSignal<Option<String>>,
) {
    let session = expect_context::<Session>();
    spawn_scoped(async move {
        let request = api::WatchJobsRequest {
            filter,
            since_hours,
        };
        let mut stream = match client().watch_jobs(authed(request, &session.token())).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                session.check(&status);
                let _ = error.try_set(Some(status.message().to_string()));
                return;
            }
        };
        let mut snapshot_done = false;
        loop {
            let (batch, end) = next_batch(&mut stream).await;
            // each upsert, and whether it came after the snapshot
            let mut upserts = Vec::with_capacity(batch.len());
            for message in batch {
                match message.event {
                    Some(job_event::Event::Upsert(job)) => upserts.push((job, snapshot_done)),
                    Some(job_event::Event::SnapshotDone(_)) => snapshot_done = true,
                    Some(job_event::Event::SnapshotTruncated(_)) => {
                        if let Some(truncated) = truncated {
                            let _ = truncated.try_set(true);
                        }
                    }
                    None => {}
                }
            }
            if !upserts.is_empty() {
                let hosts = jobs
                    .try_update(|map| finished_unseen(map, upserts))
                    .unwrap_or_default();
                if let Some(flashes) = flashes
                    && !hosts.is_empty()
                {
                    flash(flashes, hosts);
                }
            }
            match end {
                None => {}
                Some(Ok(())) => return,
                Some(Err(status)) => {
                    session.check(&status);
                    let _ = error.try_set(Some(status.message().to_string()));
                    return;
                }
            }
        }
    });
}

/// Draw `hosts` in the job colour for [`FLASH_MS`].
fn flash(flashes: RwSignal<Flashes>, hosts: Vec<String>) {
    let until = js_sys::Date::now() + FLASH_MS;
    let _ = flashes.try_update(|f| {
        for host in hosts {
            f.insert(host, until);
        }
    });
    set_timeout(
        move || {
            let now = js_sys::Date::now();
            // only notify when something expired (each flash has its timer)
            if flashes.with_untracked(|f| f.values().any(|t| *t <= now)) {
                let _ = flashes.try_update(|f| f.retain(|_, t| *t > now));
            }
        },
        std::time::Duration::from_millis(FLASH_MS as u64 + 20),
    );
}

#[component]
pub fn Jobs() -> impl IntoView {
    let session = expect_context::<Session>();
    let jobs = RwSignal::new(BTreeMap::<String, api::JobSummary>::new());
    let error = RwSignal::new(None::<String>);
    // the fleet's newest jobs only on a busy fleet: `truncated` says so
    let truncated = RwSignal::new(false);
    watch_jobs_cut(None, 24, jobs, truncated, error);
    // filters (B7: a way to narrow the list instead of a silent cut)
    let search = RwSignal::new(String::new());
    let state_filter = RwSignal::new(String::new());
    sync_query("/jobs", [("q", search), ("state", state_filter)]);
    // every job of the hosts whose id holds the search's first word, read by
    // host on the server (a few hundred hosts at most), merged into the list
    let host_word = RwSignal::new(String::new());
    let host_jobs = RwSignal::new(BTreeMap::<String, api::JobSummary>::new());
    Effect::new(move |_| {
        let word = search_words(&search.get())
            .into_iter()
            .next()
            .unwrap_or_default();
        set_timeout(
            move || {
                let current = search
                    .try_with_untracked(|s| search_words(s).into_iter().next().unwrap_or_default());
                if current.as_ref() == Some(&word) && host_word.get_untracked() != word {
                    host_word.set(word);
                }
            },
            std::time::Duration::from_millis(400),
        );
    });
    let host_stream = move || {
        let word = host_word.get();
        untrack(|| {
            host_jobs.set(BTreeMap::new());
            if !word.is_empty() {
                let selector = api::HostSelector {
                    selector: host_search_selector(&word),
                    ..Default::default()
                };
                watch_jobs_of(
                    Some(api::watch_jobs_request::Filter::Hosts(selector)),
                    24,
                    host_jobs,
                    error,
                );
            }
        });
    };
    let each_job = move |f: &mut dyn FnMut(&api::JobSummary)| {
        jobs.with(|jobs| {
            jobs.values().for_each(&mut *f);
            host_jobs.with(|extra| {
                extra
                    .values()
                    .filter(|j| !jobs.contains_key(&j.job_id))
                    .for_each(&mut *f)
            });
        })
    };
    let sort = RwSignal::new(crate::ux::Sort::new("created", false));
    crate::columns::follow_default_sort("jobs", JOB_COLUMNS, sort);
    let states = Memo::new(move |_| {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        each_job(&mut |job| *counts.entry(job.state.clone()).or_default() += 1);
        counts.into_iter().collect::<Vec<_>>()
    });
    let filtered = Memo::new(move |_| {
        let words = search_words(&search.get());
        let state = state_filter.get();
        let sort = sort.get();
        let mut list: Vec<api::JobSummary> = Vec::new();
        each_job(&mut |j| {
            let shown = (state.is_empty() || j.state == state)
                && (words.is_empty() || {
                    let hay = format!(
                        "{} {} {} {} {} {}",
                        j.host_id,
                        j.origin,
                        j.state,
                        j.compliance,
                        j.error,
                        job_label(j.mode)
                    )
                    .to_lowercase();
                    words.iter().all(|w| hay.contains(w.as_str()))
                });
            if shown {
                list.push(j.clone());
            }
        });
        list.sort_by(|a, b| sort.apply(compare_jobs(sort.key, a, b)));
        list
    });
    let limit = RwSignal::new(JOBS_PAGE);
    Effect::new(move |_| {
        search.track();
        state_filter.track();
        limit.set(crate::columns::page_size("jobs", JOBS_PAGE));
    });
    let cancel = move |job_id: String| {
        spawn_local(async move {
            let request = api::CancelJobRequest {
                command_id: command_id("cancel"),
                job_id,
            };
            match client().cancel_job(authed(request, &session.token())).await {
                Ok(_) => crate::ux::toast("Cancellation requested"),
                Err(status) => {
                    crate::ux::toast_error(format!("Cancel refused: {}", status.message()));
                    let _ = error.try_set(Some(format!("cancel refused: {}", status.message())));
                }
            }
        });
    };
    let export = move |json: bool| {
        let rows = filtered.get_untracked();
        let name = format!("regency-jobs-{}", crate::ux::today());
        if json {
            let list: Vec<serde_json::Value> = rows
                .iter()
                .map(|j| {
                    serde_json::json!({
                        "job": j.job_id,
                        "host": j.host_id,
                        "mode": job_label(j.mode),
                        "state": j.state,
                        "result": j.compliance,
                        "error": j.error,
                        "origin": j.origin,
                        "created": format_ms(j.created_at),
                        "updated": format_ms(j.updated_at),
                    })
                })
                .collect();
            let text = serde_json::to_string_pretty(&list).unwrap_or_default();
            crate::ux::download(&format!("{name}.json"), "application/json", &text);
        } else {
            let mut text = crate::ux::csv_line(&[
                "job", "host", "mode", "state", "result", "error", "origin", "created", "updated",
            ]);
            for j in &rows {
                text.push_str(&crate::ux::csv_line(&[
                    j.job_id.clone(),
                    j.host_id.clone(),
                    job_label(j.mode).to_string(),
                    j.state.clone(),
                    j.compliance.clone(),
                    j.error.clone(),
                    j.origin.clone(),
                    format_ms(j.created_at),
                    format_ms(j.updated_at),
                ]));
            }
            crate::ux::download(&format!("{name}.csv"), "text/csv", &text);
        }
    };
    // D24: rows whose live view / log is open
    let open = RwSignal::new(std::collections::BTreeSet::<String>::new());
    // D38: comments on jobs
    let comment_counts = RwSignal::new(BTreeMap::<String, usize>::new());
    let commenting = RwSignal::new(None::<(String, String)>);
    crate::team::load_job_comment_counts(session, comment_counts);
    view! {
        {move || commenting.get().map(|(job_id, host_id)| view! {
            <crate::team::JobCommentsDialog job_id host_id on_close=Callback::new(move |()| {
                commenting.set(None);
                crate::team::load_job_comment_counts(session, comment_counts);
            }) />
        })}
        <h1>"Jobs " <span class="muted">"(last 24 h, live)"</span></h1>
        <Show when=move || error.get().is_some()>
            <p class="error">{move || error.get()}</p>
        </Show>
        <div class="toolbar">
            <input type="search" placeholder="Host, origin, result…  ( / )" class="filter-search" data-search=""
                prop:value=move || search.get() on:input=move |ev| search.set(event_target_value(&ev)) />
            <select on:change=move |ev| state_filter.set(event_target_value(&ev))>
                <option value="" selected=move || state_filter.with(String::is_empty)>"All states"</option>
                {move || states.get().into_iter().map(|(name, n)| {
                    let current = state_filter.get() == name;
                    view! { <option value=name.clone() selected=current>{format!("{} ({n})", humanize(&name))}</option> }
                }).collect_view()}
            </select>
            {host_stream}
            <span class="muted">{move || {
                let mut total = 0;
                each_job(&mut |_| total += 1);
                let shown = filtered.with(Vec::len);
                if shown == total { format!("{total} jobs") } else { format!("{shown} of {total} jobs") }
            }}</span>
            <Show when=move || truncated.get()>
                <span class="muted" title="On a busy fleet the list holds the newest jobs of the last 24 h only. A search also reads every job of the hosts whose id holds its first word.">
                    "· newest jobs only: search a host for all of its jobs"</span>
            </Show>
            <span class="spacer"></span>
            <crate::team::SavedViews page="jobs" path="/jobs" />
            <crate::columns::ColumnsMenu table="jobs" all=JOB_COLUMNS sort=sort default_page=JOBS_PAGE
                label_keys=Signal::derive(Vec::new) />
            <button class="small" title="The jobs shown (filters applied, every page), as CSV" on:click=move |_| export(false)>
                <crate::icons::Icon name="download" />" CSV"</button>
            <button class="small" title="The jobs shown (filters applied, every page), as JSON" on:click=move |_| export(true)>
                <crate::icons::Icon name="download" />" JSON"</button>
        </div>
        {move || {
        let job_columns = std::sync::Arc::new(crate::columns::shown("jobs", JOB_COLUMNS));
        let head_columns = job_columns.clone();
        view! {
        <table>
            <thead><tr>
                {head_columns.iter().map(|id| head_cell(JOB_COLUMNS, id, sort)).collect_view()}
                <th></th>
            </tr></thead>
            <tbody>
                <For each=move || { let n = limit.get(); filtered.with(|f| f.iter().take(n).cloned().collect::<Vec<_>>()) }
                    key=|j| (j.job_id.clone(), j.state.clone(), j.updated_at) let:job>
                    {
                        let running = job.state == "PENDING" || job.state == "RUNNING";
                        let live = crate::live::is_running(&job.state);
                        let has_report = !job.report_month.is_empty();
                        let job_id = job.job_id.clone();
                        let is_open = Memo::new({
                            let job_id = job_id.clone();
                            move |_| open.with(|o| o.contains(&job_id))
                        });
                        let toggle = {
                            let job_id = job_id.clone();
                            move |_| open.update(|o| {
                                if !o.remove(&job_id) {
                                    o.insert(job_id.clone());
                                }
                            })
                        };
                        let detail_job = job.clone();
                        let span = (job_columns.len() + 1).to_string();
                        view! {
                            <tr>
                                {job_columns.iter().map(|column| match column.as_str() {
                                    "created" => view! { <td>{crate::ux::when(job.created_at)}</td> }.into_any(),
                                    "host" => view! { <td><a href=format!("/hosts/{}", job.host_id)>{job.host_id.clone()}</a></td> }.into_any(),
                                    "job" => view! { <td>{job_label(job.mode)}</td> }.into_any(),
                                    "state" => view! { <td>{badge(job.state.clone())}</td> }.into_any(),
                                    "result" => view! { <td>{(!job.compliance.is_empty()).then(|| badge(job.compliance.clone()))} {failed_actions_mark(&job.failed_actions)} " " <span class="muted">{job.error.clone()}</span></td> }.into_any(),
                                    "origin" => view! { <td class="muted">{origin_label(&job.origin)}</td> }.into_any(),
                                    "updated" => view! { <td>{crate::ux::when(job.updated_at)}</td> }.into_any(),
                                    "job_id" => view! { <td class="muted small"><code>{job.job_id.clone()}</code></td> }.into_any(),
                                    _ => view! { <td></td> }.into_any(),
                                }).collect_view()}
                                <td>
                                    {(live || has_report).then(|| view! {
                                        <button aria-expanded=move || is_open.get().to_string() on:click=toggle.clone()>
                                            {move || match (is_open.get(), live) {
                                                (true, _) => "Hide",
                                                (false, true) => "Live",
                                                (false, false) => "Log",
                                            }}</button> " "
                                    })}
                                    {running.then(|| view! { <button on:click=move |_| cancel(job_id.clone())>"Cancel"</button> })}
                                    {
                                        // D38: the team's notes on this job
                                        let (comment_job, comment_host) = (job.job_id.clone(), job.host_id.clone());
                                        let count_job = job.job_id.clone();
                                        view! {
                                            <button class="small" title="Comments on this job"
                                                on:click=move |_| commenting.set(Some((comment_job.clone(), comment_host.clone())))>
                                                {move || match comment_counts.with(|c| c.get(&count_job).copied().unwrap_or(0)) {
                                                    0 => "Comment".to_string(),
                                                    n => format!("Comments ({n})"),
                                                }}
                                            </button>
                                        }
                                    }
                                </td>
                            </tr>
                            <Show when=move || is_open.get()>
                                <tr class="report-detail">
                                    <td colspan=span.clone()>
                                        {
                                            let job = detail_job.clone();
                                            if live {
                                                view! { <crate::live::LiveJob job=job /> }.into_any()
                                            } else {
                                                view! { <crate::live::RunLogView job_id=job.job_id.clone() month=job.report_month.clone() finished_at=job.updated_at /> }.into_any()
                                            }
                                        }
                                    </td>
                                </tr>
                            </Show>
                        }
                    }
                </For>
            </tbody>
        </table>
        }
        }}
        {move || {
            let total = filtered.with(Vec::len);
            let shown = total.min(limit.get());
            view! { <crate::attention::TableFoot shown=shown total=total more=Callback::new(move |()| limit.update(|l| *l += crate::columns::page_size("jobs", JOBS_PAGE))) /> }
        }}
    }
}

/// Jobs rendered at a time (B7), more on request.
const JOBS_PAGE: usize = 500;

/// D57: the Jobs table's columns.
pub const JOB_COLUMNS: &[crate::columns::Column] = &[
    crate::columns::Column {
        id: "created",
        label: "Created",
        sort: Some("created"),
        default: true,
        fixed: true,
    },
    column("host", "Host", Some("host"), true),
    column("job", "Job", None, true),
    column("state", "State", Some("state"), true),
    column("result", "Result", None, true),
    column("origin", "Origin", Some("origin"), true),
    column("updated", "Updated", None, false),
    column("job_id", "Job id", None, false),
];

/// A job's origin as shown: a schedule's "Run now" (A10) is named as such.
pub fn origin_label(origin: &str) -> String {
    match crate::schedules::run_now_schedule(origin) {
        Some(schedule) => format!("{schedule} (run now)"),
        None => origin.to_string(),
    }
}

/// The Jobs table's order for a column (`ux::Sort` keys); ties by job id.
fn compare_jobs(key: &str, a: &api::JobSummary, b: &api::JobSummary) -> std::cmp::Ordering {
    let by = match key {
        // newest first when ascending
        "created" => b.created_at.cmp(&a.created_at),
        "host" => a.host_id.cmp(&b.host_id),
        "state" => a.state.cmp(&b.state),
        "origin" => a.origin.cmp(&b.origin),
        _ => std::cmp::Ordering::Equal,
    };
    by.then_with(|| a.job_id.cmp(&b.job_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, host: &str, state: &str, origin: &str) -> api::JobSummary {
        api::JobSummary {
            job_id: id.into(),
            host_id: host.into(),
            state: state.into(),
            origin: origin.into(),
            ..Default::default()
        }
    }

    #[test]
    fn hosts_of_jobs_only_seen_finished_flash() {
        let mut jobs: BTreeMap<String, api::JobSummary> = [
            ("seen".to_string(), job("seen", "h1", "RUNNING", "c")),
            ("old".to_string(), job("old", "h2", "COMPLETED", "c")),
        ]
        .into();
        let hosts = finished_unseen(
            &mut jobs,
            vec![
                // in the snapshot: never flashes
                (job("snap", "h0", "COMPLETED", "c"), false),
                // drawn running before: no flash
                (job("seen", "h1", "COMPLETED", "c"), true),
                // already known finished (resent): no flash
                (job("old", "h2", "COMPLETED", "c"), true),
                // PENDING and COMPLETED in one batch: never drawn running
                (job("quick", "h3", "PENDING", "c"), true),
                (job("quick", "h3", "COMPLETED", "c"), true),
                // only seen finished
                (job("merged", "h4", "COMPLETED", "c"), true),
                // still running: drawn running anyway
                (job("new", "h5", "RUNNING", "c"), true),
                // regops passes never run visibly
                (job("pass", "h6", "COMPLETED", "regops"), true),
            ],
        );
        assert_eq!(hosts, ["h3", "h4"]);
        assert_eq!(jobs.len(), 7);
        assert_eq!(jobs["seen"].state, "COMPLETED");
    }

    fn host() -> api::HostSummary {
        api::HostSummary {
            host_id: "web-01".into(),
            compliance: "non_compliant".into(),
            labels: [("env".to_string(), "prod".to_string())]
                .into_iter()
                .collect(),
            assignments: vec!["git/web".into()],
            effective_revision: "r".into(),
            state_revision: "r".into(),
            ..Default::default()
        }
    }

    #[test]
    fn plain_search_needs_no_syntax() {
        let h = host();
        let ok = |text: &str| search_matches(&h, &search_words(text));
        assert!(ok(""));
        assert!(ok("WEB"));
        assert!(ok("prod web-01"));
        assert!(ok("env=prod"));
        assert!(ok("non compliant"));
        assert!(ok("git/web"));
        assert!(!ok("staging"));
        assert!(!ok("web staging"));
    }

    #[test]
    fn a_host_search_selects_hosts_whose_id_holds_the_word() {
        let labels = |id: &str| {
            let mut h = host();
            h.host_id = id.into();
            labels_of(&h, None)
        };
        let sel = |word: &str| LabelSelector::parse(&host_search_selector(word)).unwrap();
        assert!(sel("as1-0014").matches(&labels("regops-as1-0014")));
        assert!(sel("web").matches(&labels("WEB-01.lab")));
        assert!(!sel("as1-0014").matches(&labels("regops-as1-0015")));
        assert!(sel("a.b").matches(&labels("x-a.b-y")));
        assert!(!sel("a.b").matches(&labels("x-axb-y")));
        assert!(sel(r#"q"\"#).matches(&labels(r#"pq"\r"#)));
    }

    #[test]
    fn label_selectors_see_built_in_labels() {
        let h = host();
        let sources = vec!["dataset".to_string()];
        let labels = labels_of(&h, Some(&sources));
        let sel = |text: &str| LabelSelector::parse(text).unwrap().matches(&labels);
        assert!(sel(r#"{env="prod"}"#));
        assert!(sel(r#"{host=~"web-.*", source="dataset"}"#));
        assert!(!sel(r#"{env!="prod"}"#));
        let mut agent = host();
        agent.agent = "regops".into();
        assert!(
            LabelSelector::parse(r#"{source="regops"}"#)
                .unwrap()
                .matches(&labels_of(&agent, None))
        );
    }
}
