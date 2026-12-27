//! The "Add a host" dialog of the Hosts page (D25): everything needed to
//! manage a host right after installation, by connection type:
//! - hosts reached by runners over SSH or SSHOQ: the runners' public keys
//!   (advertised in their instance status) to authorize on the host, and a
//!   short form creating the host definition with the pool's key (SSHOQ
//!   authenticates with the same key, as SSH3 does);
//! - hosts running regops: an enrollment token for a host id, the agent gateway's
//!   CA certificate and a ready `[Regency]` section (agent gateway URL: the
//!   `agent_gateway_url` setting, else this page's host and the agent gateway's port).

use std::collections::BTreeMap;
use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

use crate::Session;
use crate::client::{api, authed, client, format_ms};
use crate::config::{
    Entry, InstanceView, editable_source, load_catalog_with, load_instances, message_view, report,
    split_list, str_of, upsert_item, wait_for_item,
};
use crate::credentials::{Credential, CredentialEditor, CredentialForm, credentials_of};
use crate::pages::{sleep_ms, spawn_scoped};

/// Where regops keeps the files written by the commands below.
const CA_PATH: &str = "/etc/regops/regency-ca.pem";
const TOKEN_PATH: &str = "/etc/regops/regency-enrollment.token";

/// One SSH identity of a runner pool.
#[derive(Clone, Debug, PartialEq)]
pub struct RunnerKey {
    pub public_key: String,
    /// Private key file on the runners (the host's secret reference).
    pub path: String,
}

/// Runner pools and their SSH identities (live instances only; runners of a
/// pool on several machines each have their own key, at the same path).
pub fn runner_keys(instances: &[InstanceView]) -> BTreeMap<String, Vec<RunnerKey>> {
    let mut pools: BTreeMap<String, Vec<RunnerKey>> = BTreeMap::new();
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
        let keys = pools.entry(pool).or_default();
        let (Some(public_key), Some(path)) = (
            status["advertised"]["ssh_public_key"].as_str(),
            status["config"]["runner"]["ssh_key"].as_str(),
        ) else {
            continue;
        };
        let key = RunnerKey {
            public_key: public_key.to_string(),
            path: path.to_string(),
        };
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    pools
}

/// What regops agents need from the agent gateway.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentGatewayInfo {
    pub port: String,
    pub names: Vec<String>,
    pub ca_cert: Option<String>,
}

pub fn agent_gateway_info(instances: &[InstanceView]) -> Option<AgentGatewayInfo> {
    instances
        .iter()
        .filter(|i| i.summary.service == "agent-gateway" && !i.summary.gone)
        .map(|i| {
            let advertised = &i.status["advertised"];
            AgentGatewayInfo {
                port: str_of(advertised, "port"),
                names: split_list(&str_of(advertised, "server_names")),
                ca_cert: advertised["ca_cert"].as_str().map(str::to_string),
            }
        })
        // prefer an instance that publishes what is needed
        .max_by_key(|e| (e.ca_cert.is_some(), !e.names.is_empty()))
}

/// The agent gateway URL agents use: the setting, else this page's host.
pub fn agent_gateway_url(setting: &str, page_host: &str, port: &str) -> String {
    if !setting.trim().is_empty() {
        return setting.trim().trim_end_matches('/').to_string();
    }
    let host = if page_host.contains(':') {
        format!("[{page_host}]")
    } else {
        page_host.to_string()
    };
    let port = if port.is_empty() { "8443" } else { port };
    format!("https://{host}:{port}")
}

/// The host part of an `https://host[:port]` URL.
fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or_default();
    if let Some(inner) = authority.strip_prefix('[') {
        return inner.split(']').next().unwrap_or_default().to_string();
    }
    authority
        .rsplit_once(':')
        .map_or(authority, |(h, _)| h)
        .to_string()
}

/// regops' `server_name` when the URL's host is not in the certificate: a
/// DNS name the certificate has (`regency` first).
pub fn server_name_for(url: &str, names: &[String]) -> Option<String> {
    let host = url_host(url).to_lowercase();
    if names.is_empty() || names.iter().any(|n| n.to_lowercase() == host) {
        return None;
    }
    let dns = |n: &&String| n.parse::<std::net::IpAddr>().is_err() && *n != "localhost";
    names
        .iter()
        .find(|n| *n == "regency")
        .or_else(|| names.iter().find(dns))
        .cloned()
}

/// A valid host id for regops (it must be a DNS name, like its certificate's).
pub fn valid_host_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 253
        && id.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Shell commands writing the CA and the token for regops.
pub fn regops_commands(ca_cert: &str, token: &str) -> String {
    format!(
        "sudo install -d -m 0755 /etc/regops\n\
         sudo tee {CA_PATH} >/dev/null <<'EOF'\n{ca}\nEOF\n\
         echo '{token}' | sudo tee {TOKEN_PATH} >/dev/null\n\
         sudo chgrp regops {TOKEN_PATH} && sudo chmod 0640 {TOKEN_PATH}\n",
        ca = ca_cert.trim_end(),
    )
}

/// The lines to put in regops' `/etc/regops/config.toml`.
pub fn regops_config(
    url: &str,
    server_name: Option<&str>,
    host_id: &str,
    labels: &BTreeMap<String, String>,
) -> String {
    let mut text = format!(
        "# top-level key: before the first [Section]\n\
         Reporting = \"Regency\"\n\n\
         [Regency]\n\
         endpoint = \"{url}\"\n\
         ca_cert_path = \"{CA_PATH}\"\n"
    );
    if let Some(name) = server_name {
        text.push_str(&format!(
            "# the agent gateway's certificate does not name {}\nserver_name = \"{name}\"\n",
            url_host(url)
        ));
    }
    text.push_str(&format!(
        "host_id = \"{host_id}\"\n\
         tls_mode = \"BuiltInCa\"\n\
         enrollment_token_path = \"{TOKEN_PATH}\"\n"
    ));
    if !labels.is_empty() {
        // keys are `[a-zA-Z_][a-zA-Z0-9_]*`; a JSON string is a TOML string
        let pairs: Vec<String> = labels
            .iter()
            .map(|(k, v)| format!("{k} = {}", Value::from(v.as_str())))
            .collect();
        text.push_str(&format!("labels = {{ {} }}\n", pairs.join(", ")));
    }
    text
}

