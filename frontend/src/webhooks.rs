//! D65: the Runbooks page's *Webhooks* tab. A webhook runs a runbook on the
//! host an alert names (Alertmanager, Grafana, any JSON), bounded by a label
//! selection, once per host and cooldown window. Its bearer token is shown
//! once, when it is made; *Rotate token* makes a new one.

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Map, Value, json};

use crate::Session;
use crate::client::{api, api_url, authed, client, command_id};
use crate::config::{Entry, load_catalog_with, message_view, report, str_of};
use crate::runbooks::{InputField, input_fields};
use crate::ux::Ask;

type Message = RwSignal<Option<(bool, String)>>;

const RELOAD_AFTER: Duration = Duration::from_millis(1200);

/// An input of the hook's runbook: a value, or read from the alert.
#[derive(Clone, Debug, PartialEq)]
struct HookInput {
    field: InputField,
    from_alert: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct HookForm {
    existing: bool,
    hook_id: String,
    runbook: String,
    inputs: Vec<HookInput>,
    generic: bool,
    host_from: String,
    selector: String,
    cooldown: String,
    enabled: bool,
    description: String,
}

impl HookForm {
    fn new(runbook: String, runbooks: &[Entry]) -> Self {
        let mut form = Self {
            existing: false,
            hook_id: String::new(),
            runbook: String::new(),
            inputs: Vec::new(),
            generic: false,
            host_from: String::new(),
            selector: String::new(),
            cooldown: "10m".into(),
            enabled: true,
            description: String::new(),
        };
        form.pick_runbook(runbook, runbooks);
        form
    }

    fn pick_runbook(&mut self, name: String, runbooks: &[Entry]) {
        self.inputs = runbook_item(runbooks, &name)
            .map(input_fields)
            .unwrap_or_default()
            .into_iter()
            .map(|field| HookInput {
                field,
                from_alert: false,
            })
            .collect();
        self.runbook = name;
    }

    fn from_hook(hook: &api::Hook, runbooks: &[Entry]) -> Self {
        let mut form = Self::new(hook.runbook.clone(), runbooks);
        form.existing = true;
        form.hook_id = hook.hook_id.clone();
        form.generic = hook.format == "generic";
        form.host_from = hook.host_from.clone();
        form.selector = hook.label_selector.clone();
        form.cooldown = crate::schedules::format_duration(hook.cooldown_sec);
        form.enabled = hook.enabled;
        form.description = hook.description.clone();
        let saved: Map<String, Value> = serde_json::from_str(&hook.inputs_json).unwrap_or_default();
        for input in &mut form.inputs {
            if let Some(Value::Object(value)) = saved.get(&input.field.name) {
                if let Some(Value::String(field)) = value.get("field") {
                    input.from_alert = true;
                    input.field.value = field.clone();
                } else if let Some(value) = value.get("value") {
                    input.field.value = crate::runbooks::field_text(value);
                }
            }
        }
        form
    }

    fn to_hook(&self) -> Result<api::Hook, String> {
        let hook_id = self.hook_id.trim();
        if hook_id.is_empty()
            || !hook_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err("name: letters, digits, '-', '_' or '.'".into());
        }
        if self.runbook.is_empty() {
            return Err("pick a runbook".into());
        }
        if self.selector.trim().is_empty() {
            return Err("pick the hosts it may touch, by labels or All hosts".into());
        }
        let mut inputs = Map::new();
        let literal: Vec<InputField> = self
            .inputs
            .iter()
            .filter(|input| !input.from_alert)
            .map(|input| input.field.clone())
            .collect();
        let values: Map<String, Value> =
            serde_json::from_str(&crate::runbooks::inputs_json(&literal)?).unwrap_or_default();
        for (name, value) in values {
            inputs.insert(name, json!({ "value": value }));
        }
        for input in self.inputs.iter().filter(|input| input.from_alert) {
            let field = input.field.value.trim();
            if field.is_empty() {
                return Err(format!("input {}: where in the alert", input.field.name));
            }
            inputs.insert(input.field.name.clone(), json!({ "field": field }));
        }
        Ok(api::Hook {
            hook_id: hook_id.to_string(),
            runbook: self.runbook.clone(),
            inputs_json: if inputs.is_empty() {
                String::new()
            } else {
                Value::Object(inputs).to_string()
            },
            format: if self.generic {
                "generic"
            } else {
                "alertmanager"
            }
            .into(),
            host_from: self.host_from.trim().to_string(),
            label_selector: self.selector.trim().to_string(),
            cooldown_sec: crate::schedules::parse_duration(&self.cooldown)?,
            enabled: self.enabled,
            description: self.description.trim().to_string(),
            ..Default::default()
        })
    }
}

