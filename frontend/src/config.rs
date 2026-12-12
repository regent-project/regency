//! Configuration pages: sources (Git addresses...), services (instances and
//! central configuration, D21), security levels (D19), settings. Host
//! definitions are edited on the Hosts pages (`crate::hostdefs`).

use std::collections::BTreeMap;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

use crate::Session;
use crate::client::api;
use crate::client::{authed, client, command_id, format_ms};
use crate::pages::spawn_scoped;
use crate::ux::Ask;

const SERVICES: [&str; 6] = [
    "scheduler",
    "runner",
    "recorder",
    "api",
    "agent-gateway",
    "sourcesync",
];

/// Keys a central document cannot set (D21 bootstrap keys).
const LOCAL_ONLY: [&str; 9] = [
    "rabbitmq",
    "couchdb",
    "secrets",
    "health",
    "log",
    "central",
    "instance",
    "security.internal",
    "runner.pool",
];

/// What the external level means for each service (D19).
fn external_meaning(service: &str, level: u32) -> &'static str {
    match (service, level) {
        ("api", 0) => "callers without credentials act as the bootstrap admin; plain HTTP/2",
        ("api", 1) => "authentication required (sessions, API tokens, OIDC), Cedar",
        ("api", 2) => "+ TLS (own certificate or tls_offloaded), OIDC issuers https://",
        ("api", _) => "+ TLS 1.3, password login only for the bootstrap admin, sessions <= 1 h",
        ("agent-gateway", 0) => "any client certificate, unverified",
        ("agent-gateway", 1) => "CA-issued or pinned self-signed; trust on first use allowed",
        ("agent-gateway", 2) => "trust on first use forbidden (admin approval)",
        ("agent-gateway", _) => "CA-issued only (<= 30-day built-in certificates), TLS 1.3",
        ("runner", 0 | 1) => "any connection to hosts",
        ("runner", 2) => "host identity verified: SSH with a HostKey, SSHOQ without Insecure TLS",
        ("runner", _) => "+ no password authentication (keys or tokens)",
        ("sourcesync", 0 | 1) => "any Git URL",
        ("sourcesync", _) => "https:// repositories (or local paths)",
        _ => "no external surface",
    }
}

fn level_name(level: u32) -> &'static str {
    match level {
        0 => "0 open",
        1 => "1 authenticated",
        2 => "2 encrypted",
        _ => "3 hardened",
    }
}

/// Run a command RPC and report its result in `message`.
pub(crate) fn report(
    message: RwSignal<Option<(bool, String)>>,
    session: Session,
    result: Result<String, tonic::Status>,
) {
    let value = match result {
        Ok(text) => (true, text),
        Err(status) => {
            session.check(&status);
            (false, status.message().to_string())
        }
    };
    // A7: a toast as well, the inline message may be out of view
    if value.0 {
        crate::ux::toast(humanize_message(&value.1));
    } else {
        crate::ux::toast_error(format!("Refused: {}", value.1));
    }
    let _ = message.try_set(Some(value));
}

/// `"deletion accepted"` → `"Deletion accepted"`.
fn humanize_message(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub(crate) fn message_view(message: RwSignal<Option<(bool, String)>>) -> impl IntoView {
    move || {
        message.get().map(|(ok, text)| {
            let class = if ok { "notice" } else { "error" };
            view! { <p class=class>{text}</p> }
        })
    }
}

// ---------------------------------------------------------------- catalog

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub(crate) doc_id: String,
    pub(crate) item: Value,
}

fn load_catalog(kind: &'static str, into: RwSignal<Vec<Entry>>, error: RwSignal<Option<String>>) {
    load_catalog_with(expect_context::<Session>(), kind, into, error);
}

/// [`load_catalog`] with an explicit session (callable outside the component,
/// e.g. from a timer).
pub(crate) fn load_catalog_with(
    session: Session,
    kind: &'static str,
    into: RwSignal<Vec<Entry>>,
    error: RwSignal<Option<String>>,
) {
    spawn_local(async move {
        let request = api::ListCatalogRequest {
            source_id: String::new(),
            r#type: kind.into(),
        };
        match client()
            .list_catalog(authed(request, &session.token()))
            .await
        {
            Ok(response) => {
                let mut entries: Vec<Entry> = response
                    .into_inner()
                    .items
                    .into_iter()
                    .filter_map(|e| {
                        Some(Entry {
                            item: serde_json::from_str(&e.item_json).ok()?,
                            doc_id: e.doc_id,
                        })
                    })
                    .collect();
                entries.sort_by(|a, b| a.doc_id.cmp(&b.doc_id));
                let _ = into.try_set(entries);
            }
            Err(status) => {
                session.check(&status);
                let _ = error.try_set(Some(status.message().to_string()));
            }
        }
    });
}

pub(crate) fn str_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `key=value, ...` into a JSON object.
pub(crate) fn parse_pairs(text: &str) -> Result<serde_json::Map<String, Value>, String> {
    let mut map = serde_json::Map::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| format!("`{part}`: expected key=value"))?;
        map.insert(k.trim().to_string(), json!(v.trim()));
    }
    Ok(map)
}

/// `a, b, ...` into its non-empty trimmed parts.
pub(crate) fn split_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// A content hash as the revision of API/frontend items (D9).
fn content_revision(item: &Value) -> String {
    let text = item.to_string();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("ui-{hash:016x}")
}

