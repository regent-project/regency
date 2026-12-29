//! Administration pages of D12/D13: local accounts and API tokens (Users),
//! Cedar policies (Policies) and the certificate deny list of agent-based
//! hosts (Revocation, on the Security page). Writes are commands (D10):
//! api checks and hashes, recorder applies, so lists are reloaded a
//! moment after a change.

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::Value;

use crate::Session;
use crate::client::{api, authed, client, command_id};
use crate::config::{message_view, report};
use crate::ux::Ask;

/// How long recorder usually needs to apply a command.
const RELOAD_AFTER: Duration = Duration::from_millis(1200);

type Message = RwSignal<Option<(bool, String)>>;

/// Groups of the shipped role templates (`regencylib::policy::TEMPLATES`).
const ROLE_GROUPS: &[(&str, &str)] = &[
    ("viewers", "read everything"),
    ("operators", "read, Assess, cancel"),
    ("enforcers", "read, Assess, Apply, cancel"),
    (
        "agents",
        "read, Assess, Apply only as a request waiting for approval (AI agents)",
    ),
    ("auditors", "read, the audit log and the compliance report"),
    ("admins", "everything"),
];

/// Same rule as api (`UpsertUser`).
const MIN_PASSWORD: usize = 12;

/// The Cedar schema policies are validated against (D12).
const CEDAR_SCHEMA: &str = include_str!("../../regencylib/src/policy.cedarschema");

// ---------------------------------------------------------------- users

#[derive(Clone, Debug, PartialEq, Default)]
struct UserForm {
    name: String,
    existing: bool,
    service_account: bool,
    groups: Vec<String>,
    password: String,
    confirm: String,
    disabled: bool,
    must_change: bool,
    /// D54: a service account's kind; empty = integration.
    actor: String,
}

#[derive(Clone, Debug, PartialEq)]
struct TokenForm {
    account: String,
    name: String,
    expires_in_days: String,
    read_only: bool,
}

impl TokenForm {
    fn new(account: String) -> Self {
        Self {
            account,
            name: String::new(),
            expires_in_days: "90".into(),
            read_only: false,
        }
    }

    fn to_request(&self) -> Result<api::CreateApiTokenRequest, String> {
        let name = self.name.trim();
        if name.chars().count() > 100 {
            return Err("token names have 100 characters at most".into());
        }
        let days = self.expires_in_days.trim();
        let expires_in_days = if days.is_empty() {
            0
        } else {
            days.parse::<u32>().map_err(|_| {
                "the lifetime is a number of days (empty or 0: never expires)".to_string()
            })?
        };
        Ok(api::CreateApiTokenRequest {
            command_id: command_id("token"),
            account: self.account.clone(),
            name: name.to_string(),
            expires_in_days,
            read_only: self.read_only,
        })
    }
}

/// Unix seconds → `format_ms`, `never` for 0.
fn seconds(at: i64, never: &str) -> String {
    if at == 0 {
        never.to_string()
    } else {
        crate::client::format_ms(at * 1000)
    }
}

fn token_title(token: &api::ApiToken) -> String {
    format!(
        "id {}\ncreated {}\nexpires {}\nlast used {}\n{}",
        token.token_id,
        seconds(token.created_at, "unknown"),
        seconds(token.expires_at, "never"),
        seconds(token.last_used, "never"),
        if token.read_only {
            "read only"
        } else {
            "full access"
        },
    )
}

/// The groups an account can be given: the shipped roles with their rights,
/// then those of the other accounts.
fn known_groups(users: &[api::User]) -> Vec<(String, String)> {
    let mut known: Vec<(String, String)> = ROLE_GROUPS
        .iter()
        .map(|(group, rights)| (group.to_string(), rights.to_string()))
        .collect();
    let others: std::collections::BTreeSet<&String> =
        users.iter().flat_map(|u| u.groups.iter()).collect();
    for group in others {
        if !known.iter().any(|(name, _)| name == group) {
            known.push((group.clone(), String::new()));
        }
    }
    known
}

impl UserForm {
    fn from_user(user: &api::User) -> Self {
        Self {
            name: user.name.clone(),
            existing: true,
            service_account: user.service_account,
            groups: user.groups.clone(),
            disabled: user.disabled,
            actor: if user.service_account {
                user.kind.clone()
            } else {
                String::new()
            },
            ..Default::default()
        }
    }

