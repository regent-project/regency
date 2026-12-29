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
use crate::catalog::{CatalogData, Sources};
use crate::client::{api, command_id};
use crate::code::{CodeEditor, language_of, picked_text};
use crate::config::{
    Entry, delete_item, load_catalog_with, message_view, report, str_of, upsert_item,
};
use crate::guide::{Documentation, DocumentationView, Guide};
use crate::labels::LabelSelector;
use crate::ordered::{AddRow, Place, SortList, SortRow, move_item};
use crate::scripts::{Described, LastRunLine, LinkedFiles, load_described, suggested};
use crate::ux::Ask;

const RELOAD_AFTER: std::time::Duration = std::time::Duration::from_millis(1200);

/// `Other`: a program named next to it.
pub const INTERPRETERS: [&str; 7] = ["Sh", "Bash", "Pwsh", "PowerShell", "Python", "Cmd", "Other"];
const KINDS: [(&str, &str); 4] = [
    ("Script", "Script"),
    ("Service", "Service"),
    ("IisAppPool", "IIS app pool"),
    ("Other", "Other (YAML)"),
];
const SERVICE_DO: [&str; 4] = ["Start", "Stop", "Restart", "Reload"];
const POOL_DO: [&str; 4] = ["Start", "Stop", "Recycle", "Restart"];
const BECOME: [&str; 3] = ["None", "Sudo", "SudoRs"];
const INPUTS_PLACEHOLDER: &str = "pool:\n  Type: String\n  Description: the IIS application pool\ndatabases:\n  Type: List\n  Default: [sales, stock]\n";

/// What an action's folded options hold.
fn action_options(action: &ActionForm) -> Vec<String> {
    let mut set = Vec::new();
    if action.kind == "Script" {
        let args: Vec<&str> = action
            .args
            .lines()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .collect();
        if !args.is_empty() {
            set.push(args.join(" "));
        }
        if !action.working_directory.is_empty() {
            set.push(format!("in {}", action.working_directory));
        }
        if action.run_past_errors {
            set.push("does not stop at a failing line".to_string());
        }
    }
    if !action.timeout.is_empty() {
        set.push(format!("timeout {}", action.timeout));
    }
    if action.continue_on_error {
        set.push("continue on error".to_string());
    }
    set
}

/// The inputs declared in the editor's YAML, none while it does not parse.
fn input_names(yaml: &str) -> Vec<String> {
    yaml_serde::from_str::<Value>(yaml)
        .ok()
        .and_then(|inputs| Some(inputs.as_object()?.keys().cloned().collect()))
        .unwrap_or_default()
}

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
    /// Interpreter `Other`.
    program: String,
    script: String,
    render: bool,
    /// D66: the script is a file of `git_source`.
    from_git: bool,
    git_source: String,
    git_ref: String,
    entrypoint: String,
    /// One pattern per line.
    include: String,
    exclude: String,
    /// One argument per line.
    args: String,
    run_past_errors: bool,
    working_directory: String,
    guide: String,
    /// Service or pool name.
    target: String,
    act: String,
    /// `Other`: the action's `Detail` as YAML (`Http: {Url: …}`), also for a
    /// script this form cannot show.
    other: String,
    /// The stored action: what the form does not show is kept.
    stored: Value,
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
    runbook_url: String,
    guide: String,
    /// Declared inputs as YAML (name → Type, Default, Description).
    inputs: String,
    actions: Vec<ActionForm>,
    /// The stored runbook: what the form does not show is kept.
    stored: Value,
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

/// A list as lines; `None` when an item would not survive it.
fn lines_of(list: &Value) -> Option<String> {
    let items: Vec<&str> = match list {
        Value::Null => return Some(String::new()),
        Value::Array(items) => items.iter().map(Value::as_str).collect::<Option<_>>()?,
        _ => return None,
    };
    items
        .iter()
        .all(|item| !item.is_empty() && !item.contains(['\n', '\r']))
        .then(|| items.join("\n"))
}

fn list_of(lines: &str) -> Vec<&str> {
    lines.lines().filter(|line| !line.is_empty()).collect()
}

/// Fill the script part of the form; `false`: this form cannot show it.
fn read_script(form: &mut ActionForm, script: &Value) -> bool {
    let (Some(args), Some(include), Some(exclude)) = (
        lines_of(&script["Args"]),
        lines_of(&script["Include"]),
        lines_of(&script["Exclude"]),
    ) else {
        return false;
    };
    let interpreter = &script["Interpreter"];
    if let Some(name) = interpreter.as_str() {
        form.interpreter = name.to_string();
    } else if let Some(program) = interpreter["Other"]["Program"].as_str() {
        form.interpreter = "Other".into();
        form.program = program.to_string();
    } else {
        return false;
    }
    form.from_git = script["Entrypoint"].is_string();
    if !form.from_git && !script["Inline"].is_string() {
        return false;
    }
    form.script = str_of(script, "Inline");
    form.git_source = str_of(script, "Source");
    form.git_ref = str_of(script, "Ref");
    form.entrypoint = str_of(script, "Entrypoint");
    form.working_directory = str_of(script, "WorkingDirectory");
    form.render = script["Render"].as_bool().unwrap_or(false);
    form.run_past_errors = script["StopOnError"].as_bool() == Some(false);
    (form.args, form.include, form.exclude) = (args, include, exclude);
    true
}

