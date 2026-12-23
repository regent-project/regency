//! D62: secret providers declared centrally (settings `secret_providers`),
//! listed and edited on the Secrets page, picked by credentials (D61).
//! Runners add the providers of their pool to those of their local
//! `[secrets]`, which they advertise with the kinds they can use.

use std::collections::{BTreeMap, BTreeSet};

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Session;
use crate::client::{api, authed, client, command_id};
use crate::config::{InstanceView, load_instances, message_view, report};

pub const SETTING: &str = "secret_providers";

pub const KINDS: [(&str, &str); 4] = [
    ("files", "Files on the runner"),
    ("env", "Environment variables"),
    ("aws", "AWS Secrets Manager"),
    ("gcp", "Google Cloud Secret Manager"),
];

pub fn kind_title(kind: &str) -> &'static str {
    KINDS
        .iter()
        .find(|(id, _)| *id == kind)
        .map_or("?", |(_, title)| title)
}

/// What a reference of the kind is.
pub fn reference_hint(kind: &str) -> &'static str {
    match kind {
        "files" => "/etc/regency/keys/ops",
        "env" => "OPS_SSH_KEY",
        "aws" => "arn:aws:secretsmanager:eu-west-3:123456789012:secret:ops-key",
        "gcp" => "projects/my-project/secrets/ops-key/versions/latest",
        _ => "",
    }
}

/// One declared provider (`regencylib::secretproviders::DeclaredProvider`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declared {
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pools: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl Declared {
    pub fn serves(&self, pool: &str) -> bool {
        self.pools.is_empty() || self.pools.iter().any(|p| p == pool)
    }
}

/// What the live runners of a pool advertise.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PoolProviders {
    /// The kinds every runner of the pool can use.
    pub kinds: BTreeSet<String>,
    /// Providers of their local `[secrets]`.
    pub local: BTreeSet<String>,
}

pub fn runner_pools(instances: &[InstanceView]) -> BTreeMap<String, PoolProviders> {
    let mut pools: BTreeMap<String, PoolProviders> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for instance in instances {
        if instance.summary.service != "runner" || instance.summary.gone {
            continue;
        }
        let status = &instance.status;
        let pool = status["pool"]
            .as_str()
            .or(status["config"]["runner"]["pool"].as_str())
            .unwrap_or("default")
            .to_string();
        let list = |key: &str, fallback: &str| -> BTreeSet<String> {
            status["advertised"][key]
                .as_str()
                .unwrap_or(fallback)
                .split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        };
        let kinds = list("secret_provider_kinds", "files,env");
        let local = list("secret_providers", "files,env");
        let entry = pools.entry(pool.clone()).or_default();
        // a kind counts when every runner of the pool has it
        if seen.insert(pool) {
            entry.kinds = kinds;
        } else {
            entry.kinds = entry.kinds.intersection(&kinds).cloned().collect();
        }
        entry.local.extend(local);
    }
    pools
}

/// The pools whose runners cannot use `provider` (kind not built in).
pub fn unusable_on(provider: &Declared, pools: &BTreeMap<String, PoolProviders>) -> Vec<String> {
    pools
        .iter()
        .filter(|(pool, p)| provider.serves(pool) && !p.kinds.contains(&provider.kind))
        .map(|(pool, _)| pool.clone())
        .collect()
}

/// A provider a credential may name: declared, or local to some pools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderOption {
    pub name: String,
    /// Declared ones only (a runner's own: unknown, empty).
    pub kind: String,
    pub detail: String,
}

pub fn options(
    declared: &[Declared],
    pools: &BTreeMap<String, PoolProviders>,
) -> Vec<ProviderOption> {
    let mut out: Vec<ProviderOption> = declared
        .iter()
        .map(|d| ProviderOption {
            name: d.name.clone(),
            kind: d.kind.clone(),
            detail: if d.pools.is_empty() {
                kind_title(&d.kind).to_string()
            } else {
                format!("{}, pools {}", kind_title(&d.kind), d.pools.join(", "))
            },
        })
        .collect();
    let mut local: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (pool, p) in pools {
        for name in &p.local {
            local.entry(name).or_default().push(pool);
        }
    }
    for (name, in_pools) in local {
        if !out.iter().any(|o| o.name == name) {
            out.push(ProviderOption {
                name: name.to_string(),
                // the runners' default names
                kind: match name {
                    "files" | "env" => name.to_string(),
                    _ => String::new(),
                },
                detail: format!("runners' configuration, pools {}", in_pools.join(", ")),
            });
        }
    }
    out
}

