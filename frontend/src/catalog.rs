//! Catalog pages (D11, D23, D29): CRUD on the desired states and
//! assignments of API/frontend sources; items of Git sources are shown
//! read-only (edited in Git). Host definitions are in `hostdefs`.
//! Every write is a `catalog.upsert` / `catalog.delete` command (D10):
//! api accepts it, recorder applies it, so lists are reloaded a moment
//! after a change.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

use crate::Session;
use crate::builder::{Input, convert};
use crate::client::{api, authed, client, command_id};
use crate::config::{
    Entry, delete_item, load_catalog_then, load_catalog_with, message_view, report, str_of,
    upsert_item,
};
use crate::desired::job_label;
use crate::labels::{HostLabels, LabelSelector};
use crate::ordered::{Place, SortList, SortRow, move_item};
use crate::picker::ItemPicker;
use crate::ux::Ask;

/// How long recorder usually needs to apply a catalog command.
const RELOAD_AFTER: Duration = Duration::from_millis(1200);

/// The Code placeholder of a desired state (a syntax hint, not a value).
const STATE_PLACEHOLDER: &str = r#"- Name: motd present
  Become: !None
  Detail: !LineInFile
    FilePath: /etc/motd
    State: !Present
      Create: true
    Line: !Raw "Managed by regency"
"#;

const PRIORITY_DOCS: &str = "operations/assignments.html#several-assignments-on-a-host-they-add-up";

type Message = RwSignal<Option<(bool, String)>>;

/// The catalog's sources and which ones regency may edit (D11: not Git).
#[derive(Clone, Copy)]
pub(crate) struct Sources(pub(crate) RwSignal<Vec<Entry>>);

impl Sources {
    pub(crate) fn kind_of(&self, source_id: &str) -> String {
        self.0
            .get()
            .iter()
            .find(|s| str_of(&s.item, "source_id") == source_id)
            .map(|s| str_of(&s.item, "kind"))
            .unwrap_or_else(|| "?".into())
    }

    pub(crate) fn editable(&self) -> Vec<String> {
        self.0
            .get()
            .into_iter()
            .filter(|s| holds_edited_items(&s.item))
            .map(|s| str_of(&s.item, "source_id"))
            .collect()
    }

    pub(crate) fn first_editable(&self) -> String {
        self.editable().first().cloned().unwrap_or_default()
    }

    /// Whether regency may edit the items of `source_id` (known, not Git).
    pub(crate) fn is_editable(&self, source_id: &str) -> bool {
        self.0.with(|list| {
            list.iter()
                .any(|s| str_of(&s.item, "source_id") == source_id && holds_edited_items(&s.item))
        })
    }
}

/// Whether items are edited in this source: not in a Git one (D11), nor in
/// a workload manager's, which only labels hosts (D58).
pub(crate) fn holds_edited_items(source: &Value) -> bool {
    matches!(source["kind"].as_str(), Some("api" | "frontend"))
}

/// The catalog items assignments are edited with (here and on the map, D32).
#[derive(Clone, Copy)]
pub(crate) struct CatalogData {
    pub(crate) assignments: RwSignal<Vec<Entry>>,
    pub(crate) states: RwSignal<Vec<Entry>>,
    pub(crate) hostdefs: RwSignal<Vec<Entry>>,
    pub(crate) sources: Sources,
    pub(crate) error: RwSignal<Option<String>>,
    /// The host definitions have been read once: an empty list means none.
    pub(crate) hosts_read: RwSignal<bool>,
}

impl CatalogData {
    pub(crate) fn new() -> Self {
        Self {
            assignments: RwSignal::new(Vec::new()),
            states: RwSignal::new(Vec::new()),
            hostdefs: RwSignal::new(Vec::new()),
            sources: Sources(RwSignal::new(Vec::new())),
            error: RwSignal::new(None),
            hosts_read: RwSignal::new(false),
        }
    }

    pub(crate) fn load(&self, session: Session) {
        load_catalog_with(session, "assignment", self.assignments, self.error);
        load_catalog_with(session, "desired_state", self.states, self.error);
        let hosts_read = self.hosts_read;
        load_catalog_then(session, "hostdef", self.hostdefs, self.error, move || {
            crate::ux::set_if_changed(hosts_read, true);
        });
        load_catalog_with(session, "source", self.sources.0, self.error);
    }

    /// Load again once recorder applied a command.
    pub(crate) fn reload_soon(&self, session: Session) {
        let data = *self;
        set_timeout(move || data.load(session), RELOAD_AFTER);
    }

    /// The assignment `{source}/{name}`, if in the catalog.
    pub(crate) fn assignment(&self, reference: &str) -> Option<Entry> {
        self.assignments
            .with(|list| list.iter().find(|e| reference_of(e) == reference).cloned())
    }
}

/// A catalog item name, part of `{source_id}/{name}` references and doc ids.
fn check_name(what: &str, name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains(['/', ':']) {
        Err(format!("{what} must be non-empty, without '/' or ':'"))
    } else {
        Ok(())
    }
}

/// Save `item`, then close the form and reload once recorder applied it.
fn save_item(
    session: Session,
    message: Message,
    item: Value,
    on_saved: impl Fn() + Copy + Send + Sync + 'static,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) {
    spawn_local(async move {
        let result = upsert_item(session, item).await;
        let ok = result.is_ok();
        report(message, session, result);
        if ok {
            on_saved();
            set_timeout(reload, RELOAD_AFTER);
        }
    });
}

fn remove_item(
    session: Session,
    message: Message,
    doc_id: String,
    source_id: String,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) {
    spawn_local(async move {
        report(
            message,
            session,
            delete_item(session, doc_id, source_id).await,
        );
        set_timeout(reload, RELOAD_AFTER);
    });
}

/// The source picker of a form (editable sources only).
pub(crate) fn source_select(
    sources: Sources,
    get: impl Fn() -> String + Copy + Send + Sync + 'static,
    set: impl Fn(String) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    view! {
        <label>"Source"
            <select on:change=move |ev| set(event_target_value(&ev))>
                <For each=move || sources.editable() key=|s| s.clone() let:source>
                    {
                        let (value, text) = (source.clone(), source.clone());
                        view! { <option value=value selected=move || get() == source>{text}</option> }
                    }
                </For>
            </select>
        </label>
    }
}

/// When no source is editable: offers to create source `ui`.
fn no_source_hint(
    session: Session,
    sources: Sources,
    message: Message,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let create = move |_| {
        let item = json!({ "type": "source", "source_id": "ui", "kind": "frontend" });
        save_item(session, message, item, || {}, reload);
    };
    view! {
        <Show when=move || sources.editable().is_empty()>
            <button on:click=create>"Create source “ui”"</button>
        </Show>
    }
}

/// A catalog item's source, with its commit for a Git one.
pub(crate) fn source_cell(item: &Value, kind: &str) -> impl IntoView + use<> {
    let revision =
        (kind == "git").then(|| str_of(item, "revision").chars().take(8).collect::<String>());
    let (source_id, kind) = (str_of(item, "source_id"), kind.to_string());
    view! {
        <td class="nowrap">{crate::links::source(&source_id)} " " <span class="badge">{kind}</span>
            {revision.map(|r| view! { " " <code class="muted">{r}</code> })}</td>
    }
}

/// D33: the engine label value of a desired state document (catalog JSON:
/// `"state": {"Ansible": {..}}`, else embedded).
pub(crate) fn state_engine(item: &Value) -> &'static str {
    if item["state"].get("Ansible").is_some() {
        "ansible"
    } else {
        "embedded"
    }
}

/// D33: the `engine` label value of a host definition (catalog JSON:
/// `"engine": "Ansible"`, absent = embedded).
pub(crate) fn engine_label(hostdef: &Value) -> &'static str {
    match hostdef["engine"].as_str() {
        Some("Ansible") => "ansible",
        _ => "embedded",
    }
}

/// A host definition's labels, with those api computes: its Ansible groups
/// (D48) and what workload managers say of it (D58).
pub(crate) fn labels_with_computed(hostdef: &Value) -> BTreeMap<String, String> {
    [&hostdef["labels"], &hostdef["computed"]["labels"]]
        .into_iter()
        .filter_map(Value::as_object)
        .flatten()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
        .collect()
}

