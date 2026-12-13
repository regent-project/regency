//! D59: Apply in waves: the plan's fields (Apply dialog, Schedules form)
//! and the Rollouts page.

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::Session;
use crate::client::{api, authed, client, command_id};
use crate::team::who;
use crate::ux;

/// The plan as typed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WavesForm {
    pub on: bool,
    /// `1, 5, 25%`
    pub sizes: String,
    /// `0`, `2`, `10%`
    pub max_failures: String,
    /// empty = none, `manual`, or a duration (`10m`)
    pub pause: String,
    pub non_compliant_ok: bool,
    /// label selector of the hosts going first
    pub first: String,
}

impl WavesForm {
    pub fn new() -> Self {
        Self {
            sizes: "1, 10%, 50%".to_string(),
            ..Self::default()
        }
    }

    pub fn from_plan(plan: Option<&api::WavePlan>) -> Self {
        let Some(plan) = plan else {
            return Self::new();
        };
        Self {
            on: true,
            sizes: plan.sizes.join(", "),
            max_failures: plan.max_failures.clone(),
            pause: if plan.pause_manual {
                "manual".to_string()
            } else if plan.pause_sec > 0 {
                crate::schedules::format_duration(plan.pause_sec)
            } else {
                String::new()
            },
            non_compliant_ok: plan.non_compliant_is_ok,
            first: plan.first.clone(),
        }
    }

    /// `None` when off; api checks the rest.
    pub fn to_plan(&self) -> Result<Option<api::WavePlan>, String> {
        if !self.on {
            return Ok(None);
        }
        let sizes: Vec<String> = self
            .sizes
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if sizes.is_empty() {
            return Err("waves: give at least one size, e.g. 1, 10%, 50%".to_string());
        }
        let pause = self.pause.trim();
        let (pause_sec, pause_manual) = match pause {
            "" => (0, false),
            "manual" => (0, true),
            text => (crate::schedules::parse_duration(text)?, false),
        };
        Ok(Some(api::WavePlan {
            sizes,
            max_failures: self.max_failures.trim().to_string(),
            pause_sec,
            pause_manual,
            non_compliant_is_ok: self.non_compliant_ok,
            wave_timeout_sec: 0,
            first: self.first.trim().to_string(),
        }))
    }
}

#[component]
pub fn WavesFields(form: RwSignal<WavesForm>) -> impl IntoView {
    view! {
        <fieldset class="waves">
            <label class="check" title="Apply a few hosts first, then more, stopping by itself when a wave fails (like Ansible's serial)">
                <input type="checkbox" prop:checked=move || form.with(|f| f.on)
                    on:change=move |ev| form.update(|f| f.on = event_target_checked(&ev)) />
                "In waves"
            </label>
            <Show when=move || form.with(|f| f.on)>
                <label title="Hosts per wave; the last size repeats until every host is done">"Wave sizes"
                    <input type="text" placeholder="1, 10%, 50%" prop:value=move || form.with(|f| f.sizes.clone())
                        on:input=move |ev| form.update(|f| f.sizes = event_target_value(&ev)) /></label>
                <label title="The rollout stops when a wave has more failed hosts than this">"Failures allowed per wave"
                    <input type="text" placeholder="0" prop:value=move || form.with(|f| f.max_failures.clone())
                        on:input=move |ev| form.update(|f| f.max_failures = event_target_value(&ev)) /></label>
                <label title="Between waves: empty = none, a duration (10m), or manual (wait for Continue)">"Pause between waves"
                    <input type="text" placeholder="none, 10m or manual" prop:value=move || form.with(|f| f.pause.clone())
                        on:input=move |ev| form.update(|f| f.pause = event_target_value(&ev)) /></label>
                <label title="Label selector of the hosts going first (canaries)">"First"
                    <input type="text" placeholder=r#"{canary="true"}"# prop:value=move || form.with(|f| f.first.clone())
                        on:input=move |ev| form.update(|f| f.first = event_target_value(&ev)) /></label>
                <label class="check" title="By default a host still non-compliant after its Apply counts as failed">
                    <input type="checkbox" prop:checked=move || form.with(|f| f.non_compliant_ok)
                        on:change=move |ev| form.update(|f| f.non_compliant_ok = event_target_checked(&ev)) />
                    "Still non-compliant is not a failure"
                </label>
            </Show>
        </fieldset>
    }
}

