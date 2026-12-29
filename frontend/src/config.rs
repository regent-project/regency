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
use crate::schedules::{format_duration, parse_duration};
use crate::ux::Ask;

/// Reload after a command: recorder applies it within a moment.
const RELOAD_AFTER: std::time::Duration = std::time::Duration::from_millis(1200);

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
        ("api", 0) => "No sign-in: everyone is admin",
        ("api", 1) => "Sign-in required",
        ("api", 2) => "+ TLS",
        ("api", _) => "+ TLS 1.3, no password sign-in, 1 h sessions",
        ("agent-gateway", 0) => "Any certificate",
        ("agent-gateway", 1) => "CA-issued or pinned certificates",
        ("agent-gateway", 2) => "+ new hosts approved by an admin",
        ("agent-gateway", _) => "CA-issued certificates only, TLS 1.3",
        ("runner", 0 | 1) => "Any connection to hosts",
        ("runner", 2) => "Host keys verified",
        ("runner", _) => "+ no password authentication",
        ("sourcesync", 0 | 1) => "Any Git URL",
        ("sourcesync", _) => "https:// repositories only",
        _ => "",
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

/// Why the last action failed (a success is only a toast); a dialog above the
/// page shows it itself.
pub(crate) fn message_view(message: RwSignal<Option<(bool, String)>>) -> impl IntoView {
    move || (!crate::ux::dialog_open()).then(|| message_line(message))
}

pub(crate) fn message_line(message: RwSignal<Option<(bool, String)>>) -> impl IntoView {
    move || {
        message
            .get()
            .filter(|(ok, _)| !ok)
            .map(|(_, text)| view! { <p class="error">{text}</p> })
    }
}

// ---------------------------------------------------------------- catalog

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub(crate) doc_id: String,
    pub(crate) item: Value,
}

/// Reads the catalog items of `kind`.
pub(crate) fn load_catalog_with(
    session: Session,
    kind: &'static str,
    into: RwSignal<Vec<Entry>>,
    error: RwSignal<Option<String>>,
) {
    load_catalog_then(session, kind, into, error, || {});
}

/// `load_catalog_with`, then `loaded` once the items are in `into`, even
/// when there are none.
pub(crate) fn load_catalog_then(
    session: Session,
    kind: &'static str,
    into: RwSignal<Vec<Entry>>,
    error: RwSignal<Option<String>>,
    loaded: impl FnOnce() + 'static,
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
                crate::ux::set_if_changed(into, entries);
                let _ = error.try_set(None);
                loaded();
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
    if let Some(item) = item.as_object_mut() {
        item.remove("computed");
    }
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
        .map(|_| "saved".to_string())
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
        .map(|_| "deleted".to_string())
}

/// Waits (10 s at most) until recorder has written `doc_id` (of `kind`, in
/// `source_id`): commands are applied concurrently, so an item naming it
/// sent before could be refused.
pub(crate) async fn wait_for_item(
    session: Session,
    kind: &str,
    source_id: &str,
    doc_id: &str,
) -> bool {
    for _ in 0..20 {
        crate::pages::sleep_ms(500).await;
        let request = api::ListCatalogRequest {
            source_id: source_id.into(),
            r#type: kind.into(),
        };
        let found = client()
            .list_catalog(authed(request, &session.token()))
            .await
            .is_ok_and(|r| r.into_inner().items.iter().any(|i| i.doc_id == doc_id));
        if found {
            return true;
        }
    }
    false
}

/// The source items created from the web client go in: the first
/// API/frontend source, else a new `ui` source.
pub(crate) async fn editable_source(
    session: Session,
    sources: RwSignal<Vec<Entry>>,
) -> Result<String, tonic::Status> {
    let editable = sources.with_untracked(|s| {
        s.iter()
            .find(|e| crate::catalog::holds_edited_items(&e.item))
            .map(|e| str_of(&e.item, "source_id"))
    });
    if let Some(source_id) = editable {
        return Ok(source_id);
    }
    let item = json!({ "type": "source", "source_id": "ui", "kind": "frontend" });
    upsert_item(session, item).await?;
    if wait_for_item(session, "source", "ui", "source:ui").await {
        load_catalog_with(session, "source", sources, RwSignal::new(None));
        Ok("ui".to_string())
    } else {
        Err(tonic::Status::unavailable(
            "source “ui” not created yet: try again in a moment",
        ))
    }
}

// ---------------------------------------------------------------- sources

#[derive(Clone, Default)]
struct SourceForm {
    existing: bool,
    source_id: String,
    kind: String,
    repo: String,
    branch: String,
    path: String,
    /// D48: the repository's Ansible inventory (Git sources).
    ansible_inventory: String,
    poll: String,
    secret: String,
    provider: String,
    /// D50: `schedules/` and `policies/` of the repository.
    schedules: bool,
    policies: bool,
    /// D58: a workload manager's settings (`collector`).
    endpoint: String,
    api_version: String,
    user: String,
    ca_file: String,
    /// The SSH host (regent-sdk host, YAML).
    ssh_host: String,
    name_match: String,
    states: String,
    /// `zone=topology.kubernetes.io/zone`, one per line.
    copy_labels: String,
    cluster_name: String,
    stale_after: String,
}

/// D58: kinds read from a workload manager.
const COLLECTING: [&str; 3] = ["slurm", "pbs", "kubernetes"];

