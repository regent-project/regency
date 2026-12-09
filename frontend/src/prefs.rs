//! D36: the signed-in user's profile: preferences kept by regency (so they
//! follow the user from browser to browser), password and sessions.
//!
//! The preferences live in a thread-local signal, like `ux`'s, so plain
//! functions (`client::format_ms`, `ux::when`) follow them.

use std::cell::Cell;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::hooks::use_navigate;

use crate::client::{api, authed, client, command_id, save_token, storage};
use crate::{Session, Theme, icons, ux};

thread_local! {
    static PREFS: Cell<Option<RwSignal<api::Preferences>>> = const { Cell::new(None) };
}

fn prefs() -> Option<RwSignal<api::Preferences>> {
    PREFS.get()
}

/// Times in UTC rather than the browser's time zone (read untracked: views
/// showing times are rebuilt by their own data soon enough).
pub fn utc() -> bool {
    prefs().is_some_and(|p| p.with_untracked(|p| p.timezone == "utc"))
}

/// Timestamps written out rather than relative ("5 min ago"); tracked.
pub fn absolute_times() -> bool {
    prefs().is_some_and(|p| p.with(|p| p.timestamps == "absolute"))
}

/// The theme a preference stands for: `system` (or the default) follows the
/// browser's setting.
fn resolved_theme(theme: &str) -> &'static str {
    match theme {
        "dark" => "dark",
        "light" => "light",
        _ => {
            let dark = web_sys::window()
                .and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten())
                .is_some_and(|m| m.matches());
            if dark { "dark" } else { "light" }
        }
    }
}

/// Shows `theme` and remembers it in the browser for the first paint of
/// the next visit (`index.html`).
fn apply_theme(Theme(current): Theme, theme: &str) {
    let shown = resolved_theme(theme);
    if let Some(root) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    {
        let _ = root.set_attribute("data-theme", shown);
    }
    if let Some(storage) = storage() {
        let _ = match theme {
            "light" | "dark" => storage.set_item(Theme::KEY, theme),
            _ => storage.remove_item(Theme::KEY),
        };
    }
    current.set(shown);
}

/// The page a start-page preference opens.
fn start_path(start_page: &str) -> Option<&'static str> {
    match start_page {
        "attention" => Some("/attention"),
        "hosts" => Some("/hosts"),
        "jobs" => Some("/jobs"),
        _ => None,
    }
}

async fn save(session: Session, preferences: api::Preferences) -> Result<(), tonic::Status> {
    let request = api::SetPreferencesRequest {
        command_id: command_id("prefs"),
        preferences: Some(preferences),
    };
    client()
        .set_preferences(authed(request, &session.token()))
        .await
        .map(|_| ())
        .inspect_err(|status| session.check(status))
}

/// The topbar's light / dark button: shows the other theme and keeps it as
/// the user's preference.
pub fn toggle_theme(session: Session, theme: Theme) {
    let next = if theme.0.get_untracked() == "dark" {
        "light"
    } else {
        "dark"
    };
    apply_theme(theme, next);
    let Some(signal) = prefs() else { return };
    signal.update(|p| p.theme = next.to_string());
    let preferences = signal.get_untracked();
    spawn_local(async move {
        if let Err(status) = save(session, preferences).await {
            ux::toast_error(format!("Theme not saved: {}", status.message()));
        }
    });
}

/// Loads the profile once signed in: applies the theme and, when the app
/// was opened on the Live view, goes to the user's start page. Mounted once
/// inside the router.
#[component]
pub fn PrefsLoader() -> impl IntoView {
    let session = expect_context::<Session>();
    let theme = expect_context::<Theme>();
    let signal = RwSignal::new(api::Preferences::default());
    PREFS.set(Some(signal));
    let navigate = use_navigate();
    let opened_on_map = on_live_view();
    spawn_local(async move {
        let profile = match client()
            .get_profile(authed(api::GetProfileRequest {}, &session.token()))
            .await
        {
            Ok(profile) => profile.into_inner(),
            Err(status) => {
                session.check(&status);
                return;
            }
        };
        let preferences = profile.preferences.unwrap_or_default();
        if !preferences.theme.is_empty() {
            apply_theme(theme, &preferences.theme);
        }
        if opened_on_map
            && on_live_view()
            && let Some(path) = start_path(&preferences.start_page)
        {
            navigate(
                path,
                NavigateOptions {
                    replace: true,
                    ..NavigateOptions::default()
                },
            );
        }
        let _ = signal.try_set(preferences);
    });
}