/// The SSH / SSHOQ host form.
#[derive(Clone, Debug, Default)]
pub struct SshHostForm {
    pub host_id: String,
    pub address: String,
    pub user: String,
    pub pool: String,
    /// The labels field's text (`{env="prod"}`).
    pub labels: String,
    /// SSH only: host key fingerprints.
    pub fingerprints: String,
    /// SSHOQ instead of SSH.
    pub sshoq: bool,
    /// SSHOQ only: URL path of the server (empty = regent-sdk's default).
    pub path: String,
    /// SSHOQ only: server certificate check, `system` (system roots),
    /// `known_hosts` (+ the pinned certificates of `known_hosts`) or
    /// `insecure` (refused by runners from security level 2).
    pub tls: String,
    pub known_hosts: String,
    /// D33: checked by Ansible (SSH only) instead of Regent.
    pub ansible: bool,
    pub auth: Auth,
    /// D61: the credential picked (`Auth::Credential`), `{source_id}/{name}`.
    pub credential: String,
    /// `key=value, ...`
    pub vars: String,
    /// Editing: the connection is kept as stored (`Way::Kept`: localhost,
    /// none), only the address and the rest change.
    pub keep_connection: bool,
    /// Editing: the definition as stored, whose other fields (host lock,
    /// vars of other types, …) are kept.
    pub base: Option<Value>,
    /// Editing: the stored authentication (`Auth::Stored`).
    pub stored_auth: Option<Value>,
    /// Editing: a stored host key other than fingerprints (kept unless
    /// fingerprints are given).
    pub host_key: Option<Value>,
}

/// The method to switch to when what is known of the pool's key changes:
/// credentials when no runner publishes one, the runners' key again once one
/// does, unless the user picked the method (`fell_back` false).
fn method_change(auth: Auth, fell_back: bool, instances_read: bool, has_key: bool) -> Option<Auth> {
    match auth {
        Auth::RunnerKey if instances_read && !has_key => Some(Auth::Credential),
        Auth::Credential if fell_back && has_key => Some(Auth::RunnerKey),
        Auth::RunnerKey | Auth::Credential | Auth::Stored => None,
    }
}

/// How the runners log in to the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Auth {
    /// The pool's generated key (D25).
    #[default]
    RunnerKey,
    /// D61: a credential of the catalog.
    Credential,
    /// Editing: the authentication saved with the definition.
    Stored,
}

/// What a stored authentication method (regent-sdk's serde form) uses.
pub fn auth_summary(method: &Value) -> String {
    let secret = |r: &Value| {
        let sec_ref = str_of(r, "SecRef");
        match r["Provider"].as_str() {
            Some(provider) => format!("{sec_ref} ({provider})"),
            None => sec_ref,
        }
    };
    if let Some(key) = method.get("Key") {
        format!(
            "key {} for user {}",
            secret(&key["Key"]),
            str_of(key, "Username")
        )
    } else if let Some(r) = method.get("UsernamePassword") {
        format!("user and password from {}", secret(r))
    } else if let Some(r) = method.get("BearerToken") {
        format!("token {}", secret(r))
    } else {
        method.to_string()
    }
}

/// What the dialog edits: a definition of `source_id` (`item`), or a new
/// one of `host_id` there.
#[derive(Clone, Debug)]
pub struct HostTarget {
    pub source_id: String,
    pub host_id: String,
    pub item: Option<Value>,
}

impl SshHostForm {
    /// The form of a stored definition, and its connection type.
    fn from_item(item: &Value) -> (Self, Way) {
        let builder = &item["builder"];
        let connection = &builder["Connection"];
        let (way, auth) = match (connection.get("Ssh2"), connection.get("Sshoq")) {
            (Some(auth), _) => (Way::Ssh, auth.clone()),
            (None, Some(auth)) => (Way::Sshoq, auth.clone()),
            (None, None) => (Way::Kept, Value::Null),
        };
        let endpoint = str_of(builder, "Endpoint");
        let port = if way == Way::Sshoq { ":443" } else { ":22" };
        let address = match endpoint.strip_suffix(port) {
            _ if way == Way::Kept => endpoint.clone(),
            Some(rest) if rest.starts_with('[') && rest.ends_with(']') => {
                rest[1..rest.len() - 1].to_string()
            }
            Some(rest) if !rest.contains(':') => rest.to_string(),
            _ => endpoint.clone(),
        };
        let method = &auth["AuthMethod"];
        let credential = str_of(item, "credential");
        let (auth_kind, stored_auth) = if !credential.is_empty() {
            (Auth::Credential, None)
        } else if method.is_null() {
            (Auth::default(), None)
        } else {
            (Auth::Stored, Some(method.clone()))
        };
        let (fingerprints, host_key) = match auth["HostKey"].get("Fingerprints") {
            Some(list) => (
                list.as_array()
                    .map(|l| {
                        l.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default(),
                None,
            ),
            None if !auth["HostKey"].is_null() => (String::new(), Some(auth["HostKey"].clone())),
            None => (String::new(), None),
        };
        let (tls, known_hosts) = match &auth["TlsConfig"] {
            Value::String(s) if s == "Insecure" => ("insecure", String::new()),
            other => match other.get("KnownHostsFile") {
                Some(file) => ("known_hosts", file.as_str().unwrap_or_default().to_string()),
                None => ("system", String::new()),
            },
        };
        let labels = item["labels"]
            .as_object()
            .filter(|m| !m.is_empty())
            .map(|m| {
                let drafts: Vec<_> = m
                    .iter()
                    .map(|(key, value)| crate::labelpicker::Draft {
                        key: key.clone(),
                        op: "=".into(),
                        value: value.as_str().unwrap_or_default().to_string(),
                    })
                    .collect();
                crate::labelpicker::text_of(&drafts)
            })
            .unwrap_or_default();
        let pool = str_of(item, "pool");
        let form = Self {
            host_id: str_of(item, "host_id"),
            address,
            user: str_of(&method["Key"], "Username"),
            pool: if pool.is_empty() {
                "default".into()
            } else {
                pool
            },
            labels,
            fingerprints,
            sshoq: way == Way::Sshoq,
            path: str_of(&auth, "Path"),
            tls: tls.into(),
            known_hosts,
            ansible: item["engine"].as_str() == Some("Ansible"),
            auth: auth_kind,
            credential,
            vars: crate::hostdefs::pairs_text(&builder["HostVars"]),
            keep_connection: way == Way::Kept,
            base: Some(item.clone()),
            stored_auth,
            host_key,
        };
        (form, way)
    }

    /// The host definition (catalog item of `source_id`); `runner_key`: the
    /// path of the pool's key on the runners (`Auth::RunnerKey`);
    /// `credential`: the one picked (`Auth::Credential`), whose
    /// authentication is stored with it (api resolves it again at each task).
    pub fn to_item(
        &self,
        source_id: &str,
        runner_key: Option<&str>,
        credential: Option<&Credential>,
    ) -> Result<Value, String> {
        let host_id = self.host_id.trim();
        if host_id.is_empty() || host_id.contains(['/', ':']) {
            return Err("host id: required, without '/' or ':'".into());
        }
        let address = self.address.trim();
        if address.is_empty() {
            return Err("address: the host's name or IP address".into());
        }
        // a port is added unless given (IPv6 addresses go in brackets)
        let port = if self.sshoq { 443 } else { 22 };
        let endpoint = if address.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{address}]:{port}")
        } else if address.starts_with('[') || address.contains(':') {
            address.to_string()
        } else {
            format!("{address}:{port}")
        };
        let base = self.base.clone().unwrap_or_else(|| json!({}));
        let method = match self.auth {
            _ if self.keep_connection => Value::Null,
            Auth::Stored => self
                .stored_auth
                .clone()
                .ok_or("authentication: pick a method")?,
            Auth::RunnerKey => {
                let user = self.user.trim();
                if user.is_empty() {
                    return Err("user: the account the runner logs in as".into());
                }
                let path = runner_key.ok_or("no runner of this pool has published its key")?;
                json!({ "Key": { "Username": user, "Key": { "SecRef": path, "Provider": "files" } } })
            }
            Auth::Credential => credential
                .ok_or("credential: pick one (or create it)")?
                .auth_method(self.sshoq)?,
        };
        let mut auth = json!({ "AuthMethod": method });
        let method = if self.keep_connection {
            base["builder"]["Connection"].clone()
        } else if self.sshoq {
            let path = self.path.trim();
            if !path.is_empty() {
                if !path.starts_with('/') {
                    return Err("URL path: starts with / (e.g. /sshoq-server)".into());
                }
                auth["Path"] = json!(path);
            }
            match self.tls.as_str() {
                "" | "system" => {}
                "insecure" => auth["TlsConfig"] = json!("Insecure"),
                "known_hosts" => {
                    let file = self.known_hosts.trim();
                    if file.is_empty() {
                        return Err("known_hosts file: its path on the runners".into());
                    }
                    auth["TlsConfig"] = json!({ "KnownHostsFile": file });
                }
                other => return Err(format!("unknown certificate check `{other}`")),
            }
            json!({ "Sshoq": auth })
        } else {
            let fingerprints = split_list(&self.fingerprints);
            if let Some(bad) = fingerprints.iter().find(|f| !f.starts_with("SHA256:")) {
                return Err(format!("host key `{bad}`: write SHA256:… (ssh-keygen -lf)"));
            }
            if !fingerprints.is_empty() {
                auth["HostKey"] = json!({ "Fingerprints": fingerprints });
            } else if let Some(host_key) = &self.host_key {
                auth["HostKey"] = host_key.clone();
            }
            json!({ "Ssh2": auth })
        };
        let labels = crate::selectorinput::labels_of_text(&self.labels)?;
        let stored_vars = &base["builder"]["HostVars"];
        let vars = if self.base.is_some() && self.vars == crate::hostdefs::pairs_text(stored_vars) {
            stored_vars.clone()
        } else {
            let vars =
                crate::config::parse_pairs(&self.vars).map_err(|e| format!("host vars: {e}"))?;
            if vars.is_empty() {
                Value::Null
            } else {
                Value::Object(vars)
            }
        };
        let mut item = base.clone();
        let mut builder = base["builder"].clone();
        if !builder.is_object() {
            builder = json!({});
        }
        builder["Id"] = json!(host_id);
        builder["Endpoint"] = json!(if self.keep_connection {
            address.to_string()
        } else {
            endpoint
        });
        builder["Connection"] = method;
        match (vars.is_null(), builder.as_object_mut()) {
            (true, Some(map)) => {
                map.remove("HostVars");
            }
            _ => builder["HostVars"] = vars,
        }
        if !item.is_object() {
            item = json!({});
        }
        item["type"] = json!("hostdef");
        item["source_id"] = json!(source_id);
        item["host_id"] = json!(host_id);
        item["builder"] = builder;
        item["labels"] = json!(labels);
        if let Some(map) = item.as_object_mut() {
            map.remove("pool");
            map.remove("engine");
            map.remove("credential");
        }
        if !self.pool.is_empty() && self.pool != "default" {
            item["pool"] = json!(self.pool);
        }
        if self.ansible && !self.sshoq {
            item["engine"] = json!("Ansible");
        }
        if let (Auth::Credential, Some(credential), false) =
            (self.auth, credential, self.keep_connection)
        {
            item["credential"] = json!(credential.reference());
        }
        Ok(item)
    }
}