    fn to_request(&self) -> Result<api::UpsertUserRequest, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("the name is required".into());
        }
        if name.contains([':', '.']) || name.chars().any(char::is_whitespace) {
            return Err("names cannot contain ':', '.' or spaces".into());
        }
        if self.password != self.confirm {
            return Err("the two passwords differ".into());
        }
        if !self.password.is_empty() && self.password.chars().count() < MIN_PASSWORD {
            return Err(format!("passwords need at least {MIN_PASSWORD} characters"));
        }
        if !self.existing && !self.service_account && self.password.is_empty() {
            return Err("a new user needs a password (service accounts use API tokens)".into());
        }
        // command id filled when sent
        Ok(api::UpsertUserRequest {
            command_id: String::new(),
            name: name.to_string(),
            service_account: self.service_account,
            password: self.password.clone(),
            groups: self.groups.clone(),
            disabled: self.disabled,
            must_change_password: self.must_change && !self.password.is_empty(),
            kind: if self.service_account {
                self.actor.clone()
            } else {
                String::new()
            },
        })
    }
}

/// The same account, enabled or disabled; password and tokens kept.
fn toggle_request(user: &api::User, disabled: bool) -> api::UpsertUserRequest {
    api::UpsertUserRequest {
        command_id: command_id("user"),
        name: user.name.clone(),
        service_account: user.service_account,
        password: String::new(),
        groups: user.groups.clone(),
        disabled,
        must_change_password: false,
        kind: if user.service_account {
            user.kind.clone()
        } else {
            String::new()
        },
    }
}

/// The shipped policy granting a group its rights.
fn shipped_role(group: &str) -> Option<&'static str> {
    Some(match group {
        "viewers" => "builtin-viewer",
        "operators" => "builtin-operator",
        "enforcers" => "builtin-enforcer",
        "agents" => "builtin-agent",
        "auditors" => "builtin-auditor",
        "admins" => "builtin-admin",
        _ => return None,
    })
}

fn load_users(session: Session, into: RwSignal<Vec<api::User>>, error: RwSignal<Option<String>>) {
    spawn_local(async move {
        match client()
            .list_users(authed(api::ListUsersRequest {}, &session.token()))
            .await
        {
            Ok(response) => {
                crate::ux::set_if_changed(into, response.into_inner().users);
                let _ = error.try_set(None);
            }
            Err(status) => {
                session.check(&status);
                let _ = error.try_set(Some(status.message().to_string()));
            }
        }
    });
}

fn upsert_user(
    session: Session,
    message: Message,
    request: api::UpsertUserRequest,
    on_saved: impl Fn() + 'static,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) {
    spawn_local(async move {
        let name = request.name.clone();
        let result = client()
            .upsert_user(authed(request, &session.token()))
            .await
            .map(|_| format!("{name}: saved"));
        let ok = result.is_ok();
        report(message, session, result);
        if ok {
            on_saved();
            set_timeout(reload, RELOAD_AFTER);
        }
    });
}

