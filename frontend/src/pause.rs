//! D45: Apply paused on a host (`puppet agent --disable "reason"`): the
//! mark shown wherever the host is, and the host page's pause / resume.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::Session;
use crate::client::{api, authed, client, command_id, format_ms};

/// e.g. `paused by alice until 2026-12-12 10:00:00: disk full`.
pub fn line(pause: &api::HostPauseInfo) -> String {
    let until = match pause.until {
        0 => "until resumed".to_string(),
        until => format!("until {}", format_ms(until)),
    };
    format!(
        "Apply paused by {} {until}: {}",
        crate::team::who(&pause.by),
        pause.reason
    )
}

/// The "paused" tag, with the pause on hover.
pub fn mark(pause: Option<&api::HostPauseInfo>) -> Option<impl IntoView + use<>> {
    pause.map(|pause| {
        view! { " " <span class="badge paused" title=line(pause)>"Apply paused"</span> }
    })
}

/// One `<dt>/<dd>` pair for host summaries.
pub fn lines(pause: Option<&api::HostPauseInfo>) -> Option<impl IntoView + use<>> {
    pause.map(|pause| {
        view! { <dt>"Apply"</dt><dd class="paused-line">{line(pause)}</dd> }
    })
}

const DURATIONS: [(&str, i64); 5] = [
    ("1 hour", 3_600_000),
    ("4 hours", 4 * 3_600_000),
    ("1 day", 24 * 3_600_000),
    ("1 week", 7 * 24 * 3_600_000),
    ("until resumed", 0),
];

/// The host page's pause card: the pause holding now (live from the host's
/// summary, else from ListPauses for a host never run) with *Resume*, or a
/// short form to pause Apply.
#[component]
pub fn HostPause(
    host_id: String,
    /// `Some(pause)` once the host's summary is known.
    live: Signal<Option<Option<api::HostPauseInfo>>>,
    /// The Pause Apply dialog is open.
    asking: RwSignal<bool>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let listed = RwSignal::new(None::<api::HostPauseInfo>);
    {
        let host_id = host_id.clone();
        spawn_local(async move {
            if let Ok(response) = client()
                .list_pauses(authed(api::ListPausesRequest {}, &session.token()))
                .await
            {
                let found = response
                    .into_inner()
                    .pauses
                    .into_iter()
                    .find(|p| p.host_id == host_id);
                let _ = listed.try_set(found);
            }
        });
    }
    let current = Signal::derive(move || match live.get() {
        Some(pause) => pause,
        None => listed.get(),
    });
    let reason = RwSignal::new(String::new());
    let duration = RwSignal::new(3_600_000_i64);
    let busy = RwSignal::new(false);
    let pause = {
        let host_id = host_id.clone();
        move |_| {
            let text = reason.get_untracked().trim().to_string();
            if text.is_empty() {
                crate::ux::toast_error("A reason is required");
                return;
            }
            let span = duration.get_untracked();
            let until = if span == 0 {
                0
            } else {
                js_sys::Date::now() as i64 + span
            };
            let request = api::PauseHostRequest {
                command_id: command_id("pause"),
                host_id: host_id.clone(),
                reason: text.clone(),
                until,
            };
            busy.set(true);
            let host_id = host_id.clone();
            spawn_local(async move {
                match client().pause_host(authed(request, &session.token())).await {
                    Ok(_) => {
                        crate::ux::toast("Apply paused on this host");
                        let _ = reason.try_set(String::new());
                        let _ = asking.try_set(false);
                        let _ = listed.try_set(Some(api::HostPauseInfo {
                            reason: text,
                            by: "you".to_string(),
                            since: js_sys::Date::now() as i64,
                            until,
                            host_id,
                        }));
                    }
                    Err(status) => {
                        session.check(&status);
                        crate::ux::toast_error(format!("Pause refused: {}", status.message()));
                    }
                }
                let _ = busy.try_set(false);
            });
        }
    };
    let resume = {
        let host_id = host_id.clone();
        move |_| {
            let request = api::ResumeHostRequest {
                command_id: command_id("resume"),
                host_id: host_id.clone(),
            };
            busy.set(true);
            spawn_local(async move {
                match client()
                    .resume_host(authed(request, &session.token()))
                    .await
                {
                    Ok(_) => {
                        crate::ux::toast("Apply resumed on this host");
                        let _ = listed.try_set(None);
                    }
                    Err(status) => {
                        session.check(&status);
                        crate::ux::toast_error(format!("Resume refused: {}", status.message()));
                    }
                }
                let _ = busy.try_set(false);
            });
        }
    };
    view! {
        <section class="host-pause">
            {move || match current.get() {
                Some(info) => view! {
                    <div class="pause-banner">
                        <span>{line(&info)}</span>
                        " " <span class="muted">{format!("since {}", format_ms(info.since))}</span>
                        " " <button disabled=move || busy.get() on:click=resume.clone()>"Resume Apply"</button>
                    </div>
                }.into_any(),
                None => ().into_any(),
            }}
            {move || asking.get().then(|| {
                let pause = pause.clone();
                view! {
                    <crate::ux::Modal title="Pause Apply" on_close=move |()| asking.set(false)>
                        <form class="form" on:submit=move |ev: leptos::ev::SubmitEvent| { ev.prevent_default(); pause(()); }>
                            <label>"Reason"
                                <input type="text" placeholder="emergency fix, ticket" maxlength="500"
                                    prop:value=move || reason.get()
                                    on:input=move |ev| reason.set(event_target_value(&ev)) /></label>
                            <label>"For"
                                <select on:change=move |ev| duration.set(event_target_value(&ev).parse().unwrap_or(0))>
                                    {DURATIONS.iter().map(|(label, ms)| view! {
                                        <option value=ms.to_string() selected=*ms == duration.get_untracked()>{*label}</option>
                                    }).collect::<Vec<_>>()}
                                </select></label>
                            <div class="toolbar">
                                <button class="primary" type="submit" disabled=move || busy.get()>"Pause Apply"</button>
                                <button type="button" on:click=move |_| asking.set(false)>"Cancel"</button>
                            </div>
                        </form>
                    </crate::ux::Modal>
                }
            })}
        </section>
    }
}