/// On the Live view, without a query (`/?host=…`, `/?repl=1` are links to
/// follow, not a plain opening).
fn on_live_view() -> bool {
    web_sys::window().is_some_and(|w| {
        let location = w.location();
        location.pathname().is_ok_and(|p| p == "/") && location.search().is_ok_and(|s| s.is_empty())
    })
}

const THEMES: [(&str, &str); 3] = [
    ("system", "Same as the system"),
    ("light", "Light"),
    ("dark", "Dark"),
];
const TIMESTAMPS: [(&str, &str); 2] = [
    ("relative", "Relative (5 min ago), exact time on hover"),
    ("absolute", "Date and time"),
];
const TIMEZONES: [(&str, &str); 2] = [("local", "This browser's time zone"), ("utc", "UTC")];
const START_PAGES: [(&str, &str); 4] = [
    ("map", "Live view"),
    ("attention", "Needs attention"),
    ("hosts", "Hosts"),
    ("jobs", "Jobs"),
];

/// A select over `options`; the empty value reads as the first option.
fn choice(
    label: &'static str,
    options: &'static [(&'static str, &'static str)],
    value: RwSignal<String>,
) -> impl IntoView {
    view! {
        <label>{label}
            <select on:change=move |ev| value.set(event_target_value(&ev))>
                {options.iter().map(|(key, text)| {
                    let selected = move || {
                        let v = value.get();
                        v == *key || (v.is_empty() && *key == options[0].0)
                    };
                    view! { <option value=*key prop:selected=selected>{*text}</option> }
                }).collect::<Vec<_>>()}
            </select>
        </label>
    }
}

fn via_text(via: &str) -> &'static str {
    match via {
        "session" => "password (session)",
        "api_token" => "API token",
        "oidc" => "identity provider (OIDC)",
        "anonymous" => "no credentials (security level 0)",
        _ => "unknown",
    }
}

