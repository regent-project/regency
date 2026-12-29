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
    let declared = RwSignal::new(Vec::new());
    crate::providers::load_declared(session, declared);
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
                    crate::ux::set_if_changed(catalog, items);
                }
                Err(status) => {
                    session.check(&status);
                    let _ = error.try_set(Some(status.message().to_string()));
                }
            }
        });
    };
    crate::ux::keep_fresh(load);
    let all = Memo::new(move |_| {
        catalog.with(|c| instances.with(|i| inventory(c, i).into_iter().collect::<Vec<_>>()))
    });
    let rows = Memo::new(move |_| {
        let all = all.get();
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
        <crate::ux::PageHead title="Secrets" />
        <crate::providers::ProvidersCard />
        <crate::credentials::CredentialsCard />
        {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
        <div class="section-head">
            <h2>"In use"</h2>
            <crate::ux::ListFilter filter what="secret" shown=Signal::derive(move || rows.with(Vec::len)) total=Signal::derive(move || all.with(Vec::len)) />
        </div>
        <table class="table">
            <thead><tr><th>"Reference"</th><th>"Provider"</th><th>"Used by"</th></tr></thead>
            <tbody>
                {move || rows.get().into_iter().map(|(reference, uses)| view! {
                    <tr>
                        <td><code>{reference.sec_ref.clone()}</code></td>
                        <td>{if reference.provider.is_empty() {
                            "default".into_any()
                        } else if declared.with(|d| d.iter().any(|d| d.name == reference.provider)) {
                            crate::links::link(crate::links::provider_url(&reference.provider), reference.provider.clone())
                        } else {
                            reference.provider.clone().into_any()
                        }}</td>
                        <td class="small">{folded(uses.into_iter().map(|u| {
                            let link = if u.catalog {
                                crate::links::doc_url(&u.owner)
                            } else {
                                u.owner.split_once(' ').map(|(service, instance)| crate::links::instance_url(service, instance))
                            };
                            let owner = match link {
                                Some(href) => view! { <a href=href>{u.owner.clone()}</a> }.into_any(),
                                None => view! { <span>{u.owner.clone()}</span> }.into_any(),
                            };
                            view! { <div>{owner}" "<code class="muted">{u.path}</code></div> }.into_any()
                        }).collect())}</td>
                    </tr>
                }).collect_view()}
            </tbody>
        </table>
        <crate::ux::EmptyList what="secret" shown=Signal::derive(move || rows.with(Vec::len)) total=Signal::derive(move || all.with(Vec::len)) error />
    }
}

/// The first lines of a cell, the others unfolded on demand.
fn folded(mut lines: Vec<AnyView>) -> AnyView {
    const SHOWN: usize = 3;
    if lines.len() <= SHOWN + 1 {
        return lines.into_any();
    }
    let more = lines.split_off(SHOWN);
    let count = more.len();
    view! {
        {lines}
        <details><summary>{format!("{count} more")}</summary>{more}</details>
    }
    .into_any()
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
