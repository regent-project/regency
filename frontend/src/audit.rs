//! D37: the audit log (Administration → Audit log, `/config/audit`): who
//! signed in, failed to, changed what or was refused, newest first.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::Session;
use crate::client::api;
use crate::client::{authed, client, format_ms};
use crate::pages::humanize;
use crate::ux;

const PAGE: u32 = 100;

fn outcome_class(outcome: &str) -> &'static str {
    match outcome {
        "ok" => "badge compliant",
        "denied" => "badge non_compliant",
        _ => "badge failed",
    }
}

/// `User::"alice"` → `alice`; other principals as they are.
fn who(principal: &str) -> String {
    match principal.split_once("::") {
        Some(("User", name)) => name.trim_matches('"').to_string(),
        Some((kind, name)) => format!("{} ({kind})", name.trim_matches('"')),
        None => principal.to_string(),
    }
}

/// The audit log as CSV (A9's export).
fn csv(events: &[api::AuditEvent]) -> String {
    let mut text = ux::csv_line(&[
        "time",
        "principal",
        "kind",
        "via",
        "action",
        "target",
        "outcome",
        "detail",
        "address",
        "command_id",
        "ticket",
    ]);
    for e in events {
        text.push_str(&ux::csv_line(&[
            format_ms(e.at),
            e.principal.clone(),
            e.kind.clone(),
            e.via.clone(),
            e.action.clone(),
            e.target.clone(),
            e.outcome.clone(),
            e.detail.clone(),
            e.address.clone(),
            e.command_id.clone(),
            e.ticket.clone(),
        ]));
    }
    text
}