/// The `Script` of a form, or why it cannot be saved.
fn script_of(action: &ActionForm) -> Result<Value, String> {
    let mut script = action.stored["Detail"]["Script"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    for shown in [
        "Interpreter",
        "Inline",
        "Source",
        "Ref",
        "Entrypoint",
        "Include",
        "Exclude",
        "Files",
        "Args",
        "StopOnError",
        "WorkingDirectory",
        "Render",
    ] {
        script.remove(shown);
    }
    let interpreter = if action.interpreter == "Other" {
        if action.program.trim().is_empty() {
            return Err("which program runs the script?".into());
        }
        json!({ "Other": { "Program": action.program.trim() } })
    } else {
        json!(action.interpreter)
    };
    script.insert("Interpreter".into(), interpreter);
    let mut text = |key: &str, value: &str| {
        if !value.trim().is_empty() {
            script.insert(key.into(), json!(value.trim()));
        }
    };
    text("WorkingDirectory", &action.working_directory);
    if action.from_git {
        if action.git_source.is_empty() {
            return Err("pick the Git source of the script".into());
        }
        if action.entrypoint.trim().is_empty() {
            return Err("which file is the script?".into());
        }
        text("Source", &action.git_source);
        text("Ref", &action.git_ref);
        text("Entrypoint", &action.entrypoint);
        for (key, lines) in [("Include", &action.include), ("Exclude", &action.exclude)] {
            let patterns = list_of(lines);
            if !patterns.is_empty() {
                script.insert(key.into(), json!(patterns));
            }
        }
    } else {
        if action.script.trim().is_empty() {
            return Err("the script is empty".into());
        }
        script.insert("Inline".into(), json!(action.script));
    }
    let args = list_of(&action.args);
    if !args.is_empty() {
        script.insert("Args".into(), json!(args));
    }
    if action.run_past_errors {
        script.insert("StopOnError".into(), json!(false));
    }
    if action.render {
        script.insert("Render".into(), json!(true));
    }
    Ok(json!({ "Script": script }))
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
            form.stored = action.clone();
            let detail = &action["Detail"];
            form.guide = str_of(action, "Guide");
            if detail
                .get("Script")
                .is_some_and(|script| read_script(&mut form, script))
            {
                form.kind = "Script".into();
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
                let mut detail = detail.clone();
                if read_only && let Some(script) = detail["Script"].as_object_mut() {
                    script.remove("Files");
                }
                form.other = yaml_of(&detail);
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
        description: str_of(runbook, "Description"),
        runbook_url: str_of(runbook, "RunbookUrl"),
        guide: str_of(runbook, "Guide"),
        inputs,
        actions,
        stored: runbook.clone(),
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
    let mut runbook = form.stored.as_object().cloned().unwrap_or_default();
    for shown in ["Description", "RunbookUrl", "Guide", "Timeout", "Inputs"] {
        runbook.remove(shown);
    }
    if !form.description.trim().is_empty() {
        runbook.insert("Description".into(), json!(form.description.trim()));
    }
    if !form.runbook_url.trim().is_empty() {
        runbook.insert("RunbookUrl".into(), json!(form.runbook_url.trim()));
    }
    if !form.guide.trim().is_empty() {
        runbook.insert("Guide".into(), json!(form.guide));
    }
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
                script_of(action).map_err(|problem| format!("action {number}: {problem}"))?
            }
            "Service" | "IisAppPool" => {
                if action.target.trim().is_empty() {
                    return Err(format!("action {number}: which one?"));
                }
                json!({ action.kind.clone(): { "Name": action.target.trim(), "Do": action.act } })
            }
            _ => {
                let detail = crate::code::tagged_yaml(&action.other)
                    .map_err(|e| format!("action {number}: {e}"))?;
                if !detail.as_object().is_some_and(|o| o.len() == 1) {
                    return Err(format!(
                        "action {number}: one kind and its settings, e.g. `Http: {{Url: …}}`"
                    ));
                }
                detail
            }
        };
        let mut entry = action.stored.as_object().cloned().unwrap_or_default();
        for shown in ["Name", "Guide", "Become", "ContinueOnError", "Timeout"] {
            entry.remove(shown);
        }
        if !action.name.trim().is_empty() {
            entry.insert("Name".into(), json!(action.name.trim()));
        }
        if !action.guide.trim().is_empty() {
            entry.insert("Guide".into(), json!(action.guide));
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
    Ok(json!({
        "type": "runbook",
        "source_id": form.source_id,
        "runbook": Value::Object(runbook),
    }))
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
                    required: decl["Default"].is_null(),
                    description: str_of(decl, "Description"),
                    value: field_text(&decl["Default"]),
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
                field.value = field_text(value);
            }
            field
        })
        .collect()
}

/// An input's value as its field shows it.
pub fn field_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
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
        // stored as 7.0
        Value::Number(number) => match number.as_f64() {
            Some(n) => n.to_string(),
            None => number.to_string(),
        },
        other => other.to_string(),
    }
}