fn runbook_item<'a>(runbooks: &'a [Entry], name: &str) -> Option<&'a Value> {
    runbooks
        .iter()
        .map(|entry| &entry.item)
        .find(|item| str_of(&item["runbook"], "Name") == name)
}

/// Why alerts were ignored, and what to do about it.
fn ignored_text(reason: &str) -> (&'static str, &'static str) {
    match reason {
        "not_understood" => ("Payload not understood", "Check the webhook's payload type"),
        "principal_refused" => (
            "Its account may not run it",
            "Save the webhook again as an allowed user",
        ),
        "no_host" => ("No host in the alert", "Check where the host is read from"),
        "unknown_host" => (
            "Unknown host",
            "Add the host, or check where it is read from",
        ),
        "outside_hosts" => ("Not an allowed host", "Widen the webhook's allowed hosts"),
        "run_refused" => ("Run refused", ""),
        "resolved" => ("Already resolved", "Nothing to do"),
        _ => ("Other", ""),
    }
}

#[component]
fn IgnoredAlerts(hook: api::Hook) -> impl IntoView {
    let host_from = hook.host_from.clone();
    let mut reasons = hook.ignored_by;
    // what needs someone first, then the latest
    reasons.sort_by_key(|i| (i.reason == "resolved", std::cmp::Reverse(i.last_at)));
    view! {
        <table>
            <thead><tr><th>"Reason"</th><th>"Alerts"</th><th>"Latest hosts"</th><th>"Last"</th></tr></thead>
            <tbody>
                {reasons.into_iter().map(|ignored| {
                    let (title, advice) = ignored_text(&ignored.reason);
                    let detail = match ignored.reason.as_str() {
                        "no_host" => format!("Read from {host_from}"),
                        _ => ignored.detail,
                    };
                    view! {
                        <tr>
                            <td><b>{title}</b>
                                {(!detail.is_empty()).then(|| view! { <div class="small">{detail}</div> })}
                                {(!advice.is_empty()).then(|| view! { <div class="muted small">{advice}</div> })}</td>
                            <td>{ignored.count}</td>
                            <td>{ignored.hosts.join(", ")}</td>
                            <td class="nowrap">{crate::ux::when(ignored.last_at)}</td>
                        </tr>
                    }
                }).collect_view()}
            </tbody>
        </table>
    }
}

pub fn hook_url(hook_id: &str) -> String {
    format!("{}/hooks/v1/{hook_id}", api_url())
}

/// An Alertmanager receiver posting to the hook.
pub fn alertmanager_snippet(hook_id: &str, url: &str, token: &str) -> String {
    format!(
        "receivers:\n  - name: regency-{hook_id}\n    webhook_configs:\n      - url: {url}\n        send_resolved: false\n        http_config:\n          authorization:\n            credentials: {token}\n"
    )
}

/// `message`: where a refusal is told, if anywhere.
pub(crate) fn load_hooks(
    session: Session,
    into: RwSignal<Vec<api::Hook>>,
    message: Option<Message>,
) {
    spawn_local(async move {
        match client()
            .list_hooks(authed(api::ListHooksRequest {}, &session.token()))
            .await
        {
            Ok(response) => {
                let mut hooks = response.into_inner().hooks;
                hooks.sort_by(|a, b| a.hook_id.cmp(&b.hook_id));
                crate::ux::set_if_changed(into, hooks);
            }
            Err(status) => {
                session.check(&status);
                if let Some(message) = message {
                    let _ = message.try_set(Some((false, status.message().to_string())));
                }
            }
        }
    });
}

