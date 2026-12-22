//! Runbooks page (D63, D64): the catalog's runbooks (`runbook:` items),
//! edited for API/frontend sources and read-only for Git sources (D11);
//! scripts in the code editor (CodeMirror, syntax per interpreter), pasted
//! or uploaded; an ad hoc run on a host selection with its typed inputs
//! (`RunNow` with `runbook`: `runbook.run` + D47); history on the Jobs
//! page (`runbook:<name>`).

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Map, Value, json};

use crate::Session;
use crate::catalog::{CatalogData, catalog_hosts};
use crate::client::{api, command_id};
use crate::code::{CodeEditor, language_of, picked_text};
use crate::config::{
    Entry, delete_item, load_catalog_with, message_view, report, str_of, upsert_item,
};
use crate::ux::Ask;

const RELOAD_AFTER: std::time::Duration = std::time::Duration::from_millis(1200);

pub const INTERPRETERS: [&str; 6] = ["Sh", "Bash", "Pwsh", "PowerShell", "Python", "Cmd"];
const KINDS: [(&str, &str); 4] = [
    ("Script", "Script"),
    ("Service", "Service"),
    ("IisAppPool", "IIS app pool"),
    ("Other", "Other (YAML)"),
];
const SERVICE_DO: [&str; 4] = ["Start", "Stop", "Restart", "Reload"];
const POOL_DO: [&str; 4] = ["Start", "Stop", "Recycle", "Restart"];
const BECOME: [&str; 3] = ["None", "Sudo", "SudoRs"];
const INPUTS_PLACEHOLDER: &str = "pool:\n  Type: String\n  Required: true\n  Description: the IIS application pool\ndatabases:\n  Type: List\n  Default: [sales, stock]\n";

