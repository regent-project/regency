//! Host definitions (D11 `hostdef:` catalog items) on the Hosts pages: a
//! host's definitions on its page (view, edit, add, delete), and the hosts
//! that are defined but have no host doc yet (never run) for the Hosts table.

use std::collections::{BTreeMap, BTreeSet};

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

use crate::Session;
use crate::client::{api, authed, client, command_id};
use crate::config::{
    Entry, delete_item, load_catalog_with, message_view, report, str_of, upsert_item,
};
use crate::labels::{HostLabels, LabelSelector};
use crate::ux::Ask;

/// `key=value, ...` of a JSON object of strings.
pub(crate) fn pairs_text(value: &Value) -> String {
    value
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// A definition's content, its source and revision aside (to compare the
/// definitions of one host, D11).
fn content(item: &Value) -> Value {
    let mut item = item.clone();
    if let Some(map) = item.as_object_mut() {
        map.remove("source_id");
        map.remove("revision");
        map.remove("computed");
    }
    item
}

/// The catalog's assignments as (order key, `source/name`, selector), in
/// order (D29: priority, then name); unreadable ones are left out.
fn assignment_selectors(assignments: &[Entry]) -> Vec<((i64, String), String, LabelSelector)> {
    let mut list: Vec<_> = assignments
        .iter()
        .filter_map(|a| {
            let selector = LabelSelector::parse(a.item.get("selector")?.as_str()?).ok()?;
            let name = str_of(&a.item, "name");
            let priority = a.item["priority"].as_i64().unwrap_or(0);
            let full = format!("{}/{name}", str_of(&a.item, "source_id"));
            Some(((priority, name), full, selector))
        })
        .collect();
    list.sort_by(|a, b| a.0.cmp(&b.0));
    list
}

/// Hosts that have definitions but no host doc yet (never run, absent
/// from the live feed), as summaries for the Hosts table: labels from their
/// definitions, assignments computed from the catalog's selectors,
/// `conflicting` when their sources define them differently; compliance
/// `never_run`.
pub fn never_run_hosts(
    hostdefs: &[Entry],
    assignments: &[Entry],
    known: &BTreeMap<String, api::HostSummary>,
) -> Vec<api::HostSummary> {
    let mut by_host: BTreeMap<String, Vec<&Entry>> = BTreeMap::new();
    for def in hostdefs {
        let host_id = str_of(&def.item, "host_id");
        if !host_id.is_empty() && !known.contains_key(&host_id) {
            by_host.entry(host_id).or_default().push(def);
        }
    }
    let selectors = assignment_selectors(assignments);
    by_host
        .into_iter()
        .map(|(host_id, defs)| {
            let mut labels = BTreeMap::new();
            let mut sources = BTreeSet::new();
            for def in &defs {
                sources.insert(str_of(&def.item, "source_id"));
                sources.extend(crate::catalog::collected_sources(&def.item));
                labels.extend(crate::catalog::labels_with_computed(&def.item));
            }
            let engine = crate::catalog::engine_label(&defs[0].item);
            let host = HostLabels::new(
                &host_id,
                sources.iter().map(String::as_str),
                engine,
                &labels,
            );
            let first = content(&defs[0].item);
            api::HostSummary {
                compliance: "never_run".into(),
                conflicting: defs.iter().any(|d| content(&d.item) != first),
                assignments: selectors
                    .iter()
                    .filter(|(_, _, s)| s.matches(&host))
                    .map(|(_, name, _)| name.clone())
                    .collect(),
                labels: labels.into_iter().collect(),
                host_id,
                ..Default::default()
            }
        })
        .collect()
}

/// The hosts of the live feed plus the defined ones that never ran: what the
/// Hosts page lists and the map draws.
pub fn with_never_run(
    live: &BTreeMap<String, api::HostSummary>,
    hostdefs: &[Entry],
    assignments: &[Entry],
) -> BTreeMap<String, api::HostSummary> {
    let mut all = live.clone();
    for host in never_run_hosts(hostdefs, assignments, live) {
        all.insert(host.host_id.clone(), host);
    }
    all
}

/// Per host: its definitions' sources and addresses (`Endpoint`).
pub fn definitions_by_host(hostdefs: &[Entry]) -> BTreeMap<String, (Vec<String>, Vec<String>)> {
    let mut map: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
    for def in hostdefs {
        let (sources, addresses) = map.entry(str_of(&def.item, "host_id")).or_default();
        sources.push(str_of(&def.item, "source_id"));
        let address = str_of(&def.item["builder"], "Endpoint");
        if !address.is_empty() && !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    map
}

/// What a host's row on the Hosts page can change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Editable {
    /// Its definitions kept in regency.
    pub own: Vec<Entry>,
    /// Also defined in Git, or by a source not read yet: it cannot be
    /// deleted here.
    pub elsewhere: bool,
}

pub fn editable_by_host(hostdefs: &[Entry], sources: &[Entry]) -> BTreeMap<String, Editable> {
    let mut map = BTreeMap::<String, Editable>::new();
    for def in hostdefs {
        let editable = map.entry(str_of(&def.item, "host_id")).or_default();
        let source_id = str_of(&def.item, "source_id");
        if sources.iter().any(|s| {
            str_of(&s.item, "source_id") == source_id && crate::catalog::holds_edited_items(&s.item)
        }) {
            editable.own.push(def.clone());
        } else {
            editable.elsewhere = true;
        }
    }
    map
}

/// D8: the host document, its jobs and its reports.
pub async fn delete_host_data(session: Session, host_id: String) -> Result<(), tonic::Status> {
    let request = api::DeleteHostRequest {
        command_id: command_id("delete-host"),
        host_id,
    };
    client()
        .delete_host(authed(request, &session.token()))
        .await
        .map(|_| ())
}

/// Asks, then deletes a host: its definitions and all it ran.
pub fn delete_host(
    session: Session,
    host: &api::HostSummary,
    definitions: Vec<Entry>,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) {
    let host_id = host.host_id.clone();
    let never_run = host.compliance == "never_run";
    let mut text = match (definitions.is_empty(), never_run) {
        (false, true) => format!("The definition of {host_id} is deleted."),
        (false, false) => {
            format!("The definition of {host_id}, its jobs and its reports are deleted for good.")
        }
        (true, _) => format!("The jobs and reports of {host_id} are deleted for good."),
    };
    if !host.agent.is_empty() {
        text.push_str(" Its agent still runs: the host comes back at its next report.");
    }
    crate::ux::confirm_then(
        Ask::danger("Delete this host?", text, "Delete"),
        move || {
            let (host_id, definitions) = (host_id.clone(), definitions.clone());
            spawn_local(async move {
                for def in definitions {
                    let source_id = str_of(&def.item, "source_id");
                    if let Err(status) = delete_item(session, def.doc_id, source_id).await {
                        session.check(&status);
                        crate::ux::toast_error(format!("Not deleted: {}", status.message()));
                        return;
                    }
                }
                if !never_run && let Err(status) = delete_host_data(session, host_id).await {
                    session.check(&status);
                    crate::ux::toast_error(format!(
                        "Jobs and reports not deleted: {}",
                        status.message()
                    ));
                } else {
                    crate::ux::toast("Host deleted");
                }
                set_timeout(reload, std::time::Duration::from_millis(1500));
            });
        },
    );
}

/// A host's definitions on its page: one card per source (read-only for
/// Git sources), Edit / Remove for the others, and "New definition" in an
/// API/frontend source that does not define it yet. They are read into
/// `hostdefs` and `sources`.
#[component]
pub fn HostDefinitions(
    host_id: String,
    hostdefs: RwSignal<Vec<Entry>>,
    sources: RwSignal<Vec<Entry>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let error = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<(bool, String)>);
    let reload = move || {
        load_catalog_with(session, "hostdef", hostdefs, error);
        load_catalog_with(session, "source", sources, error);
    };
    reload();

    let mine = {
        let host_id = host_id.clone();
        move || {
            hostdefs.with(|defs| {
                defs.iter()
                    .filter(|d| str_of(&d.item, "host_id") == host_id)
                    .cloned()
                    .collect::<Vec<_>>()
            })
        }
    };
    let kind_of = move |source_id: &str| {
        sources.with(|s| {
            s.iter()
                .find(|s| str_of(&s.item, "source_id") == source_id)
                .map(|s| str_of(&s.item, "kind"))
                .unwrap_or_else(|| "?".into())
        })
    };
    // API/frontend sources that do not define this host yet
    let free_sources = {
        let mine = mine.clone();
        move || {
            let taken: BTreeSet<String> = mine()
                .iter()
                .map(|d| str_of(&d.item, "source_id"))
                .collect();
            sources.with(|s| {
                s.iter()
                    .filter(|s| crate::catalog::holds_edited_items(&s.item))
                    .map(|s| str_of(&s.item, "source_id"))
                    .filter(|id| !taken.contains(id))
                    .collect::<Vec<_>>()
            })
        }
    };

    let editing = RwSignal::new(None::<crate::onboarding::HostTarget>);
    let new_definition = {
        let (host_id, free_sources) = (host_id.clone(), free_sources.clone());
        move || {
            if let Some(source_id) = free_sources().first().cloned() {
                editing.set(Some(crate::onboarding::HostTarget {
                    source_id,
                    host_id: host_id.clone(),
                    item: None,
                }));
            }
        }
    };
    let create_ui_source = move |_| {
        let item = json!({ "type": "source", "source_id": "ui", "kind": "frontend" });
        spawn_local(async move {
            report(message, session, upsert_item(session, item).await);
            reload();
        });
    };
    let no_editable = move || sources.with(|s| s.iter().all(|s| str_of(&s.item, "kind") == "git"));

    view! {
        <h2>"Definition"</h2>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        {
            let mine = mine.clone();
            move || mine().is_empty().then(|| view! {
                <p class="muted">"Not defined"</p>
            })
        }
        <For
            each={
                let mine = mine.clone();
                move || mine().into_iter().map(|d| {
                    let kind = kind_of(&str_of(&d.item, "source_id"));
                    (d, kind)
                }).collect::<Vec<_>>()
            }
            key=|(d, kind)| (d.doc_id.clone(), str_of(&d.item, "revision"), kind.clone())
            let:row>
            {
                let (entry, kind) = row;
                let item = entry.item.clone();
                let source_id = str_of(&item, "source_id");
                // unknown until the sources are loaded: read-only meanwhile
                let editable = kind != "git" && kind != "?";
                let builder = &item["builder"];
                let connection = if builder["Connection"].is_null() {
                    "—".to_string()
                } else {
                    serde_json::to_string_pretty(&builder["Connection"]).unwrap_or_default()
                };
                let pool = str_of(&item, "pool");
                let (edit_item, edit_source, doc_id, delete_source) = (item.clone(), source_id.clone(), entry.doc_id.clone(), source_id.clone());
                view! {
                    <div class="card">
                        <dl>
                            <dt>"Source"</dt><dd>{crate::links::source(&source_id)} " " <span class="badge">{kind.clone()}</span>
                                {(!editable).then(|| view! { " " <span class="muted">"read-only"</span> })}</dd>
                            <dt>"Address"</dt><dd>{str_of(builder, "Endpoint")}</dd>
                            <dt>"Runner pool"</dt><dd>{if pool.is_empty() {
                                if crate::catalog::engine_label(&item) == "ansible" { "ansible".to_string() } else { "default".to_string() }
                            } else { pool }}</dd>
                            {(!pairs_text(&builder["HostVars"]).is_empty()).then(|| view! { <dt>"Host vars"</dt><dd>{pairs_text(&builder["HostVars"])}</dd> })}
                            {(!str_of(&item, "credential").is_empty()).then(|| view! {
                                <dt>"Credential"</dt>
                                <dd>{let reference = str_of(&item, "credential"); crate::links::link(crate::links::credential_url(&reference), reference)}</dd>
                            })}
                        </dl>
                        <details><summary>"Connection"</summary><crate::code::CodeView text=connection language="json" /></details>
                        {editable.then(|| view! {
                            <div class="toolbar">
                                <button on:click=move |_| editing.set(Some(crate::onboarding::HostTarget {
                                    source_id: edit_source.clone(),
                                    host_id: str_of(&edit_item, "host_id"),
                                    item: Some(edit_item.clone()),
                                }))>"Edit"</button>
                                <button class="danger" on:click=move |_| {
                                    let (doc_id, source_id) = (doc_id.clone(), delete_source.clone());
                                    crate::ux::confirm_then(
                                        Ask::danger("Remove this definition?", format!("The definition of this host in source {source_id} is removed. Its jobs and reports stay."), "Remove"),
                                        move || spawn_local(async move {
                                            report(message, session, delete_item(session, doc_id, source_id).await);
                                            set_timeout(reload, std::time::Duration::from_millis(1500));
                                        }),
                                    );
                                }>"Remove definition"</button>
                            </div>
                        })}
                    </div>
                }
            }
        </For>
        <div class="toolbar">
            {
                let (new_definition, free_sources) = (new_definition.clone(), free_sources.clone());
                move || {
                    let new_definition = new_definition.clone();
                    (!free_sources().is_empty()).then(|| view! {
                        <button on:click=move |_| new_definition()>"New definition"</button>
                    })
                }
            }
            <Show when=no_editable>
                                <button on:click=create_ui_source>"Create source “ui”"</button>
            </Show>
        </div>
        {move || editing.get().map(|target| view! {
            <crate::onboarding::AddHostDialog edit=target
                on_close=Callback::new(move |()| editing.set(None))
                // the catalog is written asynchronously (D10)
                on_saved=Callback::new(move |()| set_timeout(reload, std::time::Duration::from_millis(1500))) />
        })}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(source: &str, id: &str, labels: Value, endpoint: &str) -> Entry {
        Entry {
            doc_id: format!("hostdef:{source}:{id}"),
            item: json!({ "type": "hostdef", "source_id": source, "host_id": id,
                "revision": format!("r-{source}"), "labels": labels,
                "builder": { "Id": id, "Endpoint": endpoint } }),
        }
    }

    fn assignment(source: &str, name: &str, selector: &str, priority: i64) -> Entry {
        Entry {
            doc_id: format!("assignment:{source}:{name}"),
            item: json!({ "type": "assignment", "source_id": source, "name": name,
                "selector": selector, "priority": priority, "desired_states": [] }),
        }
    }

    #[test]
    fn never_run_hosts_are_the_defined_ones_without_host_doc() {
        let defs = [
            def("git", "web-01", json!({ "role": "web" }), "10.0.0.1:22"),
            def("ui", "web-01", json!({ "role": "web" }), "10.0.0.1:22"),
            def("ui", "db-01", json!({ "role": "db" }), "10.0.0.2:22"),
            def("ui", "seen", json!({}), "10.0.0.3:22"),
        ];
        let assignments = [
            assignment("ui", "web", r#"{role="web"}"#, 10),
            assignment("ui", "baseline", "{}", 0),
            assignment("git", "edge", r#"{source="git"}"#, 10),
        ];
        let known = BTreeMap::from([("seen".to_string(), api::HostSummary::default())]);
        let hosts = never_run_hosts(&defs, &assignments, &known);
        let ids: Vec<_> = hosts.iter().map(|h| h.host_id.as_str()).collect();
        assert_eq!(ids, ["db-01", "web-01"]);
        let web = &hosts[1];
        // priority, then name; built-in `source` label matched
        assert_eq!(web.assignments, ["ui/baseline", "git/edge", "ui/web"]);
        assert!(!web.conflicting, "same content from two sources");
        assert_eq!(crate::pages::host_state(web), "never_run");
        assert_eq!(hosts[0].assignments, ["ui/baseline"]);
    }

    #[test]
    fn different_definitions_conflict_and_unassigned_wins() {
        let defs = [
            def("git", "web-01", json!({}), "10.0.0.1:22"),
            def("ui", "web-01", json!({}), "10.0.0.9:22"),
        ];
        let hosts = never_run_hosts(&defs, &[], &BTreeMap::new());
        assert!(hosts[0].conflicting);
        assert_eq!(crate::pages::host_state(&hosts[0]), "unassigned");
        let by_host = definitions_by_host(&defs);
        assert_eq!(
            by_host["web-01"],
            (
                vec!["git".to_string(), "ui".to_string()],
                vec!["10.0.0.1:22".to_string(), "10.0.0.9:22".to_string()]
            )
        );
    }

    #[test]
    fn a_host_also_defined_in_git_is_not_deleted_here() {
        let source = |id: &str, kind: &str| Entry {
            doc_id: format!("source:{id}"),
            item: json!({ "source_id": id, "kind": kind }),
        };
        let defs = [
            def("git", "web-01", json!({}), "10.0.0.1:22"),
            def("ui", "web-01", json!({}), "10.0.0.1:22"),
            def("ui", "db-01", json!({}), "10.0.0.2:22"),
        ];
        let sources = [source("git", "git"), source("ui", "frontend")];
        let by_host = editable_by_host(&defs, &sources);
        assert_eq!(by_host["web-01"].own.len(), 1);
        assert!(by_host["web-01"].elsewhere);
        assert!(!by_host["db-01"].elsewhere);
        assert!(
            editable_by_host(&defs, &[])["db-01"].elsewhere,
            "not read yet"
        );
    }

    #[test]
    fn the_map_and_hosts_page_get_live_hosts_and_never_run_ones() {
        let defs = [
            def("ui", "seen", json!({}), "10.0.0.1:22"),
            def("ui", "new", json!({}), "10.0.0.2:22"),
        ];
        let seen = api::HostSummary {
            host_id: "seen".into(),
            compliance: "compliant".into(),
            ..Default::default()
        };
        let live = BTreeMap::from([("seen".to_string(), seen)]);
        let all = with_never_run(&live, &defs, &[]);
        assert_eq!(all.keys().collect::<Vec<_>>(), ["new", "seen"]);
        assert_eq!(all["seen"].compliance, "compliant", "the live feed wins");
        assert_eq!(all["new"].compliance, "never_run");
    }
}