pub(crate) async fn upsert_item(
    session: Session,
    mut item: Value,
) -> Result<String, tonic::Status> {
    item["revision"] = Value::Null;
    let revision = content_revision(&item);
    item["revision"] = json!(revision);
    let request = api::UpsertCatalogItemRequest {
        command_id: command_id("catalog"),
        item_json: item.to_string(),
    };
    client()
        .upsert_catalog_item(authed(request, &session.token()))
        .await
        .map(|_| "accepted: the catalog updates in a moment".to_string())
}

pub(crate) async fn delete_item(
    session: Session,
    doc_id: String,
    source_id: String,
) -> Result<String, tonic::Status> {
    let request = api::DeleteCatalogItemRequest {
        command_id: command_id("catalog-delete"),
        doc_id,
        source_id,
    };
    client()
        .delete_catalog_item(authed(request, &session.token()))
        .await
        .map(|_| "deletion accepted".to_string())
}

// ---------------------------------------------------------------- sources

#[derive(Clone, Default)]
struct SourceForm {
    source_id: String,
    kind: String,
    repo: String,
    branch: String,
    path: String,
    poll: String,
    secret: String,
    provider: String,
    /// D50: `schedules/` and `policies/` of the repository.
    schedules: bool,
    policies: bool,
}

impl SourceForm {
    fn from_item(item: &Value) -> Self {
        Self {
            source_id: str_of(item, "source_id"),
            kind: str_of(item, "kind"),
            repo: str_of(item, "repo"),
            branch: str_of(item, "branch"),
            path: str_of(item, "path"),
            poll: item["poll_interval_sec"]
                .as_u64()
                .map(|p| p.to_string())
                .unwrap_or_default(),
            secret: str_of(&item["credentials"], "SecRef"),
            provider: str_of(&item["credentials"], "Provider"),
            schedules: item["sync"]["schedules"].as_bool().unwrap_or(false),
            policies: item["sync"]["policies"].as_bool().unwrap_or(false),
        }
    }

    fn to_item(&self) -> Result<Value, String> {
        if self.source_id.trim().is_empty() {
            return Err("source id is required".into());
        }
        let mut item =
            json!({ "type": "source", "source_id": self.source_id.trim(), "kind": self.kind });
        if self.kind == "git" {
            if self.repo.trim().is_empty() {
                return Err("a Git source needs a repository URL".into());
            }
            item["repo"] = json!(self.repo.trim());
            for (key, value) in [("branch", &self.branch), ("path", &self.path)] {
                if !value.trim().is_empty() {
                    item[key] = json!(value.trim());
                }
            }
            if !self.poll.trim().is_empty() {
                item["poll_interval_sec"] = json!(
                    self.poll
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| "poll interval: seconds".to_string())?
                );
            }
            if !self.secret.trim().is_empty() {
                let mut reference = json!({ "SecRef": self.secret.trim() });
                if !self.provider.trim().is_empty() {
                    reference["Provider"] = json!(self.provider.trim());
                }
                item["credentials"] = reference;
            }
            if self.schedules || self.policies {
                item["sync"] = json!({ "schedules": self.schedules, "policies": self.policies });
            }
        }
        Ok(item)
    }
}