/// D63: interpreters that cannot stop at the first failing line (allowed,
/// with a warning).
pub fn interpreter_warning(interpreter: &str) -> Option<&'static str> {
    match interpreter {
        "Cmd" => Some("cmd does not stop at a failing line: prefer Pwsh (PowerShell 7.3+)"),
        "PowerShell" => Some(
            "Windows PowerShell 5.1 does not stop on a failing native command: prefer Pwsh (PowerShell 7.3+)",
        ),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActionForm {
    key: u64,
    name: String,
    become_: String,
    continue_on_error: bool,
    timeout: String,
    /// `Script`, `Service`, `IisAppPool` or `Other`.
    kind: String,
    interpreter: String,
    script: String,
    render: bool,
    /// Service or pool name.
    target: String,
    act: String,
    /// `Other`: the action's `Detail` as YAML (`Http: {Url: …}`).
    other: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunbookForm {
    source_id: String,
    existing: bool,
    read_only: bool,
    name: String,
    /// `Host` or `Runner`; empty until chosen (mandatory, no default).
    from: String,
    timeout: String,
    description: String,
    /// Declared inputs as YAML (name → Type, Required, Default, Description).
    inputs: String,
    actions: Vec<ActionForm>,
}

fn new_action(key: u64) -> ActionForm {
    ActionForm {
        key,
        become_: "None".into(),
        kind: "Script".into(),
        interpreter: "Bash".into(),
        act: "Restart".into(),
        ..Default::default()
    }
}

fn yaml_of(value: &Value) -> String {
    yaml_serde::to_string(value).unwrap_or_default()
}

/// The form of a stored runbook item.
pub fn form_of(item: &Value, read_only: bool) -> RunbookForm {
    let runbook = &item["runbook"];
    let actions = runbook["Actions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(index, action)| {
            let mut form = new_action(index as u64);
            form.name = str_of(action, "Name");
            form.become_ = action["Become"].as_str().unwrap_or("None").to_string();
            form.continue_on_error = action["ContinueOnError"].as_bool().unwrap_or(false);
            form.timeout = str_of(action, "Timeout");
            let detail = &action["Detail"];
            if let Some(script) = detail.get("Script").filter(|s| s.get("File").is_none()) {
                form.interpreter = str_of(script, "Interpreter");
                form.script = str_of(script, "Inline");
                form.render = script["Render"].as_bool().unwrap_or(false);
            } else if let Some(service) = detail.get("Service") {
                form.kind = "Service".into();
                form.target = str_of(service, "Name");
                form.act = str_of(service, "Do");
            } else if let Some(pool) = detail.get("IisAppPool") {
                form.kind = "IisAppPool".into();
                form.target = str_of(pool, "Name");
                form.act = str_of(pool, "Do");
            } else {
                form.kind = "Other".into();
                form.other = yaml_of(detail);
            }
            form
        })
        .collect();
    let inputs = runbook
        .get("Inputs")
        .filter(|i| i.as_object().is_some_and(|o| !o.is_empty()))
        .map(yaml_of)
        .unwrap_or_default();
    RunbookForm {
        source_id: str_of(item, "source_id"),
        existing: true,
        read_only,
        name: str_of(runbook, "Name"),
        from: str_of(runbook, "From"),
        timeout: str_of(runbook, "Timeout"),
        description: str_of(item, "description"),
        inputs,
        actions,
    }
}

/// The catalog item of a form, or why it cannot be saved (api checks the
/// rest with regent-sdk's `Runbook::check`).
pub fn item_of(form: &RunbookForm) -> Result<Value, String> {
    let name = form.name.trim();
    if name.is_empty() || name.contains(['/', ':']) {
        return Err("the name must be non-empty, without '/' or ':'".into());
    }
    if form.source_id.is_empty() {
        return Err("pick a source".into());
    }
    if !matches!(form.from.as_str(), "Host" | "Runner") {
        return Err("choose where it runs: on the host or on the runner".into());
    }
    if form.actions.is_empty() {
        return Err("a runbook needs at least one action".into());
    }
    let mut runbook = Map::new();
    runbook.insert("Name".into(), json!(name));
    runbook.insert("From".into(), json!(form.from));
    if !form.timeout.trim().is_empty() {
        runbook.insert("Timeout".into(), json!(form.timeout.trim()));
    }
    if !form.inputs.trim().is_empty() {
        let inputs: Value =
            yaml_serde::from_str(&form.inputs).map_err(|e| format!("inputs: {e}"))?;
        if !inputs.is_object() {
            return Err("inputs: a mapping of input names".into());
        }
        runbook.insert("Inputs".into(), inputs);
    }
    let mut actions = Vec::new();
    for (index, action) in form.actions.iter().enumerate() {
        let number = index + 1;
        let detail = match action.kind.as_str() {
            "Script" => {
                if action.script.trim().is_empty() {
                    return Err(format!("action {number}: the script is empty"));
                }
                let mut script =
                    json!({ "Interpreter": action.interpreter, "Inline": action.script });
                if action.render {
                    script["Render"] = json!(true);
                }
                json!({ "Script": script })
            }
            "Service" | "IisAppPool" => {
                if action.target.trim().is_empty() {
                    return Err(format!("action {number}: which one?"));
                }
                json!({ action.kind.clone(): { "Name": action.target.trim(), "Do": action.act } })
            }
            _ => {
                let detail: Value = yaml_serde::from_str(&action.other)
                    .map_err(|e| format!("action {number}: {e}"))?;
                if !detail.as_object().is_some_and(|o| o.len() == 1) {
                    return Err(format!(
                        "action {number}: one kind and its settings, e.g. `Http: {{Url: …}}`"
                    ));
                }
                detail
            }
        };
        let mut entry = Map::new();
        if !action.name.trim().is_empty() {
            entry.insert("Name".into(), json!(action.name.trim()));
        }
        if action.become_ != "None" && !action.become_.is_empty() {
            entry.insert("Become".into(), json!(action.become_));
        }
        if action.continue_on_error {
            entry.insert("ContinueOnError".into(), json!(true));
        }
        if !action.timeout.trim().is_empty() {
            entry.insert("Timeout".into(), json!(action.timeout.trim()));
        }
        entry.insert("Detail".into(), detail);
        actions.push(Value::Object(entry));
    }
    runbook.insert("Actions".into(), Value::Array(actions));
    let mut item = json!({
        "type": "runbook",
        "source_id": form.source_id,
        "runbook": Value::Object(runbook),
    });
    if !form.description.trim().is_empty() {
        item["description"] = json!(form.description.trim());
    }
    Ok(item)
}

/// A declared input of a runbook, as the run form shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct InputField {
    pub(crate) name: String,
    pub(crate) r#type: String,
    pub(crate) required: bool,
    pub(crate) description: String,
    pub(crate) value: String,
}

