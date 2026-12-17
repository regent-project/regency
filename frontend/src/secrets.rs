//! D39: inventory of the secret references regency knows (D9: references
//! only, never values): where each one is used, in the catalog (host
//! definitions, sources) and in the effective configuration of the
//! running services. Each service resolves them with its own providers.

use std::collections::BTreeMap;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::Value;

use crate::Session;
use crate::client::{api, authed, client};
use crate::config::{InstanceView, load_instances};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Reference {
    provider: String,
    sec_ref: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Use {
    owner: String,
    path: String,
    catalog: bool,
}

/// Every `{"SecRef": …, "Provider"?: …}` object under `value`, with its path.
fn find_refs(value: &Value, path: &str, out: &mut Vec<(Reference, String)>) {
    match value {
        Value::Object(map) => {
            if let Some(sec_ref) = map.get("SecRef").and_then(Value::as_str) {
                let provider = map
                    .get("Provider")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                out.push((
                    Reference {
                        provider,
                        sec_ref: sec_ref.to_string(),
                    },
                    path.to_string(),
                ));
                return;
            }
            for (key, child) in map {
                let child_path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                find_refs(child, &child_path, out);
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                find_refs(child, &format!("{path}[{i}]"), out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn catalog_link(doc_id: &str) -> Option<String> {
    let mut parts = doc_id.splitn(3, ':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("hostdef"), Some(_), Some(host)) => {
            Some(format!("/hosts/{}", js_sys::encode_uri_component(host)))
        }
        (Some("source"), Some(_), None) => Some("/config/sources".into()),
        (Some("credential"), Some(_), Some(_)) => Some("/config/secrets".into()),
        _ => None,
    }
}

fn inventory(
    catalog: &[(String, Value)],
    instances: &[InstanceView],
) -> BTreeMap<Reference, Vec<Use>> {
    let mut out: BTreeMap<Reference, Vec<Use>> = BTreeMap::new();
    let mut found = Vec::new();
    for (doc_id, item) in catalog {
        found.clear();
        find_refs(item, "", &mut found);
        for (reference, path) in found.drain(..) {
            out.entry(reference).or_default().push(Use {
                owner: doc_id.clone(),
                path,
                catalog: true,
            });
        }
    }
    for instance in instances.iter().filter(|i| !i.summary.gone) {
        found.clear();
        find_refs(&instance.status, "", &mut found);
        let owner = format!("{} {}", instance.summary.service, instance.summary.instance);
        for (reference, path) in found.drain(..) {
            let uses = out.entry(reference).or_default();
            if !uses.iter().any(|u| u.owner == owner && u.path == path) {
                uses.push(Use {
                    owner: owner.clone(),
                    path,
                    catalog: false,
                });
            }
        }
    }
    out
}

/// `/config/secrets`.
#[component]
pub fn SecretsPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let catalog = RwSignal::new(Vec::<(String, Value)>::new());
    let instances = RwSignal::new(Vec::<InstanceView>::new());
    let error = RwSignal::new(None::<String>);
    let filter = RwSignal::new(String::new());
    let load = move || {
        load_instances(session, instances, error);
        spawn_local(async move {
            let request = api::ListCatalogRequest {
                source_id: String::new(),
                r#type: String::new(),
            };
            match client()
                .list_catalog(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let items = response
                        .into_inner()
                        .items
                        .into_iter()
                        .filter_map(|e| Some((e.doc_id, serde_json::from_str(&e.item_json).ok()?)))
                        .collect();
                    let _ = catalog.try_set(items);
                }
                Err(status) => {
                    session.check(&status);
                    let _ = error.try_set(Some(status.message().to_string()));
                }
            }
        });
    };
    load();
    let rows = Memo::new(move |_| {
        let all = catalog.with(|c| instances.with(|i| inventory(c, i)));
        let words = filter.get().to_lowercase();
        all.into_iter()
            .filter(|(reference, uses)| {
                words.is_empty()
                    || reference.sec_ref.to_lowercase().contains(&words)
                    || reference.provider.to_lowercase().contains(&words)
                    || uses.iter().any(|u| u.owner.to_lowercase().contains(&words))
            })
            .collect::<Vec<_>>()
    });
    view! {
        <h1>"Secrets " <span class="muted">"(references only; values never leave their provider)"</span></h1>
        // D62, D61
        <crate::providers::ProvidersCard />
        <crate::credentials::CredentialsCard />
        <h2>"References in use"</h2>
        {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
        <div class="toolbar">
            <input type="search" placeholder="Filter: reference, provider, host, service"
                prop:value=move || filter.get() on:input=move |ev| filter.set(event_target_value(&ev)) />
            <span class="muted">{move || format!("{} references", rows.with(Vec::len))}</span>
            <span class="spacer"></span>
            <button on:click=move |_| load()>"Refresh"</button>
        </div>
        <table class="table">
            <thead><tr><th>"Reference"</th><th>"Provider"</th><th>"Used by"</th></tr></thead>
            <tbody>
                {move || rows.get().into_iter().map(|(reference, uses)| view! {
                    <tr>
                        <td><code>{reference.sec_ref.clone()}</code></td>
                        <td>{if reference.provider.is_empty() { "default".to_string() } else { reference.provider.clone() }}</td>
                        <td class="small">{uses.into_iter().map(|u| {
                            let link = if u.catalog { catalog_link(&u.owner) } else { Some("/config/services".to_string()) };
                            let owner = match link {
                                Some(href) => view! { <a href=href>{u.owner.clone()}</a> }.into_any(),
                                None => view! { <span>{u.owner.clone()}</span> }.into_any(),
                            };
                            view! { <div>{owner}" "<code class="muted">{u.path}</code></div> }
                        }).collect_view()}</td>
                    </tr>
                }).collect_view()}
            </tbody>
        </table>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn references_are_found_with_their_path() {
        let item = json!({
            "Connection": { "Ssh2": { "User": { "Key": { "SecRef": "/k", "Provider": "files" } } } },
            "Vars": [ { "SecRef": "db" } ],
        });
        let mut found = Vec::new();
        find_refs(&item, "", &mut found);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].1, "Connection.Ssh2.User.Key");
        assert_eq!(found[0].0.provider, "files");
        assert_eq!(found[1].1, "Vars[0]");
    }

    #[test]
    fn one_row_per_reference() {
        let catalog = vec![
            (
                "hostdef:dev:a".to_string(),
                json!({ "k": { "SecRef": "s" } }),
            ),
            (
                "hostdef:dev:b".to_string(),
                json!({ "k": { "SecRef": "s" } }),
            ),
        ];
        let all = inventory(&catalog, &[]);
        assert_eq!(all.len(), 1);
        assert_eq!(all.values().next().map(Vec::len), Some(2));
    }
}