/// `/profile`: who the user is, their preferences, password and sessions.
#[component]
pub fn ProfilePage() -> impl IntoView {
    let session = expect_context::<Session>();
    let shown_theme = expect_context::<Theme>();
    let profile = RwSignal::new(None::<api::Profile>);
    let theme = RwSignal::new(String::new());
    let timestamps = RwSignal::new(String::new());
    let timezone = RwSignal::new(String::new());
    let start_page = RwSignal::new(String::new());
    let load = move || {
        spawn_local(async move {
            match client()
                .get_profile(authed(api::GetProfileRequest {}, &session.token()))
                .await
            {
                Ok(response) => {
                    let response = response.into_inner();
                    let preferences = response.preferences.clone().unwrap_or_default();
                    let _ = theme.try_set(preferences.theme);
                    let _ = timestamps.try_set(preferences.timestamps);
                    let _ = timezone.try_set(preferences.timezone);
                    let _ = start_page.try_set(preferences.start_page);
                    let _ = profile.try_set(Some(response));
                }
                Err(status) => {
                    session.check(&status);
                    ux::toast_error(format!("Profile not loaded: {}", status.message()));
                }
            }
        });
    };
    load();
    let save_preferences = move |_| {
        let preferences = api::Preferences {
            theme: theme.get_untracked(),
            timestamps: timestamps.get_untracked(),
            timezone: timezone.get_untracked(),
            start_page: start_page.get_untracked(),
        };
        apply_theme(shown_theme, &preferences.theme);
        if let Some(signal) = prefs() {
            signal.set(preferences.clone());
        }
        spawn_local(async move {
            match save(session, preferences).await {
                Ok(()) => ux::toast("Preferences saved"),
                Err(status) => ux::toast_error(format!("Not saved: {}", status.message())),
            }
        });
    };

    let current = RwSignal::new(String::new());
    let new = RwSignal::new(String::new());
    let again = RwSignal::new(String::new());
    let problem = Memo::new(move |_| {
        let (n, a) = (new.get(), again.get());
        if n.is_empty() {
            None
        } else if n.chars().count() < 12 {
            Some("at least 12 characters")
        } else if !a.is_empty() && a != n {
            Some("the two new passwords differ")
        } else {
            None
        }
    });
    let can_change = move || {
        !current.get().is_empty()
            && !new.get().is_empty()
            && new.get() == again.get()
            && problem.get().is_none()
    };
    let use_token = move |response: api::LoginResponse| {
        save_token(Some(&response.token));
        session.set_pending(&response.pending_step);
        session.token.set(Some(response.token));
    };
    let change_password = move |_| {
        let request = api::ChangePasswordRequest {
            command_id: command_id("password"),
            current_password: current.get_untracked(),
            new_password: new.get_untracked(),
        };
        spawn_local(async move {
            match client()
                .change_password(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    use_token(response.into_inner());
                    current.set(String::new());
                    new.set(String::new());
                    again.set(String::new());
                    ux::toast("Password changed; your other sessions are signed out");
                }
                Err(status) => {
                    session.check(&status);
                    ux::toast_error(status.message().to_string());
                }
            }
        });
    };
    let sign_out_others = move |_| {
        ux::confirm_then(
            ux::Ask::plain(
                "Sign out your other sessions?",
                "Every other browser or device signed in with your account has to log in again. This one stays signed in.",
                "Sign out others",
            ),
            move || {
                let request = api::SignOutOtherSessionsRequest {
                    command_id: command_id("signout"),
                };
                spawn_local(async move {
                    match client()
                        .sign_out_other_sessions(authed(request, &session.token()))
                        .await
                    {
                        Ok(response) => {
                            use_token(response.into_inner());
                            ux::toast("Your other sessions are signed out");
                            load();
                        }
                        Err(status) => {
                            session.check(&status);
                            ux::toast_error(status.message().to_string());
                        }
                    }
                });
            },
        );
    };

    view! {
        <h1>"Profile"</h1>
        <div class="profile">
        {move || profile.get().map(|p| {
            let groups = if p.groups.is_empty() { "none".to_string() } else { p.groups.join(", ") };
            let local = p.local_account;
            let password = p.password_change;
            let sessions = local && p.authenticated_by == "session";
            let reset = p.sessions_after;
            view! {
                <section class="card">
                    <h2>"Account"</h2>
                    <dl>
                        <dt>"Name"</dt><dd><b>{p.name.clone()}</b>
                            {p.bootstrap_admin.then(|| view! { " " <span class="badge unknown" title="Created at installation; always authorized; can be disabled, not deleted">"bootstrap admin"</span> })}
                        </dd>
                        <dt>"Principal"</dt><dd><code>{p.principal.clone()}</code></dd>
                        <dt>"Groups"</dt><dd>{groups}</dd>
                        <dt>"Signed in with"</dt><dd>{via_text(&p.authenticated_by)}</dd>
                        <dt>"Account"</dt><dd>{if local { "local account of regency" } else { "managed by your identity provider" }}</dd>
                        {(p.password_changed_at > 0).then(|| view! {
                            <dt>"Password changed"</dt><dd>{ux::when(p.password_changed_at * 1000)}</dd>
                        })}
                        {(p.password_expires_at > 0).then(|| view! {
                            <dt>"Password expires"</dt><dd>{crate::client::format_ms(p.password_expires_at * 1000)}</dd>
                        })}
                        {p.mfa_required.then(|| view! {
                            <dt>"Second factor"</dt><dd>"required for every local user"</dd>
                        })}
                    </dl>
                </section>
                <section class="card form">
                    <h2>"Preferences"</h2>
                    <p class="muted small">"Kept by regency: they follow you to every browser."</p>
                    {choice("Theme", &THEMES, theme)}
                    {choice("Timestamps", &TIMESTAMPS, timestamps)}
                    {choice("Time zone", &TIMEZONES, timezone)}
                    {choice("Start page (when opening regency)", &START_PAGES, start_page)}
                    <div class="toolbar"><button class="primary" on:click=save_preferences>"Save preferences"</button></div>
                </section>
                {password.then(|| view! {
                    <section class="card form">
                        <h2>"Password"</h2>
                        <label>"Current password"
                            <input type="password" autocomplete="current-password" prop:value=move || current.get()
                                on:input=move |ev| current.set(event_target_value(&ev)) />
                        </label>
                        <label>"New password (at least 12 characters)"
                            <input type="password" autocomplete="new-password" prop:value=move || new.get()
                                on:input=move |ev| new.set(event_target_value(&ev)) />
                        </label>
                        <label>"New password again"
                            <input type="password" autocomplete="new-password" prop:value=move || again.get()
                                on:input=move |ev| again.set(event_target_value(&ev)) />
                        </label>
                        {move || problem.get().map(|p| view! { <p class="error small">{p}</p> })}
                        <div class="toolbar">
                            <button class="primary" disabled=move || !can_change() on:click=change_password>"Change password"</button>
                            <span class="muted small">"Your other sessions are signed out."</span>
                        </div>
                    </section>
                })}
                {p.mfa_available.then(|| view! {
                    <crate::mfa::TwoFactorCard enabled=p.mfa_enabled codes_left=p.recovery_codes_left
                        reload=Callback::new(move |()| { load(); refresh_pending(session, 1500); }) />
                })}
                {(local && !password).then(|| view! {
                    <section class="card">
                        <h2>"Password"</h2>
                        <p class="muted">"Password login is disabled for this account at this security level (D19 level 3): use OIDC or an API token."</p>
                    </section>
                })}
                {sessions.then(|| view! {
                    <section class="card">
                        <h2>"Sessions"</h2>
                        <p class="muted small">{if reset > 0 {
                            view! { "Other sessions last signed out " {ux::when(reset * 1000)} "." }.into_any()
                        } else {
                            view! { "Sessions end on their own after a while; sign the others out if you lost a device or left a session open." }.into_any()
                        }}</p>
                        <div class="toolbar">
                            <button on:click=sign_out_others><icons::Icon name="logout" />"Sign out other sessions"</button>
                        </div>
                    </section>
                })}
            }
        })}
        </div>
    }
}

