//! D61: named credentials (catalog items `credential:{source_id}:{name}`),
//! created on the Secrets page or from the Add host dialog, then picked by
//! host definitions. A credential is a secret reference with its kind and
//! login: the runners resolve it with their own providers (D9).

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

use crate::Session;
use crate::config::{
    Entry, delete_item, editable_source, load_catalog_with, message_line, message_view, report,
    str_of, upsert_item, wait_for_item,
};

pub const KINDS: [(&str, &str); 3] = [
    ("ssh_key", "SSH key"),
    ("password", "Password"),
    ("token", "Bearer token (SSHOQ)"),
];

pub fn kind_title(kind: &str) -> &'static str {
    KINDS
        .iter()
        .find(|(id, _)| *id == kind)
        .map_or("?", |(_, title)| title)
}

/// A credential of the catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct Credential {
    pub doc_id: String,
    pub source_id: String,
    pub name: String,
    pub kind: String,
    pub username: String,
    /// `{"SecRef": …, "Provider"?: …}`
    pub secret: Value,
    pub description: String,
}

impl Credential {
    /// `{source_id}/{name}`, as host definitions name it.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.source_id, self.name)
    }

    /// Usable on an SSH host (`sshoq` false) or an SSHOQ host.
    pub fn fits(&self, sshoq: bool) -> bool {
        sshoq || self.kind != "token"
    }

    /// The `AuthMethod` of a builder's connection (as
    /// `regencylib::credential::apply` sets it).
    pub fn auth_method(&self, sshoq: bool) -> Result<Value, String> {
        match self.kind.as_str() {
            "ssh_key" => Ok(json!({ "Key": { "Username": self.username, "Key": self.secret } })),
            "password" => Ok(json!({ "UsernamePassword": self.secret })),
            "token" if sshoq => Ok(json!({ "BearerToken": self.secret })),
            "token" => Err(format!(
                "credential {}: a bearer token is for SSHOQ hosts",
                self.reference()
            )),
            other => Err(format!(
                "credential {}: unknown kind {other}",
                self.reference()
            )),
        }
    }

    /// The secret reference as shown: `provider:reference`.
    pub fn secret_text(&self) -> String {
        let provider = str_of(&self.secret, "Provider");
        let reference = str_of(&self.secret, "SecRef");
        if provider.is_empty() {
            reference
        } else {
            format!("{provider}:{reference}")
        }
    }
}

pub fn credentials_of(entries: &[Entry]) -> Vec<Credential> {
    let mut list: Vec<Credential> = entries
        .iter()
        .filter(|e| str_of(&e.item, "type") == "credential")
        .map(|e| Credential {
            doc_id: e.doc_id.clone(),
            source_id: str_of(&e.item, "source_id"),
            name: str_of(&e.item, "name"),
            kind: str_of(&e.item, "kind"),
            username: str_of(&e.item, "username"),
            secret: e.item["secret"].clone(),
            description: str_of(&e.item, "description"),
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name).then(a.source_id.cmp(&b.source_id)));
    list
}

/// The credential form.
#[derive(Clone, Debug, PartialEq)]
pub struct CredentialForm {
    /// Empty for a new credential.
    pub source_id: String,
    pub name: String,
    pub kind: String,
    pub username: String,
    pub secret: String,
    pub provider: String,
    pub description: String,
}

impl Default for CredentialForm {
    fn default() -> Self {
        Self {
            source_id: String::new(),
            name: String::new(),
            kind: "ssh_key".into(),
            username: String::new(),
            secret: String::new(),
            provider: String::new(),
            description: String::new(),
        }
    }
}

impl CredentialForm {
    pub fn of(credential: &Credential) -> Self {
        Self {
            source_id: credential.source_id.clone(),
            name: credential.name.clone(),
            kind: credential.kind.clone(),
            username: credential.username.clone(),
            secret: str_of(&credential.secret, "SecRef"),
            provider: str_of(&credential.secret, "Provider"),
            description: credential.description.clone(),
        }
    }