#[component]
pub fn SourcesConfig() -> impl IntoView {
    let session = expect_context::<Session>();
    let sources = RwSignal::new(Vec::<Entry>::new());
    let error = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<(bool, String)>);
    let reload = move || load_catalog("source", sources, error);
    reload();
    let form = RwSignal::new(None::<SourceForm>);
    let save = move || {
        let Some(current) = form.get_untracked() else {
            return;
        };
        match current.to_item() {
            Err(e) => message.set(Some((false, e))),
            Ok(item) => spawn_local(async move {
                let result = upsert_item(session, item).await;
                let ok = result.is_ok();
                report(message, session, result);
                if ok {
                    let _ = form.try_set(None);
                }
            }),
        }
    };
    let refresh = move |source_id: String| {
        spawn_local(async move {
            let request = api::RefreshSourceRequest {
                command_id: command_id("refresh"),
                source_id,
            };
            report(
                message,
                session,
                client()
                    .refresh_source(authed(request, &session.token()))
                    .await
                    .map(|_| "refresh requested".to_string()),
            );
        });
    };
    let input = move |label: &'static str,
                      get: fn(&SourceForm) -> String,
                      set: fn(&mut SourceForm, String),
                      hint: &'static str| {
        view! {
            <label>{label}
                <input prop:value=move || form.get().map(|f| get(&f)).unwrap_or_default() placeholder=hint
                    on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { set(f, v) }); } />
            </label>
        }
    };
    view! {
        <h1>"Sources"</h1>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <div class="toolbar">
            <button class="primary" on:click=move |_| form.set(Some(SourceForm { kind: "git".into(), branch: "main".into(), poll: "300".into(), ..Default::default() }))>"New source"</button>
            <button on:click=move |_| reload()>"Refresh list"</button>
        </div>
        <Show when=move || form.get().is_some()>
            <div class="card form">
                <h2>"Source"</h2>
                {input("Source id", |f| f.source_id.clone(), |f, v| f.source_id = v, "infra")}
                <label>"Kind"
                    <select on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.kind = v }); }>
                        {["git", "api", "frontend"].map(|k| view! { <option value=k selected=move || form.get().is_some_and(|f| f.kind == k)>{k}</option> })}
                    </select>
                </label>
                <Show when=move || form.get().is_some_and(|f| f.kind == "git")>
                    {input("Repository", |f| f.repo.clone(), |f, v| f.repo = v, "https://git.example.com/ops/infra.git")}
                    {input("Branch", |f| f.branch.clone(), |f, v| f.branch = v, "main")}
                    {input("Path", |f| f.path.clone(), |f, v| f.path = v, "regency/")}
                    {input("Poll interval (s)", |f| f.poll.clone(), |f, v| f.poll = v, "300")}
                    {input("Credentials: secret reference", |f| f.secret.clone(), |f, v| f.secret = v, "git_token")}
                    {input("Credentials: provider", |f| f.provider.clone(), |f, v| f.provider = v, "files")}
                    <label title="Schedules in the repository's schedules/ folder; they run as you (your rights are checked at each run)">
                        <input type="checkbox" prop:checked=move || form.get().is_some_and(|f| f.schedules)
                            on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.schedules = on }); } />
                        " Schedules from schedules/ (run as you)"
                    </label>
                    <label title="Cedar policies in the repository's policies/ folder: whoever can commit there grants rights">
                        <input type="checkbox" prop:checked=move || form.get().is_some_and(|f| f.policies)
                            on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.policies = on }); } />
                        " Policies from policies/"
                    </label>
                </Show>
                <div class="toolbar">
                    <button class="primary" on:click=move |_| save()>"Save"</button>
                    <button on:click=move |_| form.set(None)>"Cancel"</button>
                </div>
            </div>
        </Show>
        <table>
            <thead><tr><th>"Source"</th><th>"Kind"</th><th>"Repository"</th><th>"Branch / path"</th><th>"Poll"</th><th>"Revision"</th><th></th></tr></thead>
            <tbody>
                <For each=move || sources.get() key=|e| (e.doc_id.clone(), str_of(&e.item, "revision")) let:entry>
                    {
                        let item = entry.item.clone();
                        let source_id = str_of(&item, "source_id");
                        let git = str_of(&item, "kind") == "git";
                        let (edit, doc_id, id_refresh, id_delete) = (item.clone(), entry.doc_id.clone(), source_id.clone(), source_id.clone());
                        view! {
                            <tr>
                                <td>{source_id.clone()}</td>
                                <td><span class="badge">{str_of(&item, "kind")}</span></td>
                                <td><code>{str_of(&item, "repo")}</code></td>
                                <td>{format!("{} {}", str_of(&item, "branch"), str_of(&item, "path"))}</td>
                                <td>{item["poll_interval_sec"].as_u64().map(|p| format!("{p} s")).unwrap_or_default()}</td>
                                <td class="muted"><code>{str_of(&item, "revision").chars().take(12).collect::<String>()}</code></td>
                                <td>
                                    {git.then(|| view! { <button on:click=move |_| refresh(id_refresh.clone())>"Sync now"</button> })}
                                    <button on:click=move |_| form.set(Some(SourceForm::from_item(&edit)))>"Edit"</button>
                                    <button on:click=move |_| {
                                        let (doc_id, source_id) = (doc_id.clone(), id_delete.clone());
                                        crate::ux::confirm_then(
                                            Ask::danger("Delete this source?", format!("Delete the source {source_id}? Its items stay until removed."), "Delete"),
                                            move || spawn_local(async move { report(message, session, delete_item(session, doc_id, source_id).await); }),
                                        );
                                    }>"Delete"</button>
                                </td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
    }
}

// ---------------------------------------------------------------- services

#[derive(Clone, PartialEq)]
pub(crate) struct InstanceView {
    pub(crate) summary: api::Instance,
    pub(crate) status: Value,
}

pub(crate) fn load_instances(
    session: Session,
    into: RwSignal<Vec<InstanceView>>,
    error: RwSignal<Option<String>>,
) {
    spawn_local(async move {
        match client()
            .list_instances(authed(api::ListInstancesRequest {}, &session.token()))
            .await
        {
            Ok(response) => {
                let list = response
                    .into_inner()
                    .instances
                    .into_iter()
                    .map(|summary| InstanceView {
                        status: serde_json::from_str(&summary.status_json).unwrap_or_default(),
                        summary,
                    })
                    .collect();
                let _ = into.try_set(list);
                let _ = error.try_set(None);
            }
            Err(status) => {
                session.check(&status);
                let _ = error.try_set(Some(status.message().to_string()));
            }
        }
    });
}

/// Poll the instances every 10 s while the page is open.
fn poll_instances(into: RwSignal<Vec<InstanceView>>, error: RwSignal<Option<String>>) {
    let session = expect_context::<Session>();
    load_instances(session, into, error);
    spawn_scoped(async move {
        loop {
            sleep_ms(10_000).await;
            load_instances(session, into, error);
        }
    });
}

async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(window) = web_sys::window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

fn flatten(value: &Value, prefix: &str, out: &mut BTreeMap<String, String>) {
    match value {
        Value::Object(map)
            if !(map.contains_key("SecRef") && prefix.contains('.')) || map.is_empty() =>
        {
            for (k, v) in map {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(v, &path, out);
            }
        }
        other => {
            out.insert(prefix.to_string(), other.to_string());
        }
    }
}