pub fn input_fields(item: &Value) -> Vec<InputField> {
    item["runbook"]["Inputs"]
        .as_object()
        .map(|inputs| {
            inputs
                .iter()
                .map(|(name, decl)| InputField {
                    name: name.clone(),
                    r#type: str_of(decl, "Type"),
                    required: decl["Required"].as_bool().unwrap_or(false),
                    description: str_of(decl, "Description"),
                    value: match &decl["Default"] {
                        Value::Null => String::new(),
                        Value::String(text) => text.clone(),
                        Value::Array(items) => items
                            .iter()
                            .map(|i| i.as_str().unwrap_or_default().to_string())
                            .collect::<Vec<_>>()
                            .join(", "),
                        other => other.to_string(),
                    },
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The fields of `item`'s inputs holding the values of a saved call
/// (`inputs_json`, as [`inputs_json`] writes it) instead of the defaults.
pub fn input_fields_with(item: &Value, given: &str) -> Vec<InputField> {
    let given: Map<String, Value> = serde_json::from_str(given).unwrap_or_default();
    input_fields(item)
        .into_iter()
        .map(|mut field| {
            if let Some(value) = given.get(&field.name) {
                field.value = match value {
                    Value::String(text) => text.clone(),
                    Value::Array(items) => items
                        .iter()
                        .map(|i| i.as_str().unwrap_or_default().to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                    Value::Object(secret) => match (secret.get("Provider"), secret.get("SecRef")) {
                        (Some(Value::String(provider)), Some(Value::String(reference))) => {
                            format!("{provider}:{reference}")
                        }
                        (_, Some(Value::String(reference))) => reference.clone(),
                        _ => value.to_string(),
                    },
                    other => other.to_string(),
                };
            }
            field
        })
        .collect()
}

/// The inputs of a run as JSON (api checks them against the declarations).
pub fn inputs_json(fields: &[InputField]) -> Result<String, String> {
    let mut inputs = Map::new();
    for field in fields {
        let text = field.value.trim();
        if text.is_empty() {
            if field.required {
                return Err(format!("input {} is required", field.name));
            }
            continue;
        }
        let value = match field.r#type.as_str() {
            "Number" => json!(
                text.parse::<f64>()
                    .map_err(|_| format!("input {}: a number", field.name))?
            ),
            "Bool" => json!(text == "true"),
            "List" => json!(
                text.split([',', '\n'])
                    .map(str::trim)
                    .filter(|i| !i.is_empty())
                    .collect::<Vec<_>>()
            ),
            "Secret" => match text.split_once(':') {
                Some((provider, reference)) => {
                    json!({ "Provider": provider.trim(), "SecRef": reference.trim() })
                }
                None => json!({ "SecRef": text }),
            },
            _ => json!(text),
        };
        inputs.insert(field.name.clone(), value);
    }
    Ok(if inputs.is_empty() {
        String::new()
    } else {
        Value::Object(inputs).to_string()
    })
}

/// Desired states naming the runbook `name` (`Remediate: !Runbook` or a
/// liveness' `OnFailure`), as `{source}/{name}`.
pub fn used_by(states: &[Entry], name: &str) -> Vec<String> {
    states
        .iter()
        .filter(|state| {
            state.item["state"]["Attributes"]
                .as_array()
                .is_some_and(|attributes| {
                    attributes
                        .iter()
                        .filter_map(crate::desired::runbook_of)
                        .any(|n| n == name)
                })
        })
        .map(|state| {
            format!(
                "{}/{}",
                str_of(&state.item, "source_id"),
                str_of(&state.item, "name")
            )
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
struct RunForm {
    runbook: String,
    selector: String,
    hosts: String,
    reason: String,
    inputs: Vec<InputField>,
}

type Message = RwSignal<Option<(bool, String)>>;

fn options(values: &[&'static str], current: String) -> impl IntoView + use<> {
    values
        .iter()
        .map(|value| {
            let selected = *value == current;
            view! { <option value=*value selected=selected>{*value}</option> }
        })
        .collect_view()
}

#[component]
fn ActionCard(form: RwSignal<Option<RunbookForm>>, key: u64) -> impl IntoView {
    let field = move |read: fn(&ActionForm) -> String| {
        form.with(|f| {
            f.as_ref()
                .and_then(|f| f.actions.iter().find(|a| a.key == key))
                .map(read)
                .unwrap_or_default()
        })
    };
    let update = move |write: Box<dyn FnOnce(&mut ActionForm)>| {
        form.update(|f| {
            if let Some(action) = f
                .as_mut()
                .and_then(|f| f.actions.iter_mut().find(|a| a.key == key))
            {
                write(action);
            }
        })
    };
    let read_only = move || form.with(|f| f.as_ref().is_some_and(|f| f.read_only));
    let kind = Memo::new(move |_| field(|a| a.kind.clone()));
    let index = move || {
        form.with(|f| {
            f.as_ref()
                .and_then(|f| f.actions.iter().position(|a| a.key == key))
                .unwrap_or(0)
        })
    };
    let shift = move |delta: isize| {
        form.update(|f| {
            if let Some(f) = f {
                let at = f.actions.iter().position(|a| a.key == key).unwrap_or(0) as isize;
                let to = at + delta;
                if to >= 0 && (to as usize) < f.actions.len() {
                    f.actions.swap(at as usize, to as usize);
                }
            }
        })
    };
    let upload = move |ev: leptos::ev::Event| {
        let target = event_target::<web_sys::Element>(&ev);
        spawn_local(async move {
            if let Some(text) = picked_text(&target.into()).await {
                update(Box::new(move |a| a.script = text));
            }
        });
    };
    view! {
        <div class="card runbook-action">
            <div class="form-row">
                <strong>{move || format!("Action {}", index() + 1)}</strong>
                <label>"Name"
                    <input placeholder="recycle the pool" prop:readonly=read_only prop:value=move || field(|a| a.name.clone())
                        on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.name = v)); } />
                </label>
                <label>"Kind"
                    <select prop:disabled=read_only on:change=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.kind = v)); }>
                        {move || KINDS.iter().map(|(value, text)| {
                            let selected = kind.get() == *value;
                            view! { <option value=*value selected=selected>{*text}</option> }
                        }).collect_view()}
                    </select>
                </label>
                <label title="Privilege escalation of this action">"Become"
                    <select prop:disabled=read_only on:change=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.become_ = v)); }>
                        {move || options(&BECOME, field(|a| a.become_.clone()))}
                    </select>
                </label>
                <label title="Default: what is left of the runbook's">"Timeout"
                    <input class="short" placeholder="5m" prop:readonly=read_only prop:value=move || field(|a| a.timeout.clone())
                        on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.timeout = v)); } />
                </label>
                <label class="check" title="Go on with the next action when this one fails (kept in the report)">
                    <input type="checkbox" prop:disabled=read_only prop:checked=move || form.with(|f| f.as_ref().and_then(|f| f.actions.iter().find(|a| a.key == key)).is_some_and(|a| a.continue_on_error))
                        on:change=move |ev| { let v = event_target_checked(&ev); update(Box::new(move |a| a.continue_on_error = v)); } />
                    "Continue on error"
                </label>
                <Show when=move || !read_only()>
                    <span class="spacer"></span>
                    <button title="Move up" on:click=move |_| shift(-1)>"↑"</button>
                    <button title="Move down" on:click=move |_| shift(1)>"↓"</button>
                    <button class="danger" on:click=move |_| form.update(|f| if let Some(f) = f { f.actions.retain(|a| a.key != key) })>"Remove"</button>
                </Show>
            </div>
            {move || match kind.get().as_str() {
                "Script" => view! {
                    <div class="form-row">
                        <label>"Interpreter"
                            <select prop:disabled=read_only on:change=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.interpreter = v)); }>
                                {move || options(&INTERPRETERS, field(|a| a.interpreter.clone()))}
                            </select>
                        </label>
                        <label class="check" title="Render the script as a Tera template with the host's vars and the inputs first">
                            <input type="checkbox" prop:disabled=read_only prop:checked=move || form.with(|f| f.as_ref().and_then(|f| f.actions.iter().find(|a| a.key == key)).is_some_and(|a| a.render))
                                on:change=move |ev| { let v = event_target_checked(&ev); update(Box::new(move |a| a.render = v)); } />
                            "Template"
                        </label>
                        <Show when=move || !read_only()>
                            <label class="upload" title="Replace the script with a file's content">"Upload…"
                                <input type="file" on:change=upload />
                            </label>
                        </Show>
                    </div>
                    {move || interpreter_warning(&field(|a| a.interpreter.clone()))
                        .map(|warning| view! { <p class="warning">"⚠ " {warning}</p> })}
                    <CodeEditor
                        value=Signal::derive(move || field(|a| a.script.clone()))
                        on_change=Callback::new(move |text: String| update(Box::new(move |a| a.script = text)))
                        language=Signal::derive(move || language_of(&field(|a| a.interpreter.clone())))
                        read_only=Signal::derive(read_only)
                        placeholder="set -e\nsystemctl restart app" />
                }.into_any(),
                "Service" | "IisAppPool" => {
                    let choices: &'static [&'static str] = if kind.get() == "Service" { &SERVICE_DO } else { &POOL_DO };
                    view! {
                        <div class="form-row">
                            <label>{if kind.get() == "Service" { "Service" } else { "Application pool" }}
                                <input prop:readonly=read_only prop:value=move || field(|a| a.target.clone())
                                    on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.target = v)); } />
                            </label>
                            <label>"Do"
                                <select prop:disabled=read_only on:change=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.act = v)); }>
                                    {move || options(choices, field(|a| a.act.clone()))}
                                </select>
                            </label>
                        </div>
                    }.into_any()
                }
                _ => view! {
                    <label>"Detail (YAML: one kind and its settings, e.g. Http: {Url: !Raw https://…, Status: [200]})"</label>
                    <CodeEditor
                        value=Signal::derive(move || field(|a| a.other.clone()))
                        on_change=Callback::new(move |text: String| update(Box::new(move |a| a.other = text)))
                        language=Signal::derive(|| "yaml")
                        read_only=Signal::derive(read_only) />
                }.into_any(),
            }}
        </div>
    }
}