fn collects(kind: &str) -> bool {
    COLLECTING.contains(&kind)
}

impl SourceForm {
    fn from_item(item: &Value) -> Self {
        Self {
            existing: true,
            source_id: str_of(item, "source_id"),
            kind: str_of(item, "kind"),
            repo: str_of(item, "repo"),
            branch: str_of(item, "branch"),
            path: str_of(item, "path"),
            ansible_inventory: str_of(item, "ansible_inventory"),
            poll: if collects(&str_of(item, "kind")) {
                &item["collector"]["poll_interval_sec"]
            } else {
                &item["poll_interval_sec"]
            }
            .as_u64()
            .map(format_duration)
            .unwrap_or_default(),
            secret: str_of(&item["credentials"], "SecRef"),
            provider: str_of(&item["credentials"], "Provider"),
            schedules: item["sync"]["schedules"].as_bool().unwrap_or(false),
            policies: item["sync"]["policies"].as_bool().unwrap_or(false),
            endpoint: str_of(&item["collector"], "endpoint"),
            api_version: str_of(&item["collector"], "api_version"),
            user: str_of(&item["collector"], "user"),
            ca_file: str_of(&item["collector"], "ca_file"),
            ssh_host: item["collector"]
                .get("ssh_host")
                .filter(|h| !h.is_null())
                .and_then(|h| yaml_serde::to_string(h).ok())
                .unwrap_or_default(),
            name_match: str_of(&item["collector"], "match"),
            states: str_of(&item["collector"], "states"),
            copy_labels: item["collector"]["copy_labels"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default(),
            cluster_name: str_of(&item["collector"], "cluster_name"),
            stale_after: item["collector"]["stale_after_sec"]
                .as_u64()
                .map(format_duration)
                .unwrap_or_default(),
        }
    }

    /// D58: the `collector` of a workload-manager source.
    fn collector(&self) -> Result<Value, String> {
        let mut collector = json!({});
        for (key, value) in [
            ("endpoint", &self.endpoint),
            ("api_version", &self.api_version),
            ("user", &self.user),
            ("ca_file", &self.ca_file),
            ("match", &self.name_match),
            ("states", &self.states),
            ("cluster_name", &self.cluster_name),
        ] {
            if !value.trim().is_empty() {
                collector[key] = json!(value.trim());
            }
        }
        if !self.ssh_host.trim().is_empty() {
            collector["ssh_host"] =
                crate::code::tagged_yaml(&self.ssh_host).map_err(|e| format!("SSH host: {e}"))?;
        }
        let mut copy = serde_json::Map::new();
        for line in self
            .copy_labels
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            let (short, from) = line
                .split_once('=')
                .ok_or_else(|| format!("copied label {line:?}: write key=node label"))?;
            copy.insert(short.trim().to_string(), json!(from.trim()));
        }
        if !copy.is_empty() {
            collector["copy_labels"] = Value::Object(copy);
        }
        for (key, value) in [
            ("poll_interval_sec", &self.poll),
            ("stale_after_sec", &self.stale_after),
        ] {
            if !value.trim().is_empty() {
                collector[key] = json!(parse_duration(value)?);
            }
        }
        if self.kind != "kubernetes"
            && self.endpoint.trim().is_empty()
            && self.ssh_host.trim().is_empty()
        {
            return Err(
                "a Slurm or PBS source needs an endpoint (slurmrestd) or an SSH host".into(),
            );
        }
        if self.kind == "kubernetes" && self.endpoint.trim().is_empty() {
            return Err("a Kubernetes source needs its API server URL".into());
        }
        Ok(collector)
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
            for (key, value) in [
                ("branch", &self.branch),
                ("path", &self.path),
                ("ansible_inventory", &self.ansible_inventory),
            ] {
                if !value.trim().is_empty() {
                    item[key] = json!(value.trim());
                }
            }
            if !self.poll.trim().is_empty() {
                item["poll_interval_sec"] = json!(parse_duration(&self.poll)?);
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
        if collects(&self.kind) {
            item["collector"] = self.collector()?;
            if !self.secret.trim().is_empty() {
                let mut reference = json!({ "SecRef": self.secret.trim() });
                if !self.provider.trim().is_empty() {
                    reference["Provider"] = json!(self.provider.trim());
                }
                item["credentials"] = reference;
            }
        }
        Ok(item)
    }
}

/// What a source defines: the catalog's kind, its name, its page.
const ITEMS: [(&str, &str, &str); 4] = [
    ("hostdef", "host", "/hosts"),
    ("desired_state", "desired state", "/states"),
    ("assignment", "assignment", "/assignments"),
    ("runbook", "runbook", "/runbooks"),
];

/// What a source's folded options hold.
fn folded_settings(form: &SourceForm) -> Vec<String> {
    let mut set = Vec::new();
    let mut add = |name: &str, value: &str| {
        if !value.trim().is_empty() {
            set.push(format!("{name} {}", value.trim()));
        }
    };
    if form.kind == "git" {
        add("Ansible inventory", &form.ansible_inventory);
        add("polled every", &form.poll);
        if form.schedules {
            set.push("schedules run as you".to_string());
        }
        return set;
    }
    if form.kind != "pbs" {
        add("CA", &form.ca_file);
    }
    if form.kind == "slurm" {
        add("API", &form.api_version);
    }
    if form.kind == "kubernetes" {
        add(
            "labels",
            &form.copy_labels.lines().collect::<Vec<_>>().join(", "),
        );
    } else if form.states == "flags" {
        add("only", "flags, down and error");
    }
    add("cluster", &form.cluster_name);
    add("read every", &form.poll);
    add("stale after", &form.stale_after);
    set
}

#[component]
pub fn SourcesConfig() -> impl IntoView {
    let session = expect_context::<Session>();
    let sources = RwSignal::new(Vec::<Entry>::new());
    let error = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<(bool, String)>);
    let statuses = RwSignal::new(Vec::<Entry>::new());
    let reload = move || {
        load_catalog_with(session, "source", sources, error);
        load_catalog_with(session, "collector", statuses, error);
    };
    crate::ux::keep_fresh(reload);
    let form = RwSignal::new(None::<SourceForm>);
    crate::links::open_from_url(
        "source",
        "",
        move |id| {
            let found = sources.with(|s| {
                s.iter()
                    .find(|e| str_of(&e.item, "source_id") == id)
                    .map(|e| SourceForm::from_item(&e.item))
            });
            let ok = found.is_some();
            if ok {
                form.set(found);
            }
            ok
        },
        move || form.with(Option::is_some),
        move || form.set(None),
    );
    let filter = RwSignal::new(String::new());
    crate::links::filter_from_url(filter);
    let visible = move || {
        let needle = filter.get();
        sources
            .get()
            .into_iter()
            .filter(|e| {
                let text = ["kind", "repo", "branch", "path"].map(|key| str_of(&e.item, key));
                crate::links::kept(&needle, &str_of(&e.item, "source_id"), &text.join(" "))
            })
            .collect::<Vec<_>>()
    };
    let items = ITEMS.map(|(kind, _, _)| (kind, RwSignal::new(Vec::<Entry>::new())));
    for (kind, list) in items {
        load_catalog_with(session, kind, list, error);
    }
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
                    set_timeout(reload, RELOAD_AFTER);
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
                    .map(|_| "sync started".to_string()),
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
    let more_set = move || form.with(|f| f.as_ref().map(folded_settings).unwrap_or_default());
    view! {
        <crate::ux::PageHead title="Sources">
            <crate::ux::ListFilter filter what="source" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || sources.with(Vec::len)) />
            <button class="primary" on:click=move |_| form.set(Some(SourceForm { kind: "git".into(), branch: "main".into(), ..Default::default() }))>"New source"</button>
        </crate::ux::PageHead>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <Show when=move || form.get().is_some()>
            <crate::ux::Modal message on_close=move |()| form.set(None)
                title=Signal::derive(move || match form.with(|f| f.as_ref().map(|f| (f.existing, f.source_id.clone()))) {
                    Some((true, id)) => format!("Source {id}"),
                    _ => "New source".to_string(),
                })>
            <div class="form">
                <crate::ux::Step n=1 title="Source">
                <div class="step-fields">
                <label>"Source id"
                    <input placeholder="infra" prop:disabled=move || form.with(|f| f.as_ref().is_some_and(|f| f.existing))
                        prop:value=move || form.get().map(|f| f.source_id).unwrap_or_default()
                        on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.source_id = v }); } />
                </label>
                <label>"Kind"
                    <select on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.kind = v }); }>
                        {["git", "api", "frontend", "slurm", "pbs", "kubernetes"].map(|k| view! { <option value=k selected=move || form.get().is_some_and(|f| f.kind == k)>{k}</option> })}
                    </select>
                </label>
                </div>
                </crate::ux::Step>
                <Show when=move || form.get().is_some_and(|f| f.kind == "git")>
                    <crate::ux::Step n=2 title="Repository">
                    <div class="step-fields">
                    {input("Repository", |f| f.repo.clone(), |f, v| f.repo = v, "https://git.example.com/ops/infra.git")}
                    {input("Branch", |f| f.branch.clone(), |f, v| f.branch = v, "main")}
                    {input("Path", |f| f.path.clone(), |f, v| f.path = v, "regency/")}
                    </div>
                    <label title="Whoever can commit there grants rights">
                        <input type="checkbox" prop:checked=move || form.get().is_some_and(|f| f.policies)
                            on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.policies = on }); } />
                        " Policies in policies/"
                    </label>
                    </crate::ux::Step>
                    <crate::ux::Step n=3 title="Access">
                    <div class="step-fields">
                    {input("Credentials (secret)", |f| f.secret.clone(), |f, v| f.secret = v, "git_token")}
                    {input("Secret provider", |f| f.provider.clone(), |f, v| f.provider = v, "files")}
                    </div>
                    </crate::ux::Step>
                    <crate::ux::Folded set=Signal::derive(more_set)>
                    {input("Ansible inventory", |f| f.ansible_inventory.clone(), |f, v| f.ansible_inventory = v, "inventory/")}
                    {input("Poll interval", |f| f.poll.clone(), |f, v| f.poll = v, "5m")}
                    <label title="They run as you: your rights are checked at each run">
                        <input type="checkbox" prop:checked=move || form.get().is_some_and(|f| f.schedules)
                            on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.schedules = on }); } />
                        " Schedules in schedules/ (run as you)"
                    </label>
                    </crate::ux::Folded>
                </Show>
                // D58: workload managers label hosts defined elsewhere
                <Show when=move || form.get().is_some_and(|f| collects(&f.kind))>
                    <crate::ux::Step n=2 title="Cluster">
                    <div class="step-fields">
                    <Show when=move || form.get().is_some_and(|f| f.kind != "pbs")>
                        {input("Endpoint", |f| f.endpoint.clone(), |f, v| f.endpoint = v, "https://slurm.example.org:6820")}
                    </Show>
                    <Show when=move || form.get().is_some_and(|f| f.kind == "slurm")>
                        {input("User", |f| f.user.clone(), |f, v| f.user = v, "regency")}
                    </Show>
                    </div>
                    <Show when=move || form.get().is_some_and(|f| f.kind != "kubernetes")>
                        <crate::code::CodeEditor label="SSH host" rows=5 language="yaml" placeholder="Id: login01\nEndpoint: login01.example.org\nConnection: !Ssh2 ..."
                            title="Runs scontrol show nodes --json, or pbsnodes -a -F json"

                            value=Signal::derive(move || form.get().map(|f| f.ssh_host).unwrap_or_default())
                            on_change=Callback::new(move |v: String| form.update(|f| if let Some(f) = f { f.ssh_host = v })) />
                    </Show>
                    </crate::ux::Step>
                    <crate::ux::Step n=3 title="Access">
                    <div class="step-fields">
                    {input("Token (secret)", |f| f.secret.clone(), |f, v| f.secret = v, "slurm_jwt")}
                    {input("Secret provider", |f| f.provider.clone(), |f, v| f.provider = v, "files")}
                    </div>
                    </crate::ux::Step>
                    <crate::ux::Step n=4 title="Hosts">
                    <label>"Node names"
                        <select on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.name_match = v }); }>
                            <option value="exact" selected=move || form.get().is_some_and(|f| f.name_match != "short")>"Equal to the host id"</option>
                            <option value="short" selected=move || form.get().is_some_and(|f| f.name_match == "short")>"Up to the first dot"</option>
                        </select>
                    </label>
                    </crate::ux::Step>
                    <crate::ux::Folded set=Signal::derive(more_set)>
                    <Show when=move || form.get().is_some_and(|f| f.kind != "pbs")>
                        {input("CA file", |f| f.ca_file.clone(), |f, v| f.ca_file = v, "/etc/regency/slurm-ca.pem")}
                    </Show>
                    <Show when=move || form.get().is_some_and(|f| f.kind == "slurm")>
                        {input("API version", |f| f.api_version.clone(), |f, v| f.api_version = v, "v0.0.41")}
                    </Show>
                    <Show when=move || form.get().is_some_and(|f| f.kind != "kubernetes")>
                        <label>"States"
                            <select on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.states = v }); }>
                                <option value="all" selected=move || form.get().is_some_and(|f| f.states != "flags")>"Every state"</option>
                                <option value="flags" selected=move || form.get().is_some_and(|f| f.states == "flags")>"Only flags, down and error"</option>
                            </select>
                        </label>
                    </Show>
                    <Show when=move || form.get().is_some_and(|f| f.kind == "kubernetes")>
                        <label>"Node labels copied"
                            <textarea rows="3" placeholder="zone=topology.kubernetes.io/zone"
                                prop:value=move || form.get().map(|f| f.copy_labels).unwrap_or_default()
                                on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| if let Some(f) = f { f.copy_labels = v }); }></textarea>
                        </label>
                    </Show>
                    {input("Cluster name", |f| f.cluster_name.clone(), |f, v| f.cluster_name = v, "hpc1")}
                    {input("Read every", |f| f.poll.clone(), |f, v| f.poll = v, "30s")}
                    {input("Stale after", |f| f.stale_after.clone(), |f, v| f.stale_after = v, "2m30s")}
                    </crate::ux::Folded>
                </Show>
                <div class="toolbar">
                    <button class="primary" on:click=move |_| save()>"Save"</button>
                    <button on:click=move |_| form.set(None)>"Cancel"</button>
                </div>
            </div>
            </crate::ux::Modal>
        </Show>
        <table>
            <thead><tr><th>"Source"</th><th>"Kind"</th><th>"Items"</th><th>"Repository"</th><th>"Branch / path"</th><th>"Poll"</th><th>"Last sync"</th><th></th></tr></thead>
            <tbody>
                <For each=visible key=|e| (e.doc_id.clone(), str_of(&e.item, "revision")) let:entry>
                    {
                        let item = entry.item.clone();
                        let source_id = str_of(&item, "source_id");
                        let git = str_of(&item, "kind") == "git";
                        let collecting = collects(&str_of(&item, "kind"));
                        let status_id = format!("collector:{source_id}");
                        let status = move || statuses.with(|s| s.iter().find(|e| e.doc_id == status_id).map(|e| e.item.clone()));
                        let content_id = source_id.clone();
                        let content = move || {
                            let mut views = Vec::new();
                            for ((_, list), (_, what, page)) in items.iter().zip(ITEMS) {
                                let n = list.with(|l| l.iter().filter(|e| str_of(&e.item, "source_id") == content_id).count());
                                if n == 0 {
                                    continue;
                                }
                                let href = if page == "/hosts" {
                                    crate::links::hosts_url(&format!("{{source=\"{content_id}\"}}"))
                                } else {
                                    crate::pages::page_url(page, &[("q", format!("{content_id}/"))])
                                };
                                views.push(view! { <div class="nowrap">{crate::links::link(href, crate::ux::count(n, what))}</div> });
                            }
                            views
                        };
                        let (edit, doc_id, id_refresh, id_delete) = (item.clone(), entry.doc_id.clone(), source_id.clone(), source_id.clone());
                        view! {
                            <tr>
                                <td>{crate::links::source(&source_id)}</td>
                                <td><span class="badge">{str_of(&item, "kind")}</span></td>
                                <td class="small">{content}</td>
                                <td>{Some(str_of(&item, "repo")).filter(|r| !r.is_empty()).map(|r| if r.starts_with("https://") {
                                    view! { <a href=r.clone() target="_blank" rel="noopener"><code>{r.clone()}</code></a> }.into_any()
                                } else {
                                    view! { <code>{r}</code> }.into_any()
                                })}</td>
                                <td>{if collecting {
                                    str_of(&item["collector"], "endpoint")
                                } else {
                                    format!("{} {}", str_of(&item, "branch"), str_of(&item, "path"))
                                }}</td>
                                <td>{if collecting {
                                    format_duration(item["collector"]["poll_interval_sec"].as_u64().unwrap_or(30))
                                } else {
                                    item["poll_interval_sec"]
                                        .as_u64()
                                        .filter(|_| str_of(&item, "kind") == "git")
                                        .map(format_duration)
                                        .unwrap_or_default()
                                }}</td>
                                <td class="muted">{if collecting {
                                    view! { <CollectorStatusCell status=Signal::derive(status) /> }.into_any()
                                } else {
                                    view! { {git.then(|| view! { <GitStatusCell status=Signal::derive(status) /> })} }.into_any()
                                }}</td>
                                <td class="actions"><div class="row-buttons">
                                    {(git || collecting).then(|| view! { <button on:click=move |_| refresh(id_refresh.clone())>{if collecting { "Read now" } else { "Sync now" }}</button> })}
                                    <button on:click=move |_| form.set(Some(SourceForm::from_item(&edit)))>"Edit"</button>
                                    <button class="danger" on:click=move |_| {
                                        let (doc_id, source_id) = (doc_id.clone(), id_delete.clone());
                                        crate::ux::confirm_then(
                                            Ask::danger("Delete this source?", format!("Delete the source {source_id}? Its items stay until removed."), "Delete"),
                                            move || spawn_local(async move {
                                                report(message, session, delete_item(session, doc_id, source_id).await);
                                                set_timeout(reload, RELOAD_AFTER);
                                            }),
                                        );
                                    }>"Delete"</button>
                                </div></td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
        <crate::ux::EmptyList what="source" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || sources.with(Vec::len)) error />
    }
}