#[component]
pub fn Webhooks() -> impl IntoView {
    let session = expect_context::<Session>();
    let hooks = RwSignal::new(Vec::<api::Hook>::new());
    let runbooks = RwSignal::new(Vec::<Entry>::new());
    let hostdefs = RwSignal::new(Vec::<Entry>::new());
    let error = RwSignal::new(None::<String>);
    let message: Message = RwSignal::new(None);
    let form = RwSignal::new(None::<HookForm>);
    // the token just made: (hook id, token), shown until closed
    let shown = RwSignal::new(None::<(String, String)>);
    let reload = move || load_hooks(session, hooks, Some(message));
    crate::ux::keep_fresh(reload);
    load_catalog_with(session, "runbook", runbooks, error);
    load_catalog_with(session, "hostdef", hostdefs, error);
    let hosts =
        crate::catalog::fleet_hosts(hostdefs, Signal::derive(move || form.with(Option::is_some)));
    let runbook_names = move || {
        runbooks.with(|list| {
            let mut names: Vec<String> = list
                .iter()
                .map(|e| str_of(&e.item["runbook"], "Name"))
                .collect();
            names.sort();
            names.dedup();
            names
        })
    };
    crate::links::open_from_url(
        "webhook",
        "",
        move |id| {
            if runbooks.with(Vec::is_empty) {
                return false;
            }
            let found = hooks.with(|h| h.iter().find(|h| h.hook_id == id).cloned());
            let Some(hook) = found else { return false };
            form.set(Some(
                runbooks.with_untracked(|list| HookForm::from_hook(&hook, list)),
            ));
            true
        },
        move || form.with(Option::is_some) || shown.with(Option::is_some),
        move || form.set(None),
    );
    let save = move |hook: api::Hook, rotate: bool| {
        spawn_local(async move {
            let hook_id = hook.hook_id.clone();
            let request = api::UpsertHookRequest {
                command_id: command_id("hook"),
                hook: Some(hook),
                rotate_token: rotate,
            };
            match client()
                .upsert_hook(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let token = response.into_inner().token;
                    if !token.is_empty() {
                        let _ = shown.try_set(Some((hook_id, token)));
                    }
                    report(message, session, Ok("saved".into()));
                    let _ = form.try_set(None);
                    set_timeout(reload, RELOAD_AFTER);
                }
                Err(status) => report(message, session, Err(status)),
            }
        });
    };
    let edit = move |f: fn(&mut HookForm, String)| {
        move |ev: leptos::ev::Event| {
            let value = event_target_value(&ev);
            form.update(|form| {
                if let Some(form) = form {
                    f(form, value)
                }
            });
        }
    };
    let why = RwSignal::new(None::<api::Hook>);
    let filter = RwSignal::new(String::new());
    crate::links::filter_from_url(filter);
    let visible = move || {
        let needle = filter.get();
        hooks
            .get()
            .into_iter()
            .filter(|h| {
                let text = format!(
                    "{} {} {} {}",
                    h.runbook, h.label_selector, h.description, h.run_as
                );
                crate::links::kept(&needle, &h.hook_id, &text)
            })
            .collect::<Vec<_>>()
    };
    let more_set = move || {
        form.with(|f| {
            f.as_ref()
                .map(|f| {
                    let mut set = vec![format!("cooldown {}", f.cooldown)];
                    if !f.description.is_empty() {
                        set.push(f.description.clone());
                    }
                    set
                })
                .unwrap_or_default()
        })
    };
    let read = move |f: fn(&HookForm) -> String| {
        move || form.with(|form| form.as_ref().map(f).unwrap_or_default())
    };

    view! {
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <div class="toolbar">
            <crate::ux::ListFilter filter what="webhook" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || hooks.with(Vec::len)) />
            <span class="spacer"></span>
            <button class="primary" disabled=move || runbooks.with(Vec::is_empty)
                on:click=move |_| {
                    let first = runbook_names().first().cloned().unwrap_or_default();
                    form.set(Some(runbooks.with_untracked(|list| HookForm::new(first, list))));
                }>"New webhook"</button>
        </div>
        <Show when=move || shown.get().is_some()>
            {move || shown.get().map(|(hook_id, token)| view! {
                <crate::ux::Modal title=format!("Token of {hook_id}") on_close=move |()| shown.set(None)>
                <div class="form">
                    <p class="warning">"Copy it now: it is shown only once."</p>
                    <label>"URL" <input readonly=true prop:value=hook_url(&hook_id) /></label>
                    <label>"Bearer token" <input readonly=true prop:value=token.clone() /></label>
                    <span class="field-label">"Alertmanager receiver"</span>
                    <crate::code::CodeView text=alertmanager_snippet(&hook_id, &hook_url(&hook_id), &token) language="yaml" />
                    <div class="toolbar"><button on:click=move |_| shown.set(None)>"Done"</button></div>
                </div>
                </crate::ux::Modal>
            })}
        </Show>
        {move || why.get().map(|hook| view! {
            <crate::ux::Modal title=format!("Alerts {} ignored", hook.hook_id) on_close=move |()| why.set(None)>
                <IgnoredAlerts hook />
            </crate::ux::Modal>
        })}
        <Show when=move || form.get().is_some()>
            <crate::ux::Modal size="full" message on_close=move |()| form.set(None)
                title=Signal::derive(move || match form.with(|f| f.as_ref().map(|f| (f.existing, f.hook_id.clone()))) {
                    Some((true, id)) => format!("Webhook {id}"),
                    _ => "New webhook".to_string(),
                })>
            <div class="form">
                <crate::ux::Step n=1 title="Alert">
                <div class="step-fields">
                <label>"Name"
                    <input prop:value=read(|f| f.hook_id.clone()) placeholder="disk-full"
                        prop:disabled=move || form.with(|f| f.as_ref().is_some_and(|f| f.existing))
                        on:input=edit(|f, v| f.hook_id = v) />
                </label>
                <label class="check" title="Runs as you: your rights are checked at every call">
                    <input type="checkbox" prop:checked=move || form.with(|f| f.as_ref().is_some_and(|f| f.enabled))
                        on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.enabled = on }); } />
                    " Enabled"
                </label>
                <label>"Payload"
                    <select on:change=edit(|f, v| f.generic = v == "generic")>
                        <option value="alertmanager" selected=move || form.with(|f| f.as_ref().is_some_and(|f| !f.generic))>"Alertmanager / Grafana alerting"</option>
                        <option value="generic" selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.generic))>"Any JSON object"</option>
                    </select>
                </label>
                <label>"Host from"
                    <input prop:value=read(|f| f.host_from.clone())
                        placeholder=move || if form.with(|f| f.as_ref().is_some_and(|f| f.generic)) { "/host" } else { "labels.instance" }
                        on:input=edit(|f, v| f.host_from = v) />
                </label>
                </div>
                </crate::ux::Step>
                <div class="editor-grid">
                <div class="column">
                <crate::ux::Step n=2 title="Allowed hosts" tip="Alerts naming other hosts are ignored">
                <crate::selectorinput::SelectorInput
                    selector=Signal::derive(move || form.with(|f| f.as_ref().map(|f| f.selector.clone()).unwrap_or_default()))
                    set_selector=Callback::new(move |text: String| form.update(|f| if let Some(f) = f { f.selector = text }))
                    hosts=Signal::derive(move || hosts.get())
                    all_hosts=true />
                </crate::ux::Step>
                <crate::ux::Step n=3 title="Runbook to run">
                <label>
                    <select aria-label="Runbook" on:change=move |ev| {
                        let name = event_target_value(&ev);
                        runbooks.with_untracked(|list| form.update(|f| if let Some(f) = f { f.pick_runbook(name, list) }));
                    }>
                        <For each=runbook_names key=|n| n.clone() let:name>
                            {
                                let (value, text) = (name.clone(), name.clone());
                                view! { <option value=value selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.runbook == name))>{text}</option> }
                            }
                        </For>
                    </select>
                </label>
                {move || form.with(|f| f.as_ref().filter(|f| !f.inputs.is_empty()).map(|f| {
                    let fields = f.inputs.iter().enumerate().map(|(index, input)| {
                        let from_alert = input.from_alert;
                        let set = Callback::new(move |v: String| form.update(|f| if let Some(f) = f { f.inputs[index].field.value = v }));
                        view! {
                            <div class="form-row">
                                {if from_alert {
                                    view! {
                                        <label>{format!("{} *", input.field.name)}
                                            <input placeholder="labels.mountpoint, annotations.summary or /a/b" prop:value=input.field.value.clone()
                                                on:input=move |ev| set.run(event_target_value(&ev)) />
                                        </label>
                                    }.into_any()
                                } else {
                                    view! { <crate::runbooks::InputControl input=input.field.clone() set=set /> }.into_any()
                                }}
                                <label class="check">
                                    <input type="checkbox" prop:checked=from_alert
                                        on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.inputs[index].from_alert = on }); } />
                                    " From the alert"
                                </label>
                            </div>
                        }
                    }).collect_view();
                    view! { <crate::runbooks::RunbookInputs runbook=f.runbook.clone()>{fields}</crate::runbooks::RunbookInputs> }
                }))}
                </crate::ux::Step>
                <crate::ux::Folded set=Signal::derive(more_set)>
                <label title="One run per host within this time"><span>"Cooldown " {crate::ux::docs_link("operations/jobs-schedules.html#webhooks")}</span>
                    <input class="short" prop:value=read(|f| f.cooldown.clone()) placeholder="10m"
                        on:input=edit(|f, v| f.cooldown = v) />
                </label>
                <label>"Description"
                    <input prop:value=read(|f| f.description.clone()) on:input=edit(|f, v| f.description = v) />
                </label>
                </crate::ux::Folded>
                </div>
                <div class="column">
                    <crate::labelpicker::MatchingHosts picked=true hosts=hosts
                        selector=Signal::derive(read(|f| f.selector.clone())) />
                </div>
                </div>
                <div class="toolbar">
                    <button class="primary" on:click=move |_| {
                        match form.get_untracked().map(|f| f.to_hook()) {
                            Some(Ok(hook)) => save(hook, false),
                            Some(Err(problem)) => message.set(Some((false, problem))),
                            None => {}
                        }
                    }>"Save"</button>
                    <button on:click=move |_| form.set(None)>"Cancel"</button>
                </div>
            </div>
            </crate::ux::Modal>
        </Show>
        <table>
            <thead><tr>
                <th>"Webhook"</th><th>"Runbook"</th><th>"Hosts"</th><th>"Cooldown"</th><th>"State"</th>
                <th>"Last call"</th><th title="Hosts it ran on">"Runs"</th><th title="Alerts that ran nothing">"Ignored"</th><th>"Run as"</th><th></th>
            </tr></thead>
            <tbody>
                <For each=visible key=|h| format!("{h:?}") let:hook>
                    {
                        let (to_edit, to_rotate, to_explain, to_toggle, to_delete) = (hook.clone(), hook.clone(), hook.clone(), hook.clone(), hook.hook_id.clone());
                        let enabled = hook.enabled;
                        view! {
                            <tr>
                                <td><a href=crate::links::hook_url(&hook.hook_id) title=hook.description.clone()>{hook.hook_id.clone()}</a></td>
                                <td>{crate::links::runbook(&hook.runbook)}</td>
                                <td>{crate::links::selector(&hook.label_selector)}</td>
                                <td>{crate::schedules::format_duration(hook.cooldown_sec)}</td>
                                <td>{crate::ux::enabled_badge(enabled)}</td>
                                <td class="nowrap">{if hook.last_call == 0 { "never".into_any() } else { crate::ux::when(hook.last_call).into_any() }}</td>
                                <td><a href=crate::links::jobs_url(&format!("hook.{}.", hook.hook_id)) title="Its jobs">{hook.accepted}</a></td>
                                <td class="nowrap">{hook.ignored}
                                    {(!hook.ignored_by.is_empty()).then(|| view! { " " <button class="small" on:click=move |_| why.set(Some(to_explain.clone()))>"Why?"</button> })}</td>
                                <td>{crate::links::who(&hook.run_as)}</td>
                                <td class="actions"><div class="row-buttons">
                                    <button on:click=move |_| form.set(Some(runbooks.with_untracked(|list| HookForm::from_hook(&to_edit, list))))>"Edit"</button>
                                    <button on:click=move |_| {
                                        let hook = to_rotate.clone();
                                        crate::ux::confirm_then(
                                            Ask::danger("Rotate the token?", format!("A new token for {}: the current one stops working at once.", hook.hook_id), "Rotate"),
                                            move || save(api::Hook { run_as: String::new(), ..hook.clone() }, true),
                                        );
                                    }>"Rotate token"</button>
                                    <button on:click=move |_| save(api::Hook { enabled: !enabled, run_as: String::new(), ..to_toggle.clone() }, false)>
                                        {if enabled { "Disable" } else { "Enable" }}
                                    </button>
                                    <button class="danger" on:click=move |_| {
                                        let hook_id = to_delete.clone();
                                        crate::ux::confirm_then(
                                            Ask::danger("Delete this webhook?", format!("Delete the webhook {hook_id}? Its calls will be refused."), "Delete"),
                                            move || {
                                                let hook_id = hook_id.clone();
                                                spawn_local(async move {
                                                    let request = api::DeleteHookRequest { command_id: command_id("hook-delete"), hook_id };
                                                    let result = client().delete_hook(authed(request, &session.token())).await.map(|_| "deleted".to_string());
                                                    report(message, session, result);
                                                    set_timeout(reload, RELOAD_AFTER);
                                                });
                                            },
                                        );
                                    }>"Delete"</button>
                                </div></td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
        <crate::ux::EmptyList what="webhook" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || hooks.with(Vec::len))
            error=Signal::derive(move || message.get().filter(|(ok, _)| !ok).map(|(_, text)| text)) />
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runbooks() -> Vec<Entry> {
        vec![Entry {
            doc_id: "runbook:ui:purge".into(),
            item: json!({
                "source_id": "ui",
                "runbook": { "Name": "purge", "From": "Host", "Inputs": {
                    "Days": { "Type": "Number", "Default": 7 },
                    "Mount": { "Type": "String" }
                } }
            }),
        }]
    }

    #[test]
    fn a_hook_round_trips_through_the_form() {
        let runbooks = runbooks();
        let mut form = HookForm::new("purge".into(), &runbooks);
        form.hook_id = "disk-full".into();
        assert!(form.to_hook().is_err(), "hosts needed");
        form.selector = r#"{role="web"}"#.into();
        let mount = form
            .inputs
            .iter()
            .position(|i| i.field.name == "Mount")
            .unwrap();
        assert!(form.to_hook().is_err(), "where in the alert");
        form.inputs[mount].from_alert = true;
        form.inputs[mount].field.value = "labels.mountpoint".into();
        let hook = form.to_hook().unwrap();
        assert_eq!(hook.cooldown_sec, 600);
        let inputs: Value = serde_json::from_str(&hook.inputs_json).unwrap();
        assert_eq!(
            inputs,
            json!({ "Days": { "value": 7.0 }, "Mount": { "field": "labels.mountpoint" } })
        );
        let back = HookForm::from_hook(&hook, &runbooks);
        assert!(back.existing && back.inputs[mount].from_alert);
        assert_eq!(back.to_hook().unwrap().inputs_json, hook.inputs_json);
    }

    #[test]
    fn the_snippet_names_url_and_token() {
        let snippet = alertmanager_snippet(
            "disk-full",
            "https://regency.example/hooks/v1/disk-full",
            "tok",
        );
        assert!(snippet.contains("/hooks/v1/disk-full"));
        assert!(snippet.contains("credentials: tok"));
    }
}