    /// The catalog item (checked as `CredentialDef::validate` does).
    pub fn to_item(&self, source_id: &str) -> Result<Value, String> {
        let name = self.name.trim();
        if name.is_empty() || name.contains(['/', ':']) {
            return Err("name: required, without '/' or ':'".into());
        }
        if !KINDS.iter().any(|(id, _)| *id == self.kind) {
            return Err(format!("unknown kind {}", self.kind));
        }
        let reference = self.secret.trim();
        if reference.is_empty() {
            return Err("secret reference: where the runners read the secret".into());
        }
        let mut secret = json!({ "SecRef": reference });
        if !self.provider.trim().is_empty() {
            secret["Provider"] = json!(self.provider.trim());
        }
        let mut item = json!({
            "type": "credential",
            "source_id": source_id,
            "name": name,
            "kind": self.kind,
            "secret": secret,
        });
        if self.kind == "ssh_key" {
            let user = self.username.trim();
            if user.is_empty() {
                return Err("user: the account an SSH key logs in as".into());
            }
            item["username"] = json!(user);
        }
        if !self.description.trim().is_empty() {
            item["description"] = json!(self.description.trim());
        }
        Ok(item)
    }
}

/// What the secret of a kind holds.
fn kind_hint(kind: &str) -> &'static str {
    match kind {
        "ssh_key" => "",
        "password" => r#"The secret holds {"Username": "ops", "Password": "…"}"#,
        _ => "",
    }
}

fn credential_title(form: &CredentialForm) -> String {
    if form.source_id.is_empty() {
        "New credential".to_string()
    } else {
        format!("Credential {}/{}", form.source_id, form.name)
    }
}

/// Creates or edits a credential; `on_saved` gets its reference once
/// recorder has written it. `kinds`: the kinds offered.
#[component]
pub fn CredentialEditor(
    initial: CredentialForm,
    #[prop(into)] kinds: Signal<Vec<&'static str>>,
    on_saved: Callback<String>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let editing = !initial.source_id.is_empty();
    let form = RwSignal::new(initial);
    let sources = RwSignal::new(Vec::<Entry>::new());
    let message = RwSignal::new(None::<(bool, String)>);
    let saving = RwSignal::new(false);
    load_catalog_with(session, "source", sources, RwSignal::new(None));
    // D62
    let providers = crate::providers::provider_options(session);
    let save = move || {
        let draft = form.get_untracked();
        if let Err(e) = draft.to_item("ui") {
            message.set(Some((false, e)));
            return;
        }
        saving.set(true);
        spawn_local(async move {
            let source_id = if draft.source_id.is_empty() {
                match editable_source(session, sources).await {
                    Ok(id) => id,
                    Err(status) => {
                        let _ = saving.try_set(false);
                        return report(message, session, Err(status));
                    }
                }
            } else {
                draft.source_id.clone()
            };
            let Ok(item) = draft.to_item(&source_id) else {
                return;
            };
            let doc_id = format!("credential:{source_id}:{}", draft.name.trim());
            match upsert_item(session, item).await {
                Ok(_) => {
                    wait_for_item(session, "credential", &source_id, &doc_id).await;
                    let _ = saving.try_set(false);
                    on_saved.run(format!("{source_id}/{}", draft.name.trim()));
                }
                Err(status) => {
                    let _ = saving.try_set(false);
                    report(message, session, Err(status));
                }
            }
        });
    };
    let field = move |label: &'static str,
                      get: fn(&CredentialForm) -> String,
                      set: fn(&mut CredentialForm, String),
                      hint: &'static str| {
        view! {
            <label>{label}
                <input prop:value=move || get(&form.get()) placeholder=hint
                    on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| set(f, v)); } />
            </label>
        }
    };
    view! {
        <div class="credential-editor">
            {message_line(message)}
            <div class="step-fields">
                <label>"Name"
                    <input prop:value=move || form.get().name placeholder="ops-ssh-key" disabled=editing
                        on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| f.name = v); } />
                </label>
                <label>"Kind"
                    <select on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| f.kind = v); }>
                        {move || kinds.get().into_iter().map(|kind| view! {
                            <option value=kind selected=move || form.with(|f| f.kind == kind)>{kind_title(kind)}</option>
                        }).collect_view()}
                    </select>
                </label>
                <Show when=move || form.with(|f| f.kind == "ssh_key")>
                    {field("User", |f| f.username.clone(), |f, v| f.username = v, "ops")}
                </Show>
                <label title="A file path, a variable name or a secret name, as the provider needs">"Secret reference"
                    <input prop:value=move || form.get().secret
                        placeholder=move || {
                            let provider = form.with(|f| f.provider.clone());
                            let kind = if provider.is_empty() {
                                "files".to_string()
                            } else {
                                providers.with(|list| list.iter().find(|o| o.name == provider).map(|o| o.kind.clone()).unwrap_or_default())
                            };
                            match crate::providers::reference_hint(&kind) {
                                "" => "the secret's name in that provider",
                                hint => hint,
                            }
                        }
                        on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| f.secret = v); } />
                </label>
                <label>"Provider"
                    <select on:change=move |ev| { let v = event_target_value(&ev); form.update(|f| f.provider = v); }>
                        <option value="" selected=move || form.with(|f| f.provider.is_empty())>"default"</option>
                        {move || {
                            let mut list = providers.get();
                            // a provider no longer listed stays selectable
                            let current = form.with(|f| f.provider.clone());
                            if !current.is_empty() && !list.iter().any(|o| o.name == current) {
                                list.push(crate::providers::ProviderOption { name: current, kind: String::new(), detail: "not declared".into() });
                            }
                            list.into_iter().map(|o| {
                                let name = o.name.clone();
                                view! {
                                    <option value=o.name.clone() selected=move || form.with(|f| f.provider == name)>
                                        {format!("{} ({})", o.name, o.detail)}
                                    </option>
                                }
                            }).collect_view()
                        }}
                    </select>
                </label>
                {field("Description", |f| f.description.clone(), |f, v| f.description = v, "")}
            </div>
            <p class="muted small">{move || kind_hint(&form.with(|f| f.kind.clone()))}</p>
            <div class="toolbar">
                <button class="primary" disabled=move || saving.get() on:click=move |_| save()>
                    {move || if saving.get() { "Saving…" } else if editing { "Save" } else { "Create" }}
                </button>
                <button on:click=move |_| on_cancel.run(())>"Cancel"</button>
            </div>
        </div>
    }
}