#[component]
pub fn UsersConfig() -> impl IntoView {
    let session = expect_context::<Session>();
    let users = RwSignal::new(Vec::<api::User>::new());
    let error = RwSignal::new(None::<String>);
    let message: Message = RwSignal::new(None);
    // a token just created: (account, token), shown once
    let fresh_token = RwSignal::new(None::<(String, String)>);
    let reload = move || load_users(session, users, error);
    crate::ux::keep_fresh(reload);

    let form = RwSignal::new(None::<UserForm>);
    let filter = RwSignal::new(String::new());
    crate::links::filter_from_url(filter);
    let visible = move || {
        let needle = filter.get();
        users
            .get()
            .into_iter()
            .filter(|u| crate::links::kept(&needle, &u.name, &u.groups.join(" ")))
            .collect::<Vec<_>>()
    };
    crate::links::open_from_url(
        "local account",
        "",
        move |name| {
            let found = users.with(|u| u.iter().find(|u| u.name == name).map(UserForm::from_user));
            let ok = found.is_some();
            if ok {
                form.set(found);
            }
            ok
        },
        move || form.with(Option::is_some),
        move || form.set(None),
    );
    let save = move || {
        let Some(current) = form.get_untracked() else {
            return;
        };
        match current.to_request() {
            Err(e) => message.set(Some((false, e))),
            Ok(request) => upsert_user(
                session,
                message,
                api::UpsertUserRequest {
                    command_id: command_id("user"),
                    ..request
                },
                move || {
                    let _ = form.try_set(None);
                },
                reload,
            ),
        }
    };
    let token_form = RwSignal::new(None::<TokenForm>);
    let create_token = move || {
        let Some(current) = token_form.get_untracked() else {
            return;
        };
        let request = match current.to_request() {
            Ok(request) => request,
            Err(e) => {
                message.set(Some((false, e)));
                return;
            }
        };
        let account = current.account;
        spawn_local(async move {
            match client()
                .create_api_token(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let token = response.into_inner().token;
                    let _ = message.try_set(None);
                    let _ = token_form.try_set(None);
                    let _ = fresh_token.try_set(Some((account, token)));
                    set_timeout(reload, RELOAD_AFTER);
                }
                Err(status) => report(message, session, Err(status)),
            }
        });
    };
    let revoke_token = move |account: String, token_id: String| {
        spawn_local(async move {
            let request = api::RevokeApiTokenRequest {
                command_id: command_id("token-revoke"),
                account: account.clone(),
                token_id: token_id.clone(),
            };
            let result = client()
                .revoke_api_token(authed(request, &session.token()))
                .await
                .map(|_| format!("token {token_id} of {account} revoked"));
            report(message, session, result);
            set_timeout(reload, RELOAD_AFTER);
        });
    };
    let reset_mfa = move |name: String| {
        spawn_local(async move {
            let request = api::ResetUserMfaRequest {
                command_id: command_id("mfa-reset"),
                name: name.clone(),
            };
            let result = client()
                .reset_user_mfa(authed(request, &session.token()))
                .await
                .map(|_| format!("{name}: two-factor authentication removed"));
            report(message, session, result);
            set_timeout(reload, RELOAD_AFTER);
        });
    };
    let delete_user = move |name: String| {
        spawn_local(async move {
            let request = api::DeleteUserRequest {
                command_id: command_id("user-delete"),
                name: name.clone(),
            };
            let result = client()
                .delete_user(authed(request, &session.token()))
                .await
                .map(|_| format!("{name}: deleted"));
            report(message, session, result);
            set_timeout(reload, RELOAD_AFTER);
        });
    };

    let edit = move |f: fn(&mut UserForm, String)| {
        move |ev: leptos::ev::Event| {
            let value = event_target_value(&ev);
            form.update(|form| {
                if let Some(form) = form {
                    f(form, value)
                }
            });
        }
    };
    let read = move |f: fn(&UserForm) -> String| {
        move || form.with(|form| form.as_ref().map(f).unwrap_or_default())
    };
    let flag =
        move |f: fn(&UserForm) -> bool| move || form.with(|form| form.as_ref().is_some_and(f));

    view! {
        <crate::ux::PageHead title="Users">
            <crate::ux::ListFilter filter what="account" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || users.with(Vec::len)) />
            <button class="primary" on:click=move |_| { message.set(None); form.set(Some(UserForm::default())) }>"New account"</button>
        </crate::ux::PageHead>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        {move || fresh_token.get().map(|(account, token)| view! {
            <crate::ux::Modal title=format!("New API token of {account}") on_close=move |()| fresh_token.set(None)>
            <div class="form">
                <p class="warning">"Copy it now: it is shown only once."</p>
                {crate::onboarding::snippet(token, "text")}
                <div class="toolbar"><button on:click=move |_| fresh_token.set(None)>"Done"</button></div>
            </div>
            </crate::ux::Modal>
        })}
        <Show when=move || form.get().is_some()>
            <crate::ux::Modal message on_close=move |()| form.set(None)
                title=Signal::derive(move || if flag(|f| f.existing)() { format!("Account {}", read(|f| f.name.clone())()) } else { "New account".to_string() })>
            <div class="form">
                <crate::ux::Step n=1 title="Account">
                <div class="step-fields">
                <label>"Name"
                    <input prop:value=read(|f| f.name.clone()) placeholder="alice"
                        prop:disabled=flag(|f| f.existing)
                        on:input=edit(|f, v| f.name = v) />
                </label>
                <label>"Kind"
                    <select prop:disabled=flag(|f| f.existing)
                        on:change=edit(|f, v| f.service_account = v == "service")>
                        <option value="user" selected=move || !flag(|f| f.service_account)()>"User"</option>
                        <option value="service" selected=flag(|f| f.service_account)>"Service account"</option>
                    </select>
                </label>
                <Show when=flag(|f| f.service_account)>
                    <label>"Used by"
                        <select on:change=edit(|f, v| f.actor = v)>
                            {[("integration", "An integration"), ("ci", "CI / CD pipelines"), ("agent", "An AI agent")].into_iter().map(|(value, label)| view! {
                                <option value=value selected=move || form.with(|f| f.as_ref().is_some_and(|f| f.actor == value || (value == "integration" && f.actor.is_empty())))>{label}</option>
                            }).collect::<Vec<_>>()}
                        </select>
                    </label>
                </Show>
                <label class="check">
                    <input type="checkbox" prop:checked=flag(|f| !f.disabled)
                        on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.disabled = !on }); } />
                    " Enabled"
                </label>
                </div>
                </crate::ux::Step>
                <crate::ux::Step n=2 title="Groups" tip="What the account may do">
                <crate::picker::MultiPicker free=true label="Add a group" none="No other group" every="none: no right"
                    values=Signal::derive(move || form.with(|f| f.as_ref().map(|f| f.groups.clone()).unwrap_or_default()))
                    set=Callback::new(move |groups| form.update(|f| if let Some(f) = f { f.groups = groups }))
                    known=Signal::derive(move || users.with(|u| known_groups(u))) />
                </crate::ux::Step>
                <Show when=move || !flag(|f| f.service_account)()>
                    <crate::ux::Step n=3 title="Password">
                    <div class="step-fields">
                    <label>{move || if flag(|f| f.existing)() { "New password" } else { "Password" }}
                        <input type="password" autocomplete="new-password" prop:value=read(|f| f.password.clone())
                            placeholder=format!("{MIN_PASSWORD} characters at least")
                            on:input=edit(|f, v| f.password = v) />
                    </label>
                    <label>"Password again"
                        <input type="password" autocomplete="new-password" prop:value=read(|f| f.confirm.clone())
                            on:input=edit(|f, v| f.confirm = v) />
                    </label>
                    </div>
                    <label class="check">
                        <input type="checkbox" prop:checked=flag(|f| f.must_change)
                            on:change=move |ev| { let on = event_target_checked(&ev); form.update(|f| if let Some(f) = f { f.must_change = on }); } />
                        " Must change it at next sign-in"
                    </label>
                    </crate::ux::Step>
                </Show>
                <div class="toolbar">
                    <button class="primary" on:click=move |_| save()>"Save"</button>
                    <button on:click=move |_| form.set(None)>"Cancel"</button>
                </div>
            </div>
            </crate::ux::Modal>
        </Show>
        <Show when=move || token_form.with(Option::is_some)>
        <crate::ux::Modal message on_close=move |()| token_form.set(None)
            title=Signal::derive(move || format!("New API token of {}", token_form.with(|t| t.as_ref().map(|t| t.account.clone())).unwrap_or_default()))>
        {move || token_form.get().map(|current| {
            let edit_token = move |f: fn(&mut TokenForm, String)| move |ev: leptos::ev::Event| {
                let value = event_target_value(&ev);
                token_form.update(|t| if let Some(t) = t { f(t, value) });
            };
            view! {
                <div class="form">
                    <label>"Name"
                        <input prop:value=current.name.clone() placeholder="ci-pipeline" on:input=edit_token(|t, v| t.name = v) />
                    </label>
                    <label>"Expires after (days, 0 = never)"
                        <input inputmode="numeric" prop:value=current.expires_in_days.clone() on:input=edit_token(|t, v| t.expires_in_days = v) />
                    </label>
                    <label class="check">
                        <input type="checkbox" prop:checked=current.read_only
                            on:change=move |ev| { let on = event_target_checked(&ev); token_form.update(|t| if let Some(t) = t { t.read_only = on }); } />
                        " Read only"
                    </label>
                    <div class="toolbar">
                        <button class="primary" on:click=move |_| create_token()>"Save"</button>
                        <button on:click=move |_| token_form.set(None)>"Cancel"</button>
                    </div>
                </div>
            }
        })}
        </crate::ux::Modal>
        </Show>
        <table>
            <thead><tr>
                <th>"Name"</th><th>"Kind"</th><th>"Groups"</th><th>"State"</th><th>"2FA"</th><th>"API tokens"</th><th></th>
            </tr></thead>
            <tbody>
                <For each=visible key=|u| format!("{u:?}") let:user>
                    {
                        let name = user.name.clone();
                        let disabled = user.disabled;
                        let bootstrap = user.bootstrap;
                        let (to_edit, to_toggle) = (user.clone(), user.clone());
                        let (token_for, delete_name, mfa_name) = (name.clone(), name.clone(), name.clone());
                        let mfa = user.mfa_enabled;
                        let now = (crate::clock::now() / 1000.0) as i64;
                        let tokens = user.tokens.iter().map(|token| {
                            let (account, token_id) = (name.clone(), token.token_id.clone());
                            let label = if token.name.is_empty() { token_id.clone() } else { token.name.clone() };
                            let expired = token.expires_at != 0 && token.expires_at <= now;
                            let title = token_title(token);
                            let read_only = token.read_only;
                            view! {
                                <span class="chip" class:expired=expired title=title>
                                    <code class="chip-text">{label}</code>
                                    {read_only.then(|| view! { <span class="muted">" read only"</span> })}
                                    {expired.then(|| view! { <span class="badge non_compliant">"Expired"</span> })}
                                    <button class="chip-x" title="Revoke this token" on:click=move |_| {
                                        let (account, token_id) = (account.clone(), token_id.clone());
                                        crate::ux::confirm_then(
                                            Ask::danger("Revoke this API token?", format!("Revoke the API token {token_id} of {account}? Clients using it are refused at once."), "Revoke"),
                                            move || revoke_token(account, token_id),
                                        );
                                    }>"✕"</button>
                                </span>
                            }
                        }).collect::<Vec<_>>();
                        view! {
                            <tr>
                                <td>{crate::links::link(crate::links::user_url(&name), name.clone())}
                                    {bootstrap.then(|| view! { " " <span class="badge unknown" title="Always authorized">"Bootstrap admin"</span> })}</td>
                                <td>{if user.service_account {
                                    match user.kind.as_str() {
                                        "ci" => "Service account · CI",
                                        "agent" => "Service account · AI agent",
                                        _ => "Service account",
                                    }
                                } else { "User" }}</td>
                                <td>{if user.groups.is_empty() {
                                    ().into_any()
                                } else {
                                    user.groups.iter().map(|g| view! { <span class="chip"><span class="chip-text">{match shipped_role(g) {
                                        Some(policy) => crate::links::link(crate::links::policy_url(policy), g.clone()),
                                        None => g.clone().into_any(),
                                    }}</span></span> " " }).collect::<Vec<_>>().into_any()
                                }}</td>
                                <td>{crate::ux::enabled_badge(!disabled)}</td>
                                <td>{if mfa {
                                    view! { <span class="badge compliant">"On"</span> }.into_any()
                                } else if user.service_account {
                                    view! { <span class="muted">"—"</span> }.into_any()
                                } else {
                                    view! { <span class="muted">"Off"</span> }.into_any()
                                }}</td>
                                <td><div class="chip-line">
                                    {tokens}
                                </div></td>
                                <td class="actions"><div class="row-buttons">
                                    <button on:click=move |_| { message.set(None); form.set(Some(UserForm::from_user(&to_edit))) }>"Edit"</button>
                                    <button on:click=move |_| { message.set(None); token_form.set(Some(TokenForm::new(token_for.clone()))) }>"New API token"</button>
                                    {mfa.then(|| view! {
                                        <button on:click=move |_| {
                                            let name = mfa_name.clone();
                                            crate::ux::confirm_then(
                                                Ask::danger("Reset two-factor authentication?", format!("Remove the second factor of {name}? They sign in with their password only, until they set it up again. Make sure the request really comes from them."), "Reset"),
                                                move || reset_mfa(name),
                                            );
                                        }>"Reset 2FA"</button>
                                    })}
                                    <button on:click=move |_| {
                                        let user = to_toggle.clone();
                                        let warn = if user.bootstrap && !disabled { " It is the bootstrap admin: make sure another admin can log in first." } else { "" };
                                        let verb = if disabled { "Enable" } else { "Disable" };
                                        let ask = Ask { danger: !disabled, ..Ask::plain(format!("{verb} {}?", user.name), format!("{verb} the account {}?{warn}", user.name), verb) };
                                        crate::ux::confirm_then(ask, move || upsert_user(session, message, toggle_request(&user, !disabled), || {}, reload));
                                    }>{if disabled { "Enable" } else { "Disable" }}</button>
                                    {(!bootstrap).then(|| view! {
                                        <button class="danger" on:click=move |_| {
                                            let name = delete_name.clone();
                                            crate::ux::confirm_then(
                                                Ask::danger("Delete this account?", format!("Delete the account {name} and its API tokens?"), "Delete"),
                                                move || delete_user(name),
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
        <crate::ux::EmptyList what="account" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || users.with(Vec::len)) error />
    }
}

// ---------------------------------------------------------------- policies

#[derive(Clone, Debug, PartialEq, Default)]
struct PolicyForm {
    policy_id: String,
    existing: bool,
    description: String,
    text: String,
    /// Shipped with regency, or from a Git source.
    read_only: bool,
}

const NEW_POLICY: &str = r#"// Members of group "dba" may read everything, and Assess / Apply
// the hosts of the assignment ui/db.
permit(principal in Group::"dba", action == Action::"read", resource);
permit(
  principal in Group::"dba",
  action in [Action::"assess", Action::"apply.unattended"],
  resource in Assignment::"ui/db"
);
"#;

impl PolicyForm {
    fn new() -> Self {
        Self {
            text: NEW_POLICY.into(),
            ..Default::default()
        }
    }

    fn from_policy(policy: &api::Policy) -> Self {
        Self {
            policy_id: policy.policy_id.clone(),
            existing: true,
            description: policy.description.clone(),
            text: policy.text.clone(),
            read_only: policy.builtin || !policy.source.is_empty(),
        }
    }

    fn to_request(&self) -> Result<api::UpsertPolicyRequest, String> {
        let policy_id = self.policy_id.trim();
        if policy_id.is_empty() {
            return Err("the policy id is required".into());
        }
        if policy_id.starts_with("builtin-") {
            return Err("builtin-* ids are reserved for the shipped roles".into());
        }
        if self.text.trim().is_empty() {
            return Err("the policy text is empty".into());
        }
        // command id filled when sent
        Ok(api::UpsertPolicyRequest {
            command_id: String::new(),
            policy_id: policy_id.to_string(),
            text: self.text.clone(),
            description: self.description.trim().to_string(),
        })
    }
}

fn load_policies(
    session: Session,
    into: RwSignal<Vec<api::Policy>>,
    error: RwSignal<Option<String>>,
) {
    spawn_local(async move {
        match client()
            .list_policies(authed(api::ListPoliciesRequest {}, &session.token()))
            .await
        {
            Ok(response) => {
                crate::ux::set_if_changed(into, response.into_inner().policies);
                let _ = error.try_set(None);
            }
            Err(status) => {
                session.check(&status);
                let _ = error.try_set(Some(status.message().to_string()));
            }
        }
    });
}

#[component]
pub fn PoliciesConfig() -> impl IntoView {
    let session = expect_context::<Session>();
    let policies = RwSignal::new(Vec::<api::Policy>::new());
    let error = RwSignal::new(None::<String>);
    let message: Message = RwSignal::new(None);
    let reload = move || load_policies(session, policies, error);
    crate::ux::keep_fresh(reload);

    let form = RwSignal::new(None::<PolicyForm>);
    let filter = RwSignal::new(String::new());
    crate::links::filter_from_url(filter);
    let visible = move || {
        let needle = filter.get();
        policies
            .get()
            .into_iter()
            .filter(|p| {
                let text = format!("{} {} {}", p.description, p.source, p.text);
                crate::links::kept(&needle, &p.policy_id, &text)
            })
            .collect::<Vec<_>>()
    };
    crate::links::open_from_url(
        "policy",
        "",
        move |id| {
            let found = policies.with(|p| {
                p.iter()
                    .find(|p| p.policy_id == id)
                    .map(PolicyForm::from_policy)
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
    let save = move || {
        let Some(current) = form.get_untracked() else {
            return;
        };
        let request = match current.to_request() {
            Ok(request) => api::UpsertPolicyRequest {
                command_id: command_id("policy"),
                ..request
            },
            Err(e) => return message.set(Some((false, e))),
        };
        spawn_local(async move {
            let id = request.policy_id.clone();
            let result = client()
                .upsert_policy(authed(request, &session.token()))
                .await
                .map(|_| format!("{id}: saved"));
            let ok = result.is_ok();
            report(message, session, result);
            if ok {
                let _ = form.try_set(None);
                set_timeout(reload, RELOAD_AFTER);
            }
        });
    };
    let delete = move |policy_id: String| {
        spawn_local(async move {
            let request = api::DeletePolicyRequest {
                command_id: command_id("policy-delete"),
                policy_id: policy_id.clone(),
            };
            let result = client()
                .delete_policy(authed(request, &session.token()))
                .await
                .map(|_| format!("{policy_id}: deleted"));
            report(message, session, result);
            set_timeout(reload, RELOAD_AFTER);
        });
    };
    let edit = move |f: fn(&mut PolicyForm, String)| {
        move |ev: leptos::ev::Event| {
            let value = event_target_value(&ev);
            form.update(|form| {
                if let Some(form) = form {
                    f(form, value)
                }
            });
        }
    };
    let read = move |f: fn(&PolicyForm) -> String| {
        move || form.with(|form| form.as_ref().map(f).unwrap_or_default())
    };
    let existing = move || form.with(|f| f.as_ref().is_some_and(|f| f.existing));
    let read_only = move || form.with(|f| f.as_ref().is_some_and(|f| f.read_only));

    view! {
        <crate::ux::PageHead title="Policies">
            <crate::ux::ListFilter filter what="policy" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || policies.with(Vec::len)) />
            <button class="primary" on:click=move |_| { message.set(None); form.set(Some(PolicyForm::new())) }>"New policy"</button>
        </crate::ux::PageHead>
        <Show when=move || error.get().is_some()><p class="error">{move || error.get()}</p></Show>
        {message_view(message)}
        <Show when=move || form.get().is_some()>
            <crate::ux::Modal size="large" message on_close=move |()| form.set(None)
                title=Signal::derive(move || {
                    let id = read(|f| f.policy_id.clone())();
                    match (read_only(), existing()) {
                        (true, _) => format!("Policy {id} (read-only)"),
                        (false, true) => format!("Policy {id}"),
                        (false, false) => "New policy".to_string(),
                    }
                })>
            <div class="form">
                <label>"Id"
                    <input prop:value=read(|f| f.policy_id.clone()) placeholder="dba-db-hosts"
                        prop:disabled=existing on:input=edit(|f, v| f.policy_id = v) />
                </label>
                <label>"Description"
                    <input prop:value=read(|f| f.description.clone()) placeholder="DBAs run the database hosts" prop:readonly=read_only
                        on:input=edit(|f, v| f.description = v) />
                </label>
                <crate::code::CodeEditor label="Rules (Cedar)" rows=14 language="cedar"
                            read_only=Signal::derive(read_only)
                            value=Signal::derive(move || form.get().map(|f| f.text).unwrap_or_default())
                            on_change=Callback::new(move |v: String| form.update(|f| if let Some(f) = f { f.text = v })) />
                <details>
                    <summary>"Schema"</summary>
                    <crate::code::CodeView text=CEDAR_SCHEMA language="cedar" />
                    <p class="muted">"Resource ids: " <code>"Host::\"web-01\""</code> ", " <code>"Assignment::\"<source>/<name>\""</code> ", " <code>"Source::\"<source>\""</code> ", " <code>"DesiredState::\"<source>/<name>\""</code> ", " <code>"Schedule::\"<name>\""</code> ", " <code>"Settings::\"global\""</code> "."</p>
                </details>
                <div class="toolbar">
                    <Show when=move || !read_only()>
                        <button class="primary" on:click=move |_| save()>"Save"</button>
                    </Show>
                    <button on:click=move |_| form.set(None)>{move || if read_only() { "Close" } else { "Cancel" }}</button>
                </div>
            </div>
            </crate::ux::Modal>
        </Show>
        <table>
            <thead><tr><th>"Policy"</th><th>"Description"</th><th>"Source"</th><th></th></tr></thead>
            <tbody>
                <For each=visible key=|p| format!("{p:?}") let:policy>
                    {
                        let read_only = policy.builtin || !policy.source.is_empty();
                        let id = policy.policy_id.clone();
                        let origin = if policy.builtin {
                            view! { <span class="badge unknown">"Shipped role"</span> }.into_any()
                        } else {
                            crate::links::defined_by(&policy.source)
                        };
                        let edited = policy.clone();
                        view! {
                            <tr>
                                <td>{crate::links::link(crate::links::policy_url(&id), id.clone())}</td>
                                <td>{(!policy.builtin).then(|| policy.description.clone())}</td>
                                <td>{origin}</td>
                                <td class="actions"><div class="row-buttons">
                                    {(!read_only).then(|| view! {
                                        <button on:click=move |_| form.set(Some(PolicyForm::from_policy(&edited)))>"Edit"</button>
                                        <button class="danger" on:click=move |_| {
                                            let id = id.clone();
                                            crate::ux::confirm_then(
                                                Ask::danger("Delete this policy?", format!("Delete the policy {id}? The rights it grants are withdrawn at once."), "Delete"),
                                                move || delete(id),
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
        <crate::ux::EmptyList what="policy" shown=Signal::derive(move || visible().len()) total=Signal::derive(move || policies.with(Vec::len)) error />
    }
}

// ---------------------------------------------------------------- revocation

/// The deny lists of D13 (settings keys, see `regencylib::model`).
const DENY_LISTS: [(&str, &str, &str); 3] = [
    ("revoked_hosts", "Hosts", "web-02"),
    ("revoked_serials", "Certificate serial numbers", "7f3a…"),
    (
        "revoked_fingerprints",
        "Certificate fingerprints (SHA-256)",
        "AB:CD:…",
    ),
];

/// One entry per line (or comma separated) → JSON list.
fn lines_to_list(text: &str) -> String {
    let items: Vec<&str> = text
        .split(['\n', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    Value::from(items).to_string()
}

fn list_to_lines(value: &Value) -> String {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Agent-based hosts refused by the agent gateway (D13 deny list), on the
/// Security page.
#[component]
pub fn Revocation() -> impl IntoView {
    let session = expect_context::<Session>();
    let lists = DENY_LISTS.map(|_| RwSignal::new(String::new()));
    let message: Message = RwSignal::new(None);
    let load = move || {
        spawn_local(async move {
            match client()
                .get_settings(authed(api::GetSettingsRequest {}, &session.token()))
                .await
            {
                Ok(response) => {
                    let values: Value = serde_json::from_str(&response.into_inner().settings_json)
                        .unwrap_or_default();
                    for ((key, _, _), list) in DENY_LISTS.iter().zip(lists) {
                        let _ = list.try_set(list_to_lines(&values[*key]));
                    }
                }
                Err(status) => report(message, session, Err(status)),
            }
        });
    };
    load();
    let save = move || {
        let values: Vec<(String, String)> = DENY_LISTS
            .iter()
            .zip(lists)
            .map(|((key, _, _), list)| (key.to_string(), lines_to_list(&list.get_untracked())))
            .collect();
        spawn_local(async move {
            for (key, value_json) in values {
                let request = api::SetSettingsRequest {
                    command_id: command_id("revocation"),
                    key,
                    value_json,
                };
                if let Err(status) = client()
                    .set_settings(authed(request, &session.token()))
                    .await
                {
                    return report(message, session, Err(status));
                }
            }
            report(message, session, Ok("revocations saved".to_string()));
            set_timeout(load, RELOAD_AFTER);
        });
    };
    view! {
        <h2 title="Agent-based hosts refused by the agent gateway">"Revoked hosts and certificates"</h2>
        {message_view(message)}
        <div class="card form">
            {DENY_LISTS.iter().zip(lists).map(|((_, label, placeholder), list)| view! {
                <label>{*label}
                    <textarea spellcheck="false" rows="4" placeholder=*placeholder
                        prop:value=move || list.get() on:input=move |ev| list.set(event_target_value(&ev))></textarea>
                </label>
            }).collect::<Vec<_>>()}
            <div class="toolbar">
                <button class="primary" on:click=move |_| save()>"Save"</button>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_roles_then_the_groups_in_use() {
        let users = [api::User {
            groups: vec!["dba".into(), "admins".into()],
            ..Default::default()
        }];
        let known = known_groups(&users);
        assert_eq!(known.len(), ROLE_GROUPS.len() + 1);
        assert_eq!(known[ROLE_GROUPS.len()].0, "dba");
    }

    #[test]
    fn user_form_checks_what_backend_would_refuse() {
        let mut form = UserForm {
            name: "alice".into(),
            ..Default::default()
        };
        assert!(form.to_request().is_err(), "new user without password");
        form.password = "short".into();
        form.confirm = "short".into();
        assert!(form.to_request().is_err());
        form.password = "a long enough one".into();
        assert!(form.to_request().is_err(), "confirmation differs");
        form.confirm = form.password.clone();
        form.groups = vec!["operators".into(), "ops".into()];
        let request = form.to_request().unwrap();
        assert_eq!(request.groups, ["operators", "ops"]);
        form.name = "a.b".into();
        assert!(form.to_request().is_err());

        let robot = UserForm {
            name: "ci".into(),
            service_account: true,
            ..Default::default()
        };
        assert!(robot.to_request().unwrap().password.is_empty());
        let existing = UserForm {
            name: "bob".into(),
            existing: true,
            ..Default::default()
        };
        assert!(existing.to_request().is_ok(), "password kept");
    }

    #[test]
    fn policy_ids_are_checked() {
        let mut form = PolicyForm::new();
        assert!(form.to_request().is_err());
        form.policy_id = "builtin-x".into();
        assert!(form.to_request().is_err());
        form.policy_id = " dba ".into();
        assert_eq!(form.to_request().unwrap().policy_id, "dba");
    }

    #[test]
    fn deny_lists_round_trip_as_lines() {
        assert_eq!(
            lines_to_list(" web-02\n\nweb-03, db-01 "),
            r#"["web-02","web-03","db-01"]"#
        );
        assert_eq!(list_to_lines(&serde_json::json!(["a", "b"])), "a\nb");
        assert_eq!(list_to_lines(&Value::Null), "");
    }
}