#[component]
pub fn AuditLog() -> impl IntoView {
    let session = expect_context::<Session>();
    let events = RwSignal::new(Vec::<api::AuditEvent>::new());
    let next = RwSignal::new(String::new());
    let loading = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let principal = RwSignal::new(String::new());
    let action = RwSignal::new(String::new());
    let outcome = RwSignal::new(String::new());
    let text = RwSignal::new(String::new());

    let fetch = move |more: bool| {
        loading.set(true);
        let request = api::ListAuditEventsRequest {
            before: if more {
                next.get_untracked()
            } else {
                String::new()
            },
            limit: PAGE,
            principal: principal.get_untracked().trim().to_string(),
            action: action.get_untracked().trim().to_string(),
            outcome: outcome.get_untracked(),
            text: text.get_untracked().trim().to_string(),
        };
        spawn_local(async move {
            match client()
                .list_audit_events(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let response = response.into_inner();
                    let _ = error.try_set(None);
                    let _ = next.try_set(response.next_before);
                    let _ = events.try_update(|list| {
                        if !more {
                            list.clear();
                        }
                        list.extend(response.events);
                    });
                }
                Err(status) => {
                    session.check(&status);
                    let _ = error.try_set(Some(status.message().to_string()));
                }
            }
            let _ = loading.try_set(false);
        });
    };
    fetch(false);
    // typing in a filter searches by itself, once it pauses
    let typed = StoredValue::new(0u32);
    let search_soon = move || {
        typed.update_value(|n| *n += 1);
        let mine = typed.get_value();
        set_timeout(
            move || {
                if typed.try_get_value() == Some(mine) {
                    fetch(false);
                }
            },
            std::time::Duration::from_millis(400),
        );
    };
    let field = move |hint: &'static str, signal: RwSignal<String>| {
        view! {
            <input type="search" placeholder=hint aria-label=hint prop:value=move || signal.get()
                on:input=move |ev| { signal.set(event_target_value(&ev)); search_soon(); } />
        }
    };

    let changed = RwSignal::new(None::<api::AuditEvent>);
    view! {
        <ux::PageHead title="Audit log" />
        <div class="toolbar">
            {field("Search", text)}
            {field("Who", principal)}
            {field("Action", action)}
            <select aria-label="Outcome" on:change=move |ev| { outcome.set(event_target_value(&ev)); fetch(false); }>
                <option value="">"All outcomes"</option>
                <option value="ok">"Ok"</option>
                <option value="denied">"Denied"</option>
                <option value="failed">"Failed"</option>
            </select>
            <span class="muted">{move || if loading.get() {
                "loading…".to_string()
            } else {
                format!("{} entries", events.with(Vec::len))
            }}</span>
            <span class="spacer"></span>
            <button class="small" title="The entries loaded, as CSV"
                on:click=move |_| ux::download("regency-audit.csv", "text/csv", &events.with(|e| csv(e)))>
                <crate::icons::Icon name="download" />" CSV"</button>
        </div>
        {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
        <table class="audit">
            <thead><tr>
                <th>"Time"</th><th>"Who"</th><th>"Action"</th><th>"Target"</th><th>"Ticket"</th><th>"Outcome"</th><th>"Detail"</th><th>"From"</th>
            </tr></thead>
            <tbody>
                <For each=move || events.get() key=|e| e.id.clone() let:event>
                    <tr>
                        <td class="nowrap">{ux::when(event.at)}</td>
                        <td title=format!("{} ({})", event.principal, if event.via.is_empty() { "—" } else { event.via.as_str() })>
                            {crate::links::who(&event.principal)}
                            // D54: machine principals stand out
                            {match event.kind.as_str() {
                                "agent" => Some(view! { " " <span class="badge unknown" title="AI agent (service account kind)">"agent"</span> }),
                                "ci" => Some(view! { " " <span class="badge unknown" title="CI / CD (service account kind)">"CI"</span> }),
                                "integration" => Some(view! { " " <span class="badge unknown" title="Integration (service account)">"integration"</span> }),
                                _ => None,
                            }}</td>
                        <td><code>{event.action.clone()}</code></td>
                        <td>{crate::links::target(&event.action, &event.target)}</td>
                        <td>{(!event.ticket.is_empty()).then(|| {
                            let ticket = event.ticket.clone();
                            view! { <button class="link" title="Everything done under this ticket"
                                on:click=move |_| { text.set(ticket.clone()); fetch(false); }>{event.ticket.clone()}</button> }
                        })}</td>
                        <td><span class=outcome_class(&event.outcome)>{humanize(&event.outcome)}</span></td>
                        <td class="muted">{event.detail.clone()}
                            {(!event.before.is_empty() || !event.after.is_empty()).then(|| {
                                let event = event.clone();
                                view! { " " <button
                                    on:click=move |_| changed.set(Some(event.clone()))>"Change"</button> }
                            })}</td>
                        <td class="nowrap muted">{event.address.clone()}</td>
                    </tr>
                </For>
            </tbody>
        </table>
        {move || changed.get().map(|event| view! {
            <ux::Modal size="large" title=format!("{} {}", event.action, event.target) on_close=move |()| changed.set(None)>
                <p class="muted">{who(&event.principal)} " · " {ux::when(event.at)}</p>
                {ux::labelled_diff(&event.before, &event.after, "Change", true, "json")}
            </ux::Modal>
        })}
        <Show when=move || !next.get().is_empty()>
            <div class="toolbar">
                <button disabled=move || loading.get() on:click=move |_| fetch(true)>"Older entries"</button>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn principals_read_as_names() {
        assert_eq!(who("User::\"alice\""), "alice");
        assert_eq!(who("ServiceAccount::\"ci\""), "ci (ServiceAccount)");
        assert_eq!(who("service:api"), "service:api");
    }

    #[test]
    fn csv_has_one_line_per_entry() {
        let event = api::AuditEvent {
            principal: "User::\"alice\"".into(),
            action: "login".into(),
            outcome: "denied".into(),
            detail: "invalid username, or password".into(),
            ..Default::default()
        };
        let text = csv(&[event]);
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("\"invalid username, or password\""));
    }
}