/// The inputs of a run as JSON: what the fields show, a cleared one as an
/// empty value and not as its default (api checks them against the declarations).
pub fn inputs_json(fields: &[InputField]) -> Result<String, String> {
    let mut inputs = Map::new();
    for field in fields {
        let text = field.value.trim();
        if text.is_empty() {
            let empty = match field.r#type.as_str() {
                _ if field.required => return Err(format!("input {} is required", field.name)),
                "String" => json!(""),
                "List" => json!([]),
                _ => return Err(format!("input {} needs a value", field.name)),
            };
            inputs.insert(field.name.clone(), empty);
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

/// The attributes of `states` naming the runbook `name`, by state.
fn named_by(states: &[Entry], name: &str) -> Vec<(String, Vec<String>)> {
    states
        .iter()
        .filter_map(|state| {
            let attributes: Vec<String> = state.item["state"]["Attributes"]
                .as_array()?
                .iter()
                .filter(|a| crate::desired::runbook_of(a).as_deref() == Some(name))
                .map(|a| {
                    a["Name"]
                        .as_str()
                        .unwrap_or("unnamed attribute")
                        .to_string()
                })
                .collect();
            (!attributes.is_empty()).then(|| (crate::catalog::reference_of(state), attributes))
        })
        .collect()
}

fn webhook_link(hook_id: &str) -> AnyView {
    crate::links::link(crate::links::hook_url(hook_id), hook_id.to_string()).into_any()
}

/// What runs a runbook: attributes, schedules, webhooks.
#[component]
fn RunbookUse(
    #[prop(into)] name: Signal<String>,
    states: RwSignal<Vec<Entry>>,
    schedules: RwSignal<Vec<api::Schedule>>,
    hooks: RwSignal<Vec<api::Hook>>,
) -> impl IntoView {
    move || {
        let name = name.get();
        let attributes = states.with(|s| named_by(s, &name));
        let schedules: Vec<api::Schedule> = schedules.with(|list| {
            list.iter()
                .filter(|s| s.runbook.as_ref().is_some_and(|r| r.name == name))
                .cloned()
                .collect()
        });
        let hooks: Vec<api::Hook> =
            hooks.with(|list| list.iter().filter(|h| h.runbook == name).cloned().collect());
        if attributes.is_empty() && schedules.is_empty() && hooks.is_empty() {
            return view! { <p class="muted">"Nothing runs it yet"</p> }.into_any();
        }
        view! {
            <h3>"Used by"</h3>
            {(!attributes.is_empty()).then(|| view! {
                <div class="field"><span class="field-label">"Attributes"</span>
                <ul class="used-by">{attributes.into_iter().map(|(state, names)| view! {
                    <li>{names.join(", ")} " " <span class="muted">"in "</span>{crate::links::state(&state)}</li>
                }).collect_view()}</ul></div>
            })}
            {(!schedules.is_empty()).then(|| view! {
                <div class="field"><span class="field-label">"Schedules"</span>
                <ul class="used-by">{schedules.into_iter().map(|s| view! {
                    <li>{crate::links::schedule(&s.schedule_id)} " " <span class="muted">{crate::schedules::recurrence_text(&s)}</span></li>
                }).collect_view()}</ul></div>
            })}
            {(!hooks.is_empty()).then(|| view! {
                <div class="field"><span class="field-label">"Webhooks"</span>
                <ul class="used-by">{hooks.into_iter().map(|h| view! {
                    <li>{webhook_link(&h.hook_id)} " " {crate::links::selector(&h.label_selector)}</li>
                }).collect_view()}</ul></div>
            })}
        }
        .into_any()
    }
}

/// The field of a runbook's input: its name, its description, and a control
/// fitting its type.
#[component]
pub fn InputControl(input: InputField, set: Callback<String>) -> impl IntoView {
    let InputField {
        name,
        r#type,
        required,
        description,
        value,
    } = input;
    let label = format!("{name}{}", if required { " *" } else { "" });
    let control = if r#type == "Bool" {
        let (unset, yes, no) = (value.is_empty(), value == "true", value == "false");
        view! {
            <select on:change=move |ev| set.run(event_target_value(&ev))>
                {unset.then(|| view! { <option value="" selected=true></option> })}
                <option value="true" selected=yes>"true"</option>
                <option value="false" selected=no>"false"</option>
            </select>
        }
        .into_any()
    } else {
        let placeholder = match r#type.as_str() {
            "Number" => "number",
            "List" => "a, b, c",
            "Secret" => "provider:reference",
            _ => "",
        };
        view! {
            <input placeholder=placeholder inputmode=(r#type == "Number").then_some("decimal")
                prop:value=value on:input=move |ev| set.run(event_target_value(&ev)) />
        }
        .into_any()
    };
    view! {
        <label>{label}
            {control}
            {(!description.is_empty()).then(|| view! { <span class="muted small">{description}</span> })}
        </label>
    }
}

/// The part of a form that only exists for this runbook.
#[component]
pub fn RunbookInputs(runbook: String, children: Children) -> impl IntoView {
    view! {
        <fieldset class="runbook-inputs">
            <legend>"Inputs of "<code>{runbook}</code></legend>
            {children()}
        </fieldset>
    }
}

#[derive(Clone, Debug, Default)]
struct RunForm {
    source_id: String,
    runbook: String,
    doc: Documentation,
    selector: String,
    comment: String,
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
fn ActionCard(
    form: RwSignal<Option<RunbookForm>>,
    key: u64,
    sources: Sources,
    described: Described,
) -> impl IntoView {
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
    let flag = move |read: fn(&ActionForm) -> bool| {
        form.with(|f| {
            f.as_ref()
                .and_then(|f| f.actions.iter().find(|a| a.key == key))
                .is_some_and(read)
        })
    };
    let from_git = Memo::new(move |_| flag(|a| a.from_git));
    let is_script = move || kind.get() == "Script";
    let more_set = move || {
        form.with(|f| {
            f.as_ref()
                .and_then(|f| f.actions.iter().find(|a| a.key == key))
                .map(action_options)
                .unwrap_or_default()
        })
    };
    let Place(shown) = expect_context::<Place>();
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
                <strong title="In order">{move || shown.get() + 1}</strong>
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
                <Show when=move || !read_only()>
                    <span class="spacer"></span>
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
                        <Show when=move || field(|a| a.interpreter.clone()) == "Other">
                            <label title="A name on PATH or an absolute path">"Program"
                                <input placeholder="perl" prop:readonly=read_only prop:value=move || field(|a| a.program.clone())
                                    on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.program = v)); } />
                            </label>
                        </Show>
                        <label class="check" title="Render the script as a Tera template with the host's vars and the inputs first">
                            <input type="checkbox" prop:disabled=read_only prop:checked=move || form.with(|f| f.as_ref().and_then(|f| f.actions.iter().find(|a| a.key == key)).is_some_and(|a| a.render))
                                on:change=move |ev| { let v = event_target_checked(&ev); update(Box::new(move |a| a.render = v)); } />
                            "Template"
                        </label>
                        <Show when=move || !read_only() && !from_git.get()>
                            <label class="upload" title="Replace the script with a file's content">"Upload…"
                                <input type="file" on:change=upload />
                            </label>
                        </Show>
                    </div>
                    {move || interpreter_warning(&field(|a| a.interpreter.clone()))
                        .map(|warning| view! { <p class="warning">"⚠ " {warning}</p> })}
                    <div class="page-tabs">
                        <button type="button" class:active=move || !from_git.get() disabled=read_only
                            on:click=move |_| update(Box::new(|a| a.from_git = false))>"Write here"</button>
                        <button type="button" class:active=move || from_git.get() disabled=read_only
                            on:click=move |_| update(Box::new(|a| a.from_git = true))>"From Git"</button>
                    </div>
                    <Show when=move || from_git.get() fallback=move || view! {
                        <CodeEditor
                            value=Signal::derive(move || field(|a| a.script.clone()))
                            on_change=Callback::new(move |text: String| update(Box::new(move |a| a.script = text)))
                            language=Signal::derive(move || language_of(&field(|a| a.interpreter.clone())))
                            read_only=Signal::derive(read_only)
                            placeholder="set -e\nsystemctl restart app" />
                    }>
                        <GitScript form=form key=key sources=sources described=described />
                    </Show>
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
            <crate::ux::Folded set=Signal::derive(more_set)>
                <div class="form-row">
                    <Show when=is_script>
                            <label title="One argument per line, passed as is (never split); {{ … }} is replaced">"Arguments"
                                <textarea rows="3" placeholder="--days\n{{ inputs.days }}" prop:readonly=read_only prop:value=move || field(|a| a.args.clone())
                                    on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.args = v)); }></textarea>
                            </label>
                            <label title="Default: the root of the script's files">"Working directory"
                                <input placeholder="/srv/app" prop:readonly=read_only prop:value=move || field(|a| a.working_directory.clone())
                                    on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.working_directory = v)); } />
                            </label>
                            <label class="check" title="Run the script as written: only its exit code decides">
                                <input type="checkbox" prop:disabled=read_only prop:checked=move || flag(|a| a.run_past_errors)
                                    on:change=move |ev| { let v = event_target_checked(&ev); update(Box::new(move |a| a.run_past_errors = v)); } />
                                "Do not stop at a failing line"
                            </label>
                    </Show>
                <label title="Default: what is left of the runbook's">"Timeout"
                    <input class="short" placeholder="5m" prop:readonly=read_only prop:value=move || field(|a| a.timeout.clone())
                        on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.timeout = v)); } />
                </label>
                <label class="check" title="Go on with the next action when this one fails (kept in the report)">
                    <input type="checkbox" prop:disabled=read_only prop:checked=move || form.with(|f| f.as_ref().and_then(|f| f.actions.iter().find(|a| a.key == key)).is_some_and(|a| a.continue_on_error))
                        on:change=move |ev| { let v = event_target_checked(&ev); update(Box::new(move |a| a.continue_on_error = v)); } />
                    "Continue on error"
                </label>
                </div>
            </crate::ux::Folded>
            <GuideField value=Signal::derive(move || field(|a| a.guide.clone())) read_only=Signal::derive(read_only)
                set=Callback::new(move |text: String| update(Box::new(move |a| a.guide = text))) />
        </div>
    }
}