pub fn declared_of(settings: &Value) -> Vec<Declared> {
    settings
        .get(SETTING)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// Loads the declared providers (settings) into `into`.
pub fn load_declared(session: Session, into: RwSignal<Vec<Declared>>) {
    spawn_local(async move {
        if let Ok(response) = client()
            .get_settings(authed(api::GetSettingsRequest {}, &session.token()))
            .await
        {
            let values: Value =
                serde_json::from_str(&response.into_inner().settings_json).unwrap_or_default();
            let _ = into.try_set(declared_of(&values));
        }
    });
}

/// The providers a credential may name, kept current while shown.
pub fn provider_options(session: Session) -> Memo<Vec<ProviderOption>> {
    let declared = RwSignal::new(Vec::<Declared>::new());
    let instances = RwSignal::new(Vec::<InstanceView>::new());
    load_declared(session, declared);
    load_instances(session, instances, RwSignal::new(None));
    Memo::new(move |_| declared.with(|d| instances.with(|i| options(d, &runner_pools(i)))))
}

/// The Secrets page's providers: declared ones (editable) and those of the
/// runners' own configuration.
#[component]
pub fn ProvidersCard() -> impl IntoView {
    let session = expect_context::<Session>();
    let declared = RwSignal::new(Vec::<Declared>::new());
    let instances = RwSignal::new(Vec::<InstanceView>::new());
    let error = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<(bool, String)>);
    // (index edited, None = new; the draft; pools as typed)
    let editor = RwSignal::new(None::<(Option<usize>, Declared, String)>);
    let load = move || {
        load_declared(session, declared);
        load_instances(session, instances, error);
    };
    crate::ux::keep_fresh(load);
    let pools = Memo::new(move |_| instances.with(|i| runner_pools(i)));
    let save_list = move |list: Vec<Declared>| {
        spawn_local(async move {
            let request = api::SetSettingsRequest {
                command_id: command_id("settings"),
                key: SETTING.into(),
                value_json: serde_json::to_string(&list).unwrap_or_default(),
            };
            let result = client()
                .set_settings(authed(request, &session.token()))
                .await
                .map(|_| "saved".to_string());
            let ok = result.is_ok();
            report(message, session, result);
            if ok {
                let _ = editor.try_set(None);
                let _ = declared.try_set(list);
            }
        });
    };
    let save = move || {
        let Some((index, mut draft, pools_text)) = editor.get_untracked() else {
            return;
        };
        draft.name = draft.name.trim().to_string();
        draft.region = draft.region.trim().to_string();
        draft.description = draft.description.trim().to_string();
        draft.pools = pools_text
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        if draft.kind != "aws" {
            draft.region.clear();
        }
        let mut list = declared.get_untracked();
        if list
            .iter()
            .enumerate()
            .any(|(i, d)| d.name == draft.name && Some(i) != index)
        {
            message.set(Some((
                false,
                format!("provider {} exists already", draft.name),
            )));
            return;
        }
        match index {
            Some(i) if i < list.len() => list[i] = draft,
            _ => list.push(draft),
        }
        save_list(list);
    };
    let remove = move |index: usize| {
        let mut list = declared.get_untracked();
        if index >= list.len() {
            return;
        }
        let removed = list.remove(index);
        let ask = crate::ux::Ask::danger(
            format!("Delete provider {}?", removed.name),
            "Credentials naming it can no longer be resolved by the runners.".to_string(),
            "Delete",
        );
        crate::ux::confirm_then(ask, move || save_list(list.clone()));
    };
    let text = move |label: &'static str,
                     get: fn(&Declared) -> String,
                     set: fn(&mut Declared, String),
                     hint: &'static str| {
        view! {
            <label>{label}
                <input prop:value=move || editor.with(|e| e.as_ref().map(|(_, d, _)| get(d)).unwrap_or_default())
                    placeholder=hint
                    on:input=move |ev| { let v = event_target_value(&ev); editor.update(|e| if let Some((_, d, _)) = e { set(d, v) }); } />
            </label>
        }
    };
    crate::links::open_from_url(
        "provider",
        "provider:",
        move |name| {
            let found = declared.with(|list| {
                list.iter()
                    .position(|d| d.name == name)
                    .map(|i| (Some(i), list[i].clone(), list[i].pools.join(", ")))
            });
            let ok = found.is_some();
            if ok {
                editor.set(found);
            }
            ok
        },
        move || editor.with(Option::is_some),
        move || editor.set(None),
    );
    view! {
        <div class="section">
            <div class="section-head">
                <h2>"Providers"</h2>
                <button class="primary" on:click=move |_| editor.set(Some((None, Declared { kind: "aws".into(), ..Default::default() }, String::new())))>"New provider"</button>
            </div>
            {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
            {message_view(message)}
            <Show when=move || editor.with(Option::is_some)>
                <crate::ux::Modal message on_close=move |()| editor.set(None)
                    title=Signal::derive(move || match editor.with(|e| e.as_ref().map(|(index, d, _)| (index.is_some(), d.name.clone()))) {
                        Some((true, name)) => format!("Provider {name}"),
                        _ => "New provider".to_string(),
                    })>
                <div class="credential-editor">
                    <div class="step-fields">
                        {text("Name", |d| d.name.clone(), |d, v| d.name = v, "aws-prod")}
                        <label>"Kind"
                            <select on:change=move |ev| { let v = event_target_value(&ev); editor.update(|e| if let Some((_, d, _)) = e { d.kind = v }); }>
                                {KINDS.iter().map(|(id, title)| view! {
                                    <option value=*id selected=move || editor.with(|e| e.as_ref().is_some_and(|(_, d, _)| d.kind == *id))>{*title}</option>
                                }).collect_view()}
                            </select>
                        </label>
                        <Show when=move || editor.with(|e| e.as_ref().is_some_and(|(_, d, _)| d.kind == "aws"))>
                            {text("Region", |d| d.region.clone(), |d, v| d.region = v, "eu-west-3")}
                        </Show>
                        <label>"Runner pools"
                            <input list="provider-pools" placeholder="every pool"
                                prop:value=move || editor.with(|e| e.as_ref().map(|(_, _, p)| p.clone()).unwrap_or_default())
                                on:input=move |ev| { let v = event_target_value(&ev); editor.update(|e| if let Some((_, _, p)) = e { *p = v }); } />
                            <datalist id="provider-pools">
                                {move || pools.get().into_keys().map(|p| view! { <option value=p></option> }).collect_view()}
                            </datalist>
                        </label>
                        {text("Description", |d| d.description.clone(), |d, v| d.description = v, "")}
                    </div>
                    <div class="toolbar">
                        <button class="primary" on:click=move |_| save()>"Save"</button>
                        <button on:click=move |_| editor.set(None)>"Cancel"</button>
                    </div>
                </div>
                </crate::ux::Modal>
            </Show>
            <table class="table">
                <thead><tr><th>"Name"</th><th>"Kind"</th><th>"Runner pools"</th><th>"Settings"</th><th></th></tr></thead>
                <tbody>
                    {move || {
                        let list = declared.get();
                        let pools = pools.get();
                        let mut rows: Vec<AnyView> = list.into_iter().enumerate().map(|(i, d)| {
                            let unusable = unusable_on(&d, &pools);
                            let edited = d.clone();
                            view! {
                                <tr>
                                    <td><a href=crate::links::provider_url(&d.name) title=d.description.clone()>{d.name.clone()}</a></td>
                                    <td>{kind_title(&d.kind)}</td>
                                    <td>{if d.pools.is_empty() { "every pool".to_string() } else { d.pools.join(", ") }}
                                        {(!unusable.is_empty()).then(|| view! {
                                            <div class="warn small">{format!("not supported by the runners of {}", unusable.join(", "))}</div>
                                        })}</td>
                                    <td class="small">{if d.region.is_empty() { "—".to_string() } else { format!("region {}", d.region) }}</td>
                                    <td class="actions">
                                        <button on:click=move |_| editor.set(Some((Some(i), edited.clone(), edited.pools.join(", "))))>"Edit"</button>
                                        <button class="danger" on:click=move |_| remove(i)>"Delete"</button>
                                    </td>
                                </tr>
                            }.into_any()
                        }).collect();
                        // the runners' own, read-only
                        let mut local: BTreeMap<String, Vec<String>> = BTreeMap::new();
                        for (pool, p) in &pools {
                            for name in &p.local {
                                local.entry(name.clone()).or_default().push(pool.clone());
                            }
                        }
                        rows.extend(local.into_iter().map(|(name, in_pools)| view! {
                            <tr class="muted">
                                <td>{name}</td>
                                <td>"—"</td>
                                <td>{in_pools.join(", ")}</td>
                                <td class="small">"in runner.toml"</td>
                                <td></td>
                            </tr>
                        }.into_any()));
                        if rows.is_empty() {
                            return view! { <tr><td colspan="5" class="muted">"No provider yet."</td></tr> }.into_any();
                        }
                        rows.collect_view().into_any()
                    }}
                </tbody>
            </table>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn runner(pool: &str, kinds: &str, local: &str) -> InstanceView {
        InstanceView {
            summary: api::Instance {
                service: "runner".into(),
                ..Default::default()
            },
            status: json!({ "pool": pool, "advertised": {
                "secret_provider_kinds": kinds, "secret_providers": local } }),
        }
    }

    #[test]
    fn pools_and_options() {
        let pools = runner_pools(&[
            runner("default", "files,env,aws,gcp", "files,env"),
            runner("default", "files,env", "files,env,vault"),
            runner("dmz", "files,env,aws", "files"),
        ]);
        assert_eq!(
            pools["default"].kinds,
            BTreeSet::from(["env".to_string(), "files".to_string()]),
            "a kind every runner of the pool has"
        );
        let aws = Declared {
            name: "aws-prod".into(),
            kind: "aws".into(),
            ..Default::default()
        };
        assert_eq!(unusable_on(&aws, &pools), ["default"]);
        let dmz_only = Declared {
            pools: vec!["dmz".into()],
            ..aws.clone()
        };
        assert!(unusable_on(&dmz_only, &pools).is_empty());
        let names: Vec<String> = options(&[aws], &pools)
            .into_iter()
            .map(|o| o.name)
            .collect();
        assert_eq!(names, ["aws-prod", "env", "files", "vault"]);
        assert_eq!(
            declared_of(&json!({ SETTING: [{ "name": "a", "kind": "env" }] })).len(),
            1
        );
    }
}