/// The workload-manager sources labelling a defined host.
pub(crate) fn collected_sources(hostdef: &Value) -> Vec<String> {
    hostdef["computed"]["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// One host of the catalog, its definitions merged.
struct MergedHost {
    sources: BTreeSet<String>,
    labels: BTreeMap<String, String>,
    /// The first definition's (definitions disagreeing are conflicting).
    engine: &'static str,
}

/// Every host of the catalog with its labels, own and built-in (D26):
/// definitions of one host from several sources are merged.
pub(crate) fn catalog_hosts(hostdefs: &[Entry]) -> Vec<(String, HostLabels)> {
    let mut by_host: BTreeMap<String, MergedHost> = BTreeMap::new();
    for entry in hostdefs {
        let host = by_host
            .entry(str_of(&entry.item, "host_id"))
            .or_insert_with(|| MergedHost {
                sources: BTreeSet::new(),
                labels: BTreeMap::new(),
                engine: engine_label(&entry.item),
            });
        host.sources.insert(str_of(&entry.item, "source_id"));
        host.sources.extend(collected_sources(&entry.item));
        host.labels.extend(labels_with_computed(&entry.item));
    }
    by_host
        .into_iter()
        .map(|(id, host)| {
            let MergedHost {
                sources,
                labels,
                engine,
            } = host;
            let labels = HostLabels::new(&id, sources.iter().map(String::as_str), engine, &labels);
            (id, labels)
        })
        .collect()
}

/// Every host of the fleet with its labels: the catalog's, and those known by
/// their agent only (D28). Empty while not `needed`: the live feed changes all
/// the time.
pub(crate) fn fleet_hosts(
    hostdefs: RwSignal<Vec<Entry>>,
    needed: Signal<bool>,
) -> Memo<Vec<(String, HostLabels)>> {
    let live = expect_context::<crate::feeds::Feeds>().hosts;
    Memo::new(move |_| {
        if !needed.get() {
            return Vec::new();
        }
        let mut hosts: BTreeMap<String, HostLabels> = hostdefs
            .with(|defs| catalog_hosts(defs))
            .into_iter()
            .collect();
        live.with(|live| {
            for (id, host) in live {
                let sources: Option<Vec<String>> = hosts.get(id).map(|labels| {
                    labels
                        .iter()
                        .filter(|(key, _)| key.as_str() == "source")
                        .flat_map(|(_, values)| values.iter().cloned())
                        .collect()
                });
                hosts.insert(id.clone(), crate::pages::labels_of(host, sources.as_ref()));
            }
        });
        hosts.into_iter().collect()
    })
}

/// The engine of an assignment: its base state's (D33).
pub(crate) fn engine_of_stack(states: &[Entry], stack: &[String]) -> Option<String> {
    let base = stack.first()?;
    states
        .iter()
        .find(|e| reference_of(e) == *base)
        .map(|e| state_engine(&e.item).to_string())
}

/// The hosts at least one of `assignments` selects.
pub(crate) fn hosts_of_assignments(
    assignments: &[&Entry],
    hosts: &[(String, HostLabels)],
) -> Vec<(String, HostLabels)> {
    let selectors: Vec<LabelSelector> = assignments
        .iter()
        .filter_map(|a| LabelSelector::parse(&str_of(&a.item, "selector")).ok())
        .collect();
    hosts
        .iter()
        .filter(|(_, labels)| selectors.iter().any(|s| s.matches(labels)))
        .cloned()
        .collect()
}

/// D33: the engine choice, the same wherever one is made.
#[component]
pub(crate) fn EngineSelect(
    #[prop(into)] ansible: Signal<bool>,
    #[prop(into)] set: Callback<bool>,
    #[prop(into)] disabled: Signal<bool>,
    #[prop(optional, into)] title: Signal<&'static str>,
) -> impl IntoView {
    view! {
        <label>"Engine"
            <select disabled=move || disabled.get() title=move || title.get()
                on:change=move |ev| set.run(event_target_value(&ev) == "ansible")>
                <option value="embedded" selected=move || !ansible.get()>"Regent"</option>
                <option value="ansible" selected=move || ansible.get()>"Ansible"</option>
            </select>
        </label>
    }
}

/// What a change of a desired state reaches: the assignments using it, and
/// their hosts.
#[component]
fn StateReach(
    /// `{source}/{name}` of the state.
    #[prop(into)]
    reference: Signal<String>,
    #[prop(into)] engine: Signal<String>,
    assignments: RwSignal<Vec<Entry>>,
    hosts: Memo<Vec<(String, HostLabels)>>,
) -> impl IntoView {
    let using = Memo::new(move |_| {
        let reference = reference.get();
        assignments.with(|list| {
            list.iter()
                .filter(|a| crate::desired::stack_of(&a.item).contains(&reference))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let reached = Memo::new(move |_| {
        using.with(|using| {
            let using: Vec<&Entry> = using.iter().collect();
            hosts.with(|hosts| hosts_of_assignments(&using, hosts))
        })
    });
    view! {
        <Show when=move || !using.with(Vec::is_empty)
            fallback=|| view! { <p class="muted">"No assignment uses it yet"</p> }>
            <h3>"Used by"</h3>
            <ul class="used-by">
                {move || using.with(|using| hosts.with(|hosts| using.iter().map(|a| {
                    let n = hosts_of_assignments(&[a], hosts).len();
                    view! { <li>{crate::links::assignment(&reference_of(a))} " " <span class="muted">{crate::ux::count(n, "host")}</span></li> }
                }).collect_view()))}
            </ul>
            <crate::labelpicker::MatchingHosts selector="{}" hosts=reached engine=engine
                total=Signal::derive(move || Some(hosts.with(Vec::len))) />
        </Show>
    }
}

/// The hosts `selector` selects.
fn selected_hosts(selector: &LabelSelector, hosts: &[(String, HostLabels)]) -> Vec<String> {
    hosts
        .iter()
        .filter(|(_, labels)| selector.matches(labels))
        .map(|(id, _)| id.clone())
        .collect()
}

/// "3 hosts: a, b, c" (at most 10 names).
fn describe_hosts(hosts: &[String]) -> String {
    let mut shown: Vec<&str> = hosts.iter().take(10).map(String::as_str).collect();
    if hosts.len() > shown.len() {
        shown.push("…");
    }
    if shown.is_empty() {
        "no host".to_string()
    } else {
        format!(
            "{}: {}",
            crate::ux::count(hosts.len(), "host"),
            shown.join(", ")
        )
    }
}

// --------------------------------------------------------- desired states

#[derive(Clone, Default)]
struct StateForm {
    source_id: String,
    name: String,
    yaml: String,
    /// The YAML as opened, to show what an edit changes (A5).
    original: String,
    existing: bool,
    read_only: bool,
    /// D33: an Ansible role and its vars instead of attributes.
    ansible: bool,
    role: String,
    /// D48: a playbook of the Git source instead of a role.
    playbook: String,
    /// Vars as YAML (a mapping).
    vars: String,
    /// Git source holding the role (API/frontend states).
    content: String,
}

/// D33: the `Ansible` part of a desired state from the form, or why it is
/// not valid.
fn ansible_state(form: &StateForm) -> Result<Value, String> {
    let role = form.role.trim();
    let playbook = form.playbook.trim();
    match (role.is_empty(), playbook.is_empty()) {
        (true, true) => return Err("a role or a playbook is required".into()),
        (false, false) => return Err("a role or a playbook, not both".into()),
        _ => {}
    }
    if form.content.is_empty() {
        return Err("pick the Git source holding the role".into());
    }
    let vars: Value = if form.vars.trim().is_empty() {
        json!({})
    } else {
        yaml_serde::from_str(&form.vars).map_err(|e| format!("vars: {e}"))?
    };
    if !vars.is_object() {
        return Err("vars must be a mapping (key: value)".into());
    }
    Ok(if playbook.is_empty() {
        json!({ "Ansible": { "Role": role, "Vars": vars, "Content": form.content } })
    } else {
        json!({ "Ansible": { "Playbook": playbook, "Vars": vars, "Content": form.content } })
    })
}

/// What a desired state holds, for the table (D33: an Ansible role).
fn state_summary(item: &Value) -> String {
    match item["state"].get("Ansible") {
        Some(ansible) => match ansible["Playbook"].as_str() {
            Some(playbook) => format!("Ansible playbook {playbook}"),
            None => format!("Ansible role {}", ansible["Role"].as_str().unwrap_or("?")),
        },
        None => {
            let steps = item["state"]["Attributes"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let mut text = crate::ux::count(steps.len(), "attribute");
            let runbooks: std::collections::BTreeSet<String> = steps
                .iter()
                .filter_map(crate::desired::runbook_of)
                .collect();
            if !runbooks.is_empty() {
                let names: Vec<String> = runbooks.into_iter().collect();
                text.push_str(&format!(" · runbook {}", names.join(", ")));
            }
            text
        }
    }
}

#[component]
pub fn DesiredStatesConfig() -> impl IntoView {
    let session = expect_context::<Session>();
    let states = RwSignal::new(Vec::<Entry>::new());
    let assignments = RwSignal::new(Vec::<Entry>::new());
    let sources = Sources(RwSignal::new(Vec::new()));
    let hostdefs = RwSignal::new(Vec::<Entry>::new());
    let error = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<(bool, String)>);
    let reload = move || {
        load_catalog_with(session, "hostdef", hostdefs, error);
        load_catalog_with(session, "desired_state", states, error);
        load_catalog_with(session, "assignment", assignments, error);
        load_catalog_with(session, "source", sources.0, error);
    };
    crate::ux::keep_fresh(reload);
    let form = RwSignal::new(None::<StateForm>);
    let filter = RwSignal::new(String::new());
    // the YAML as checked by api (the SDK's serde, D9 included):
    // Ok(attribute count) or the problem
    let check = RwSignal::new(None::<Result<usize, String>>);
    let busy = RwSignal::new(false);

    let used_by = move |reference: &str| {
        assignments
            .get()
            .iter()
            .filter(|a| {
                crate::desired::stack_of(&a.item)
                    .iter()
                    .any(|s| s == reference)
            })
            .map(|a| {
                format!(
                    "{}/{}",
                    str_of(&a.item, "source_id"),
                    str_of(&a.item, "name")
                )
            })
            .collect::<Vec<_>>()
    };

    // check the YAML as it changes (debounced)
    let generation = RwSignal::new(0u64);
    Effect::new(move |_| {
        let Some(yaml) = form.with(|f| f.as_ref().filter(|f| !f.ansible).map(|f| f.yaml.clone()))
        else {
            return;
        };
        let this = generation.get_untracked() + 1;
        generation.set(this);
        if yaml.trim().is_empty() {
            check.set(Some(Ok(0)));
            return;
        }
        check.set(None);
        set_timeout(
            move || {
                if generation.try_get_untracked() != Some(this) {
                    return;
                }
                spawn_local(async move {
                    let result = convert(session, Input::Yaml(yaml)).await;
                    if generation.try_get_untracked() == Some(this) {
                        let _ = check.try_set(Some(match result {
                            Ok((_, json, None)) => Ok(serde_json::from_str::<Value>(&json)
                                .ok()
                                .and_then(|v| v.as_array().map(Vec::len))
                                .unwrap_or(0)),
                            Ok((_, _, Some(problem))) | Err(problem) => Err(problem),
                        }));
                    }
                });
            },
            Duration::from_millis(400),
        );
    });

    // open an item: its attributes as the SDK's YAML
    let open = move |item: Value, read_only: bool| {
        error.set(None);
        let attributes = item["state"]["Attributes"].clone();
        let base = StateForm {
            source_id: str_of(&item, "source_id"),
            name: str_of(&item, "name"),
            yaml: String::new(),
            original: String::new(),
            existing: true,
            read_only,
            ansible: false,
            role: String::new(),
            playbook: String::new(),
            vars: String::new(),
            content: String::new(),
        };
        // D33: an Ansible role
        if let Some(ansible) = item["state"].get("Ansible") {
            let vars = ansible
                .get("Vars")
                .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()))
                .and_then(|v| yaml_serde::to_string(v).ok())
                .unwrap_or_default();
            form.set(Some(StateForm {
                ansible: true,
                role: str_of(ansible, "Role"),
                playbook: str_of(ansible, "Playbook"),
                vars,
                // a Git source's states use its own roles
                content: ansible["Content"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| base.source_id.clone()),
                ..base
            }));
            return;
        }
        if attributes.as_array().is_none_or(Vec::is_empty) {
            form.set(Some(base));
            return;
        }
        spawn_local(async move {
            match convert(session, Input::Json(attributes.to_string())).await {
                Ok((yaml, _, _)) => {
                    let _ = form.try_set(Some(StateForm {
                        original: yaml.clone(),
                        yaml,
                        ..base
                    }));
                }
                Err(e) => report(message, session, Err(tonic::Status::internal(e))),
            }
        });
    };
    let save = move || {
        let Some(current) = form.get_untracked() else {
            return;
        };
        if current.source_id.is_empty() {
            message.set(Some((false, "pick a source".into())));
            return;
        }
        let name = current.name.trim().to_string();
        if let Err(e) = check_name("desired state name", &name) {
            message.set(Some((false, e)));
            return;
        }
        if current.ansible {
            match ansible_state(&current) {
                Ok(state) => {
                    let item = json!({
                        "type": "desired_state",
                        "source_id": current.source_id,
                        "name": name,
                        "state": state,
                    });
                    save_item(
                        session,
                        message,
                        item,
                        move || {
                            let _ = form.try_set(None);
                        },
                        reload,
                    );
                }
                Err(problem) => message.set(Some((false, problem))),
            }
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let attributes = if current.yaml.trim().is_empty() {
                Ok(Value::Array(Vec::new()))
            } else {
                match convert(session, Input::Yaml(current.yaml.clone())).await {
                    Ok((_, json, None)) => serde_json::from_str(&json).map_err(|e| e.to_string()),
                    Ok((_, _, Some(problem))) | Err(problem) => Err(problem),
                }
            };
            match attributes {
                Ok(attributes) => {
                    let item = json!({
                        "type": "desired_state",
                        "source_id": current.source_id,
                        "name": name,
                        "state": { "Attributes": attributes },
                    });
                    save_item(
                        session,
                        message,
                        item,
                        move || {
                            let _ = form.try_set(None);
                        },
                        reload,
                    );
                }
                Err(problem) => {
                    let _ = message.try_set(Some((false, problem)));
                }
            }
            let _ = busy.try_set(false);
        });
    };
    crate::links::filter_from_url(filter);
    crate::links::open_from_url(
        "desired state",
        "",
        move |id| {
            // read-only or not depends on its source
            if sources.0.with(Vec::is_empty) {
                return false;
            }
            let found = states.with(|s| s.iter().find(|e| reference_of(e) == id).cloned());
            let Some(entry) = found else { return false };
            open(
                entry.item.clone(),
                !sources.is_editable(&str_of(&entry.item, "source_id")),
            );
            true
        },
        move || form.with(Option::is_some),
        move || form.set(None),
    );
    let visible = move || {
        let needle = filter.get();
        states
            .get()
            .into_iter()
            .filter(|e| crate::links::kept(&needle, &reference_of(e), ""))
            .map(|e| {
                let kind = sources.kind_of(&str_of(&e.item, "source_id"));
                (e, kind)
            })
            .collect::<Vec<_>>()
    };
    let read_only = move || form.get().is_some_and(|f| f.read_only);
    let is_ansible = move || form.get().is_some_and(|f| f.ansible);
    let existing = Memo::new(move |_| form.with(|f| f.as_ref().is_some_and(|f| f.existing)));
    let hosts = fleet_hosts(hostdefs, existing.into());
    let is_git_state = move || {
        form.get()
            .is_some_and(|f| sources.kind_of(&f.source_id) == "git")
    };
    let git_sources = move || {
        sources
            .0
            .get()
            .iter()
            .filter(|s| str_of(&s.item, "kind") == "git")
            .map(|s| str_of(&s.item, "source_id"))
            .collect::<Vec<_>>()
    };

    view! {
        <crate::ux::PageHead title="Desired states">
            <crate::ux::ListFilter filter what="desired state" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || states.with(Vec::len)) />
            {no_source_hint(session, sources, message, reload)}
            <button class="primary" disabled=move || sources.editable().is_empty()
                on:click=move |_| form.set(Some(StateForm { source_id: sources.first_editable(), ..Default::default() }))>"New desired state"</button>
        </crate::ux::PageHead>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <Show when=move || form.get().is_some()>
            <crate::ux::Modal size="full" message on_close=move |()| form.set(None)
                title=Signal::derive(move || match form.with(|f| f.as_ref().map(|f| (f.existing, f.read_only, f.name.clone()))) {
                    Some((true, true, name)) => format!("Desired state {name} (read-only)"),
                    Some((true, false, name)) => format!("Desired state {name}"),
                    _ => "New desired state".to_string(),
                })>
            <div class="form">
                <crate::ux::Step n=1 title=Signal::derive(move || if existing.get() { "" } else { "Name and engine" })>
                <div class="step-fields">
                <Show when=move || !existing.get()>
                    {source_select(sources,
                        move || form.get().map(|f| f.source_id).unwrap_or_default(),
                        move |v| form.update(|f| if let Some(f) = f { f.source_id = v }))}
                    <label>"Name"
                        <input placeholder="nginx" prop:value=move || form.get().map(|f| f.name).unwrap_or_default()
                            on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.name = v }); } />
                    </label>
                </Show>
                <EngineSelect ansible=Signal::derive(is_ansible) disabled=Signal::derive(read_only)
                    set=move |ansible: bool| form.update(|f| if let Some(f) = f {
                        f.ansible = ansible;
                        if ansible && f.content.is_empty() {
                            f.content = git_sources().into_iter().next().unwrap_or_default();
                        }
                    }) />
                </div>
                </crate::ux::Step>
                <div class="editor-grid wide-left" class:single=move || !existing.get()>
                <div class="column">
                <Show when=is_ansible fallback=move || view! {
                    <crate::ux::Step n=Signal::derive(move || if existing.get() { 0 } else { 2 }) title="Attributes">
                    <crate::code::CodeEditor rows=16 language="yaml" placeholder=STATE_PLACEHOLDER
                            read_only=Signal::derive(read_only)
                            value=Signal::derive(move || form.get().map(|f| f.yaml).unwrap_or_default())
                            on_change=Callback::new(move |v: String| form.update(|f| if let Some(f) = f { f.yaml = v })) />
                    // A5: what saving would change
                    {move || form.with(|f| f.as_ref().filter(|f| f.existing && f.yaml != f.original)
                        .map(|f| crate::ux::diff_view(&f.original, &f.yaml)))}
                    </crate::ux::Step>
                }>
                    <crate::ux::Step n=Signal::derive(move || if existing.get() { 0 } else { 2 }) title="Role or playbook">
                    <div class="step-fields">
                        <label>"Role"
                            <input placeholder="nginx" prop:readonly=read_only
                                prop:value=move || form.get().map(|f| f.role).unwrap_or_default()
                                on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.role = v }); } />
                        </label>
                        <label>"or playbook"
                            <input placeholder="site.yml" prop:readonly=read_only
                                prop:value=move || form.get().map(|f| f.playbook).unwrap_or_default()
                                on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.playbook = v }); } />
                        </label>
                        <label>"From source"
                            <select prop:disabled=move || read_only() || is_git_state()
                                on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.content = v }); }>
                                {move || {
                                    let current = form.get().map(|f| f.content).unwrap_or_default();
                                    let mut options = git_sources();
                                    if !current.is_empty() && !options.contains(&current) {
                                        options.insert(0, current.clone());
                                    }
                                    options.into_iter().map(|id| {
                                        let selected = id == current;
                                        view! { <option value=id.clone() selected=selected>{id.clone()}</option> }
                                    }).collect_view()
                                }}
                            </select>
                        </label>
                    </div>
                    </crate::ux::Step>
                    <crate::ux::Step n=Signal::derive(move || if existing.get() { 0 } else { 3 }) title="Vars">
                    <crate::code::CodeEditor rows=10 language="yaml" placeholder="nginx_port: 8080"
                            read_only=Signal::derive(read_only)
                            value=Signal::derive(move || form.get().map(|f| f.vars).unwrap_or_default())
                            on_change=Callback::new(move |v: String| form.update(|f| if let Some(f) = f { f.vars = v })) />
                    </crate::ux::Step>
                </Show>
                <Show when=move || !read_only() && is_ansible()>
                    <p class="b-check">{move || match form.get().map(|f| ansible_state(&f)) {
                        Some(Ok(_)) => view! { <span class="notice">"✓ valid"</span> }.into_any(),
                        Some(Err(problem)) => view! { <span class="error">{problem}</span> }.into_any(),
                        None => ().into_any(),
                    }}</p>
                </Show>
                <Show when=move || !read_only() && !is_ansible()>
                    <p class="b-check">{move || match check.get() {
                        None => view! { <span class="muted">"checking…"</span> }.into_any(),
                        Some(Ok(0)) => view! { <span class="muted">"No attribute"</span> }.into_any(),
                        Some(Ok(n)) => view! { <span class="notice">{format!("✓ {}", crate::ux::count(n, "attribute"))}</span> }.into_any(),
                        Some(Err(problem)) => view! { <span class="error">{problem}</span> }.into_any(),
                    }}</p>
                </Show>
                </div>
                <Show when=move || existing.get()>
                    <div class="column">
                        <StateReach assignments hosts
                            reference=Signal::derive(move || form.with(|f| f.as_ref().map(|f| format!("{}/{}", f.source_id, f.name)).unwrap_or_default()))
                            engine=Signal::derive(move || if is_ansible() { "ansible" } else { "embedded" }.to_string()) />
                    </div>
                </Show>
                </div>
                <div class="toolbar">
                    <Show when=move || !read_only()>
                        <button class="primary"
                            disabled=move || busy.get() || if is_ansible() {
                                form.get().is_some_and(|f| ansible_state(&f).is_err())
                            } else {
                                matches!(check.get(), Some(Err(_)))
                            }
                            on:click=move |_| save()>"Save"</button>
                    </Show>
                    <button on:click=move |_| form.set(None)>{move || if read_only() { "Close" } else { "Cancel" }}</button>
                </div>
            </div>
            </crate::ux::Modal>
        </Show>
        <table>
            <thead><tr><th>"Desired state"</th><th>"Source"</th><th>"Content"</th><th>"Used by"</th><th></th></tr></thead>
            <tbody>
                <For each=visible key=|(e, kind)| (e.doc_id.clone(), str_of(&e.item, "revision"), kind.clone()) let:row>
                    {
                        let (entry, kind) = row;
                        let item = entry.item.clone();
                        let source_id = str_of(&item, "source_id");
                        let name = str_of(&item, "name");
                        let reference = format!("{source_id}/{name}");
                        let editable = kind != "git";
                        let count = state_summary(&item);
                        let usage_ref = reference.clone();
                        let delete_ref = reference.clone();
                        let (edit_item, doc_id) = (item.clone(), entry.doc_id.clone());
                        let href = crate::links::state_url(&reference);
                        view! {
                            <tr>
                                <td><a href=href>{name.clone()}</a></td>
                                {source_cell(&item, &kind)}
                                <td>{count}</td>
                                <td>{move || crate::links::joined(&used_by(&usage_ref), ", ", crate::links::assignment)}</td>
                                <td class="actions"><div class="row-buttons">
                                    {editable.then(|| view! {
                                        <button on:click=move |_| open(edit_item.clone(), false)>"Edit"</button>
                                        <button class="danger" on:click=move |_| {
                                            let users = used_by(&delete_ref);
                                            let warning = if users.is_empty() {
                                                String::new()
                                            } else {
                                                format!(" It is used by {}: their hosts can then not be checked.", users.join(", "))
                                            };
                                            let (doc_id, source_id) = (doc_id.clone(), source_id.clone());
                                            crate::ux::confirm_then(
                                                Ask::danger("Delete this desired state?", format!("Delete the desired state {}?{warning}", delete_ref), "Delete"),
                                                move || remove_item(session, message, doc_id, source_id, reload),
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
        <crate::ux::EmptyList what="desired state" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || states.with(Vec::len)) error />
    }
}

// ------------------------------------------------------------ assignments

#[derive(Clone, Default)]
pub(crate) struct AssignmentForm {
    source_id: String,
    name: String,
    /// Label selector of its hosts (D29), as text.
    pub(crate) selector: String,
    /// Schedule among a host's assignments, lower first (D29); as typed.
    priority: String,
    /// Base first, last wins (D27).
    desired_states: Vec<String>,
    /// D49: `<attribute Name>: <reason>`, one per line.
    exclude: String,
    existing: bool,
}

/// How many exceptions the form's lines hold.
fn exceptions(text: &str) -> usize {
    text.lines().filter(|line| !line.trim().is_empty()).count()
}

/// D49: an assignment's `exclude` list as the form's lines.
fn exclude_text(item: &Value) -> String {
    item["exclude"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|w| format!("{}: {}", str_of(w, "rule"), str_of(w, "reason")))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn exclude_of(text: &str) -> Result<Vec<Value>, String> {
    let mut out: Vec<Value> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (rule, reason) = line
            .split_once(':')
            .map(|(r, why)| (r.trim(), why.trim()))
            .unwrap_or((line, ""));
        if reason.is_empty() {
            return Err(format!(
                "excluded rule {rule}: write `{rule}: <reason>` (a reason is required)"
            ));
        }
        if out.iter().any(|w| w["rule"] == rule) {
            return Err(format!("rule {rule} is excluded twice"));
        }
        out.push(json!({ "rule": rule, "reason": reason }));
    }
    Ok(out)
}

/// `<source>/<name>`, both parts non-empty.
fn is_reference(text: &str) -> bool {
    text.split_once('/')
        .is_some_and(|(s, n)| !s.is_empty() && !n.is_empty())
}

/// An assignment of the catalog, as the page needs it.
#[derive(Clone, Debug, PartialEq)]
struct AssignmentRow {
    reference: String,
    source_id: String,
    name: String,
    priority: i32,
    selector: String,
}

impl AssignmentRow {
    fn of(entry: &Entry) -> Self {
        let item = &entry.item;
        Self {
            reference: reference_of(entry),
            source_id: str_of(item, "source_id"),
            name: str_of(item, "name"),
            priority: priority_of(item),
            selector: str_of(item, "selector"),
        }
    }
}

fn priority_of(item: &Value) -> i32 {
    item["priority"].as_i64().unwrap_or(0) as i32
}

impl AssignmentForm {
    /// A new assignment of `source_id` selecting `selector`.
    pub(crate) fn new(source_id: String, selector: String) -> Self {
        Self {
            source_id,
            selector,
            priority: "0".into(),
            ..Default::default()
        }
    }

    pub(crate) fn from_item(item: &Value) -> Self {
        Self {
            source_id: str_of(item, "source_id"),
            name: str_of(item, "name"),
            selector: str_of(item, "selector"),
            priority: priority_of(item).to_string(),
            desired_states: crate::desired::stack_of(item),
            exclude: exclude_text(item),
            existing: true,
        }
    }

    fn priority(&self) -> Result<i32, String> {
        let text = self.priority.trim();
        if text.is_empty() {
            return Ok(0);
        }
        text.parse()
            .map_err(|_| format!("priority {text:?}: a whole number (lower runs first)"))
    }

    fn to_item(&self) -> Result<Value, String> {
        if self.source_id.is_empty() {
            return Err("pick a source".into());
        }
        let name = self.name.trim();
        check_name("assignment name", name)?;
        let selector = LabelSelector::parse(&self.selector).map_err(|e| format!("hosts: {e}"))?;
        let priority = self.priority()?;
        if self.desired_states.is_empty() {
            return Err("add at least one desired state".into());
        }
        for (i, state) in self.desired_states.iter().enumerate() {
            if !is_reference(state) || self.desired_states[..i].contains(state) {
                return Err(format!("desired state {state}: invalid or twice"));
            }
        }
        let mut item = json!({
            "type": "assignment",
            "source_id": self.source_id,
            "name": name,
            "selector": selector.to_string(),
            "priority": priority,
            "desired_states": self.desired_states,
        });
        let exclude = exclude_of(&self.exclude)?;
        if !exclude.is_empty() {
            item["exclude"] = Value::Array(exclude);
        }
        Ok(item)
    }

    /// Another source's assignment with the same priority and name (D29:
    /// their order would be ambiguous), if any.
    fn ambiguous_with<'a>(&self, rows: &'a [AssignmentRow]) -> Option<&'a AssignmentRow> {
        let priority = self.priority().ok()?;
        rows.iter().find(|r| {
            r.name == self.name.trim() && r.priority == priority && r.source_id != self.source_id
        })
    }
}

/// The catalog's hosts with their labels, for a label filters field.
pub(crate) fn hosts_to_filter(session: Session) -> Memo<Vec<(String, HostLabels)>> {
    let hostdefs = RwSignal::new(Vec::new());
    load_catalog_with(session, "hostdef", hostdefs, RwSignal::new(None));
    fleet_hosts(hostdefs, Signal::stored(true))
}

/// The catalog's assignments and their selectors, to pick from.
pub(crate) fn assignments_to_pick(session: Session) -> Signal<Vec<(String, String)>> {
    let assignments = RwSignal::new(Vec::<Entry>::new());
    load_catalog_with(session, "assignment", assignments, RwSignal::new(None));
    Signal::derive(move || {
        assignments.with(|list| {
            list.iter()
                .map(|e| (reference_of(e), str_of(&e.item, "selector")))
                .collect()
        })
    })
}

/// The names of the desired states' attributes and the states holding them, to
/// pick from.
pub(crate) fn attributes_to_pick(session: Session) -> Signal<Vec<(String, String)>> {
    let states = RwSignal::new(Vec::<Entry>::new());
    load_catalog_with(session, "desired_state", states, RwSignal::new(None));
    Signal::derive(move || states.with(|list| attribute_names(list)))
}

fn attribute_names(states: &[Entry]) -> Vec<(String, String)> {
    let mut names = BTreeMap::<String, Vec<String>>::new();
    for state in states {
        let attributes = state.item["state"]["Attributes"].as_array();
        for attribute in attributes.into_iter().flatten() {
            let name = str_of(attribute, "Name");
            if !name.is_empty() {
                names.entry(name).or_default().push(reference_of(state));
            }
        }
    }
    names
        .into_iter()
        .map(|(name, holders)| (name, holders.join(", ")))
        .collect()
}

/// `{source}/{name}` of a catalog entry.
pub(crate) fn reference_of(entry: &Entry) -> String {
    format!(
        "{}/{}",
        str_of(&entry.item, "source_id"),
        str_of(&entry.item, "name")
    )
}

/// The final desired state of a stack (D27), composed by api
/// (`ComposeStates`): each attribute with the state it comes from and the
/// ones it overrides, the suspected conflicts, and the hosts the selector
/// selects.
#[component]
fn FinalState(
    /// Desired states, base first.
    #[prop(into)]
    stack: Signal<Vec<String>>,
    /// Label selector, as text; empty: the hosts are not shown (the editor
    /// shows them in its own column).
    #[prop(into)]
    selector: Signal<String>,
    #[prop(into)] hosts: Signal<Vec<(String, HostLabels)>>,
    /// Changes when a desired state changes (recompose).
    #[prop(into)]
    version: Signal<String>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let composed = RwSignal::new(None::<Result<crate::desired::StateEntry, String>>);
    // D33: an Ansible stack's final state
    let ansible = RwSignal::new(None::<api::AnsibleComposition>);
    let generation = StoredValue::new(0u64);
    Effect::new(move |_| {
        version.track();
        let stack = stack.get();
        let current = generation.get_value() + 1;
        generation.set_value(current);
        if stack.is_empty() {
            composed.set(None);
            return;
        }
        crate::pages::spawn_scoped(async move {
            let request = api::ComposeStatesRequest {
                desired_states: stack,
            };
            let result = match client()
                .compose_states(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let r = response.into_inner();
                    if generation.try_get_value() == Some(current) {
                        let _ = ansible.try_set(r.ansible.clone());
                    }
                    if r.error.is_empty() && r.ansible.is_some() {
                        Ok(crate::desired::StateEntry::default())
                    } else if r.error.is_empty() {
                        crate::desired::StateEntry::composed(
                            &r.state_json,
                            "",
                            &r.blame,
                            &r.warnings,
                        )
                        .ok_or_else(|| "unreadable state".to_string())
                    } else {
                        Err(r.error)
                    }
                }
                Err(status) => {
                    session.check(&status);
                    Err(status.message().to_string())
                }
            };
            if generation.try_get_value() == Some(current) {
                let _ = composed.try_set(Some(result));
            }
        });
    });
    let selected = Memo::new(move |_| {
        LabelSelector::parse(&selector.get()).map(|s| hosts.with(|h| selected_hosts(&s, h)))
    });
    let selects = move || match selected.get() {
        _ if selector.with(|s| s.trim().is_empty()) => ().into_any(),
        Ok(list) => view! {
            <p><code>{selector.get()}</code> " · " {describe_hosts(&list)}</p>
        }
        .into_any(),
        // the selector field says what is wrong (once applied)
        Err(_) => ().into_any(),
    };
    let state = Signal::derive(move || {
        composed.with(|c| c.as_ref().and_then(|r| r.as_ref().ok()).cloned())
    });
    view! {
        <div class="final-state" role="group" aria-label="Final desired state">
            {selects}
            {move || match composed.get() {
                None => view! { <p class="muted">"No desired state yet."</p> }.into_any(),
                Some(Err(e)) => view! { <p class="error">{e}</p> }.into_any(),
                Some(Ok(_)) => match ansible.get() {
                    Some(composition) => view! { <crate::desired::AnsibleView composition /> }.into_any(),
                    None => view! { <crate::desired::DesiredStateView state=state /> }.into_any(),
                },
            }}
        </div>
    }
}

type StackChange = Box<dyn FnOnce(&mut Vec<String>)>;

/// The ordered desired states of an assignment, base first; the last row adds
/// one of the catalog's others.
#[component]
fn StackEditor(
    form: RwSignal<Option<AssignmentForm>>,
    states: RwSignal<Vec<Entry>>,
) -> impl IntoView {
    let stack = Memo::new(move |_| {
        form.with(|f| {
            f.as_ref()
                .map(|f| f.desired_states.clone())
                .unwrap_or_default()
        })
    });
    let known = Memo::new(move |_| {
        states.with(|s| {
            s.iter()
                .map(|e| (reference_of(e), state_summary(&e.item)))
                .collect::<Vec<_>>()
        })
    });
    let edit = move |change: StackChange| {
        form.update(|f| {
            if let Some(f) = f {
                change(&mut f.desired_states)
            }
        })
    };
    // a state listed twice stays two rows
    let rows = Memo::new(move |_| {
        stack.with(|stack| {
            stack
                .iter()
                .enumerate()
                .map(|(i, r)| (r.clone(), stack[..i].iter().filter(|s| *s == r).count()))
                .collect::<Vec<_>>()
        })
    });
    let row = move |key: (String, usize)| {
        let reference = key.0.clone();
        let at = Memo::new(move |_| {
            rows.with(|rows| rows.iter().position(|r| *r == key))
                .unwrap_or_default()
        });
        view! {
            <SortRow at name=reference.clone() class="chip">
                <StackRow reference known on_remove=move |()| {
                    let i = at.get_untracked();
                    edit(Box::new(move |s| { s.remove(i); }));
                } />
            </SortRow>
        }
    };
    view! {
        <div class="selector-input state-picker">
            <div class="selector-box">
                <SortList class="state-rows"
                    on_move=move |(from, to)| edit(Box::new(move |s| move_item(s, from, to)))>
                    <For each=move || rows.get() key=|key| key.clone() let:key>{row(key)}</For>
                    <li class="next">
                        <ItemPicker known used=stack label="Add a desired state" none="No other desired state"
                            add=move |reference: String| edit(Box::new(move |s| s.push(reference))) />
                    </li>
                </SortList>
            </div>
        </div>
    }
}

/// A desired state of the stack: its place, its link, its removal.
#[component]
fn StackRow(
    reference: String,
    known: Memo<Vec<(String, String)>>,
    #[prop(into)] on_remove: Callback<()>,
) -> impl IntoView {
    let Place(shown) = expect_context::<Place>();
    let missing = {
        let reference = reference.clone();
        Memo::new(move |_| !known.with(|known| known.iter().any(|(r, _)| *r == reference)))
    };
    view! {
        <span class="chip-index">{move || shown.get() + 1}</span>
        <span class="chip-text" class:missing=move || missing.get()
            title=move || match (shown.get(), missing.get()) {
                (_, true) => "No such desired state in the catalog",
                (0, _) => "The base",
                _ => "Overrides the states above it",
            }>{crate::links::state(&reference)}</span>
        <button type="button" class="chip-x" title="Remove from the stack" aria-label=format!("Remove {reference}")
            on:click=move |ev| { ev.stop_propagation(); on_remove.run(()); }>"×"</button>
    }
}

/// The hosts field: the selector as text with autocompletion, like
/// Grafana's Loki label filter.
fn selector_body(
    form: RwSignal<Option<AssignmentForm>>,
    hosts: Memo<Vec<(String, HostLabels)>>,
) -> impl IntoView {
    view! {
        <crate::selectorinput::SelectorInput
            selector=Signal::derive(move || form.with(|f| f.as_ref().map(|f| f.selector.clone()).unwrap_or_default()))
            set_selector=Callback::new(move |text: String| form.update(|f| if let Some(f) = f { f.selector = text }))
            hosts=Signal::derive(move || hosts.get())
            empty="{}" />
    }
}

/// The form of an assignment (shown while `form` holds one), in two sections:
/// its properties (source, name, priority, compliance, comments) and its
/// content (hosts, and the stack of desired states with its final state).
/// `on_saved` runs once api accepted it.
#[component]
pub(crate) fn AssignmentEditor(
    form: RwSignal<Option<AssignmentForm>>,
    catalog: CatalogData,
    message: Message,
    #[prop(into)] on_saved: Callback<()>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let CatalogData {
        assignments,
        states,
        hostdefs,
        sources,
        ..
    } = catalog;
    let state_version = Memo::new(move |_| {
        states.with(|s| {
            s.iter()
                .map(|e| format!("{}@{}", e.doc_id, str_of(&e.item, "revision")))
                .collect::<Vec<_>>()
                .join(",")
        })
    });
    let hosts = fleet_hosts(hostdefs, Signal::stored(true));
    let rows = Memo::new(move |_| {
        assignments.with(|list| list.iter().map(AssignmentRow::of).collect::<Vec<_>>())
    });
    let save = move || {
        let Some(current) = form.get_untracked() else {
            return;
        };
        // D29: api refuses it too; say it before
        if let Some(other) = rows.with_untracked(|r| current.ambiguous_with(r).cloned()) {
            message.set(Some((
                false,
                format!(
                    "assignment {} has the same priority ({}) and name: their order would be ambiguous; change the priority or the name",
                    other.reference, other.priority
                ),
            )));
            return;
        }
        match current.to_item() {
            Err(e) => message.set(Some((false, e))),
            Ok(item) => save_item(
                session,
                message,
                item,
                move || on_saved.run(()),
                move || catalog.load(session),
            ),
        }
    };
    let selector_of =
        move || form.with(|f| f.as_ref().map(|f| f.selector.clone()).unwrap_or_default());
    let stack_of = move || {
        form.with(|f| {
            f.as_ref()
                .map(|f| f.desired_states.clone())
                .unwrap_or_default()
        })
    };
    // creating one is a path; an existing one is mostly read
    let step = move |n: usize| {
        move || {
            form.with(|f| f.as_ref().is_some_and(|f| !f.existing))
                .then(|| view! { <span class="step-n">{n}</span> })
        }
    };
    let common = move || {
        view! {
            <div class="naming">
            <Show when=move || form.with(|f| f.as_ref().is_some_and(|f| !f.existing))>
                <h4>{step(1)}"Name and priority"</h4>
            </Show>
            <div class="form form-row">
                <Show when=move || !form.get().is_some_and(|f| f.existing)>
                    {source_select(sources,
                        move || form.get().map(|f| f.source_id).unwrap_or_default(),
                        move |v| form.update(|f| if let Some(f) = f { f.source_id = v }))}
                    <label>"Name"
                        <input placeholder="web" prop:value=move || form.get().map(|f| f.name).unwrap_or_default()
                            on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.name = v }); } />
                    </label>
                </Show>
                <label class="priority" title="Lower first"><span>"Priority " {crate::ux::docs_link(PRIORITY_DOCS)}</span>
                    <input type="number" step="1" prop:value=move || form.get().map(|f| f.priority).unwrap_or_default()
                        on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.priority = v }); } />
                </label>
            </div>
            </div>
        }
    };
    let engine_of = move || states.with(|list| engine_of_stack(list, &stack_of()));
    let matching = move || {
        view! {
            <crate::labelpicker::MatchingHosts
                selector=Signal::derive(selector_of)
                hosts=Signal::derive(move || hosts.get())
                engine=Signal::derive(engine_of) />
        }
    };
    let final_state = move || {
        view! {
            <FinalState
                stack=Signal::derive(stack_of)
                selector=""
                hosts=Signal::derive(move || hosts.get())
                version=state_version />
        }
    };
    // D49: the rules left out (waivers)
    let exclude = move || {
        view! {
            <crate::ux::Folded title="Exceptions" docs="operations/compliance.html#exceptions" set=Signal::derive(move || {
                let n = form.with(|f| f.as_ref().map(|f| exceptions(&f.exclude)).unwrap_or_default());
                (n > 0).then(|| n.to_string()).into_iter().collect::<Vec<_>>()
            })>
            <crate::code::CodeEditor rows=3 language="yaml" placeholder="sshd-permit-root: legacy backup host, CAB-1234"
                            title="Attributes neither assessed nor applied, each with its reason"

                            value=Signal::derive(move || form.get().map(|f| f.exclude).unwrap_or_default())
                            on_change=Callback::new(move |v: String| form.update(|f| if let Some(f) = f { f.exclude = v })) />
            </crate::ux::Folded>
        }
    };
    let buttons = move || {
        view! {
            <div class="toolbar">
                <button class="primary" on:click=move |_| save()>"Save"</button>
                <button on:click=move |_| form.set(None)>"Cancel"</button>
            </div>
        }
    };
    let trend_day = RwSignal::new(None::<String>);
    // a memo: typing in the form must not rebuild the comments being written
    let existing = Memo::new(move |_| {
        form.with(|f| {
            f.as_ref()
                .filter(|f| f.existing)
                .map(|f| format!("{}/{}", f.source_id, f.name))
        })
    });
    view! {
        <Show when=move || form.with(Option::is_some)>
            <div class="assignment-editor">
                <section>
                    <div class="editor-top">
                        {common}
                        {move || existing.get().map(|assignment| view! {
                            <div class="property">
                                <div class="field-label">"Compliance, last 30 days"</div>
                                <crate::evidence::ComplianceTrend assignment=assignment.clone() day=trend_day />
                            </div>
                            // D38: the team's notes on this assignment
                            <div class="property comments-property">
                                <div class="field-label">"Comments"</div>
                                <crate::team::Comments target=format!("assignment:{assignment}") />
                            </div>
                        })}
                    </div>
                    {move || existing.get().map(|assignment| view! {
                        <crate::evidence::ComplianceFailures assignment day=trend_day />
                    })}
                </section>
                <section>
                    <div class="editor-grid">
                        <div class="column">
                            <h4 title="All label filters must hold; none: every host">{step(2)}"Hosts"</h4>
                            {selector_body(form, hosts)}
                            {matching}
                        </div>
                        <div class="column">
                            <h4 title="In order, the last wins">{step(3)}"Desired states"</h4>
                            <StackEditor form states />
                            {final_state}
                            {exclude}
                        </div>
                    </div>
                </section>
                {buttons}
            </div>
        </Show>
    }
}