/// D39: asks api again what the account must do first, after `delay_ms`
/// (a change goes through recorder before api sees it).
pub fn refresh_pending(session: Session, delay_ms: i32) {
    spawn_local(async move {
        if delay_ms > 0 {
            crate::pages::sleep_ms(delay_ms).await;
        }
        match client()
            .who_am_i(authed(api::WhoAmIRequest {}, &session.token()))
            .await
        {
            Ok(me) => session.set_pending(&me.into_inner().pending_step),
            Err(status) => session.check(&status),
        }
    });
}

fn pending_text(step: &str) -> &'static str {
    match step {
        "change_password" => {
            "Your password must be changed before you go on: it was set by an administrator, or it is too old."
        }
        "set_up_second_factor" => {
            "Two-factor authentication is required: set it up with an authenticator app before you go on."
        }
        _ => "Your account needs an action before you go on.",
    }
}

/// D39: what a signed-in account sees while a step is pending: only its
/// profile (password, second factor), nothing of the fleet.
#[component]
pub fn PendingStepPage() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="pending-step">
            <header class="topbar">
                <span class="sidebar-brand"><img src="/regent-logo.png" alt="" /><span>"regency"</span></span>
                <span class="spacer"></span>
                <button on:click=move |_| {
                    save_token(None);
                    session.pending.set(None);
                    session.token.set(None);
                }><icons::Icon name="logout" />"Log out"</button>
            </header>
            <main>
                <p class="warning">{move || pending_text(&session.pending.get().unwrap_or_default())}</p>
                <ProfilePage />
            </main>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_pages_open_their_route() {
        assert_eq!(start_path(""), None);
        assert_eq!(start_path("map"), None);
        assert_eq!(start_path("attention"), Some("/attention"));
        for (key, _) in START_PAGES.iter().skip(1) {
            assert!(start_path(key).is_some(), "{key}");
        }
    }

    #[test]
    fn explicit_themes_ignore_the_system() {
        assert_eq!(resolved_theme("dark"), "dark");
        assert_eq!(resolved_theme("light"), "light");
    }
}