fn state_class(state: &str) -> &'static str {
    match state {
        "COMPLETED" => "compliant",
        "STOPPED" => "failed",
        "WAITING" | "PAUSED" => "non_compliant",
        _ => "running",
    }
}

fn plan_text(plan: Option<&api::WavePlan>) -> String {
    let Some(plan) = plan else {
        return String::new();
    };
    let mut parts = vec![plan.sizes.join(", ")];
    if !plan.max_failures.is_empty() && plan.max_failures != "0" {
        parts.push(format!("≤ {} failed", plan.max_failures));
    }
    if plan.pause_manual {
        parts.push("manual".to_string());
    } else if plan.pause_sec > 0 {
        parts.push(format!(
            "pause {}",
            crate::schedules::format_duration(plan.pause_sec)
        ));
    }
    parts.join(" · ")
}

fn load(session: Session, rollouts: RwSignal<Vec<api::Rollout>>, active_only: bool) {
    spawn_local(async move {
        let request = api::ListRolloutsRequest {
            active_only,
            origin: String::new(),
        };
        match client()
            .list_rollouts(authed(request, &session.token()))
            .await
        {
            Ok(response) => {
                let _ = rollouts.try_set(response.into_inner().rollouts);
            }
            Err(status) => session.check(&status),
        }
    });
}