/// D65: the Runbooks page, with its Webhooks tab (`?tab=webhooks`).
#[component]
pub fn RunbooksTabs() -> impl IntoView {
    let query = leptos_router::hooks::use_query_map();
    let webhooks = move || query.with(|q| q.get("tab").as_deref() == Some("webhooks"));
    view! {
        <h1>"Runbooks"</h1>
        <div class="page-tabs">
            <a href="/runbooks" class=move || if webhooks() { "" } else { "active" }>"Runbooks"</a>
            <a href="/runbooks?tab=webhooks" class=move || if webhooks() { "active" } else { "" }
                title="Monitoring alerts that run a runbook on the alerting host">"Webhooks"</a>
        </div>
        <Show when=webhooks fallback=|| view! { <RunbooksPage /> }>
            <crate::webhooks::Webhooks />
        </Show>
    }
}

#[component]
pub fn RunbooksPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let data = CatalogData::new();
    let runbooks = RwSignal::new(Vec::<Entry>::new());
    let schedules = RwSignal::new(Vec::<api::Schedule>::new());
    let schedules_error = RwSignal::new(None::<String>);
    let message: Message = RwSignal::new(None);
    let reload = move || {
        data.load(session);
        load_catalog_with(session, "runbook", runbooks, data.error);
        crate::schedules::load_schedules(session, schedules, schedules_error);
    };
    reload();
    let sources = data.sources;
    let form = RwSignal::new(None::<RunbookForm>);
    let run = RwSignal::new(None::<RunForm>);
    let filter = RwSignal::new(String::new());
    let next_key = StoredValue::new(1000u64);
    let hosts = Memo::new(move |_| data.hostdefs.with(|defs| catalog_hosts(defs)));

    let save = move || {
        let Some(current) = form.get_untracked() else {
            return;
        };
        match item_of(&current) {
            Ok(item) => spawn_local(async move {
                let result = upsert_item(session, item).await;
                let ok = result.is_ok();
                report(message, session, result);
                if ok {
                    let _ = form.try_set(None);
                    set_timeout(reload, RELOAD_AFTER);
                }
            }),
            Err(problem) => message.set(Some((false, problem))),
        }
    };
    let start_run = move || {
        let Some(current) = run.get_untracked() else {
            return;
        };
        let inputs_json = match inputs_json(&current.inputs) {
            Ok(json) => json,
            Err(problem) => {
                message.set(Some((false, problem)));
                return;
            }
        };
        let host_ids: Vec<String> = current
            .hosts
            .split([',', ' ', '\n'])
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_string)
            .collect();
        let selector = current.selector.trim().to_string();
        if host_ids.is_empty() && selector.is_empty() {
            message.set(Some((
                false,
                "say which hosts: ids or a label selector".into(),
            )));
            return;
        }
        let request = api::RunNowRequest {
            command_id: command_id("runbook"),
            selector: Some(api::HostSelector {
                hosts: host_ids,
                selector,
                ..Default::default()
            }),
            mode: api::Mode::Apply as i32,
            pool: String::new(),
            ad_hoc_yaml: String::new(),
            confirm_concurrent: false,
            confirm_paused: false,
            reason: current.reason.clone(),
            waves: None,
            runbook: Some(api::RunbookRun {
                name: current.runbook.clone(),
                inputs_json,
            }),
        };
        let name = current.runbook.clone();
        spawn_local(async move {
            let result = crate::team::run_now(session, request).await.map(|answer| {
                if answer.get_ref().pending_approval {
                    format!("Run of {name} waiting for approval")
                } else {
                    format!("Run of {name} accepted: follow it in Jobs (runbook:{name})")
                }
            });
            let ok = result.is_ok();
            report(message, session, result);
            if ok {
                let _ = run.try_set(None);
            }
        });
    };
    let visible = move || {
        let needle = filter.get().to_lowercase();
        runbooks
            .get()
            .into_iter()
            .filter(|e| needle.is_empty() || e.doc_id.to_lowercase().contains(&needle))
            .map(|e| {
                let kind = sources.kind_of(&str_of(&e.item, "source_id"));
                (e, kind)
            })
            .collect::<Vec<_>>()
    };
    let read_only = move || form.with(|f| f.as_ref().is_some_and(|f| f.read_only));
    let form_field = move |read: fn(&RunbookForm) -> String| {
        form.with(|f| f.as_ref().map(read).unwrap_or_default())
    };
    let action_keys = move || {
        form.with(|f| {
            f.as_ref()
                .map(|f| f.actions.iter().map(|a| a.key).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    };
    let add_action = move || {
        let key = next_key.get_value();
        next_key.set_value(key + 1);
        form.update(|f| {
            if let Some(f) = f {
                f.actions.push(new_action(key));
            }
        });
    };

    view! {
        <Show when=move || data.error.get().is_some()><p class="error">{move || data.error.get()}</p></Show>
        {message_view(message)}
        <div class="toolbar">
            <input placeholder="Filter" prop:value=move || filter.get() on:input=move |ev| filter.set(event_target_value(&ev)) />
            <button class="primary" disabled=move || sources.editable().is_empty()
                on:click=move |_| {
                    let key = next_key.get_value();
                    next_key.set_value(key + 1);
                    form.set(Some(RunbookForm {
                        source_id: sources.first_editable(),
                        actions: vec![new_action(key)],
                        ..Default::default()
                    }));
                }>"New runbook"</button>
            <button on:click=move |_| reload()>"Refresh"</button>
        </div>
        <Show when=move || form.get().is_some()>
            <div class="card form wide-form">
                <h2>{move || if read_only() { "Runbook (read-only: Git source)" } else { "Runbook" }}</h2>
                <div class="form-row">
                    <Show when=move || !form.with(|f| f.as_ref().is_some_and(|f| f.existing))
                        fallback=move || view! { <p class="muted">{move || form_field(|f| format!("{}/{}", f.source_id, f.name))}</p> }>
                        <label>"Source"
                            <select on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.source_id = v }); }>
                                {move || {
                                    let current = form_field(|f| f.source_id.clone());
                                    sources.editable().into_iter().map(|id| {
                                        let selected = id == current;
                                        view! { <option value=id.clone() selected=selected>{id.clone()}</option> }
                                    }).collect_view()
                                }}
                            </select>
                        </label>
                        <label title="Unique fleet-wide: attributes name it">"Name"
                            <input placeholder="recycle-app-pool" prop:value=move || form_field(|f| f.name.clone())
                                on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.name = v }); } />
                        </label>
                    </Show>
                    <label title="Mandatory: on the target host, or on the runner (regops alone cannot run Runner runbooks)">"Runs on"
                        <select prop:disabled=read_only on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.from = v }); }>
                            {move || {
                                let current = form_field(|f| f.from.clone());
                                view! {
                                    <option value="" selected=current.is_empty() disabled=true>"— choose —"</option>
                                    <option value="Host" selected=current == "Host">"the host"</option>
                                    <option value="Runner" selected=current == "Runner">"the runner"</option>
                                }
                            }}
                        </select>
                    </label>
                    <label title="The whole runbook's (default 10m)">"Timeout"
                        <input class="short" placeholder="10m" prop:readonly=read_only prop:value=move || form_field(|f| f.timeout.clone())
                            on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.timeout = v }); } />
                    </label>
                </div>
                <Show when=move || form_field(|f| f.from.clone()) == "Runner">
                    <p class="warning">"⚠ Agent-based hosts running on their own (regops) refuse runbooks that run on the runner."</p>
                </Show>
                <label>"Description"
                    <input prop:readonly=read_only prop:value=move || form_field(|f| f.description.clone())
                        on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.description = v }); } />
                </label>
                <label>"Inputs (YAML: name → Type String | Number | Bool | List | Secret, Required, Default, Description)"</label>
                <CodeEditor
                    value=Signal::derive(move || form_field(|f| f.inputs.clone()))
                    on_change=Callback::new(move |text: String| form.update(|f| if let Some(f) = f { f.inputs = text }))
                    language=Signal::derive(|| "yaml")
                    read_only=Signal::derive(read_only)
                    placeholder=INPUTS_PLACEHOLDER />
                <p class="muted">"Scripts get the host id, host vars, the triggering attribute, its check output and the inputs as environment variables (REGENT_*) and as JSON. The first failing line stops a script; the first failing action stops the runbook."</p>
                <For each=action_keys key=|k| *k let:key>
                    <ActionCard form=form key=key />
                </For>
                <div class="toolbar">
                    <Show when=move || !read_only()>
                        <button on:click=move |_| add_action()>"+ Action"</button>
                        <button class="primary" on:click=move |_| save()>"Save"</button>
                    </Show>
                    <button on:click=move |_| form.set(None)>{move || if read_only() { "Close" } else { "Cancel" }}</button>
                </div>
                <p class="muted">"You are responsible for what a runbook contains: scripts are not scanned for credentials. Use Secret inputs for secrets."</p>
            </div>
        </Show>
        <Show when=move || run.get().is_some()>
            <div class="card form">
                <h2>{move || run.with(|r| r.as_ref().map(|r| format!("Run {} (Apply)", r.runbook)).unwrap_or_default())}</h2>
                <label>"Hosts (ids)"
                    <input placeholder="web-01, web-02" prop:value=move || run.with(|r| r.as_ref().map(|r| r.hosts.clone()).unwrap_or_default())
                        on:input=move |ev| { let v = event_target_value(&ev); run.update(|r| if let Some(r) = r { r.hosts = v }); } />
                </label>
                <label>"or Labels"</label>
                <crate::selectorinput::SelectorInput
                    selector=Signal::derive(move || run.with(|r| r.as_ref().map(|r| r.selector.clone()).unwrap_or_default()))
                    set_selector=Callback::new(move |text: String| run.update(|r| if let Some(r) = r { r.selector = text }))
                    hosts=Signal::derive(move || hosts.get()) />
                {move || run.with(|r| r.as_ref().map(|r| r.inputs.iter().enumerate().map(|(index, input)| {
                    let label = format!("{}{} ({})", input.name, if input.required { " *" } else { "" }, input.r#type);
                    let placeholder = match input.r#type.as_str() {
                        "List" => "a, b, c".to_string(),
                        "Bool" => "true / false".to_string(),
                        "Secret" => "provider:reference".to_string(),
                        _ => String::new(),
                    };
                    let title = input.description.clone();
                    view! {
                        <label title=title>{label}
                            <input placeholder=placeholder prop:value=input.value.clone()
                                on:input=move |ev| { let v = event_target_value(&ev); run.update(|r| if let Some(r) = r { r.inputs[index].value = v }); } />
                        </label>
                    }
                }).collect_view()))}
                <label>"Reason (shown to approvers)"
                    <input prop:value=move || run.with(|r| r.as_ref().map(|r| r.reason.clone()).unwrap_or_default())
                        on:input=move |ev| { let v = event_target_value(&ev); run.update(|r| if let Some(r) = r { r.reason = v }); } />
                </label>
                <div class="toolbar">
                    <button class="primary apply" on:click=move |_| {
                        let name = run.with_untracked(|r| r.as_ref().map(|r| r.runbook.clone()).unwrap_or_default());
                        crate::ux::confirm_then(
                            Ask::danger("Run this runbook?", format!("Run {name} on the selected hosts? It changes them."), "Run"),
                            start_run,
                        );
                    }>"Run"</button>
                    <button on:click=move |_| run.set(None)>"Cancel"</button>
                </div>
            </div>
        </Show>
        <table>
            <thead><tr><th>"Runbook"</th><th>"Source"</th><th>"Runs on"</th><th>"Actions"</th><th>"Inputs"</th><th>"Used by"</th><th title="Schedules running it (Schedules page)">"Schedules"</th><th>"Revision"</th><th></th></tr></thead>
            <tbody>
                <For each=visible key=|(e, kind)| (e.doc_id.clone(), str_of(&e.item, "revision"), kind.clone()) let:row>
                    {
                        let (entry, kind) = row;
                        let item = entry.item.clone();
                        let source_id = str_of(&item, "source_id");
                        let name = str_of(&item["runbook"], "Name");
                        // unknown until the sources are loaded: read-only meanwhile
                        let editable = kind != "git" && kind != "?";
                        let from = str_of(&item["runbook"], "From");
                        let count = item["runbook"]["Actions"].as_array().map(Vec::len).unwrap_or(0);
                        let inputs: Vec<String> = item["runbook"]["Inputs"].as_object()
                            .map(|o| o.keys().cloned().collect()).unwrap_or_default();
                        let revision: String = str_of(&item, "revision").chars().take(12).collect();
                        let description = str_of(&item, "description");
                        let (usage_name, delete_name, history) = (name.clone(), name.clone(), format!("/jobs?q=runbook:{name}"));
                        let (open_item, run_item, doc_id) = (item.clone(), item.clone(), entry.doc_id.clone());
                        view! {
                            <tr>
                                <td title=description>{name.clone()}</td>
                                <td>{source_id.clone()} " " <span class="badge">{kind.clone()}</span></td>
                                <td>{from}</td>
                                <td>{count}</td>
                                <td>{inputs.join(", ")}</td>
                                <td>{move || data.states.with(|s| used_by(s, &usage_name)).join(", ")}</td>
                                <td>{
                                    let name = name.clone();
                                    move || schedules.with(|list| list.iter()
                                        .filter(|s| s.runbook.as_ref().is_some_and(|r| r.name == name))
                                        .map(|s| s.schedule_id.clone())
                                        .collect::<Vec<_>>()
                                        .join(", "))
                                }</td>
                                <td class="muted"><code>{revision}</code></td>
                                <td>
                                    <button on:click=move |_| form.set(Some(form_of(&open_item, !editable)))>{if editable { "Edit" } else { "View" }}</button>
                                    <button class="apply" on:click=move |_| run.set(Some(RunForm {
                                        runbook: str_of(&run_item["runbook"], "Name"),
                                        inputs: input_fields(&run_item),
                                        ..Default::default()
                                    }))>"Run…"</button>
                                    <a class="button" href=history>"History"</a>
                                    {editable.then(|| view! {
                                        <button on:click=move |_| {
                                            let users = data.states.with(|s| used_by(s, &delete_name));
                                            let warning = if users.is_empty() { String::new() } else {
                                                format!(" Named by {}: refused while no other source defines it.", users.join(", "))
                                            };
                                            let (doc_id, source_id) = (doc_id.clone(), source_id.clone());
                                            let name = delete_name.clone();
                                            crate::ux::confirm_then(
                                                Ask::danger("Delete this runbook?", format!("Delete the runbook {name}?{warning}"), "Delete"),
                                                move || spawn_local(async move {
                                                    report(message, session, delete_item(session, doc_id, source_id).await);
                                                    set_timeout(reload, RELOAD_AFTER);
                                                }),
                                            );
                                        }>"Delete"</button>
                                    })}
                                </td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
        <Show when=move || runbooks.with(Vec::is_empty)>
            <p class="muted">"No runbook yet. An attribute names one with Remediate: !Runbook { Name: … }."</p>
        </Show>
    }
}