fn instance_state(i: &api::Instance) -> (&'static str, String) {
    if i.gone {
        ("unknown", "gone".into())
    } else if i.restart_pending {
        ("cancelled", "restarting".into())
    } else if !i.config_error.is_empty() {
        ("error", "config refused".into())
    } else if i.ready {
        ("compliant", "ready".into())
    } else {
        ("non_compliant", "not ready".into())
    }
}

#[component]
pub fn ServicesConfig() -> impl IntoView {
    let session = expect_context::<Session>();
    let instances = RwSignal::new(Vec::<InstanceView>::new());
    let error = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<(bool, String)>);
    poll_instances(instances, error);

    // central configuration editor (TOML, D21)
    let service = RwSignal::new("scheduler".to_string());
    let pool = RwSignal::new(String::new());
    let text = RwSignal::new(String::new());
    let meta = RwSignal::new(String::new());
    let load_doc = move || {
        let (service, pool) = (service.get_untracked(), pool.get_untracked());
        spawn_local(async move {
            let request = api::GetServiceConfigRequest { service, pool };
            match client()
                .get_service_config(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let doc = response.into_inner();
                    let settings: Value =
                        serde_json::from_str(&doc.settings_json).unwrap_or(json!({}));
                    let toml_text = toml::to_string_pretty(&settings).unwrap_or_default();
                    let _ = text.try_set(toml_text);
                    let _ = meta.try_set(if doc.revision.is_empty() {
                        "no central document yet: every key comes from the service's file, env or defaults".into()
                    } else {
                        format!("revision {} by {} at {}", doc.revision, doc.updated_by, format_ms(doc.updated_at))
                    });
                }
                Err(status) => report(message, session, Err(status)),
            }
        });
    };
    load_doc();
    let save_doc = move || {
        let parsed: Result<toml::Table, _> = text.get_untracked().parse();
        let settings = match parsed {
            Ok(table) => serde_json::to_value(table).unwrap_or(json!({})),
            Err(e) => {
                message.set(Some((false, format!("invalid TOML: {e}"))));
                return;
            }
        };
        let (service, pool) = (service.get_untracked(), pool.get_untracked());
        spawn_local(async move {
            let request = api::SetServiceConfigRequest {
                command_id: command_id("config"),
                service,
                pool,
                settings_json: settings.to_string(),
            };
            report(
                message,
                session,
                client()
                    .set_service_config(authed(request, &session.token()))
                    .await
                    .map(|_| {
                        "accepted: instances check it, then restart one by one to apply it"
                            .to_string()
                    }),
            );
        });
    };
    let selected = RwSignal::new(None::<String>);
    let effective = move || {
        let id = selected.get()?;
        let instance = instances
            .get()
            .into_iter()
            .find(|i| format!("{}/{}", i.summary.service, i.summary.instance) == id)?;
        let mut keys = BTreeMap::new();
        flatten(&instance.status["config"], "", &mut keys);
        let origins = instance.status["origins"].clone();
        Some((id, keys, origins))
    };

    view! {
        <h1>"Services"</h1>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <h2>"Instances " <span class="muted">"(live status, D21)"</span></h2>
        <table>
            <thead><tr><th>"Service"</th><th>"Instance"</th><th>"Version"</th><th>"Pool"</th><th>"State"</th><th>"Security"</th><th>"Started"</th><th>"Last seen"</th><th></th></tr></thead>
            <tbody>
                <For each=move || instances.get() key=|i| (i.summary.service.clone(), i.summary.instance.clone(), i.summary.last_seen) let:instance>
                    {
                        let s = instance.summary.clone();
                        let (state, label) = instance_state(&s);
                        let id = format!("{}/{}", s.service, s.instance);
                        view! {
                            <tr>
                                <td><b>{s.service.clone()}</b></td>
                                <td>{s.instance.clone()}</td>
                                <td>{s.version.clone()} <div class="muted">{format!("regent-sdk {}", s.sdk_version)}</div></td>
                                <td>{s.pool.clone()}</td>
                                <td><span class=format!("badge {state}")>{label}</span>
                                    {(!s.config_error.is_empty()).then(|| view! { <div class="error">{s.config_error.clone()}</div> })}</td>
                                <td>{format!("internal {} · external {}", s.security_internal, s.security_external)}</td>
                                <td>{crate::ux::when(s.started_at)}</td>
                                <td>{crate::ux::when(s.last_seen)}</td>
                                <td><button on:click=move |_| selected.set(Some(id.clone()))>"Effective config"</button></td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
        {move || effective().map(|(id, keys, origins)| view! {
            <div class="card">
                <h2>{format!("Effective configuration of {id}")} " " <button on:click=move |_| selected.set(None)>"Close"</button></h2>
                <table>
                    <thead><tr><th>"Key"</th><th>"Value"</th><th>"From"</th></tr></thead>
                    <tbody>
                        {keys.into_iter().map(|(key, value)| {
                            // secret references are shown whole; their origin is per sub-key
                            let origin = origins.get(&key).and_then(Value::as_str).or_else(|| {
                                origins.as_object()?.iter()
                                    .find(|(k, _)| k.starts_with(&format!("{key}.")))
                                    .and_then(|(_, v)| v.as_str())
                            }).unwrap_or("default").to_string();
                            let local_only = LOCAL_ONLY.iter().any(|p| key == *p || key.starts_with(&format!("{p}.")));
                            let note = if local_only {
                                " (local only)"
                            } else if origin == "file" || origin == "env" {
                                " (pinned)"
                            } else {
                                ""
                            };
                            view! { <tr><td><code>{key}</code></td><td><code>{value}</code></td>
                                <td>{origin}{note}</td></tr> }
                        }).collect::<Vec<_>>()}
                    </tbody>
                </table>
            </div>
        })}
        <h2>"Central configuration"</h2>
        <div class="toolbar">
            <select on:change=move |ev| { service.set(event_target_value(&ev)); load_doc(); }>
                {SERVICES.map(|s| view! { <option value=s selected=move || service.get() == s>{s}</option> })}
            </select>
            <Show when=move || service.get() == "runner">
                <input placeholder="pool (empty = every pool)" prop:value=move || pool.get()
                    on:change=move |ev| { pool.set(event_target_value(&ev)); load_doc(); } />
            </Show>
            <span class="muted">{move || meta.get()}</span>
        </div>
        <textarea class="code" rows="14" prop:value=move || text.get() on:input=move |ev| text.set(event_target_value(&ev))
            placeholder="[scheduler]\ncommand_prefetch = 16"></textarea>
        <div class="toolbar">
            <button class="primary" on:click=move |_| save_doc()>"Save"</button>
            <button on:click=move |_| load_doc()>"Reload"</button>
        </div>
    }
}

// ---------------------------------------------------------------- security

#[component]
pub fn SecurityConfig() -> impl IntoView {
    let session = expect_context::<Session>();
    let instances = RwSignal::new(Vec::<InstanceView>::new());
    let error = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<(bool, String)>);
    poll_instances(instances, error);

    let set_external = move |service: String, level: u32| {
        spawn_local(async move {
            // read-modify-write of the service's central document
            let request = api::GetServiceConfigRequest {
                service: service.clone(),
                pool: String::new(),
            };
            let current = match client()
                .get_service_config(authed(request, &session.token()))
                .await
            {
                Ok(doc) => serde_json::from_str::<Value>(&doc.into_inner().settings_json)
                    .unwrap_or(json!({})),
                Err(status) => return report(message, session, Err(status)),
            };
            let mut settings = current;
            settings["security"]["external"] = json!(level);
            let request = api::SetServiceConfigRequest {
                command_id: command_id("security"),
                service: service.clone(),
                pool: String::new(),
                settings_json: settings.to_string(),
            };
            report(
                message,
                session,
                client()
                    .set_service_config(authed(request, &session.token()))
                    .await
                    .map(|_| {
                        format!(
                            "{service}: external level {} accepted, instances restart to apply it",
                            level_name(level)
                        )
                    }),
            );
        });
    };
    let rows = move || {
        SERVICES
            .iter()
            .map(|service| {
                let live: Vec<InstanceView> = instances
                    .get()
                    .into_iter()
                    .filter(|i| i.summary.service == *service && !i.summary.gone)
                    .collect();
                (service.to_string(), live)
            })
            .collect::<Vec<_>>()
    };
    let warnings = move || {
        let mut list = Vec::new();
        for i in instances.get().iter().filter(|i| !i.summary.gone) {
            let s = &i.summary;
            if s.security_external == 0 && matches!(s.service.as_str(), "api" | "agent-gateway") {
                list.push(format!(
                    "{}/{}: external level 0 (open) — reachable without authentication",
                    s.service, s.instance
                ));
            }
            if s.security_internal == 0 {
                list.push(format!("{}/{}: internal level 0 — only for a trusted, isolated network (e.g. inside the all-in-one container)", s.service, s.instance));
            }
            if s.security_internal < 2 && s.security_external >= 2 {
                list.push(format!("{}/{}: external {} but internal {}: broker and database links are not encrypted", s.service, s.instance, s.security_external, s.security_internal));
            }
        }
        list
    };

    view! {
        <h1>"Security levels"</h1>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <For each=warnings key=|w| w.clone() let:warning>
            <p class="warning">{warning}</p>
        </For>
        <table>
            <thead><tr><th>"Service"</th><th>"Instances"</th><th>"Internal"</th><th>"External"</th><th>"Meaning"</th><th>"Set external"</th></tr></thead>
            <tbody>
                <For each=rows key=|(s, live)| (s.clone(), live.iter().map(|i| (i.summary.instance.clone(), i.summary.security_external, i.summary.security_internal)).collect::<Vec<_>>()) let:row>
                    {
                        let (service, live) = row;
                        let internal: Vec<String> = live.iter().map(|i| level_name(i.summary.security_internal).to_string()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
                        let externals: std::collections::BTreeSet<u32> = live.iter().map(|i| i.summary.security_external).collect();
                        let pinned = live.iter().any(|i| matches!(i.status["origins"]["security.external"].as_str(), Some("file" | "env")));
                        let current = externals.iter().next().copied().unwrap_or(3);
                        let surface = matches!(service.as_str(), "api" | "agent-gateway" | "runner" | "sourcesync");
                        let set_service = service.clone();
                        view! {
                            <tr>
                                <td><b>{service.clone()}</b></td>
                                <td>{live.len()}</td>
                                <td>{internal.join(", ")}</td>
                                <td>{externals.iter().map(|l| level_name(*l)).collect::<Vec<_>>().join(", ")}
                                    {pinned.then(|| view! { <div class="muted">"pinned locally on some instances"</div> })}</td>
                                <td class="muted">{external_meaning(&service, current)}</td>
                                <td>{surface.then(|| view! {
                                    <select on:change=move |ev| {
                                        if let Ok(level) = event_target_value(&ev).parse::<u32>() {
                                            let service = set_service.clone();
                                            crate::ux::confirm_then(
                                                Ask::plain("Change the security level?", format!("Set the external level of {service} to {}?", level_name(level)), "Set level"),
                                                move || set_external(service, level),
                                            );
                                        }
                                    }>
                                        <option value="">"—"</option>
                                        {(0..=3u32).map(|l| view! { <option value=l.to_string()>{level_name(l)}</option> }).collect::<Vec<_>>()}
                                    </select>
                                })}</td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
        <crate::admin::Revocation />
    }
}

// ---------------------------------------------------------------- settings

/// D24 setting (same key and default as `regencylib::model`).
const RUN_LOG_MAX_BYTES: &str = "run_log_max_bytes";
const DEFAULT_RUN_LOG_MAX_BYTES: u64 = 1024 * 1024;
/// D34 setting (same key and default as `regencylib::repl`).
const REPL_OUTPUT_MAX_BYTES: &str = "repl_output_max_bytes";
const DEFAULT_REPL_OUTPUT_MAX_BYTES: u64 = 1024 * 1024;

#[component]
pub fn SettingsConfig() -> impl IntoView {
    let session = expect_context::<Session>();
    let retention = RwSignal::new(String::new());
    // D24: size limit of the log kept with each job, shown in KiB
    let run_log_kib = RwSignal::new(String::new());
    // D25: agent gateway URL shown to regops agents (empty = derived)
    let agent_gateway_url = RwSignal::new(String::new());
    // D34: REPL output kept per host (KiB)
    let repl_output_kib = RwSignal::new(String::new());
    let message = RwSignal::new(None::<(bool, String)>);
    spawn_scoped(async move {
        if let Ok(response) = client()
            .get_settings(authed(api::GetSettingsRequest {}, &session.token()))
            .await
        {
            let values: Value =
                serde_json::from_str(&response.into_inner().settings_json).unwrap_or_default();
            let _ = retention.try_set(
                values["retention_months"]
                    .as_i64()
                    .map(|m| m.to_string())
                    .unwrap_or_default(),
            );
            let bytes = values[RUN_LOG_MAX_BYTES]
                .as_u64()
                .unwrap_or(DEFAULT_RUN_LOG_MAX_BYTES);
            let _ = run_log_kib.try_set((bytes / 1024).to_string());
            let _ = agent_gateway_url.try_set(str_of(&values, "agent_gateway_url"));
            let bytes = values[REPL_OUTPUT_MAX_BYTES]
                .as_u64()
                .unwrap_or(DEFAULT_REPL_OUTPUT_MAX_BYTES);
            let _ = repl_output_kib.try_set((bytes / 1024).to_string());
        }
    });
    let save = move || {
        let months = retention.get_untracked().trim().to_string();
        let kib = run_log_kib.get_untracked().trim().to_string();
        let url = agent_gateway_url.get_untracked().trim().to_string();
        let repl_kib = repl_output_kib.get_untracked().trim().to_string();
        spawn_local(async move {
            let Ok(repl_kib) = repl_kib.parse::<u64>() else {
                let _ = message.try_set(Some((
                    false,
                    "the REPL output limit must be a whole number of KiB".into(),
                )));
                return;
            };
            let bytes = match kib.parse::<u64>() {
                Ok(kib) => kib.saturating_mul(1024),
                Err(_) => {
                    let _ = message.try_set(Some((
                        false,
                        "the job log limit must be a whole number of KiB (0 = no log kept)".into(),
                    )));
                    return;
                }
            };
            for (key, value, accepted) in [
                ("retention_months", months, "retention accepted"),
                (RUN_LOG_MAX_BYTES, bytes.to_string(), "settings accepted"),
                (
                    "agent_gateway_url",
                    Value::String(url.clone()).to_string(),
                    "settings accepted",
                ),
                (
                    REPL_OUTPUT_MAX_BYTES,
                    repl_kib.saturating_mul(1024).to_string(),
                    "settings accepted",
                ),
            ] {
                let request = api::SetSettingsRequest {
                    command_id: command_id("settings"),
                    key: key.into(),
                    value_json: value,
                };
                let result = client()
                    .set_settings(authed(request, &session.token()))
                    .await
                    .map(|_| accepted.to_string());
                let failed = result.is_err();
                report(message, session, result);
                if failed {
                    return;
                }
            }
        });
    };
    view! {
        <h1>"Settings"</h1>
        {message_view(message)}
        <div class="card form">
            <label>"Retention (months of jobs and reports kept, D8; hosts are never removed by retention)"
                <input type="number" min="1" prop:value=move || retention.get() on:input=move |ev| retention.set(event_target_value(&ev)) />
            </label>
            <label>"Job log size limit, KiB (the live view of each job is kept with its report up to this size, D24; beyond it the log is cropped and marked ⚠; 0 = no log kept)"
                <input type="number" min="0" prop:value=move || run_log_kib.get() on:input=move |ev| run_log_kib.set(event_target_value(&ev)) />
            </label>
            <label>"Agent gateway URL for regops agents (https://…; empty = the web client's host with the agent gateway's port; shown by Hosts → Add host)"
                <input placeholder="https://regency.example.com:8443" prop:value=move || agent_gateway_url.get() on:input=move |ev| agent_gateway_url.set(event_target_value(&ev)) />
            </label>
            <label>"REPL mode: raw output kept per host and command, KiB (the beginning is kept, the rest marked as cut)"
                <input type="number" min="0" prop:value=move || repl_output_kib.get() on:input=move |ev| repl_output_kib.set(event_target_value(&ev)) />
            </label>
            <div class="toolbar"><button class="primary" on:click=move |_| save()>"Save"</button></div>
        </div>
        <AuditSettings />
        <IdentitySettings />
    }
}

/// D44: the audit log's own retention and required change references.
#[component]
fn AuditSettings() -> impl IntoView {
    let session = expect_context::<Session>();
    let months = RwSignal::new("13".to_string());
    let require_ticket = RwSignal::new(false);
    let message = RwSignal::new(None::<(bool, String)>);
    spawn_scoped(async move {
        if let Ok(response) = client()
            .get_settings(authed(api::GetSettingsRequest {}, &session.token()))
            .await
        {
            let values: Value =
                serde_json::from_str(&response.into_inner().settings_json).unwrap_or_default();
            if let Some(m) = values["audit_retention_months"].as_i64() {
                let _ = months.try_set(m.to_string());
            }
            let _ = require_ticket.try_set(values["require_ticket"].as_bool().unwrap_or(false));
        }
    });
    let save = move |_| {
        let months = months.get_untracked().trim().to_string();
        let require = require_ticket.get_untracked();
        spawn_local(async move {
            for (key, value) in [
                ("audit_retention_months", months),
                ("require_ticket", require.to_string()),
            ] {
                let request = api::SetSettingsRequest {
                    command_id: command_id("settings"),
                    key: key.into(),
                    value_json: value,
                };
                let result = client()
                    .set_settings(authed(request, &session.token()))
                    .await
                    .map(|_| "settings accepted".to_string());
                let failed = result.is_err();
                report(message, session, result);
                if failed {
                    return;
                }
            }
        });
    };
    view! {
        <h2>"Audit log"</h2>
        {message_view(message)}
        <div class="card form">
            <label>"Months of audit log kept (apart from jobs and reports; the current and previous months are always kept)"
                <input type="number" min="1" prop:value=move || months.get() on:input=move |ev| months.set(event_target_value(&ev)) />
            </label>
            <label class="check" title="Applies, catalog, schedule, policy, settings, configuration, host and account changes; REPL commands and Assess runs are not concerned">
                <input type="checkbox" prop:checked=move || require_ticket.get()
                    on:change=move |ev| require_ticket.set(event_target_checked(&ev)) />
                " Every change needs a change reference (masthead's Change ref, or the confirmation dialog)"
            </label>
            <div class="toolbar"><button class="primary" on:click=save>"Save"</button></div>
        </div>
    }
}

/// D39: `from = a, b` per line → `[{"from": …, "to": [a, b]}]`.
fn parse_group_mappings(text: &str) -> Result<Value, String> {
    let mut mappings = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((from, to)) = line.rsplit_once('=') else {
            return Err(format!(
                "group mappings, line {}: write `external group = regency group, …`",
                n + 1
            ));
        };
        let to: Vec<&str> = to
            .split(',')
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .collect();
        if from.trim().is_empty() || to.is_empty() {
            return Err(format!(
                "group mappings, line {}: a group on each side of `=`",
                n + 1
            ));
        }
        mappings.push(serde_json::json!({ "from": from.trim(), "to": to }));
    }
    Ok(Value::Array(mappings))
}

fn group_mappings_text(value: &Value) -> String {
    value
        .as_array()
        .map(|mappings| {
            mappings
                .iter()
                .map(|m| {
                    let to: Vec<&str> = m["to"]
                        .as_array()
                        .map(|t| t.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    format!(
                        "{} = {}",
                        m["from"].as_str().unwrap_or_default(),
                        to.join(", ")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn lines_value(text: &str) -> Value {
    Value::Array(
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| Value::String(l.to_string()))
            .collect(),
    )
}

/// D39: sign-in rules, external groups and host certificate autosigning.
#[component]
fn IdentitySettings() -> impl IntoView {
    let session = expect_context::<Session>();
    let lockout_failures = RwSignal::new("10".to_string());
    let lockout_minutes = RwSignal::new("15".to_string());
    let max_age = RwSignal::new("0".to_string());
    let history = RwSignal::new("0".to_string());
    let mfa_required = RwSignal::new(false);
    let mappings = RwSignal::new(String::new());
    let keep_unmapped = RwSignal::new(true);
    let autosign = RwSignal::new(String::new());
    let message = RwSignal::new(None::<(bool, String)>);
    spawn_scoped(async move {
        if let Ok(response) = client()
            .get_settings(authed(api::GetSettingsRequest {}, &session.token()))
            .await
        {
            let values: Value =
                serde_json::from_str(&response.into_inner().settings_json).unwrap_or_default();
            let number = |key: &str, signal: RwSignal<String>| {
                if let Some(n) = values[key].as_u64() {
                    let _ = signal.try_set(n.to_string());
                }
            };
            number("login_lockout_failures", lockout_failures);
            number("login_lockout_minutes", lockout_minutes);
            number("password_max_age_days", max_age);
            number("password_history", history);
            let _ = mfa_required.try_set(values["mfa_required"].as_bool().unwrap_or(false));
            let _ = keep_unmapped.try_set(values["keep_unmapped_groups"].as_bool().unwrap_or(true));
            let _ = mappings.try_set(group_mappings_text(&values["group_mappings"]));
            let _ = autosign.try_set(
                values["autosign_hosts"]
                    .as_array()
                    .map(|p| {
                        p.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default(),
            );
        }
    });
    let save = move || {
        let mut values: Vec<(&'static str, Value)> = Vec::new();
        for (key, signal, what) in [
            (
                "login_lockout_failures",
                lockout_failures,
                "failed sign-ins before lockout",
            ),
            ("login_lockout_minutes", lockout_minutes, "lockout duration"),
            ("password_max_age_days", max_age, "password maximum age"),
            ("password_history", history, "password history"),
        ] {
            match signal.get_untracked().trim().parse::<u64>() {
                Ok(n) => values.push((key, Value::from(n))),
                Err(_) => {
                    message.set(Some((false, format!("{what}: a whole number"))));
                    return;
                }
            }
        }
        match parse_group_mappings(&mappings.get_untracked()) {
            Ok(v) => values.push(("group_mappings", v)),
            Err(e) => {
                message.set(Some((false, e)));
                return;
            }
        }
        values.push(("mfa_required", Value::Bool(mfa_required.get_untracked())));
        values.push((
            "keep_unmapped_groups",
            Value::Bool(keep_unmapped.get_untracked()),
        ));
        values.push(("autosign_hosts", lines_value(&autosign.get_untracked())));
        spawn_local(async move {
            for (key, value) in values {
                let request = api::SetSettingsRequest {
                    command_id: command_id("settings"),
                    key: key.into(),
                    value_json: value.to_string(),
                };
                let result = client()
                    .set_settings(authed(request, &session.token()))
                    .await
                    .map(|_| "settings accepted".to_string());
                let failed = result.is_err();
                report(message, session, result);
                if failed {
                    return;
                }
            }
        });
    };
    view! {
        <h2>"Sign-in and accounts"</h2>
        {message_view(message)}
        <div class="card form">
            <label>"Failed sign-ins before an account is locked (per api replica; 0 = never locked)"
                <input type="number" min="0" prop:value=move || lockout_failures.get() on:input=move |ev| lockout_failures.set(event_target_value(&ev)) />
            </label>
            <label>"Lockout duration, minutes"
                <input type="number" min="1" prop:value=move || lockout_minutes.get() on:input=move |ev| lockout_minutes.set(event_target_value(&ev)) />
            </label>
            <label>"Password maximum age, days (local users change it at their next sign-in; 0 = never expires)"
                <input type="number" min="0" prop:value=move || max_age.get() on:input=move |ev| max_age.set(event_target_value(&ev)) />
            </label>
            <label>"Previous passwords that cannot be reused (0 to 24)"
                <input type="number" min="0" max="24" prop:value=move || history.get() on:input=move |ev| history.set(event_target_value(&ev)) />
            </label>
            <label title="Local users without a second factor set it up at their next sign-in; OIDC and directory users follow their provider">"Require two-factor authentication for local users "
                <input type="checkbox" prop:checked=move || mfa_required.get() on:change=move |ev| mfa_required.set(event_target_checked(&ev)) />
            </label>
            <label>"Group mappings: groups of OIDC providers and LDAP directories → regency groups, one per line"
                <textarea rows="4" placeholder="cn=sre,ou=groups,dc=example,dc=com = admins\nplatform-team = operators, viewers"
                    prop:value=move || mappings.get() on:input=move |ev| mappings.set(event_target_value(&ev))></textarea>
            </label>
            <label title="Off: only mapped groups count, so an external group never matches a policy by its name alone">"Keep external groups that no mapping names "
                <input type="checkbox" prop:checked=move || keep_unmapped.get() on:change=move |ev| keep_unmapped.set(event_target_checked(&ev)) />
            </label>
            <label>"Autosign: host ids whose self-signed certificate is approved at first contact, one pattern per line (* and ?; honoured at external security level 0 or 1 only)"
                <textarea rows="3" placeholder="lab-*" prop:value=move || autosign.get() on:input=move |ev| autosign.set(event_target_value(&ev))></textarea>
            </label>
            <div class="toolbar"><button class="primary" on:click=move |_| save()>"Save"</button></div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_mappings_round_trip() {
        let value =
            parse_group_mappings("# comment\nsre = admins, viewers\n\ncn=x,dc=y = operators")
                .unwrap();
        assert_eq!(value[1]["from"], "cn=x,dc=y");
        assert_eq!(
            group_mappings_text(&value),
            "sre = admins, viewers\ncn=x,dc=y = operators"
        );
        assert!(parse_group_mappings("sre =").is_err());
        assert!(parse_group_mappings("just a group").is_err());
    }
}