/// A Git source's last synchronization, and what went wrong with it.
#[component]
fn GitStatusCell(status: Signal<Option<Value>>) -> impl IntoView {
    move || match status.get() {
        None => view! { <span>"not synced yet"</span> }.into_any(),
        Some(s) => {
            let read_at = s["read_at"].as_i64().unwrap_or(0);
            let error = str_of(&s, "error");
            view! {
                <span>
                    {if read_at > 0 { crate::ux::when(read_at * 1000).into_any() } else { "never synced".into_any() }}
                    {(!error.is_empty()).then(|| view! { <div class="error small">{error}</div> })}
                </span>
            }.into_any()
        }
    }
}

/// D58: a workload-manager source's last read.
#[component]
fn CollectorStatusCell(status: Signal<Option<Value>>) -> impl IntoView {
    move || match status.get() {
        None => view! { <span>"not read yet"</span> }.into_any(),
        Some(s) => {
            let read_at = s["read_at"].as_i64().unwrap_or(0);
            let list = |key: &str| {
                s[key]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default()
            };
            let (unmatched, clashes) = (list("unmatched"), list("clashes"));
            let error = str_of(&s, "error");
            view! {
                <span>
                    {if read_at > 0 { view! { "read " {crate::ux::when(read_at * 1000)} }.into_any() } else { view! { "never read" }.into_any() }}
                    {format!(" · {} nodes, {} matched", s["nodes"].as_u64().unwrap_or(0), s["matched"].as_u64().unwrap_or(0))}
                    {(!unmatched.is_empty()).then(|| view! { <span title=unmatched.clone()>" · unmatched: "{unmatched.chars().take(60).collect::<String>()}</span> })}
                    {(!clashes.is_empty()).then(|| view! { <span class="error" title="Nodes several hosts claim: no labels">" · clashes: "{clashes}</span> })}
                    {(!error.is_empty()).then(|| view! { <div class="error small">{error}</div> })}
                </span>
            }.into_any()
        }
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
        ("unknown", "Gone".into())
    } else if i.restart_pending {
        ("cancelled", "Restarting".into())
    } else if !i.config_error.is_empty() {
        ("error", "Config refused".into())
    } else if i.ready {
        ("compliant", "Ready".into())
    } else {
        ("non_compliant", "Not ready".into())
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
                        "".into()
                    } else {
                        format!(
                            "Changed by {}, {}",
                            crate::team::who(&doc.updated_by),
                            format_ms(doc.updated_at)
                        )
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
                    .map(|_| "saved: instances restart one by one to apply it".to_string()),
            );
        });
    };
    let selected = RwSignal::new(None::<String>);
    crate::links::open_from_url(
        "instance",
        "",
        move |id| {
            let found = instances.with(|list| {
                list.iter()
                    .any(|i| format!("{}/{}", i.summary.service, i.summary.instance) == id)
            });
            if found {
                selected.set(Some(id.to_string()));
            }
            found
        },
        move || selected.with(Option::is_some),
        move || selected.set(None),
    );
    let effective = move || {
        let id = selected.get()?;
        let instance = instances
            .get()
            .into_iter()
            .find(|i| format!("{}/{}", i.summary.service, i.summary.instance) == id)?;
        let mut keys = BTreeMap::new();
        flatten(&instance.status["config"], "", &mut keys);
        let origins = instance.status["origins"].clone();
        Some((keys, origins))
    };

    view! {
        <crate::ux::PageHead title="Services" />
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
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
                                <td>{crate::links::link(crate::links::instance_url(&s.service, &s.instance), s.instance.clone())}</td>
                                <td>{s.version.clone()} <div class="muted">{format!("regent-sdk {}", s.sdk_version)}</div></td>
                                <td>{s.pool.clone()}</td>
                                <td><span class=format!("badge {state}")>{label}</span>
                                    {(!s.config_error.is_empty()).then(|| view! { <div class="error">{s.config_error.clone()}</div> })}</td>
                                <td>{view! { <span title="internal / external">{format!("{} / {}", s.security_internal, s.security_external)}</span> }}</td>
                                <td>{crate::ux::when(s.started_at)}</td>
                                <td>{crate::ux::when(s.last_seen)}</td>
                                <td><button on:click=move |_| selected.set(Some(id.clone()))>"Configuration"</button></td>
                            </tr>
                        }
                    }
                </For>
            </tbody>
        </table>
        <Show when=move || selected.with(Option::is_some)>
        <crate::ux::Modal size="large" on_close=move |()| selected.set(None)
            title=Signal::derive(move || format!("Configuration of {}", selected.get().unwrap_or_default()))>
        {move || effective().map(|(keys, origins)| view! {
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
        })}
        </crate::ux::Modal>
        </Show>
        <h2 title="Overridden by an instance's own file and environment">"Central configuration"</h2>
        <div class="toolbar">
            <select on:change=move |ev| { service.set(event_target_value(&ev)); load_doc(); }>
                {SERVICES.map(|s| view! { <option value=s selected=move || service.get() == s>{s}</option> })}
            </select>
            <Show when=move || service.get() == "runner">
                <crate::picker::PoolSelect every="every pool" value=pool
                    set=move |name: String| { pool.set(name); load_doc(); } />
            </Show>
            <span class="muted">{move || meta.get()}</span>
        </div>
        <crate::code::CodeEditor rows=12 language="toml" placeholder="[scheduler]\ncommand_prefetch = 16"
                            value=text on_change=Callback::new(move |v: String| text.set(v)) />
        <div class="toolbar">
            <button class="primary" on:click=move |_| save_doc()>"Save"</button>
            <button on:click=move |_| load_doc()>"Discard changes"</button>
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
                            "{service}: external level {}, instances restart to apply it",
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
                list.push(format!(
                    "{}/{}: internal level 0 (open) — broker and database without credentials",
                    s.service, s.instance
                ));
            }
            if s.security_internal < 2 && s.security_external >= 2 {
                list.push(format!("{}/{}: external {} but internal {}: broker and database links are not encrypted", s.service, s.instance, s.security_external, s.security_internal));
            }
        }
        list
    };

    view! {
        <crate::ux::PageHead title="Security levels" />
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <For each=warnings key=|w| w.clone() let:warning>
            <p class="warning">{warning}</p>
        </For>
        <table>
            <thead><tr><th>"Service"</th><th>"Instances"</th><th>"Internal"</th><th>"External"</th><th>"Requires"</th></tr></thead>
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
                                <td>{crate::links::link("/config/services".to_string(), service.clone())}</td>
                                <td>{live.len()}</td>
                                <td>{internal.join(", ")}</td>
                                <td>{if surface {
                                    view! {
                                        <select disabled=pinned prop:value=current.to_string() on:change=move |ev| {
                                            let level = event_target_value(&ev).parse::<u32>().unwrap_or(current);
                                            // shows the level in force until the instances restart
                                            event_target::<web_sys::HtmlSelectElement>(&ev).set_value(&current.to_string());
                                            let service = set_service.clone();
                                            crate::ux::confirm_then(
                                                Ask::plain("Change the security level?", format!("{service}: {} → {}. Its instances restart.", level_name(current), level_name(level)), "Change"),
                                                move || set_external(service, level),
                                            );
                                        }>
                                            {(0..=3u32).map(|l| view! { <option value=l.to_string() selected=l == current>{level_name(l)}</option> }).collect::<Vec<_>>()}
                                        </select>
                                    }.into_any()
                                } else {
                                    view! { <span class="muted">"—"</span> }.into_any()
                                }}
                                    {(externals.len() > 1).then(|| view! { <div class="muted small">{format!("instances: {}", externals.iter().map(|l| level_name(*l)).collect::<Vec<_>>().join(", "))}</div> })}
                                    {pinned.then(|| view! { <div class="muted small">"set in a local file"</div> })}</td>
                                <td class="muted">{external_meaning(&service, current)}</td>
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
/// D66 setting (same key and default as `regencylib::model`).
const RUNBOOK_FILES_MAX_BYTES: &str = "runbook_files_max_bytes";
const DEFAULT_RUNBOOK_FILES_MAX_BYTES: u64 = 256 * 1024;

/// Sends each setting (key, JSON value) in turn, until one is refused.
async fn save_settings(
    session: Session,
    message: RwSignal<Option<(bool, String)>>,
    values: impl IntoIterator<Item = (&'static str, String)>,
) {
    for (key, value_json) in values {
        let request = api::SetSettingsRequest {
            command_id: command_id("settings"),
            key: key.into(),
            value_json,
        };
        if let Err(status) = client()
            .set_settings(authed(request, &session.token()))
            .await
        {
            return report(message, session, Err(status));
        }
    }
    report(message, session, Ok("settings saved".to_string()));
}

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
    // D66: files sent with a runbook (KiB)
    let runbook_files_kib = RwSignal::new(String::new());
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
            let bytes = values[RUNBOOK_FILES_MAX_BYTES]
                .as_u64()
                .unwrap_or(DEFAULT_RUNBOOK_FILES_MAX_BYTES);
            let _ = runbook_files_kib.try_set((bytes / 1024).to_string());
        }
    });
    let save = move || {
        let months = retention.get_untracked().trim().to_string();
        let kib = run_log_kib.get_untracked().trim().to_string();
        let url = agent_gateway_url.get_untracked().trim().to_string();
        let repl_kib = repl_output_kib.get_untracked().trim().to_string();
        let files_kib = runbook_files_kib.get_untracked().trim().to_string();
        spawn_local(async move {
            let Some(files_kib) = files_kib
                .parse::<u64>()
                .ok()
                .filter(|kib| (1..=1024).contains(kib))
            else {
                let _ = message.try_set(Some((
                    false,
                    "the limit of a runbook's files must be between 1 and 1024 KiB".into(),
                )));
                return;
            };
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
            let values = [
                ("retention_months", months),
                (RUN_LOG_MAX_BYTES, bytes.to_string()),
                ("agent_gateway_url", Value::String(url).to_string()),
                (
                    REPL_OUTPUT_MAX_BYTES,
                    repl_kib.saturating_mul(1024).to_string(),
                ),
                (RUNBOOK_FILES_MAX_BYTES, (files_kib * 1024).to_string()),
            ];
            save_settings(session, message, values).await;
        });
    };
    view! {
        <crate::ux::PageHead title="Settings" />
        <h2>"Jobs"</h2>
        {message_view(message)}
        <div class="card form fields">
            <label>"Jobs and reports kept (months)"
                <input type="number" min="1" prop:value=move || retention.get() on:input=move |ev| retention.set(event_target_value(&ev)) />
            </label>
            <label>"Log kept per job (KiB, 0 = none)"
                <input type="number" min="0" prop:value=move || run_log_kib.get() on:input=move |ev| run_log_kib.set(event_target_value(&ev)) />
            </label>
            <label>"REPL output kept per host and command (KiB)"
                <input type="number" min="0" prop:value=move || repl_output_kib.get() on:input=move |ev| repl_output_kib.set(event_target_value(&ev)) />
            </label>
            <label title="Scripts and files taken from Git, sent to every host of a run">"Files of a runbook (KiB, at most 1024)"
                <input type="number" min="1" max="1024" prop:value=move || runbook_files_kib.get() on:input=move |ev| runbook_files_kib.set(event_target_value(&ev)) />
            </label>
            <label title="Empty: this address, with the agent gateway's port">"Agent gateway URL"
                <input placeholder="https://regency.example.com:8443" prop:value=move || agent_gateway_url.get() on:input=move |ev| agent_gateway_url.set(event_target_value(&ev)) />
            </label>
            <div class="toolbar"><button class="primary" on:click=move |_| save()>"Save"</button></div>
        </div>
        <AuditSettings />
        <IdentitySettings />
    }
}