fn reset_remediations(host_id: String, assignment: String, attribute: String) {
    let session = expect_context::<Session>();
    let what = if attribute.is_empty() {
        "every remediation failure count".to_string()
    } else {
        format!("the failure count of {attribute}")
    };
    crate::ux::confirm_then(
        Ask::danger(
            "Reset remediation failures?",
            format!("Reset {what} on {host_id}? The next Apply remediates again."),
            "Reset",
        ),
        move || {
            let request = api::ResetRemediationsRequest {
                command_id: command_id("reset"),
                host_id: host_id.clone(),
                assignment: assignment.clone(),
                attribute: attribute.clone(),
            };
            spawn_local(async move {
                match crate::client::client()
                    .reset_remediations(crate::client::authed(request, &session.token()))
                    .await
                {
                    Ok(_) => crate::ux::toast("Reset: the next Apply remediates again"),
                    Err(status) => {
                        session.check(&status);
                        crate::ux::toast_error(format!("Reset refused: {}", status.message()));
                    }
                }
            });
        },
    );
}

/// D63: a host's attributes whose remediation failed on the last Applies
/// (the remediation limit counts them), with their reset.
pub fn remediation_lines(host: &api::HostSummary) -> impl IntoView + use<> {
    (!host.remediations.is_empty()).then(|| {
        let host_id = host.host_id.clone();
        let all = host_id.clone();
        let rows = host
            .remediations
            .iter()
            .map(|count| {
                let (host_id, assignment, attribute) = (
                    host_id.clone(),
                    count.assignment.clone(),
                    count.attribute.clone(),
                );
                let place = if count.assignment.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", count.assignment)
                };
                view! {
                    <div>
                        <strong>{count.attribute.clone()}</strong>{place}
                        {format!(": {} failed remediation(s) since ", count.failures)}
                        {crate::ux::when(count.since)} " "
                        <button class="small" on:click=move |_| reset_remediations(host_id.clone(), assignment.clone(), attribute.clone())>"Reset"</button>
                    </div>
                }
            })
            .collect_view();
        view! {
            <dt title="After its remediation limit (default 3), an attribute is left non-compliant without remediating">"Failed remediations"</dt>
            <dd>
                {rows}
                <button class="small" on:click=move |_| reset_remediations(all.clone(), String::new(), String::new())>"Reset all"</button>
            </dd>
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored() -> Value {
        json!({
            "type": "runbook", "source_id": "ui", "revision": "abc",
            "description": "recycle when hung",
            "runbook": {
                "Name": "recycle", "From": "Host", "Timeout": "5m",
                "Inputs": { "pool": { "Type": "String", "Required": true },
                            "dbs": { "Type": "List", "Default": ["sales", "stock"] } },
                "Actions": [
                    { "Name": "check", "Become": "Sudo", "ContinueOnError": true,
                      "Detail": { "Script": { "Interpreter": "Pwsh", "Inline": "Get-Date" } } },
                    { "Detail": { "IisAppPool": { "Name": "app", "Do": "Recycle" } } },
                    { "Detail": { "Http": { "Url": { "Raw": "https://x" }, "Status": [200] } } }
                ]
            }
        })
    }

    #[test]
    fn a_stored_runbook_round_trips_through_the_form() {
        let item = stored();
        let form = form_of(&item, false);
        assert_eq!(form.actions.len(), 3);
        assert_eq!(form.actions[0].kind, "Script");
        assert_eq!(form.actions[1].kind, "IisAppPool");
        assert_eq!(form.actions[2].kind, "Other");
        let mut back = item_of(&form).unwrap();
        let mut expected = item;
        expected.as_object_mut().unwrap().remove("revision");
        // the inputs went through YAML: compare as values
        back["runbook"]["Inputs"] = expected["runbook"]["Inputs"].clone();
        assert_eq!(back, expected);
    }

    #[test]
    fn where_it_runs_is_mandatory() {
        let mut form = form_of(&stored(), false);
        form.from = String::new();
        assert!(item_of(&form).unwrap_err().contains("where it runs"));
    }

    #[test]
    fn inputs_are_typed_for_the_run() {
        let mut fields = input_fields(&stored());
        assert_eq!(fields.len(), 2);
        let dbs = fields.iter().position(|f| f.name == "dbs").unwrap();
        assert_eq!(fields[dbs].value, "sales, stock");
        assert!(inputs_json(&fields).unwrap_err().contains("pool"));
        let pool = fields.iter().position(|f| f.name == "pool").unwrap();
        fields[pool].value = "AppPool".into();
        let json: Value = serde_json::from_str(&inputs_json(&fields).unwrap()).unwrap();
        assert_eq!(
            json,
            json!({ "pool": "AppPool", "dbs": ["sales", "stock"] })
        );
        // a schedule's saved call fills the form back
        let again = input_fields_with(&stored(), &inputs_json(&fields).unwrap());
        assert_eq!(again, fields);
    }

    #[test]
    fn cmd_and_windows_powershell_are_warned() {
        assert!(interpreter_warning("Cmd").is_some());
        assert!(interpreter_warning("PowerShell").is_some());
        assert!(interpreter_warning("Pwsh").is_none());
    }

    #[test]
    fn states_naming_a_runbook() {
        let states = [Entry {
            doc_id: "desired_state:ui:app".into(),
            item: json!({ "source_id": "ui", "name": "app", "state": { "Attributes": [
                { "Name": "app answers", "Remediate": { "Runbook": { "Name": "recycle" } },
                  "Detail": { "HttpCheck": {} } }
            ] } }),
        }];
        assert_eq!(used_by(&states, "recycle"), ["ui/app"]);
        assert!(used_by(&states, "other").is_empty());
    }
}