/// Markdown for people, shown as they will read it once it is left.
#[component]
fn GuideField(
    #[prop(into)] value: Signal<String>,
    #[prop(into)] read_only: Signal<bool>,
    set: Callback<String>,
) -> impl IntoView {
    let open = untrack(|| !value.with(String::is_empty));
    view! {
        <Show when=move || !read_only.get() || !value.with(String::is_empty)>
            <details class="more" open=open>
                <summary title="For people: when to use it, what to check, what to do if it fails. Never run.">"Guide"</summary>
                <Show when=move || !read_only.get()>
                    <textarea rows="4" title="Markdown" aria-label="Guide, in Markdown" prop:value=move || value.get()
                        on:input=move |ev| set.run(event_target_value(&ev))></textarea>
                </Show>
                {move || view! { <Guide text=value.get() /> }}
            </details>
        </Show>
    }
}

/// A script linked to a declared Git source.
#[component]
fn GitScript(
    form: RwSignal<Option<RunbookForm>>,
    key: u64,
    sources: Sources,
    described: Described,
) -> impl IntoView {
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
    let git_sources = move || {
        sources.0.with(|list| {
            list.iter()
                .filter(|s| str_of(&s.item, "kind") == "git")
                .map(|s| str_of(&s.item, "source_id"))
                .collect::<Vec<_>>()
        })
    };
    view! {
        <div class="form-row">
            <label>"Git source"
                <select prop:disabled=read_only on:change=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.git_source = v)); }>
                    {move || {
                        let current = field(|a| a.git_source.clone());
                        let mut ids = git_sources();
                        if !current.is_empty() && !ids.contains(&current) {
                            ids.push(current.clone());
                        }
                        let own = if read_only() { "this runbook's" } else { "— choose —" };
                        view! {
                            <option value="" selected=current.is_empty() disabled=true>{own}</option>
                            {ids.into_iter().map(|id| {
                                let selected = id == current;
                                view! { <option value=id.clone() selected=selected>{id.clone()}</option> }
                            }).collect_view()}
                        }
                    }}
                </select>
            </label>
            <label title="Empty: follows the source's branch, whoever pushes to it changes what runs. A commit never moves; a tag can be moved.">"Tag or commit"
                <input placeholder="follow the branch" prop:readonly=read_only prop:value=move || field(|a| a.git_ref.clone())
                    on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.git_ref = v)); } />
            </label>
            <label title="The script's file, relative to the source's path">"Entrypoint"
                <input placeholder="bin/purge.sh" prop:readonly=read_only prop:value=move || field(|a| a.entrypoint.clone())
                    on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.entrypoint = v)); }
                    on:change=move |_| update(Box::new(|a| {
                        if let Some((interpreter, program)) = suggested(&a.entrypoint, &a.interpreter) {
                            a.interpreter = interpreter.to_string();
                            a.program = program.to_string();
                        }
                    })) />
            </label>
        </div>
        <div class="form-row">
            <label title="The other files the script needs, one path or pattern per line (*, ?, **). Files not listed are not sent; packages are not installed.">"Include"
                <textarea rows="3" placeholder="lib/**\nconf/*.json" prop:readonly=read_only prop:value=move || field(|a| a.include.clone())
                    on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.include = v)); }></textarea>
            </label>
            <label title="Left out of Include, one path or pattern per line">"Exclude"
                <textarea rows="3" placeholder="lib/tests/**" prop:readonly=read_only prop:value=move || field(|a| a.exclude.clone())
                    on:input=move |ev| { let v = event_target_value(&ev); update(Box::new(move |a| a.exclude = v)); }></textarea>
            </label>
        </div>
        <Show when=move || !read_only() && git_sources().is_empty()>
            <p class="warning">"⚠ No Git source is declared: add one in Sources first."</p>
        </Show>
        <LinkedFiles described=described link=Signal::derive(move || (
            field(|a| a.git_source.clone()),
            field(|a| a.git_ref.trim().to_string()),
            field(|a| a.entrypoint.trim().to_string()),
        )) />
    }
}