#[component]
pub fn AssignmentsConfig() -> impl IntoView {
    let session = expect_context::<Session>();
    let catalog = CatalogData::new();
    let CatalogData {
        assignments,
        states,
        hostdefs,
        sources,
        error,
        hosts_read: _,
    } = catalog;
    let message = RwSignal::new(None::<(bool, String)>);
    let reload = move || catalog.load(session);
    crate::ux::keep_fresh(reload);
    let form = RwSignal::new(None::<AssignmentForm>);
    // the assignment whose details are shown
    let details = RwSignal::new(None::<String>);
    // where each assignment stands now, and the one whose failures are shown
    let feeds = expect_context::<crate::feeds::Feeds>();
    let standing = Memo::new(move |_| feeds.hosts.with(crate::evidence::standings));
    let failing = RwSignal::new(None::<String>);
    let filter = RwSignal::new(String::new());

    let state_refs =
        Memo::new(move |_| states.with(|s| s.iter().map(reference_of).collect::<Vec<_>>()));
    let state_version = Memo::new(move |_| {
        states.with(|s| {
            s.iter()
                .map(|e| format!("{}@{}", e.doc_id, str_of(&e.item, "revision")))
                .collect::<Vec<_>>()
                .join(",")
        })
    });
    let hosts = Memo::new(move |_| hostdefs.with(|h| catalog_hosts(h)));
    let open_form = move |f: AssignmentForm| {
        details.set(None);
        form.set(Some(f));
    };
    crate::links::filter_from_url(filter);
    crate::links::open_from_url(
        "assignment",
        "",
        move |id| {
            if sources.0.with(Vec::is_empty) {
                return false;
            }
            let Some(entry) = catalog.assignment(id) else {
                return false;
            };
            if sources.is_editable(&str_of(&entry.item, "source_id")) {
                open_form(AssignmentForm::from_item(&entry.item));
            } else {
                form.set(None);
                details.set(Some(id.to_string()));
            }
            true
        },
        move || form.with(Option::is_some) || details.with(Option::is_some),
        move || {
            form.set(None);
            details.set(None);
        },
    );
    let visible = Memo::new(move |_| {
        let needle = filter.get();
        let mut rows: Vec<_> = assignments
            .get()
            .into_iter()
            .filter(|e| crate::links::kept(&needle, &reference_of(e), &e.item.to_string()))
            .map(|e| {
                let kind = sources.kind_of(&str_of(&e.item, "source_id"));
                let selected = LabelSelector::parse(&str_of(&e.item, "selector"))
                    .ok()
                    .map(|s| {
                        let mut ids: BTreeSet<String> =
                            hosts.with(|h| selected_hosts(&s, h)).into_iter().collect();
                        // those only their agent makes known (D28)
                        standing.with(|all| {
                            if let Some(now) = all.get(&reference_of(&e)) {
                                ids.extend(now.hosts.iter().cloned());
                            }
                        });
                        ids.into_iter().collect::<Vec<_>>()
                    });
                (e, kind, selected)
            })
            .collect();
        // in the order they are applied (D29)
        rows.sort_by_key(|(e, _, _)| {
            (
                priority_of(&e.item),
                str_of(&e.item, "name"),
                e.doc_id.clone(),
            )
        });
        rows
    });
    let shown = Memo::new(move |_| {
        let reference = details.get()?;
        assignments.with(|list| list.iter().find(|e| reference_of(e) == reference).cloned())
    });
    view! {
        {move || failing.get().map(|reference| {
            let hosts = standing.with_untracked(|s| s.get(&reference).map(|now| now.failing.clone()).unwrap_or_default());
            view! {
                <crate::ux::Modal size="large" title=format!("{reference}: {} not compliant", crate::ux::count(hosts.len(), "host"))
                    on_close=move |()| failing.set(None)>
                    <crate::evidence::FailingNow hosts />
                </crate::ux::Modal>
            }
        })}
        <crate::ux::PageHead title="Assignments">
            <crate::ux::ListFilter filter what="assignment" shown=Signal::derive(move || visible.with(Vec::len)) total=Signal::derive(move || assignments.with(Vec::len)) />
            {no_source_hint(session, sources, message, reload)}
            <Show when=move || state_refs.with(Vec::is_empty)>
                <a class="button" href="/states">"New desired state"</a>
            </Show>
            <button class="primary" disabled=move || sources.editable().is_empty() || state_refs.with(Vec::is_empty)
                on:click=move |_| open_form(AssignmentForm::new(sources.first_editable(), "{}".into()))>"New assignment"</button>
        </crate::ux::PageHead>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <Show when=move || form.with(Option::is_some)>
            <crate::ux::Modal size="full" message on_close=move |()| form.set(None)
                title=Signal::derive(move || match form.with(|f| f.as_ref().map(|f| (f.existing, f.source_id.clone(), f.name.clone()))) {
                    Some((true, source, name)) => format!("Assignment {source}/{name}"),
                    _ => "New assignment".to_string(),
                })>
                <AssignmentEditor form catalog message on_saved=move |()| { let _ = form.try_set(None); } />
            </crate::ux::Modal>
        </Show>
        {move || shown.get().map(|entry| {
            let reference = reference_of(&entry);
            let stack = crate::desired::stack_of(&entry.item);
            let selector = str_of(&entry.item, "selector");
            let priority = priority_of(&entry.item);
            let exceptions = exclude_text(&entry.item);
            let trend_day = RwSignal::new(None::<String>);
            let rows_view = stack.iter().enumerate().map(|(i, s)| view! {
                <li><span class="index">{i + 1}</span> <span class="stack-ref">{crate::links::state(s)}</span></li>
            }).collect::<Vec<_>>();
            view! {
                <crate::ux::Modal size="full" title=format!("Assignment {reference} (read-only)") on_close=move |()| details.set(None)>
                <div class="assignment-editor">
                    <section>
                        <div class="editor-top">
                            <div class="property">
                                <div class="field-label" title="Lower first">"Priority " {crate::ux::docs_link(PRIORITY_DOCS)}</div>
                                <b>{priority}</b>
                            </div>
                            <div class="property">
                                <div class="field-label">"Compliance, last 30 days"</div>
                                <crate::evidence::ComplianceTrend assignment=reference.clone() day=trend_day />
                            </div>
                        </div>
                        <crate::evidence::ComplianceFailures assignment=reference.clone() day=trend_day />
                    </section>
                    <section>
                        <div class="split-editor">
                            <div class="form">
                                <div class="field">
                                    <div class="field-label">"Hosts"</div>
                                    <div>{crate::links::selector(&selector)}</div>
                                </div>
                                <div class="field">
                                    <div class="field-label" title="In order, the last wins">"Desired states"</div>
                                    <ol class="stack-list">{rows_view}</ol>
                                </div>
                                {(!exceptions.is_empty()).then(|| view! {
                                    <div class="field">
                                        <div class="field-label">"Exceptions " {crate::ux::docs_link("operations/compliance.html#exceptions")}</div>
                                        <crate::code::CodeView text=exceptions.clone() language="yaml" />
                                    </div>
                                })}
                            </div>
                            <FinalState
                                stack=Signal::derive(move || stack.clone())
                                selector=Signal::derive(move || selector.clone())
                                hosts=Signal::derive(move || hosts.get())
                                version=state_version />
                        </div>
                    </section>
                    <div class="toolbar"><button on:click=move |_| details.set(None)>"Close"</button></div>
                </div>
                </crate::ux::Modal>
            }
        })}
        <table>
            <thead><tr><th>"Priority"</th><th>"Assignment"</th><th>"Source"</th><th>"Hosts"</th><th>"Compliance"</th><th>"Desired states"</th><th></th></tr></thead>
            <tbody>
                <For each=move || visible.get() key=|(e, kind, selected)| (e.doc_id.clone(), str_of(&e.item, "revision"), kind.clone(), selected.as_ref().map(Vec::len)) let:row>
                    {
                        let (entry, kind, selected) = row;
                        let item = entry.item.clone();
                        let source_id = str_of(&item, "source_id");
                        let reference = format!("{source_id}/{}", str_of(&item, "name"));
                        let editable = kind != "git";
                        let selector = str_of(&item, "selector");
                        let stack = crate::desired::stack_of(&item);
                        let stack_view = stack.iter().enumerate().map(|(i, state)| {
                            let wanted = state.clone();
                            let missing = move || !state_refs.get().contains(&wanted);
                            view! {
                                {(i > 0).then(|| view! { <span class="muted">" → "</span> })}
                                {crate::links::state(state)}
                                {move || missing().then(|| view! { " " <span class="error small" title="No such desired state in the catalog">"(missing)"</span> })}
                            }
                        }).collect::<Vec<_>>();
                        let count = selected.as_ref().map_or(0, Vec::len);
                        let hosts_title = selected.as_deref().map(describe_hosts).unwrap_or_default();
                        let run_selector = api::HostSelector { assignments: vec![reference.clone()], ..Default::default() };
                        let run_ref = reference.clone();
                        let run = move |job: api::Mode| {
                            let label = job_label(job as i32);
                            let selector = run_selector.clone();
                            let text = format!("{label} {} of {run_ref}?", crate::ux::count(count, "host"));
                            let ask = if job == api::Mode::Apply {
                                Ask::danger(format!("Apply {run_ref}?"), format!("{text} It changes them."), "Apply")
                            } else {
                                Ask::plain(format!("Assess {run_ref}?"), text, "Assess")
                            };
                            crate::ux::confirm_then(ask, move || run_now(session, message, selector, job));
                        };
                        let run_apply = run.clone();
                        let (edit_item, doc_id, delete_ref) = (item.clone(), entry.doc_id.clone(), reference.clone());
                        let hosts_href = crate::links::hosts_url(&selector);
                        let standing_ref = reference.clone();
                        view! {
                            <tr>
                                <td>{priority_of(&item)}</td>
                                <td><a href=crate::links::assignment_url(&reference)>{str_of(&item, "name")}</a></td>
                                {source_cell(&item, &kind)}
                                <td>{crate::links::selector(&selector)}
                                    {selected.is_none().then(|| view! { " " <span class="error small" title="Unreadable label selector">"(invalid)"</span> })}
                                    " " <a class="nowrap small" href=hosts_href title=hosts_title>{crate::ux::count(count, "host")}</a>
                                </td>
                                <td class="nowrap">{move || standing.with(|s| s.get(&standing_ref).cloned()).map(|now| {
                                    let bad = now.failing.len();
                                    let opened = standing_ref.clone();
                                    view! {
                                        {(now.good > 0).then(|| view! { <span class="badge compliant" title="Hosts compliant">{now.good}</span> " " })}
                                        {(bad > 0).then(|| view! {
                                            <span class="badge non_compliant" title="Hosts not compliant">{bad}</span> " "
                                            <button class="small" on:click=move |_| failing.set(Some(opened.clone()))>"Why?"</button>
                                        })}
                                    }
                                })}</td>
                                <td>{stack_view}</td>
                                <td class="actions"><div class="row-buttons">
                                    <button disabled=count == 0 on:click=move |_| run(api::Mode::Assess)>"Assess"</button>
                                    <button class="primary apply" disabled=count == 0 on:click=move |_| run_apply(api::Mode::Apply)>{move || session.apply_label()}</button>
                                {editable.then(|| view! {
                                    <button on:click=move |_| open_form(AssignmentForm::from_item(&edit_item))>"Edit"</button>
                                    <button class="danger" on:click=move |_| {
                                        let (doc_id, source_id) = (doc_id.clone(), source_id.clone());
                                        crate::ux::confirm_then(
                                            Ask::danger("Delete this assignment?", format!("Delete the assignment {delete_ref}? Its hosts no longer get its desired states."), "Delete"),
                                            move || remove_item(session, message, doc_id, source_id, reload),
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
        <crate::ux::EmptyList what="assignment" shown=Signal::derive(move || visible.with(Vec::len)) total=Signal::derive(move || assignments.with(Vec::len)) error />
    }
}

/// Assess / Apply now the hosts of `selector`, each against its effective
/// desired state (D23); results show in Jobs and on the hosts.
fn run_now(session: Session, message: Message, selector: api::HostSelector, job: api::Mode) {
    spawn_local(async move {
        let request = api::RunNowRequest {
            command_id: command_id("run"),
            selector: Some(selector),
            mode: job as i32,
            pool: String::new(),
            ad_hoc_yaml: String::new(),
            confirm_concurrent: false,
            confirm_paused: false,
            reason: String::new(),
            waves: None,
            runbook: None,
        };
        let result = crate::team::run_now(session, request)
            .await
            .map(|_| format!("{} started", job_label(job as i32)));
        report(message, session, result);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_are_named_once() {
        let state = |name: &str, attributes: Value| Entry {
            doc_id: format!("desired_state:ui:{name}"),
            item: json!({ "source_id": "ui", "name": name, "state": { "Attributes": attributes } }),
        };
        let states = [
            state("web", json!([{ "Name": "nginx" }, { "Detail": {} }])),
            state("proxy", json!([{ "Name": "nginx" }])),
        ];
        assert_eq!(
            attribute_names(&states),
            [("nginx".to_string(), "ui/web, ui/proxy".to_string())]
        );
    }

    fn hostdef(source: &str, id: &str, labels: Value) -> Entry {
        Entry {
            doc_id: format!("hostdef:{source}:{id}"),
            item: json!({ "type": "hostdef", "source_id": source, "host_id": id, "labels": labels }),
        }
    }

    #[test]
    fn a_state_reaches_the_hosts_of_the_assignments_using_it() {
        let entry = |item: Value| Entry {
            doc_id: str_of(&item, "name"),
            item,
        };
        let hosts: Vec<(String, HostLabels)> = [("web-01", "web"), ("db-01", "db"), ("ci", "ci")]
            .map(|(id, role)| {
                let labels = BTreeMap::from([("role".to_string(), role.to_string())]);
                (
                    id.to_string(),
                    HostLabels::new(id, ["ui"], "embedded", &labels),
                )
            })
            .into();
        let web = entry(json!({ "source_id": "ui", "name": "web", "selector": r#"{role="web"}"# }));
        let servers = entry(
            json!({ "source_id": "ui", "name": "servers", "selector": r#"{role=~"web|db"}"# }),
        );
        let ids = |assignments: &[&Entry]| {
            hosts_of_assignments(assignments, &hosts)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&[&web, &servers]), ["web-01", "db-01"], "each once");
        assert!(ids(&[]).is_empty());

        let role = entry(json!({ "source_id": "git", "name": "nginx",
            "state": { "Ansible": { "Role": "nginx" } } }));
        let states = [role];
        assert_eq!(
            engine_of_stack(&states, &["git/nginx".into()]).as_deref(),
            Some("ansible")
        );
        assert_eq!(engine_of_stack(&states, &[]), None);
    }

    #[test]
    fn hosts_and_selectors_like_regencylib() {
        let defs = [
            hostdef("git", "web-01", json!({ "env": "prod", "role": "web" })),
            hostdef("ui", "web-01", json!({ "team": "a" })),
            hostdef("ui", "db-01", json!({ "env": "prod", "role": "db" })),
        ];
        let hosts = catalog_hosts(&defs);
        assert_eq!(hosts.len(), 2, "one host from two sources");
        let sel = |t: &str| LabelSelector::parse(t).unwrap();
        assert_eq!(selected_hosts(&sel("{}"), &hosts), ["db-01", "web-01"]);
        assert_eq!(
            selected_hosts(&sel(r#"{role=~"web|api"}"#), &hosts),
            ["web-01"]
        );
        assert_eq!(
            selected_hosts(&sel(r#"{source="git"}"#), &hosts),
            ["web-01"]
        );
        assert_eq!(
            selected_hosts(&sel(r#"{team="a", env="prod"}"#), &hosts),
            ["web-01"]
        );
        assert_eq!(selected_hosts(&sel(r#"{role!="db"}"#), &hosts), ["web-01"]);
        assert_eq!(describe_hosts(&[]), "no host");
    }

    #[test]
    fn items_are_edited_in_api_and_frontend_sources_only() {
        for (kind, edited) in [
            ("frontend", true),
            ("api", true),
            ("git", false),
            ("slurm", false),
        ] {
            assert_eq!(
                holds_edited_items(&json!({ "kind": kind })),
                edited,
                "{kind}"
            );
        }
    }

    #[test]
    fn selectors_match_ansible_groups_and_slurm_states() {
        let defs = [Entry {
            doc_id: "hostdef:git:cn002".into(),
            item: json!({"source_id": "git", "host_id": "cn002", "labels": {"role": "compute"},
                "computed": {"labels": {"role": "compute", "group": "gpu,compute",
                    "slurm_state": "idle,drain,drained"}, "sources": ["slurm-a"]}}),
        }];
        let hosts = catalog_hosts(&defs);
        for selector in [
            r#"{role="compute"}"#,
            r#"{group="compute"}"#,
            r#"{slurm_state="drained"}"#,
            r#"{source="slurm-a"}"#,
        ] {
            let selector = LabelSelector::parse(selector).unwrap();
            assert_eq!(selected_hosts(&selector, &hosts), ["cn002"]);
        }
    }

    #[test]
    fn assignment_form_round_trip_and_checks() {
        let form = AssignmentForm {
            source_id: "ui".into(),
            name: "web".into(),
            selector: r#"{ role =~ "web|api",env="prod" }"#.into(),
            priority: "10".into(),
            desired_states: vec!["infra/base".into(), "infra/nginx".into()],
            exclude: "motd: CAB-1, kept for the legal team".into(),
            existing: false,
        };
        let item = form.to_item().unwrap();
        assert_eq!(item["type"], "assignment");
        assert_eq!(item["desired_states"], json!(["infra/base", "infra/nginx"]));
        assert_eq!(item["priority"], 10);
        assert_eq!(
            item["selector"], r#"{role=~"web|api", env="prod"}"#,
            "canonical form"
        );
        assert_eq!(
            item["exclude"],
            json!([{"rule": "motd", "reason": "CAB-1, kept for the legal team"}])
        );
        let back = AssignmentForm::from_item(&item);
        assert_eq!(back.desired_states, form.desired_states);
        assert_eq!(back.exclude, form.exclude);
        assert_eq!(back.priority, "10");
        assert!(back.existing);
        // one state, no priority
        let old = AssignmentForm::from_item(&json!({"source_id": "ui", "name": "a",
            "selector": "{}", "desired_state": "ui/x"}));
        assert_eq!(old.desired_states, ["ui/x"]);
        assert_eq!(old.priority().unwrap(), 0);
        let bad = |change: fn(&mut AssignmentForm)| {
            let mut f = form.clone();
            change(&mut f);
            f.to_item().is_err()
        };
        assert!(bad(|f| f.name = "a/b".into()));
        assert!(bad(|f| f.selector = "{env=prod}".into()));
        assert!(bad(|f| f.priority = "high".into()));
        assert!(bad(|f| f.desired_states.clear()));
        assert!(bad(|f| f.desired_states.push("infra/base".into())));
        assert!(bad(|f| f.exclude = "motd".into()));
        assert!(bad(|f| f.exclude = "a: x\na: y".into()));
        // same priority and name in another source: ambiguous
        let row = |source: &str, priority: i32| AssignmentRow {
            reference: format!("{source}/web"),
            source_id: source.into(),
            name: "web".into(),
            priority,
            selector: "{}".into(),
        };
        assert!(form.ambiguous_with(&[row("git", 10)]).is_some());
        assert!(
            form.ambiguous_with(&[row("git", 5), row("ui", 10)])
                .is_none()
        );
    }
}