#[component]
pub fn RolloutsPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let rollouts = RwSignal::new(Vec::<api::Rollout>::new());
    let active_only = RwSignal::new(false);
    load(session, rollouts, false);
    let refresh = set_interval_with_handle(
        move || load(session, rollouts, active_only.get_untracked()),
        Duration::from_secs(5),
    )
    .ok();
    on_cleanup(move || {
        if let Some(handle) = refresh {
            handle.clear();
        }
    });
    let control = move |rollout: api::Rollout, action: &'static str| {
        let (label, ask) = match action {
            "stop" => (
                "Stop",
                ux::Ask::plain(
                    "Stop this rollout?",
                    "No new wave starts; the hosts of the wave in progress finish their Apply.",
                    "Stop",
                ),
            ),
            "stop_and_cancel" => (
                "Stop and cancel",
                ux::Ask::danger(
                    "Stop this rollout and cancel its wave?",
                    "No new wave starts and the jobs of the wave in progress are cancelled (each stops after its current change).",
                    "Stop and cancel",
                ),
            ),
            "continue" => (
                "Continue",
                ux::Ask::danger(
                    "Start the next wave?",
                    format!(
                        "{} more host(s) get their Apply now.",
                        rollout.next_hosts.len()
                    ),
                    "Continue",
                ),
            ),
            _ => (
                "Resume",
                ux::Ask::danger(
                    "Resume this rollout?",
                    "The failures so far are accepted and the next waves run.",
                    "Resume",
                ),
            ),
        };
        ux::confirm_then(ask, move || {
            spawn_local(async move {
                let request = api::ControlRolloutRequest {
                    command_id: command_id("rollout"),
                    rollout_id: rollout.rollout_id.clone(),
                    action: action.to_string(),
                };
                match client()
                    .control_rollout(authed(request, &session.token()))
                    .await
                {
                    Ok(_) => {
                        ux::toast(format!("{label}: done"));
                        set_timeout(
                            move || load(session, rollouts, active_only.get_untracked()),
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
        <h1>"Rollouts"</h1>
        <p class="muted small">"Applies in waves: a few hosts first, then more; a wave failing on more hosts than allowed stops the rollout."</p>
        <div class="toolbar">
            <label class="check"><input type="checkbox" prop:checked=move || active_only.get()
                on:change=move |ev| {
                    active_only.set(event_target_checked(&ev));
                    load(session, rollouts, event_target_checked(&ev));
                } />"In progress only"</label>
        </div>
        <section class="card">
            <table class="table">
                <thead><tr><th>"Started"</th><th>"By"</th><th>"What"</th><th>"Plan"</th><th>"Waves"</th><th>"Current wave"</th><th>"State"</th><th></th></tr></thead>
                <tbody>
                    {move || rollouts.get().into_iter().map(|r| {
                        let state = r.state.clone();
                        let active = matches!(state.as_str(), "RUNNING" | "PAUSED" | "WAITING");
                        let what = if r.schedule_id.is_empty() {
                            format!("run of {}", if r.assignments.is_empty() { "hosts".to_string() } else { r.assignments.join(", ") })
                        } else {
                            format!("schedule {}", r.schedule_id)
                        };
                        let current = r.waves.last().map(|w| {
                            let mut text = format!("{} ok · {} failed", w.ok, w.failed);
                            if w.running > 0 { text.push_str(&format!(" · {} running", w.running)); }
                            if w.skipped > 0 { text.push_str(&format!(" · {} skipped", w.skipped)); }
                            text
                        }).unwrap_or_default();
                        let waiting = matches!(state.as_str(), "PAUSED" | "WAITING");
                        let (stop, cancel_all, go, resume) = (r.clone(), r.clone(), r.clone(), r.clone());
                        let until = (r.paused_until > 0).then(|| format!(" until {}", crate::client::format_ms(r.paused_until)));
                        view! {
                            <tr>
                                <td>{ux::when(r.created_at)}</td>
                                <td><b>{who(&r.author)}</b></td>
                                <td>{what}<div class="muted small">{format!("{} host(s)", r.hosts)}</div></td>
                                <td class="small">{plan_text(r.plan.as_ref())}</td>
                                <td>{format!("{} / {}", r.waves.len(), r.planned_waves)}</td>
                                <td class="small">{current}</td>
                                <td><span class=format!("badge {}", state_class(&state))>{state.to_lowercase()}</span>
                                    {until.map(|u| view! { <span class="muted small">{u}</span> })}
                                    {(!r.reason.is_empty()).then(|| view! { <div class="muted small">{r.reason.clone()}</div> })}
                                </td>
                                <td class="actions">
                                    {waiting.then(|| view! { <button class="apply" on:click=move |_| control(go.clone(), "continue")>"Continue"</button> })}
                                    {active.then(|| view! {
                                        <button on:click=move |_| control(stop.clone(), "stop")>"Stop"</button>
                                        <button class="danger" on:click=move |_| control(cancel_all.clone(), "stop_and_cancel")>"Stop and cancel"</button>
                                    })}
                                    {(state == "STOPPED" && (r.waves.len() as u32) < r.planned_waves).then(|| view! {
                                        <button on:click=move |_| control(resume.clone(), "resume")>"Resume"</button>
                                    })}
                                </td>
                            </tr>
                        }
                    }).collect_view()}
                </tbody>
            </table>
            <Show when=move || rollouts.with(Vec::is_empty)>
                <p class="muted">"No rollout. Choose “In waves” when you Apply an assignment, or on an Apply schedule."</p>
            </Show>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_round_trips_a_plan() {
        let form = WavesForm {
            on: true,
            sizes: " 1, 5 ,25% ".to_string(),
            max_failures: "10%".to_string(),
            pause: "10m".to_string(),
            non_compliant_ok: true,
            first: r#"{canary="true"}"#.to_string(),
        };
        let plan = form.to_plan().unwrap().unwrap();
        assert_eq!(plan.sizes, ["1", "5", "25%"]);
        assert_eq!(plan.pause_sec, 600);
        let back = WavesForm::from_plan(Some(&plan));
        assert_eq!(back.sizes, "1, 5, 25%");
        assert_eq!(back.pause, "10m");
        assert!(back.non_compliant_ok);
        assert_eq!(WavesForm::new().to_plan(), Ok(None));
        let manual = WavesForm {
            pause: "manual".to_string(),
            ..form
        };
        assert!(manual.to_plan().unwrap().unwrap().pause_manual);
    }
}