/// D65: the Runbooks page, with its Webhooks tab (`?tab=webhooks`).
#[component]
pub fn RunbooksTabs() -> impl IntoView {
    let tab = crate::links::param("tab");
    let webhooks = move || tab.with(|t| t.as_deref() == Some("webhooks"));
    view! {
        <crate::ux::PageHead title="Runbooks" />
        <div class="page-tabs">
            <a href="/runbooks" class=move || if webhooks() { "" } else { "active" }>"Runbooks"</a>
            <a href="/runbooks?tab=webhooks" class=move || if webhooks() { "active" } else { "" }
                title="Alerts that run a runbook">"Webhooks"</a>
        </div>
        <Show when=webhooks fallback=|| view! { <RunbooksPage /> }>
            <crate::webhooks::Webhooks />
        </Show>
    }
}

/// `source/name` of a runbook item.
fn reference(item: &Value) -> String {
    format!(
        "{}/{}",
        str_of(item, "source_id"),
        str_of(&item["runbook"], "Name")
    )
}

#[component]
pub fn RunbooksPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let data = CatalogData::new();
    let runbooks = RwSignal::new(Vec::<Entry>::new());
    let schedules = RwSignal::new(Vec::<api::Schedule>::new());
    let schedules_error = RwSignal::new(None::<String>);
    let hooks = RwSignal::new(Vec::<api::Hook>::new());
    let message: Message = RwSignal::new(None);
    let reload = move || {
        data.load(session);
        load_catalog_with(session, "runbook", runbooks, data.error);
        crate::schedules::load_schedules(session, schedules, schedules_error);
        crate::webhooks::load_hooks(session, hooks, None);
    };
    crate::ux::keep_fresh(reload);
    let sources = data.sources;
    let form = RwSignal::new(None::<RunbookForm>);
    let run = RwSignal::new(None::<RunForm>);
    let filter = RwSignal::new(String::new());
    // of the runbook opened, edited or about to run
    let described: Described = RwSignal::new(None);
    let shown = Memo::new(move |_| {
        form.with(|f| {
            f.as_ref()
                .filter(|f| f.existing)
                .map(|f| (f.source_id.clone(), f.name.clone()))
        })
        .or_else(|| run.with(|r| r.as_ref().map(|r| (r.source_id.clone(), r.runbook.clone()))))
    });
    Effect::new(move |_| {
        shown.track();
        described.set(None);
        load_described(session, shown, described);
    });
    let next_key = StoredValue::new(1000u64);
    let hosts = crate::catalog::fleet_hosts(
        data.hostdefs,
        Signal::derive(move || run.with(Option::is_some)),
    );
    let run_selector =
        move || run.with(|r| r.as_ref().map(|r| r.selector.clone()).unwrap_or_default());
    let matching = Memo::new(move |_| {
        let text = run_selector();
        if text.is_empty() {
            return None;
        }
        let selector = LabelSelector::parse(&text).ok()?;
        Some(hosts.with(|hosts| {
            hosts
                .iter()
                .filter(|(_, labels)| selector.matches(labels))
                .count()
        }))
    });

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
        let selector = current.selector.trim().to_string();
        if selector.is_empty() {
            message.set(Some((
                false,
                "pick hosts by their labels, or All hosts".into(),
            )));
            return;
        }
        let request = api::RunNowRequest {
            command_id: command_id("runbook"),
            selector: Some(api::HostSelector {
                selector,
                ..Default::default()
            }),
            mode: api::Mode::Apply as i32,
            pool: String::new(),
            ad_hoc_yaml: String::new(),
            confirm_concurrent: false,
            confirm_paused: false,
            reason: current.comment.clone(),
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
                    format!("{name} started")
                }
            });
            let ok = result.is_ok();
            report(message, session, result);
            if ok {
                let _ = run.try_set(None);
            }
        });
    };
    crate::links::filter_from_url(filter);
    crate::links::open_from_url(
        "runbook",
        "",
        move |id| {
            if sources.0.with(Vec::is_empty) {
                return false;
            }
            let found = runbooks.with(|list| {
                list.iter()
                    .find(|e| reference(&e.item) == id || str_of(&e.item["runbook"], "Name") == id)
                    .cloned()
            });
            let Some(entry) = found else { return false };
            let editable = sources.is_editable(&str_of(&entry.item, "source_id"));
            form.set(Some(form_of(&entry.item, !editable)));
            true
        },
        move || form.with(Option::is_some),
        move || form.set(None),
    );
    let visible = move || {
        let needle = filter.get();
        runbooks
            .get()
            .into_iter()
            .filter(|e| crate::links::kept(&needle, &reference(&e.item), ""))
            .map(|e| {
                let kind = sources.kind_of(&str_of(&e.item, "source_id"));
                (e, kind)
            })
            .collect::<Vec<_>>()
    };
    let read_only = move || form.with(|f| f.as_ref().is_some_and(|f| f.read_only));
    let existing = Memo::new(move |_| form.with(|f| f.as_ref().is_some_and(|f| f.existing)));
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
            <crate::ux::ListFilter filter what="runbook" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || runbooks.with(Vec::len)) />
            <span class="spacer"></span>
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
        </div>
        <Show when=move || form.get().is_some()>
            <crate::ux::Modal size="full" message on_close=move |()| form.set(None)
                title=Signal::derive(move || match form.with(|f| f.as_ref().map(|f| (f.existing, f.read_only, f.name.clone()))) {
                    Some((true, true, name)) => format!("Runbook {name} (read-only)"),
                    Some((true, false, name)) => format!("Runbook {name}"),
                    _ => "New runbook".to_string(),
                })>
            <div class="form">
                <LastRunLine described=described />
                <crate::ux::Step n=1 title="Runbook">
                <div class="step-fields">
                    <Show when=move || !form.with(|f| f.as_ref().is_some_and(|f| f.existing))>
                        {crate::catalog::source_select(sources, move || form_field(|f| f.source_id.clone()),
                            move |v| form.update(|f| if let Some(f) = f { f.source_id = v }))}
                        <label>"Name"
                            <input placeholder="recycle-app-pool" prop:value=move || form_field(|f| f.name.clone())
                                on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.name = v }); } />
                        </label>
                    </Show>
                    <label><span>"Runs on " {crate::ux::docs_link("operations/runbooks.html")}</span>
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
                </div>
                <Show when=move || form_field(|f| f.from.clone()) == "Runner">
                    <p class="warning">"⚠ Refused by agent-based hosts running on their own."</p>
                </Show>
                <label>"Description"
                    <input prop:readonly=read_only prop:value=move || form_field(|f| f.description.clone())
                        on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.description = v }); } />
                </label>
                <label title="The procedure in your documentation (wiki, Git…)">"Documentation URL"
                    <input placeholder="https://wiki.example/purge-logs" prop:readonly=read_only prop:value=move || form_field(|f| f.runbook_url.clone())
                        on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.runbook_url = v }); } />
                </label>
                <Show when=move || read_only() && !form_field(|f| f.runbook_url.clone()).is_empty()>
                    <p>{move || crate::guide::runbook_link(&form_field(|f| f.runbook_url.clone()))}</p>
                </Show>
                <GuideField value=Signal::derive(move || form_field(|f| f.guide.clone())) read_only=Signal::derive(read_only)
                    set=Callback::new(move |text: String| form.update(|f| if let Some(f) = f { f.guide = text })) />
                <Show when=move || !read_only() || !form_field(|f| f.inputs.clone()).trim().is_empty()>
                    <crate::ux::Folded title="Inputs"
                        set=Signal::derive(move || input_names(&form_field(|f| f.inputs.clone())))>
                <CodeEditor rows=3
                    value=Signal::derive(move || form_field(|f| f.inputs.clone()))
                    on_change=Callback::new(move |text: String| form.update(|f| if let Some(f) = f { f.inputs = text }))
                    language=Signal::derive(|| "yaml")
                    read_only=Signal::derive(read_only)
                    placeholder=INPUTS_PLACEHOLDER />
                    </crate::ux::Folded>
                </Show>
                </crate::ux::Step>
                <div class="editor-grid wide-left" class:single=move || !existing.get()>
                <div class="column">
                <crate::ux::Step n=2 title="Actions">
                <SortList class="runbook-actions" compact=true on_move=move |(from, to)| form.update(|f| if let Some(f) = f { move_item(&mut f.actions, from, to) })>
                    <For each=action_keys key=|k| *k let:key>
                        <SortRow by_grip=true fixed=Signal::derive(read_only)
                            at=Signal::derive(move || action_keys().iter().position(|k| *k == key).unwrap_or_default())
                            name=Signal::derive(move || form.with(|f| f.as_ref()
                                .and_then(|f| f.actions.iter().find(|a| a.key == key).map(|a| a.name.clone()))
                                .filter(|name| !name.is_empty())
                                .unwrap_or_else(|| "action".to_string())))>
                            <ActionCard form=form key=key sources=sources described=described />
                        </SortRow>
                    </For>
                    <Show when=move || !read_only()>
                        <li class="next"><AddRow label="Action" on_add=move |()| add_action() /></li>
                    </Show>
                </SortList>
                </crate::ux::Step>
                <Show when=move || !read_only() || !form_field(|f| f.timeout.clone()).is_empty()>
                    <crate::ux::Folded set=Signal::derive(move || {
                        let timeout = form_field(|f| f.timeout.clone());
                        (!timeout.is_empty()).then(|| format!("timeout {timeout}")).into_iter().collect::<Vec<_>>()
                    })>
                    <label>"Timeout"
                        <input class="short" placeholder="10m" prop:readonly=read_only prop:value=move || form_field(|f| f.timeout.clone())
                            on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.timeout = v }); } />
                    </label>
                    </crate::ux::Folded>
                </Show>
                </div>
                <Show when=move || existing.get()>
                    <div class="column">
                        <RunbookUse name=Signal::derive(move || form_field(|f| f.name.clone())) states=data.states schedules hooks />
                    </div>
                </Show>
                </div>
                <div class="toolbar">
                    <Show when=move || !read_only()>
                        <button class="primary" on:click=move |_| save()>"Save"</button>
                    </Show>
                    <button on:click=move |_| form.set(None)>{move || if read_only() { "Close" } else { "Cancel" }}</button>
                </div>
            </div>
            </crate::ux::Modal>
        </Show>
        <Show when=move || run.get().is_some()>
            <crate::ux::Modal size="full" message on_close=move |()| run.set(None)
                title=Signal::derive(move || run.with(|r| r.as_ref().map(|r| format!("Run {}", r.runbook)).unwrap_or_default()))>
            <div class="form">
                <LastRunLine described=described />
                {move || run.with(|r| r.as_ref().map(|r| view! { <DocumentationView doc=r.doc.clone() /> }))}
                <div class="editor-grid">
                <div class="column">
                <crate::ux::Step n=1 title="On which hosts">
                    <crate::selectorinput::SelectorInput
                        selector=Signal::derive(run_selector)
                        set_selector=Callback::new(move |text: String| run.update(|r| if let Some(r) = r { r.selector = text }))
                        hosts=Signal::derive(move || hosts.get())
                        all_hosts=true />
                </crate::ux::Step>
                {move || run.with(|r| r.as_ref().filter(|r| !r.inputs.is_empty()).map(|r| {
                    let fields = r.inputs.iter().enumerate().map(|(index, input)| view! {
                        <InputControl input=input.clone()
                            set=Callback::new(move |v| run.update(|r| if let Some(r) = r { r.inputs[index].value = v })) />
                    }).collect_view();
                    view! { <crate::ux::Step n=2 title="Inputs">{fields}</crate::ux::Step> }
                }))}
                <crate::ux::Step title="Comment"
                    n=Signal::derive(move || if run.with(|r| r.as_ref().is_some_and(|r| !r.inputs.is_empty())) { 3 } else { 2 })>
                <label>
                    <input aria-label="Comment" prop:value=move || run.with(|r| r.as_ref().map(|r| r.comment.clone()).unwrap_or_default())
                        on:input=move |ev| { let v = event_target_value(&ev); run.update(|r| if let Some(r) = r { r.comment = v }); } />
                </label>
                </crate::ux::Step>
                </div>
                <div class="column">
                    <crate::labelpicker::MatchingHosts picked=true selector=Signal::derive(run_selector) hosts=hosts />
                </div>
                </div>
                <div class="toolbar">
                    <button class="primary apply" on:click=move |_| {
                        let name = run.with_untracked(|r| r.as_ref().map(|r| r.runbook.clone()).unwrap_or_default());
                        crate::ux::confirm_then(
                            Ask::danger("Run this runbook?", format!("Run {name} on {}? It changes them.", crate::ux::count(matching.get_untracked().unwrap_or_default(), "host")), "Run"),
                            start_run,
                        );
                    }>"Run"</button>
                    <button on:click=move |_| run.set(None)>"Cancel"</button>
                </div>
            </div>
            </crate::ux::Modal>
        </Show>
        <table>
            <thead><tr><th>"Runbook"</th><th>"Source"</th><th>"Runs on"</th><th>"Actions"</th><th>"Inputs"</th><th>"Used by"</th><th></th></tr></thead>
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
                        let description = str_of(&item["runbook"], "Description");
                        let (usage_name, delete_name, history) = (name.clone(), name.clone(), format!("/jobs?q=runbook:{name}"));
                        let (edit_item, run_item, doc_id) = (item.clone(), item.clone(), entry.doc_id.clone());
                        let href = crate::links::runbook_url(&reference(&item));
                        view! {
                            <tr>
                                <td><a href=href title=description>{name.clone()}</a></td>
                                {crate::catalog::source_cell(&item, &kind)}
                                <td>{from}</td>
                                <td>{count}</td>
                                <td>{inputs.join(", ")}</td>
                                <td>{
                                    let name = name.clone();
                                    move || {
                                        let states = data.states.with(|s| used_by(s, &usage_name));
                                        let runs: Vec<String> = schedules.with(|list| list.iter()
                                            .filter(|s| s.runbook.as_ref().is_some_and(|r| r.name == name))
                                            .map(|s| s.schedule_id.clone())
                                            .collect());
                                        let calls: Vec<String> = hooks.with(|list| list.iter()
                                            .filter(|h| h.runbook == name)
                                            .map(|h| h.hook_id.clone())
                                            .collect());
                                        view! {
                                            {crate::links::joined(&states, ", ", crate::links::state)}
                                            {(!states.is_empty() && !runs.is_empty()).then_some(", ")}
                                            {(!runs.is_empty()).then_some("schedule ")}
                                            {crate::links::joined(&runs, ", ", crate::links::schedule)}
                                            {(!calls.is_empty() && !(states.is_empty() && runs.is_empty())).then_some(", ")}
                                            {(!calls.is_empty()).then_some("webhook ")}
                                            {crate::links::joined(&calls, ", ", webhook_link)}
                                        }
                                    }
                                }</td>
                                <td class="actions"><div class="row-buttons">
                                    <button class="apply" on:click=move |_| run.set(Some(RunForm {
                                        source_id: str_of(&run_item, "source_id"),
                                        runbook: str_of(&run_item["runbook"], "Name"),
                                        doc: Documentation::of_item(&run_item),
                                        inputs: input_fields(&run_item),
                                        ..Default::default()
                                    }))>"Run"</button>
                                    {editable.then(|| view! {
                                        <button on:click=move |_| form.set(Some(form_of(&edit_item, false)))>"Edit"</button>
                                    })}
                                    <a class="button" href=history>"History"</a>
                                    {editable.then(|| view! {
                                        <button class="danger" on:click=move |_| {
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
                                </div></td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
        <crate::ux::EmptyList what="runbook" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || runbooks.with(Vec::len)) error=data.error />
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
                    Ok(_) => crate::ux::toast("Failure count reset"),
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
                let place = (!count.assignment.is_empty()).then(|| {
                    view! { " (" {crate::links::assignment(&count.assignment)} ")" }
                });
                view! {
                    <div>
                        <strong>{count.attribute.clone()}</strong>{place}
                        {format!(" ×{} since ", count.failures)}
                        {crate::ux::when(count.since)} " "
                        <button class="small" on:click=move |_| reset_remediations(host_id.clone(), assignment.clone(), attribute.clone())>"Reset"</button>
                    </div>
                }
            })
            .collect_view();
        view! {
            <dt title="At its limit, an attribute is no longer remediated">"Failed remediations"</dt>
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
            "runbook": {
                "Description": "recycle when hung", "Guide": "**careful**",
                "Name": "recycle", "From": "Host", "Timeout": "5m",
                "Inputs": { "pool": { "Type": "String" },
                            "dbs": { "Type": "List", "Default": ["sales", "stock"] } },
                "Actions": [
                    { "Name": "check", "Become": "Sudo", "ContinueOnError": true,
                      "Guide": "first", "Detail": { "Script": { "Interpreter": "Pwsh", "Inline": "Get-Date", "Args": ["-x"] } } },
                    { "Detail": { "Script": { "Interpreter": { "Other": { "Program": "perl" } }, "Source": "tools",
                      "Ref": "v1", "Entrypoint": "a.pl", "Include": ["lib/**", "b.json"], "Exclude": ["lib/t"],
                      "StopOnError": false, "WorkingDirectory": "lib" } } },
                    { "Detail": { "Script": { "Interpreter": "Sh", "Inline": "x", "Args": ["a\nb"] } } },
                    { "Detail": { "IisAppPool": { "Name": "app", "Do": "Recycle" } } },
                    { "Detail": { "Http": { "Url": { "Raw": "https://x" }, "Status": [200] } } }
                ]
            }
        })
    }

    #[test]
    fn a_runbook_lists_the_attributes_naming_it() {
        let state = Entry {
            doc_id: "desired_state:ui:cache".into(),
            item: json!({ "source_id": "ui", "name": "cache", "state": { "Attributes": [
                { "Name": "cache answers", "Remediate": { "Runbook": { "Name": "restart" } } },
                { "Name": "swappiness" }
            ] } }),
        };
        let states = [state];
        assert_eq!(
            named_by(&states, "restart"),
            [("ui/cache".to_string(), vec!["cache answers".to_string()])]
        );
        assert!(named_by(&states, "purge").is_empty());
    }

    #[test]
    fn a_stored_runbook_round_trips_through_the_form() {
        let item = stored();
        let form = form_of(&item, false);
        let kinds: Vec<&str> = form.actions.iter().map(|a| a.kind.as_str()).collect();
        assert_eq!(kinds, ["Script", "Script", "Other", "IisAppPool", "Other"]);
        assert!(form.actions[1].from_git && !form.actions[0].from_git);
        let mut back = item_of(&form).unwrap();
        let mut expected = item;
        expected.as_object_mut().unwrap().remove("revision");
        // the inputs went through YAML: compare as values
        back["runbook"]["Inputs"] = expected["runbook"]["Inputs"].clone();
        assert_eq!(back, expected);
    }

    #[test]
    fn a_script_is_written_here_or_taken_from_git() {
        let mut form = form_of(&stored(), false);
        form.actions[1].from_git = false;
        assert!(item_of(&form).unwrap_err().contains("script is empty"));
        form.actions[1].script = "echo".into();
        let saved = item_of(&form).unwrap();
        let script = &saved["runbook"]["Actions"][1]["Detail"]["Script"];
        assert_eq!(script["Inline"], "echo");
        assert!(script["Source"].is_null() && script["Include"].is_null());
        form.actions[1].from_git = true;
        form.actions[1].git_source.clear();
        assert!(item_of(&form).unwrap_err().contains("Git source"));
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

    #[test]
    fn a_folded_action_says_what_is_set() {
        let mut action = new_action(0);
        action.kind = "Script".into();
        assert!(action_options(&action).is_empty());
        action.args = "--days\n30\n".into();
        action.timeout = "5m".into();
        action.continue_on_error = true;
        assert_eq!(
            action_options(&action),
            ["--days 30", "timeout 5m", "continue on error"]
        );
        action.kind = "Service".into();
        assert_eq!(action_options(&action), ["timeout 5m", "continue on error"]);
    }
}