/// D44: the audit log's own retention and required tickets.
#[component]
fn AuditSettings() -> impl IntoView {
    let session = expect_context::<Session>();
    let months = RwSignal::new("13".to_string());
    let history = RwSignal::new("25".to_string());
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
            if let Some(m) = values["compliance_history_months"].as_i64() {
                let _ = history.try_set(m.to_string());
            }
            let _ = require_ticket.try_set(values["require_ticket"].as_bool().unwrap_or(false));
        }
    });
    let save = move |_| {
        let months = months.get_untracked().trim().to_string();
        let history = history.get_untracked().trim().to_string();
        let require = require_ticket.get_untracked();
        spawn_local(async move {
            let values = [
                ("audit_retention_months", months),
                ("compliance_history_months", history),
                ("require_ticket", require.to_string()),
            ];
            save_settings(session, message, values).await;
        });
    };
    view! {
        <h2>"Audit"</h2>
        {message_view(message)}
        <div class="card form fields">
            <label>"Audit log kept (months)"
                <input type="number" min="1" prop:value=move || months.get() on:input=move |ev| months.set(event_target_value(&ev)) />
            </label>
            <label>"Compliance history kept (months)"
                <input type="number" min="1" prop:value=move || history.get() on:input=move |ev| history.set(event_target_value(&ev)) />
            </label>
            <label class="check" title="Not for Assess runs and REPL commands">
                <input type="checkbox" prop:checked=move || require_ticket.get()
                    on:change=move |ev| require_ticket.set(event_target_checked(&ev)) />
                " Every change needs a ticket"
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
    let lockout = RwSignal::new("15m".to_string());
    let max_age = RwSignal::new("0".to_string());
    let history = RwSignal::new("0".to_string());
    let mfa_required = RwSignal::new(false);
    let mappings = RwSignal::new(String::new());
    let keep_unmapped = RwSignal::new(true);
    let autosign = RwSignal::new(String::new());
    let rp_id = RwSignal::new(String::new());
    let origins = RwSignal::new(String::new());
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
            if let Some(minutes) = values["login_lockout_minutes"].as_u64() {
                let _ = lockout.try_set(format_duration(minutes * 60));
            }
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
            let _ = rp_id.try_set(
                values["webauthn_rp_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            );
            let _ = origins.try_set(
                values["webauthn_origins"]
                    .as_array()
                    .map(|o| {
                        o.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default(),
            );
        }
    });
    let this_address = move |_| {
        let Some(location) = web_sys::window().map(|w| w.location()) else {
            return;
        };
        if let (Ok(origin), Ok(host)) = (location.origin(), location.hostname()) {
            rp_id.set(host);
            if !origins.get_untracked().lines().any(|l| l.trim() == origin) {
                origins.update(|text| {
                    if !text.trim().is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&origin);
                });
            }
        }
    };
    let save = move || {
        let mut values: Vec<(&'static str, Value)> = Vec::new();
        for (key, signal, what) in [
            (
                "login_lockout_failures",
                lockout_failures,
                "failed sign-ins before lockout",
            ),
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
        match parse_duration(&lockout.get_untracked()) {
            Ok(seconds) => {
                values.push(("login_lockout_minutes", Value::from(seconds.div_ceil(60))));
            }
            Err(e) => {
                message.set(Some((false, e)));
                return;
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
        values.push(("webauthn_rp_id", Value::from(rp_id.get_untracked().trim())));
        values.push(("webauthn_origins", lines_value(&origins.get_untracked())));
        spawn_local(async move {
            let values = values
                .into_iter()
                .map(|(key, value)| (key, value.to_string()));
            save_settings(session, message, values).await;
        });
    };
    view! {
        <h2>"Sign-in and accounts"</h2>
        {message_view(message)}
        <div class="card form fields">
            <label>"Failed sign-ins before lockout (0 = never)"
                <input type="number" min="0" prop:value=move || lockout_failures.get() on:input=move |ev| lockout_failures.set(event_target_value(&ev)) />
            </label>
            <label>"Lockout"
                <input placeholder="15m" prop:value=move || lockout.get() on:input=move |ev| lockout.set(event_target_value(&ev)) />
            </label>
            <label>"Password expires after (days, 0 = never)"
                <input type="number" min="0" prop:value=move || max_age.get() on:input=move |ev| max_age.set(event_target_value(&ev)) />
            </label>
            <label>"Previous passwords refused (0 to 24)"
                <input type="number" min="0" max="24" prop:value=move || history.get() on:input=move |ev| history.set(event_target_value(&ev)) />
            </label>
            <label class="check" title="Local users only: others follow their identity provider">
                <input type="checkbox" prop:checked=move || mfa_required.get() on:change=move |ev| mfa_required.set(event_target_checked(&ev)) />
                " Two-factor authentication required"
            </label>
            <label>"External groups = regency groups"
                <textarea rows="4" placeholder="cn=sre,ou=groups,dc=example,dc=com = admins\nplatform-team = operators, viewers"
                    prop:value=move || mappings.get() on:input=move |ev| mappings.set(event_target_value(&ev))></textarea>
            </label>
            <label class="check">
                <input type="checkbox" prop:checked=move || keep_unmapped.get() on:change=move |ev| keep_unmapped.set(event_target_checked(&ev)) />
                " Keep external groups not listed above"
            </label>
            <label title="Their self-signed certificate is approved at first contact (external security level 0 or 1)">"Hosts trusted at first contact"
                <textarea rows="3" placeholder="lab-*" prop:value=move || autosign.get() on:input=move |ev| autosign.set(event_target_value(&ev))></textarea>
            </label>
            <label title="Changing it makes every registered key unusable. Empty: no security key">"Security keys: domain"
                <input placeholder="regency.example.com" prop:value=move || rp_id.get() on:input=move |ev| rp_id.set(event_target_value(&ev)) />
            </label>
            <label>"Security keys: web addresses"
                <textarea rows="2" placeholder="https://regency.example.com" prop:value=move || origins.get() on:input=move |ev| origins.set(event_target_value(&ev))></textarea>
            </label>
            <div class="toolbar">
                <button class="primary" on:click=move |_| save()>"Save"</button>
                <button title="Fills the security keys' domain and address" on:click=this_address>"Use this address"</button>
            </div>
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

    #[test]
    fn a_folded_source_says_what_is_set() {
        let mut form = SourceForm {
            kind: "git".into(),
            schedules: true,
            policies: true,
            ..Default::default()
        };
        assert_eq!(folded_settings(&form), ["schedules run as you"]);
        form.kind = "slurm".into();
        form.states = "flags".into();
        form.cluster_name = "hpc1".into();
        assert_eq!(
            folded_settings(&form),
            ["only flags, down and error", "cluster hpc1"]
        );
    }
}