/// A block of text to paste somewhere, with a Copy button.
pub(crate) fn snippet(text: String, language: &'static str) -> impl IntoView {
    let copied = RwSignal::new(false);
    let to_copy = text.clone();
    view! {
        <div class="snippet">
            <button class="copy" on:click=move |_| {
                crate::ux::copy_text(&to_copy);
                copied.set(true);
                set_timeout(move || { let _ = copied.try_set(false); }, Duration::from_secs(2));
            }>{move || if copied.get() { "Copied" } else { "Copy" }}</button>
            <crate::code::CodeView text language />
        </div>
    }
}

/// The dialog's first choice: how the host is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Ssh,
    Sshoq,
    Regops,
    /// Editing a definition whose connection is neither SSH nor SSHOQ
    /// (localhost, none): kept as is.
    Kept,
}

impl Way {
    const ALL: [Way; 3] = [Way::Ssh, Way::Sshoq, Way::Regops];

    fn title(self) -> &'static str {
        match self {
            Way::Ssh => "SSH",
            Way::Sshoq => "SSHOQ",
            Way::Regops => "Regops agent",
            Way::Kept => "As defined",
        }
    }
}

/// "Add a host" (D25), opened from the Hosts page: what is common first
/// (engine, runner pool, labels), then the connection type and the fields
/// that type needs, step by step. With `edit`, the same dialog edits a
/// host definition (or adds one of that host in another source).
#[component]
pub fn AddHostDialog(
    on_close: Callback<()>,
    #[prop(optional)] edit: Option<HostTarget>,
    #[prop(optional)] on_saved: Option<Callback<()>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let (initial, initial_way) = match &edit {
        Some(HostTarget {
            source_id: _,
            host_id: _,
            item: Some(item),
        }) => SshHostForm::from_item(item),
        Some(HostTarget {
            source_id: _,
            host_id,
            item: None,
        }) => (
            SshHostForm {
                host_id: host_id.clone(),
                pool: "default".into(),
                ..Default::default()
            },
            Way::Ssh,
        ),
        None => (
            SshHostForm {
                pool: "default".into(),
                ..Default::default()
            },
            Way::Ssh,
        ),
    };
    let editing = edit.is_some();
    let fixed_source = StoredValue::new(edit.as_ref().map(|t| t.source_id.clone()));
    let title = match &edit {
        Some(HostTarget {
            source_id,
            host_id,
            item: Some(_),
        }) => format!("Edit {host_id} (source {source_id})"),
        Some(HostTarget {
            source_id,
            host_id,
            item: None,
        }) => format!("Define {host_id} in source {source_id}"),
        None => "Add host".to_string(),
    };
    let kept_connection = (initial_way == Way::Kept).then(|| {
        let connection = initial
            .base
            .as_ref()
            .map(|b| b["builder"]["Connection"].clone())
            .unwrap_or_default();
        let name = match connection
            .as_object()
            .and_then(|m| m.keys().next().cloned())
        {
            Some(kind) => kind,
            None => "No connection".to_string(),
        };
        (name, connection)
    });
    let way = RwSignal::new(initial_way);
    let instances = RwSignal::new(Vec::<InstanceView>::new());
    let sources = RwSignal::new(Vec::<Entry>::new());
    let error = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<(bool, String)>);
    let setting_url = RwSignal::new(String::new());
    load_instances(session, instances, error);
    load_catalog_with(session, "source", sources, error);
    // instances publish their status every 30 s (the first one may be lost
    // on a brand-new broker): follow them while the dialog is open, so a
    // runner or agent gateway started meanwhile shows up by itself
    spawn_scoped(async move {
        loop {
            sleep_ms(10_000).await;
            load_instances(session, instances, error);
        }
    });
    spawn_scoped(async move {
        if let Ok(response) = client()
            .get_settings(authed(api::GetSettingsRequest {}, &session.token()))
            .await
        {
            let values: Value =
                serde_json::from_str(&response.into_inner().settings_json).unwrap_or_default();
            let _ = setting_url.try_set(str_of(&values, "agent_gateway_url"));
        }
    });
    // the known hosts' labels, suggested in the labels field
    let feeds = expect_context::<crate::feeds::Feeds>();
    let known_labels = Signal::derive(move || {
        feeds.hosts.with(|hosts| {
            hosts
                .values()
                .map(|h| (h.host_id.clone(), crate::pages::labels_of(h, None)))
                .collect::<Vec<_>>()
        })
    });

    let pools = Memo::new(move |_| instances.with(|i| runner_keys(i)));
    let endpoint = Memo::new(move |_| instances.with(|i| agent_gateway_info(i)));
    let page_host = web_sys::window()
        .and_then(|w| w.location().hostname().ok())
        .unwrap_or_else(|| "localhost".into());
    let url = Memo::new(move |_| {
        let port = endpoint.with(|e| e.as_ref().map(|e| e.port.clone()).unwrap_or_default());
        agent_gateway_url(&setting_url.get(), &page_host, &port)
    });
    let server_name = Memo::new(move |_| {
        endpoint.with(|e| {
            e.as_ref()
                .and_then(|e| server_name_for(&url.get(), &e.names))
        })
    });

    let form = RwSignal::new(initial);
    let pool_names = Memo::new(move |_| -> Vec<String> {
        pools
            .get()
            .into_iter()
            .filter(|(_, keys)| !keys.is_empty())
            .map(|(pool, _)| pool)
            .collect()
    });
    // the pool shown is the pool used: the first one when `default` has no
    // runner
    Effect::new(move |_| {
        let names = pool_names.get();
        if !editing && !names.is_empty() && form.with_untracked(|f| !names.contains(&f.pool)) {
            form.update(|f| f.pool = names[0].clone());
        }
    });
    let pool_keys = Memo::new(move |_| {
        let pool = form.with(|f| f.pool.clone());
        pools.with(|p| p.get(&pool).cloned().unwrap_or_default())
    });
    let labels = Memo::new(move |_| form.with(|f| crate::selectorinput::labels_of_text(&f.labels)));
    // D61: the catalog's credentials, the one picked, the inline editor
    let credential_entries = RwSignal::new(Vec::<Entry>::new());
    load_catalog_with(session, "credential", credential_entries, error);
    let credentials = Memo::new(move |_| credential_entries.with(|c| credentials_of(c)));
    let picked = Memo::new(move |_| {
        let reference = form.with(|f| f.credential.clone());
        credentials.with(|list| list.iter().find(|c| c.reference() == reference).cloned())
    });
    let creating = RwSignal::new(false);
    // a stored key that is the pool's own key reads as "Runners' key"
    Effect::new(move |_| {
        let paths: Vec<String> = pool_keys.with(|k| k.iter().map(|k| k.path.clone()).collect());
        let runner_key = form.with_untracked(|f| {
            f.auth == Auth::Stored
                && f.stored_auth.as_ref().is_some_and(|m| {
                    m["Key"]["Key"]["Provider"].as_str() == Some("files")
                        && m["Key"]["Key"]["SecRef"]
                            .as_str()
                            .is_some_and(|p| paths.iter().any(|k| k == p))
                })
        });
        if runner_key {
            form.update(|f| f.auth = Auth::RunnerKey);
        }
    });
    // regency itself always has instances: an empty list is not read yet
    let instances_read = Memo::new(move |_| !instances.with(Vec::is_empty));
    let fell_back = StoredValue::new(false);
    Effect::new(move |_| {
        let has_key = !pool_keys.with(Vec::is_empty);
        let auth = form.with_untracked(|f| f.auth);
        if let Some(auth) =
            method_change(auth, fell_back.get_value(), instances_read.get(), has_key)
        {
            fell_back.set_value(auth == Auth::Credential);
            form.update(|f| f.auth = auth);
        }
    });

    // ---- SSH / SSHOQ hosts
    let created = RwSignal::new(None::<String>);
    let add_ssh = move || {
        let mut host = form.get_untracked();
        host.sshoq = way.get_untracked() == Way::Sshoq;
        host.keep_connection = way.get_untracked() == Way::Kept;
        let key_path = pool_keys.with_untracked(|k| k.first().map(|k| k.path.clone()));
        let credential = picked.get_untracked();
        let fixed_source = fixed_source.get_value();
        // checked before the source may be created
        if let Err(e) = host.to_item(
            fixed_source.as_deref().unwrap_or("ui"),
            key_path.as_deref(),
            credential.as_ref(),
        ) {
            message.set(Some((false, e)));
            return;
        }
        spawn_local(async move {
            let source_id = match fixed_source {
                Some(id) => id,
                None => match editable_source(session, sources).await {
                    Ok(id) => id,
                    Err(status) => return report(message, session, Err(status)),
                },
            };
            match host.to_item(&source_id, key_path.as_deref(), credential.as_ref()) {
                Err(e) => {
                    let _ = message.try_set(Some((false, e)));
                }
                Ok(item) => {
                    let result = upsert_item(session, item).await;
                    if result.is_ok() && editing {
                        if let Some(saved) = on_saved {
                            saved.run(());
                        }
                        return on_close.run(());
                    }
                    if result.is_ok() {
                        if let Some(saved) = on_saved {
                            let doc_id = format!("hostdef:{source_id}:{}", host.host_id.trim());
                            spawn_local(async move {
                                wait_for_item(session, "hostdef", &source_id, &doc_id).await;
                                saved.try_run(());
                            });
                        }
                        let _ = created.try_set(Some(host.host_id.trim().to_string()));
                        let _ = form.try_update(|f| {
                            f.host_id.clear();
                            f.address.clear();
                            f.fingerprints.clear();
                        });
                    }
                    report(message, session, result);
                }
            }
        });
    };

    // ---- regops hosts
    let ttl_hours = RwSignal::new("24".to_string());
    // (host id, token, expires at ms, labels)
    let token = RwSignal::new(None::<(String, String, i64, BTreeMap<String, String>)>);
    let issue = move || {
        let host_id = form.with_untracked(|f| f.host_id.trim().to_lowercase());
        if !valid_host_id(&host_id) {
            message.set(Some((false, "host id: a DNS name (letters, digits, '-', '.'); by default regops uses the machine's hostname".into())));
            return;
        }
        let Ok(hours) = ttl_hours.get_untracked().trim().parse::<u32>() else {
            message.set(Some((
                false,
                "validity: a number of hours (1 to 168)".into(),
            )));
            return;
        };
        let own = match labels.get_untracked() {
            Ok(own) => own,
            Err(e) => return message.set(Some((false, e))),
        };
        spawn_local(async move {
            let request = api::IssueEnrollmentTokenRequest {
                host_id: host_id.clone(),
                ttl_sec: hours.clamp(1, 168) * 3600,
            };
            match client()
                .issue_enrollment_token(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let response = response.into_inner();
                    let _ = token.try_set(Some((
                        host_id,
                        response.token,
                        response.expires_at * 1000,
                        own,
                    )));
                    let _ = message.try_set(None);
                }
                Err(status) => report(message, session, Err(status)),
            }
        });
    };
    let ca_cert = move || endpoint.with(|e| e.as_ref().and_then(|e| e.ca_cert.clone()));

    let input = move |label: &'static str,
                      get: fn(&SshHostForm) -> String,
                      set: fn(&mut SshHostForm, String),
                      hint: &'static str| {
        view! {
            <label>{label}
                <input prop:value=move || get(&form.get()) placeholder=hint
                    on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| set(f, v)); } />
            </label>
        }
    };
    let regops = move || way.get() == Way::Regops;
    let ansible = move || form.with(|f| f.ansible);

    crate::ux::dialog_layer(on_close);
    view! {
        <div class="overlay" on:click=move |_| on_close.run(())>
        <div class="dialog wide add-host" on:click=|ev| ev.stop_propagation()>
        <div class="dialog-head">
            <h2>{title}</h2>
        </div>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        {move || created.get().map(|host| view! {
            <p class="notice">"Added: " {crate::links::host(&host)}</p>
        })}

        <div class="add-host-common">
            <label>"Engine"
                <select disabled=regops
                    title=move || if regops() { "Set by its repository" } else { "" }
                    on:change=move |ev| {
                        let ansible = event_target_value(&ev) == "ansible";
                        form.update(|f| f.ansible = ansible);
                        // Ansible connects with its own SSH
                        if ansible && way.get_untracked() == Way::Sshoq {
                            way.set(Way::Ssh);
                        }
                    }>
                    <option value="embedded" selected=move || !ansible()>"Regent"</option>
                    <option value="ansible" selected=ansible>"Ansible"</option>
                </select>
            </label>
            <label>"Runner pool"
                <select disabled=move || regops() || (!editing && pool_names.with(Vec::is_empty))
                    on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| f.pool = v); }>
                    {move || {
                        let mut names = pool_names.get();
                        let current = form.with(|f| f.pool.clone());
                        if editing && !names.contains(&current) {
                            names.push(current);
                        }
                        if names.is_empty() {
                            return view! { <option>"no runner yet"</option> }.into_any();
                        }
                        names.into_iter().map(|pool| {
                            let selected = form.with_untracked(|f| f.pool == pool);
                            view! { <option value=pool.clone() selected=selected>{pool.clone()}</option> }
                        }).collect_view().into_any()
                    }}
                </select>
            </label>
            <div class="labels-field">
                <span class="field-label">"Labels"</span>
                <crate::selectorinput::SelectorInput labels=true
                    selector=Signal::derive(move || form.with(|f| f.labels.clone()))
                    set_selector=Callback::new(move |text: String| form.update(|f| f.labels = text))
                    hosts=known_labels />
            </div>
        </div>

        <section class="step">
            <h3><span class="step-n">"1"</span>"Connection type"</h3>
            <div class="choice-cards" role="radiogroup">
                {Way::ALL.into_iter()
                    .filter(|w| !(editing && *w == Way::Regops))
                    .chain(kept_connection.is_some().then_some(Way::Kept))
                    .map(|w| {
                    let kept_name = kept_connection.as_ref().map(|(name, _)| name.clone());
                    let unavailable = move || w == Way::Sshoq && ansible();
                    view! {
                        <button type="button" role="radio" class="choice-card"
                            class:active=move || way.get() == w
                            aria-checked=move || (way.get() == w).to_string()
                            disabled=unavailable
                            title=move || if unavailable() { "Ansible connects over SSH" } else { "" }
                            on:click=move |_| {
                                way.set(w);
                                message.set(None);
                                // a token credential is for SSHOQ hosts
                                if w != Way::Sshoq && picked.with_untracked(|c| c.as_ref().is_some_and(|c| !c.fits(false))) {
                                    form.update(|f| f.credential.clear());
                                }
                            }>
                            <b>{if w == Way::Kept { kept_name.unwrap_or_default() } else { w.title().to_string() }}</b>
                        </button>
                    }
                }).collect_view()}
            </div>
        </section>

        <section class="step">
            <h3><span class="step-n">"2"</span>"Host"</h3>
            <div class="step-fields">
                <label>"Host id"
                    <input prop:value=move || form.get().host_id placeholder="web-01" disabled=editing
                        on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| f.host_id = v); } />
                </label>
                <Show when=move || !regops()>
                    <label>"Address"
                        <input prop:value=move || form.get().address
                            placeholder=move || match way.get() { Way::Sshoq => "web-01.example.com (:443)", Way::Kept => "localhost", _ => "10.0.0.5 (:22)" }
                            on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| f.address = v); } />
                    </label>
                </Show>
                <Show when=move || !regops()>
                    {input("Host vars (optional)", |f| f.vars.clone(), |f, v| f.vars = v, "key=value, ...")}
                </Show>
                <Show when=move || way.get() == Way::Ssh>
                    <label title="Empty: any host key is accepted">"Host key fingerprints (optional)"
                        <input prop:value=move || form.get().fingerprints placeholder="SHA256:…, from ssh-keygen -lf"
                            on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| f.fingerprints = v); } />
                    </label>
                </Show>
                <Show when=move || way.get() == Way::Sshoq>
                    {input("URL path (optional)", |f| f.path.clone(), |f, v| f.path = v, "/sshoq-server")}
                    <label>"Server certificate"
                        <select on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| f.tls = v); }>
                            <option value="system" selected=move || form.with(|f| f.tls.is_empty() || f.tls == "system")>"Checked against the system CAs"</option>
                            <option value="known_hosts" selected=move || form.with(|f| f.tls == "known_hosts")>"Pinned in a known_hosts file"</option>
                            <option value="insecure" selected=move || form.with(|f| f.tls == "insecure")>"Not verified"</option>
                        </select>
                    </label>
                    <Show when=move || form.with(|f| f.tls == "known_hosts")>
                        {input("known_hosts file (on the runners)", |f| f.known_hosts.clone(), |f, v| f.known_hosts = v, "/etc/regency/sshoq_known_hosts")}
                    </Show>
                </Show>
                {move || (way.get() == Way::Ssh).then(|| form.with(|f| f.host_key.clone())).flatten().map(|key| view! {
                    <p class="muted small">"Stored host key " <code>{key.to_string()}</code> ""</p>
                })}
                {kept_connection.clone().map(|(_, connection)| view! {
                    <Show when=move || way.get() == Way::Kept>
                        <p class="muted small">"Connection " <code>{connection.to_string()}</code></p>
                    </Show>
                })}
                <Show when=regops>
                    <p>
                        {move || match endpoint.get() {
                            None => view! { <span class="muted">"No agent gateway"</span> }.into_any(),
                            Some(_) => view! { <span>"Agent gateway " <code>{move || url.get()}</code></span> }.into_any(),
                        }}
                        " · "
                        <a href="https://github.com/regent-project/regops/releases" target="_blank">"regops releases"</a>
                    </p>
                </Show>
            </div>
        </section>

        <Show when=move || matches!(way.get(), Way::Ssh | Way::Sshoq)>
            <section class="step">
                <h3><span class="step-n">"3"</span>"Authentication"</h3>
                <div class="step-fields">
                    <label>"Method"
                        <select on:change=move |ev| {
                            let auth = match event_target_value(&ev).as_str() {
                                "credential" => Auth::Credential,
                                "stored" => Auth::Stored,
                                _ => Auth::RunnerKey,
                            };
                            fell_back.set_value(false);
                            form.update(|f| f.auth = auth);
                        }>
                            <Show when=move || form.with(|f| f.stored_auth.is_some())>
                                <option value="stored" selected=move || form.with(|f| f.auth == Auth::Stored)>"As stored"</option>
                            </Show>
                            <option value="runner_key" disabled=move || pool_keys.with(Vec::is_empty)
                                selected=move || form.with(|f| f.auth == Auth::RunnerKey)>
                                {move || if instances_read.get() && pool_keys.with(Vec::is_empty) { "Runners' key (none published)" } else { "Runners' key" }}
                            </option>
                            <option value="credential" selected=move || form.with(|f| f.auth == Auth::Credential)>"Credential"</option>
                        </select>
                    </label>
                    <Show when=move || form.with(|f| f.auth == Auth::RunnerKey)>
                        {input("User", |f| f.user.clone(), |f, v| f.user = v, "ops")}
                    </Show>
                    <Show when=move || form.with(|f| f.auth == Auth::Credential)>
                        <label>"Credential"
                            <select on:change=move |ev| {
                                let v = event_target_value(&ev);
                                fell_back.set_value(false);
                                if v == "+new" {
                                    creating.set(true);
                                } else {
                                    creating.set(false);
                                    form.update(|f| f.credential = v);
                                }
                            }>
                                <option value="" selected=move || picked.with(Option::is_none) && !creating.get()>"— pick one —"</option>
                                {move || {
                                    let sshoq = way.get() == Way::Sshoq;
                                    credentials.get().into_iter().filter(|c| c.fits(sshoq)).map(|c| {
                                        let reference = c.reference();
                                        let text = if c.username.is_empty() {
                                            format!("{} ({})", c.name, crate::credentials::kind_title(&c.kind))
                                        } else {
                                            format!("{} ({}, {})", c.name, crate::credentials::kind_title(&c.kind), c.username)
                                        };
                                        let current = reference.clone();
                                        view! { <option value=reference selected=move || !creating.get() && form.with(|f| f.credential == current)>{text}</option> }
                                    }).collect_view()
                                }}
                                <option value="+new" selected=move || creating.get()>"+ New credential…"</option>
                            </select>
                        </label>
                    </Show>
                </div>
                {move || match form.with(|f| f.auth) {
                    Auth::Stored => view! {
                        <p class="muted small">{form.with(|f| f.stored_auth.as_ref().map(auth_summary).unwrap_or_default())}</p>
                    }.into_any(),
                    Auth::RunnerKey if pool_keys.with(Vec::is_empty) => view! {
                        <p class="muted small">"Loading the runners' key…"</p>
                    }.into_any(),
                    Auth::RunnerKey => {
                        let keys = pool_keys.get();
                        let lines = keys.iter().map(|k| k.public_key.clone()).collect::<Vec<_>>().join("\n");
                        let command = format!(
                            "mkdir -p ~/.ssh && chmod 700 ~/.ssh && cat >> ~/.ssh/authorized_keys <<'EOF'\n{lines}\nEOF\nchmod 600 ~/.ssh/authorized_keys"
                        );
                        let pool = form.with(|f| f.pool.clone());
                        view! {
                            <p class="muted small">{move || {
                                let user = form.with(|f| f.user.trim().to_string());
                                let user = if user.is_empty() { "that user".to_string() } else { user };
                                format!("On the host, as {user} (key of pool {pool})")
                            }}</p>
                            {snippet(command, "sh")}
                        }.into_any()
                    }
                    Auth::Credential if creating.get() => {
                        let sshoq = way.get() == Way::Sshoq;
                        view! {
                            <CredentialEditor initial=CredentialForm::default()
                                kinds=Signal::derive(move || {
                                    crate::credentials::KINDS.iter().map(|(id, _)| *id)
                                        .filter(|id| sshoq || *id != "token").collect()
                                })
                                on_saved=Callback::new(move |reference: String| {
                                    load_catalog_with(session, "credential", credential_entries, error);
                                    form.update(|f| f.credential = reference);
                                    creating.set(false);
                                })
                                on_cancel=Callback::new(move |()| creating.set(false)) />
                        }.into_any()
                    }
                    Auth::Credential => match picked.get() {
                        None => ().into_any(),
                        Some(c) => view! {
                            <p class="muted small">
                                {format!("{} · ", crate::credentials::kind_title(&c.kind))}
                                {(!c.username.is_empty()).then(|| format!("user {} · ", c.username))}
                                "secret " <code>{c.secret_text()}</code>
                            </p>
                        }.into_any(),
                    },
                }}
            </section>
        </Show>

        <Show when=regops>
            <section class="step">
                <h3><span class="step-n">"3"</span>"Enrollment"</h3>
                <div class="step-fields">
                    <label>"Token validity (hours)"
                        <input type="number" min="1" max="168" prop:value=move || ttl_hours.get() on:input=move |ev| ttl_hours.set(event_target_value(&ev)) />
                    </label>
                </div>
                {move || match token.get() {
                    None => ().into_any(),
                    Some((host_id, value, expires, own)) => {
                        let commands = match ca_cert() {
                            Some(ca) => regops_commands(&ca, &value),
                            None => format!("# the agent gateway has no built-in CA: put the CA of its certificate in {CA_PATH}\necho '{value}' | sudo tee {TOKEN_PATH} >/dev/null\nsudo chgrp regops {TOKEN_PATH} && sudo chmod 0640 {TOKEN_PATH}\n"),
                        };
                        let config = regops_config(&url.get(), server_name.get().as_deref(), &host_id, &own);
                        view! {
                            <h3>{format!("On {host_id}")}</h3>
                            <p class="muted small">{format!("Token valid until {}", format_ms(expires))}</p>
                            {snippet(commands, "sh")}
                            <h3>"/etc/regops/config.toml"</h3>
                            {snippet(config, "toml")}
                            {snippet("sudo systemctl restart regops".to_string(), "sh")}
                        }.into_any()
                    }
                }}
            </section>
        </Show>
        <div class="actions">
            <button on:click=move |_| on_close.run(())>"Close"</button>
            {move || if regops() {
                view! {
                    <button class="primary" disabled=move || endpoint.with(Option::is_none)
                        on:click=move |_| issue()>"Issue a token"</button>
                }.into_any()
            } else {
                view! {
                    <button class="primary" on:click=move |_| add_ssh()>{if editing { "Save" } else { "Add" }}</button>
                }.into_any()
            }}
        </div>
        </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(service: &str, gone: bool, status: Value) -> InstanceView {
        InstanceView {
            summary: api::Instance {
                service: service.into(),
                gone,
                ..Default::default()
            },
            status,
        }
    }

    #[test]
    fn runner_keys_per_pool_live_and_deduplicated() {
        let runner = |pool: &str, key: &str| {
            json!({ "pool": pool,
                "config": { "runner": { "pool": pool, "ssh_key": "/k" } },
                "advertised": { "ssh_public_key": key } })
        };
        let instances = vec![
            instance("runner", false, runner("default", "ssh-ed25519 A r1")),
            instance("runner", false, runner("default", "ssh-ed25519 A r1")),
            instance("runner", false, runner("default", "ssh-ed25519 B r2")),
            instance("runner", true, runner("default", "ssh-ed25519 C gone")),
            instance("runner", false, runner("dmz", "ssh-ed25519 D r3")),
            instance("runner", false, json!({ "pool": "edge" })),
            instance("agent-gateway", false, json!({})),
        ];
        let pools = runner_keys(&instances);
        assert_eq!(pools["default"].len(), 2);
        assert_eq!(pools["dmz"][0].path, "/k");
        assert!(pools["edge"].is_empty());
    }

    #[test]
    fn endpoint_url_and_server_name() {
        assert_eq!(
            agent_gateway_url("", "192.168.1.40", "8443"),
            "https://192.168.1.40:8443"
        );
        assert_eq!(agent_gateway_url("", "::1", ""), "https://[::1]:8443");
        assert_eq!(
            agent_gateway_url("https://r.example.com:443/", "x", "8443"),
            "https://r.example.com:443"
        );
        let names: Vec<String> = ["localhost", "regency", "inference", "192.168.1.40"]
            .map(String::from)
            .to_vec();
        assert_eq!(server_name_for("https://192.168.1.40:8443", &names), None);
        assert_eq!(server_name_for("https://INFERENCE:8443", &names), None);
        assert_eq!(
            server_name_for("https://10.0.0.9:8443", &names).as_deref(),
            Some("regency")
        );
        assert_eq!(
            server_name_for("https://[::1]:8443", &names).as_deref(),
            Some("regency")
        );
        assert_eq!(server_name_for("https://x:8443", &[]), None);
    }

    #[test]
    fn regops_snippets() {
        let labels = BTreeMap::from([("env".to_string(), "prod".to_string())]);
        let config = regops_config("https://10.0.0.9:8443", Some("regency"), "web-01", &labels);
        assert!(config.contains("labels = { env = \"prod\" }\n"));
        assert!(config.contains("Reporting = \"Regency\"\n\n[Regency]\n"));
        assert!(config.contains("server_name = \"regency\""));
        assert!(config.contains("tls_mode = \"BuiltInCa\""));
        assert!(!regops_config("https://a:1", None, "h", &BTreeMap::new()).contains("server_name"));
        let commands = regops_commands(
            "-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\n",
            "tok",
        );
        assert!(
            commands.contains(
                "<<'EOF'\n-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\nEOF\n"
            )
        );
        assert!(commands.contains("echo 'tok' | sudo tee /etc/regops/regency-enrollment.token"));
        assert!(valid_host_id("web-01.example.com"));
        assert!(!valid_host_id("web_01") && !valid_host_id("-a") && !valid_host_id(""));
    }

    #[test]
    fn login_method_follows_the_runners_key() {
        let change = method_change;
        // instances not read yet: no conclusion
        assert_eq!(change(Auth::RunnerKey, false, false, false), None);
        assert_eq!(change(Auth::RunnerKey, false, true, true), None);
        assert_eq!(
            change(Auth::RunnerKey, false, true, false),
            Some(Auth::Credential)
        );
        assert_eq!(
            change(Auth::Credential, true, true, true),
            Some(Auth::RunnerKey)
        );
        // picked by the user, or stored with the definition
        assert_eq!(change(Auth::Credential, false, true, true), None);
        assert_eq!(change(Auth::Stored, false, true, false), None);
    }

    #[test]
    fn ssh_host_definition() {
        let form = SshHostForm {
            host_id: "web-01".into(),
            address: "10.0.0.5".into(),
            user: "ops".into(),
            pool: "dmz".into(),
            labels: r#"{env="prod"}"#.into(),
            fingerprints: "SHA256:abc".into(),
            ..Default::default()
        };
        let item = form
            .to_item("ui", Some("/var/lib/regency/secrets/runner-ssh-key"), None)
            .unwrap();
        assert_eq!(item["builder"]["Endpoint"], "10.0.0.5:22");
        let ssh = &item["builder"]["Connection"]["Ssh2"];
        assert_eq!(
            ssh["AuthMethod"]["Key"]["Key"]["SecRef"],
            "/var/lib/regency/secrets/runner-ssh-key"
        );
        assert_eq!(ssh["HostKey"]["Fingerprints"], json!(["SHA256:abc"]));
        assert_eq!(item["pool"], "dmz");
        assert!(item.get("engine").is_none());
        let ansible = SshHostForm {
            ansible: true,
            ..form.clone()
        }
        .to_item("ui", Some("/k"), None)
        .unwrap();
        assert_eq!(ansible["engine"], "Ansible");
        let plain = SshHostForm {
            fingerprints: String::new(),
            pool: "default".into(),
            address: "h:2222".into(),
            ..form.clone()
        }
        .to_item("ui", Some("/k"), None)
        .unwrap();
        assert_eq!(plain["builder"]["Endpoint"], "h:2222");
        assert!(
            plain["builder"]["Connection"]["Ssh2"]
                .get("HostKey")
                .is_none()
        );
        assert!(plain.get("pool").is_none());
        assert_eq!(
            SshHostForm {
                address: "fe80::1".into(),
                ..form.clone()
            }
            .to_item("ui", Some("/k"), None)
            .unwrap()["builder"]["Endpoint"],
            "[fe80::1]:22"
        );
        assert!(
            SshHostForm {
                fingerprints: "MD5:x".into(),
                ..form.clone()
            }
            .to_item("ui", Some("/k"), None)
            .is_err()
        );
        assert!(
            SshHostForm {
                user: String::new(),
                ..form
            }
            .to_item("ui", Some("/k"), None)
            .is_err()
        );
    }

    #[test]
    fn a_host_names_its_credential() {
        let credential = |kind: &str| Credential {
            doc_id: String::new(),
            source_id: "ui".into(),
            name: "ops".into(),
            kind: kind.into(),
            username: "ops".into(),
            secret: json!({ "SecRef": "/etc/regency/keys/ops" }),
            description: String::new(),
        };
        let form = SshHostForm {
            host_id: "web-01".into(),
            address: "10.0.0.5".into(),
            auth: Auth::Credential,
            credential: "ui/ops".into(),
            ..Default::default()
        };
        let key = credential("ssh_key");
        let item = form.to_item("ui", None, Some(&key)).unwrap();
        assert_eq!(item["credential"], "ui/ops");
        assert_eq!(
            item["builder"]["Connection"]["Ssh2"]["AuthMethod"],
            json!({ "Key": { "Username": "ops", "Key": { "SecRef": "/etc/regency/keys/ops" } } })
        );
        assert!(form.to_item("ui", None, None).is_err(), "none picked");
        let token = credential("token");
        assert!(form.to_item("ui", None, Some(&token)).is_err());
        let sshoq = SshHostForm {
            sshoq: true,
            ..form.clone()
        }
        .to_item("ui", None, Some(&token))
        .unwrap();
        assert!(sshoq["builder"]["Connection"]["Sshoq"]["AuthMethod"]["BearerToken"].is_object());
        let runner_key = SshHostForm {
            auth: Auth::RunnerKey,
            user: "ops".into(),
            ..form
        }
        .to_item("ui", Some("/k"), Some(&key))
        .unwrap();
        assert!(runner_key.get("credential").is_none());
    }

    #[test]
    fn sshoq_host_definition() {
        let form = SshHostForm {
            host_id: "web-01".into(),
            address: "web-01.example.com".into(),
            user: "ops".into(),
            pool: "default".into(),
            fingerprints: "ignored".into(),
            sshoq: true,
            ..Default::default()
        };
        let item = form.to_item("ui", Some("/k"), None).unwrap();
        assert_eq!(item["builder"]["Endpoint"], "web-01.example.com:443");
        let method = &item["builder"]["Connection"];
        assert!(method.get("Ssh2").is_none());
        assert_eq!(
            method["Sshoq"],
            json!({ "AuthMethod": { "Key": { "Username": "ops",
                "Key": { "SecRef": "/k", "Provider": "files" } } } })
        );
        let pinned = SshHostForm {
            path: "/ssh3".into(),
            tls: "known_hosts".into(),
            known_hosts: "/etc/regency/kh".into(),
            ..form.clone()
        }
        .to_item("ui", Some("/k"), None)
        .unwrap();
        let sshoq = &pinned["builder"]["Connection"]["Sshoq"];
        assert_eq!(sshoq["Path"], "/ssh3");
        assert_eq!(
            sshoq["TlsConfig"],
            json!({ "KnownHostsFile": "/etc/regency/kh" })
        );
        let insecure = SshHostForm {
            tls: "insecure".into(),
            ..form.clone()
        }
        .to_item("ui", Some("/k"), None)
        .unwrap();
        assert_eq!(
            insecure["builder"]["Connection"]["Sshoq"]["TlsConfig"],
            "Insecure"
        );
        assert!(
            SshHostForm {
                tls: "known_hosts".into(),
                ..form.clone()
            }
            .to_item("ui", Some("/k"), None)
            .is_err()
        );
        assert!(
            SshHostForm {
                path: "ssh3".into(),
                ..form
            }
            .to_item("ui", Some("/k"), None)
            .is_err()
        );
    }

    #[test]
    fn an_edited_definition_keeps_what_the_form_does_not_show() {
        let stored = json!({
            "type": "hostdef", "source_id": "api", "host_id": "web-01", "revision": "r1",
            "builder": {
                "Id": "web-01", "Endpoint": "[fe80::1]:22",
                "Connection": { "Ssh2": {
                    "AuthMethod": { "Key": { "Username": "ops", "Key": { "SecRef": "/k", "Provider": "files" } } },
                    "HostKey": { "KnownHostsFile": "/etc/ssh/known" },
                } },
                "HostVars": { "port": 8080 },
                "HostLock": { "path": "/run/lock" },
            },
            "labels": { "env": "prod", "role": "web" },
            "pool": "dmz",
        });
        let (form, way) = SshHostForm::from_item(&stored);
        assert!(way == Way::Ssh);
        assert_eq!(form.address, "fe80::1");
        assert_eq!(form.auth, Auth::Stored);
        assert_eq!(form.labels, r#"{env="prod", role="web"}"#);
        assert_eq!(
            auth_summary(form.stored_auth.as_ref().unwrap()),
            "key /k (files) for user ops"
        );
        let item = form.to_item("api", None, None).unwrap();
        assert_eq!(item["builder"], stored["builder"]);
        assert_eq!(item["labels"], stored["labels"]);
        assert_eq!(item["pool"], "dmz");

        let mut changed = form.clone();
        changed.vars = "a=b".into();
        changed.pool = "default".into();
        let item = changed.to_item("api", None, None).unwrap();
        assert_eq!(item["builder"]["HostVars"], json!({ "a": "b" }));
        assert!(item.get("pool").is_none());
        assert_eq!(item["builder"]["HostLock"], stored["builder"]["HostLock"]);
    }

    #[test]
    fn a_localhost_definition_keeps_its_connection() {
        let stored = json!({
            "type": "hostdef", "source_id": "dev", "host_id": "h1",
            "builder": { "Id": "h1", "Endpoint": "localhost", "Connection": { "Localhost": "CurrentUser" } },
            "labels": {},
        });
        let (form, way) = SshHostForm::from_item(&stored);
        assert!(way == Way::Kept);
        assert!(form.keep_connection);
        let mut form = form;
        form.labels = r#"{env="lab"}"#.into();
        let item = form.to_item("dev", None, None).unwrap();
        assert_eq!(item["builder"], stored["builder"]);
        assert_eq!(item["labels"], json!({ "env": "lab" }));
    }
}