/// The Secrets page's credentials: list, create, edit, delete.
#[component]
pub fn CredentialsCard() -> impl IntoView {
    let session = expect_context::<Session>();
    let credentials = RwSignal::new(Vec::<Entry>::new());
    let hostdefs = RwSignal::new(Vec::<Entry>::new());
    let error = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<(bool, String)>);
    // None: closed; Some(form): the editor (a new one when its source is empty)
    let editor = RwSignal::new(None::<CredentialForm>);
    let load = move || {
        load_catalog_with(session, "credential", credentials, error);
        load_catalog_with(session, "hostdef", hostdefs, error);
    };
    crate::ux::keep_fresh(load);
    let list = Memo::new(move |_| credentials.with(|c| credentials_of(c)));
    let used_by = move |reference: &str| -> Vec<String> {
        hostdefs.with(|defs| {
            defs.iter()
                .filter(|d| str_of(&d.item, "credential") == reference)
                .map(|d| str_of(&d.item, "host_id"))
                .collect()
        })
    };
    let remove = move |credential: Credential| {
        let ask = crate::ux::Ask::danger(
            format!("Delete credential {}?", credential.name),
            "Hosts must stop using it first. The secret itself stays where it is.".to_string(),
            "Delete",
        );
        crate::ux::confirm_then(ask, move || {
            let credential = credential.clone();
            spawn_local(async move {
                let result = delete_item(
                    session,
                    credential.doc_id.clone(),
                    credential.source_id.clone(),
                )
                .await;
                report(message, session, result);
            });
        });
    };
    crate::links::open_from_url(
        "credential",
        "credential:",
        move |id| {
            let found = list.with(|l| {
                l.iter()
                    .find(|c| c.reference() == id)
                    .map(CredentialForm::of)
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
                <h2>"Credentials"</h2>
                <button class="primary" on:click=move |_| editor.set(Some(CredentialForm::default()))>"New credential"</button>
            </div>
            {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
            {message_view(message)}
            {move || editor.get().map(|initial| view! {
                <crate::ux::Modal title=credential_title(&initial) on_close=move |()| editor.set(None)>
                <CredentialEditor initial=initial
                    kinds=Signal::derive(|| KINDS.iter().map(|(id, _)| *id).collect())
                    on_saved=Callback::new(move |_| { editor.set(None); load(); })
                    on_cancel=Callback::new(move |()| editor.set(None)) />
                </crate::ux::Modal>
            })}
            <table class="table">
                <thead><tr><th>"Name"</th><th>"Kind"</th><th>"User"</th><th>"Secret reference"</th><th>"Used by"</th><th></th></tr></thead>
                <tbody>
                    {move || {
                        let rows = list.get();
                        if rows.is_empty() {
                            return view! { <tr><td colspan="6" class="muted">"No credential yet."</td></tr> }.into_any();
                        }
                        rows.into_iter().map(|credential| {
                            let hosts = used_by(&credential.reference());
                            let used = if hosts.is_empty() { "—".into_any() } else { crate::links::some_hosts(&hosts) };
                            let href = crate::links::credential_url(&credential.reference());
                            let (edited, removed) = (credential.clone(), credential.clone());
                            view! {
                                <tr>
                                    <td><a href=href title=credential.description.clone()>{credential.name.clone()}</a></td>
                                    <td>{kind_title(&credential.kind)}</td>
                                    <td>{if credential.username.is_empty() { "—".to_string() } else { credential.username.clone() }}</td>
                                    <td><code>{credential.secret_text()}</code></td>
                                    <td class="small">{used}</td>
                                    <td class="actions">
                                        <button on:click=move |_| editor.set(Some(CredentialForm::of(&edited)))>"Edit"</button>
                                        <button class="danger" on:click=move |_| remove(removed.clone())>"Delete"</button>
                                    </td>
                                </tr>
                            }
                        }).collect_view().into_any()
                    }}
                </tbody>
            </table>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(item: Value) -> Entry {
        Entry {
            doc_id: format!(
                "credential:{}:{}",
                str_of(&item, "source_id"),
                str_of(&item, "name")
            ),
            item,
        }
    }

    #[test]
    fn a_form_makes_a_credential_and_back() {
        let form = CredentialForm {
            name: "ops".into(),
            username: "ops".into(),
            secret: "/etc/regency/keys/ops".into(),
            provider: "files".into(),
            ..Default::default()
        };
        let item = form.to_item("ui").unwrap();
        assert_eq!(
            item["secret"],
            json!({ "SecRef": "/etc/regency/keys/ops", "Provider": "files" })
        );
        let list = credentials_of(&[entry(item)]);
        assert_eq!(list[0].reference(), "ui/ops");
        assert_eq!(list[0].secret_text(), "files:/etc/regency/keys/ops");
        let again = CredentialForm::of(&list[0]);
        assert_eq!(again.secret, form.secret);
        assert_eq!(again.username, "ops");
        assert!(
            CredentialForm {
                username: String::new(),
                ..form.clone()
            }
            .to_item("ui")
            .is_err()
        );
        let password = CredentialForm {
            kind: "password".into(),
            ..form.clone()
        }
        .to_item("ui")
        .unwrap();
        assert!(password.get("username").is_none(), "the secret holds it");
        assert!(
            CredentialForm {
                name: "a/b".into(),
                ..form
            }
            .to_item("ui")
            .is_err()
        );
    }

    #[test]
    fn auth_methods_per_kind() {
        let credential = |kind: &str| Credential {
            doc_id: String::new(),
            source_id: "ui".into(),
            name: "c".into(),
            kind: kind.into(),
            username: "ops".into(),
            secret: json!({ "SecRef": "/s" }),
            description: String::new(),
        };
        assert_eq!(
            credential("ssh_key").auth_method(false).unwrap(),
            json!({ "Key": { "Username": "ops", "Key": { "SecRef": "/s" } } })
        );
        assert_eq!(
            credential("password").auth_method(true).unwrap(),
            json!({ "UsernamePassword": { "SecRef": "/s" } })
        );
        assert!(credential("token").auth_method(false).is_err());
        assert!(!credential("token").fits(false) && credential("token").fits(true));
    }
}
