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
    static LOADED: Cell<Option<RwSignal<bool>>> = const { Cell::new(None) };
}

fn prefs() -> Option<RwSignal<api::Preferences>> {
    PREFS.get()
}

/// Creates the preferences signals under the app's root owner: the pages
/// of a pending step (D39) read them while the signed-in branch, where
/// `PrefsLoader` runs, is disposed.
pub fn init() {
    PREFS.set(Some(RwSignal::new(api::Preferences::default())));
    LOADED.set(Some(RwSignal::new(false)));
}

/// Reads the preferences (tracked); `None` before the profile loader runs.
pub fn read<R>(f: impl FnOnce(&api::Preferences) -> R) -> Option<R> {
    prefs().map(|p| p.with(f))
}

/// The profile has been read (tracked): defaults applied from then on
/// are the user's, not the empty ones.
pub fn loaded() -> bool {
    LOADED.get().is_some_and(|l| l.get())
}

/// D57: changes a preference where it is seen and keeps it in the profile.
pub fn change(session: Session, f: impl FnOnce(&mut api::Preferences)) {
    let Some(signal) = prefs() else { return };
    signal.update(f);
    let preferences = signal.get_untracked();
    spawn_local(async move {
        if let Err(status) = save(session, preferences).await {
            ux::toast_error(format!("Preference not saved: {}", status.message()));
        }
    });
}

/// Absolute dates as ISO 8601 (`iso`), in the browser's locale (`locale`)
/// or as `2026-12-12 18:03:49` (default).
pub fn date_format() -> String {
    prefs()
        .map(|p| p.with_untracked(|p| p.date_format.clone()))
        .unwrap_or_default()
}

/// D57: masthead counters the user can hide (the change freeze is always
/// shown).
pub const MASTHEAD: [(&str, &str); 4] = [
    ("fleet", "Fleet (hosts by state)"),
    ("jobs", "Jobs in progress"),
    ("approvals", "Applies to approve"),
    ("activity", "Runs in progress by the team"),
];

/// Whether the masthead shows `counter` (tracked).
pub fn masthead_shows(counter: &str) -> bool {
    read(|p| !p.masthead_hidden.iter().any(|h| h == counter)).unwrap_or(true)
}

/// D57: what the map draws, read on each frame (untracked).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapDrawing {
    /// Host names (and engine badges) from this many screen pixels of
    /// name font size.
    pub names_px: f64,
    pub engine_badges: bool,
    pub comment_badges: bool,
    pub pause_badges: bool,
    pub flow: bool,
}

pub fn map_drawing() -> MapDrawing {
    let map = prefs()
        .and_then(|p| p.with_untracked(|p| p.map.clone()))
        .unwrap_or_default();
    let shown = |badge: &str| !map.hidden_badges.iter().any(|b| b == badge);
    MapDrawing {
        names_px: match map.names.as_str() {
            "near" => 10.0,
            "far" => 4.5,
            _ => 7.0,
        },
        engine_badges: shown("engine"),
        comment_badges: shown("comments"),
        pause_badges: shown("pause"),
        flow: map.flow != "off",
    }
}

/// D57 density: `data-density` on the document, read by the CSS.
fn apply_density(density: &str) {
    if let Some(root) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    {
        let _ = if density == "compact" {
            root.set_attribute("data-density", "compact")
        } else {
            root.remove_attribute("data-density")
        };
    }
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
    let (Some(signal), Some(loaded)) = (PREFS.get(), LOADED.get()) else {
        return;
    };
    signal.set(api::Preferences::default());
    loaded.set(false);
    Effect::new(move |_| signal.with(|p| apply_density(&p.density)));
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
        let start = if opened_on_map && on_live_view() {
            match preferences.start_page.strip_prefix("view:") {
                Some(view_id) => view_path(session, view_id).await,
                None => start_path(&preferences.start_page).map(str::to_string),
            }
        } else {
            None
        };
        if let Some(path) = start
            && on_live_view()
        {
            navigate(
                &path,
                NavigateOptions {
                    replace: true,
                    ..NavigateOptions::default()
                },
            );
        }
        let _ = signal.try_set(preferences);
        let _ = loaded.try_set(true);
    });
}

/// The URL of a saved view (D38), if it still exists.
async fn view_path(session: Session, view_id: &str) -> Option<String> {
    let request = api::ListViewsRequest {
        page: String::new(),
    };
    let views = client()
        .list_views(authed(request, &session.token()))
        .await
        .ok()?
        .into_inner()
        .views;
    views
        .into_iter()
        .find(|v| v.view_id == view_id)
        .map(|v| view_href(&v))
}

/// Where a saved view opens.
pub fn view_href(view: &api::SavedView) -> String {
    let path = match view.page.as_str() {
        "hosts" => "/hosts",
        "jobs" => "/jobs",
        _ => "/",
    };
    if view.query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", view.query.trim_start_matches('?'))
    }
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

/// The start page: one of the main pages or a saved view (D57).
#[component]
fn StartPageChoice(value: RwSignal<String>) -> impl IntoView {
    let session = expect_context::<Session>();
    let views = RwSignal::new(Vec::<api::SavedView>::new());
    spawn_local(async move {
        let request = api::ListViewsRequest {
            page: String::new(),
        };
        if let Ok(response) = client().list_views(authed(request, &session.token())).await {
            let _ = views.try_set(response.into_inner().views);
        }
    });
    view! {
        <label>"Start page (when opening regency)"
            <select on:change=move |ev| value.set(event_target_value(&ev))>
                {START_PAGES.iter().map(|(key, text)| {
                    let selected = move || {
                        let v = value.get();
                        v == *key || (v.is_empty() && *key == START_PAGES[0].0)
                    };
                    view! { <option value=*key prop:selected=selected>{*text}</option> }
                }).collect_view()}
                {move || views.get().into_iter().map(|v| {
                    let key = format!("view:{}", v.view_id);
                    let selected = {
                        let key = key.clone();
                        move || value.get() == key
                    };
                    view! { <option value=key prop:selected=selected>{format!("Saved view: {}", v.name)}</option> }
                }).collect_view()}
            </select>
        </label>
    }
}

/// D57: forgets every display choice (the D36 preferences stay).
fn reset_display(p: &mut api::Preferences) {
    *p = api::Preferences {
        theme: std::mem::take(&mut p.theme),
        timestamps: std::mem::take(&mut p.timestamps),
        timezone: std::mem::take(&mut p.timezone),
        start_page: std::mem::take(&mut p.start_page),
        ..api::Preferences::default()
    };
}

fn map_of(p: &api::Preferences) -> api::MapPrefs {
    p.map.clone().unwrap_or_default()
}

fn edit_map(session: Session, f: impl FnOnce(&mut api::MapPrefs)) {
    change(session, |p| {
        let mut map = map_of(p);
        f(&mut map);
        p.map = Some(map);
    });
}

/// A select changing a display preference at once.
fn live_choice(
    label: &'static str,
    options: &'static [(&'static str, &'static str)],
    current: impl Fn() -> String + Send + Sync + 'static,
    set: impl Fn(String) + Send + Sync + 'static + Copy,
) -> impl IntoView {
    let current = std::sync::Arc::new(current);
    view! {
        <label>{label}
            <select on:change=move |ev| set(event_target_value(&ev))>
                {options.iter().map(|(key, text)| {
                    let current = current.clone();
                    let selected = move || {
                        let v = current();
                        v == *key || (v.is_empty() && *key == options[0].0)
                    };
                    view! { <option value=*key prop:selected=selected>{*text}</option> }
                }).collect_view()}
            </select>
        </label>
    }
}

const DENSITIES: [(&str, &str); 2] = [
    ("comfortable", "Comfortable"),
    ("compact", "Compact (smaller rows and paddings)"),
];
const DATE_FORMATS: [(&str, &str); 3] = [
    ("", "2026-12-12 18:03:49"),
    ("iso", "ISO 8601 (2026-12-12T18:03:49+01:00)"),
    ("locale", "This browser's language"),
];
const MAP_NAMES: [(&str, &str); 3] = [
    ("default", "At the usual zoom"),
    ("near", "Only zoomed in closer"),
    ("far", "Already from farther"),
];
const MAP_FLOW: [(&str, &str); 2] = [
    (
        "on",
        "On (off anyway when the system asks for reduced motion)",
    ),
    ("off", "Off"),
];
const BADGES: [(&str, &str); 3] = [
    ("engine", "Engine (R, A)"),
    ("comments", "Comments (i)"),
    ("pause", "Paused hosts"),
];

/// D57: the Profile's Display card: every display choice, changed here or
/// where it is seen, each with its reset. Display only.
#[component]
fn DisplayCard() -> impl IntoView {
    let session = expect_context::<Session>();
    let current = move || read(Clone::clone).unwrap_or_default();
    let views = RwSignal::new(Vec::<api::SavedView>::new());
    spawn_local(async move {
        let request = api::ListViewsRequest {
            page: String::new(),
        };
        if let Ok(response) = client().list_views(authed(request, &session.token())).await {
            let _ = views.try_set(response.into_inner().views);
        }
    });
    view! {
        <section class="card form">
            <h2>"Display"</h2>
            <p class="muted small">"Only how regency looks for you: nothing here changes what you may do. Changes apply at once."</p>
            {live_choice("Density", &DENSITIES, move || current().density,
                move |v| change(session, move |p| p.density = if v == "comfortable" { String::new() } else { v }))}
            {live_choice("Absolute dates", &DATE_FORMATS, move || current().date_format,
                move |v| change(session, move |p| p.date_format = v))}
            <fieldset>
                <legend>"Top bar"</legend>
                {MASTHEAD.iter().map(|(key, text)| {
                    let key = *key;
                    view! {
                        <label class="inline">
                            <input type="checkbox" prop:checked=move || masthead_shows(key)
                                on:change=move |ev| {
                                    let on = event_target_checked(&ev);
                                    change(session, move |p| {
                                        p.masthead_hidden.retain(|h| h != key);
                                        if !on {
                                            p.masthead_hidden.push(key.to_string());
                                        }
                                    });
                                } />
                            {*text}
                        </label>
                    }
                }).collect_view()}
            </fieldset>
            <fieldset>
                <legend>"Live view (map)"</legend>
                <p class="small">{move || {
                    let map = map_of(&current());
                    match map.display.as_str() {
                        "" => "Opens as you last left it in this browser. Use Make default in its toolbar to choose.".to_string(),
                        "labels" => format!("Opens by labels ({}), links {}.",
                            if map.label_keys.is_empty() { "no key".to_string() } else { map.label_keys.join(", ") },
                            if map.links == "per_host" { "per host" } else { "grouped" }),
                        _ => format!("Opens by assignment, links {}.", if map.links == "per_host" { "per host" } else { "grouped" }),
                    }
                }}
                    " " <button class="link small" on:click=move |_| edit_map(session, |m| {
                        m.display.clear();
                        m.label_keys.clear();
                        m.links.clear();
                    })>"Reset"</button>
                </p>
                {live_choice("Moving links (flow)", &MAP_FLOW, move || map_of(&current()).flow,
                    move |v| edit_map(session, move |m| m.flow = if v == "on" { String::new() } else { v }))}
                {live_choice("Host names", &MAP_NAMES, move || map_of(&current()).names,
                    move |v| edit_map(session, move |m| m.names = if v == "default" { String::new() } else { v }))}
                <div class="inline-checks">
                    <span class="small">"Badges: "</span>
                    {BADGES.iter().map(|(key, text)| {
                        let key = *key;
                        view! {
                            <label class="inline">
                                <input type="checkbox"
                                    prop:checked=move || !map_of(&current()).hidden_badges.iter().any(|b| b == key)
                                    on:change=move |ev| {
                                        let on = event_target_checked(&ev);
                                        edit_map(session, move |m| {
                                            m.hidden_badges.retain(|b| b != key);
                                            if !on {
                                                m.hidden_badges.push(key.to_string());
                                            }
                                        });
                                    } />
                                {*text}
                            </label>
                        }
                    }).collect_view()}
                </div>
            </fieldset>
            <fieldset>
                <legend>"Sidebar"</legend>
                <p class="small">{move || {
                    let s = current().sidebar.unwrap_or_default();
                    if s.hidden.is_empty() && s.order.is_empty() && s.pinned.is_empty() {
                        "As shipped. Customize it at the bottom of the sidebar.".to_string()
                    } else {
                        format!("{} hidden, {} reordered, {} pinned.", s.hidden.len(), s.order.len(), s.pinned.len())
                    }
                }}
                    " " <button class="link small" on:click=move |_| change(session, |p| p.sidebar = None)>"Reset"</button>
                </p>
            </fieldset>
            <fieldset>
                <legend>"Tables"</legend>
                {crate::columns::TABLES.iter().map(|(table, name)| {
                    let table = *table;
                    view! {
                        <p class="small">{*name}": "
                            {move || if crate::columns::customized(&current(), table) {
                                "your columns, rows or sort"
                            } else {
                                "as shipped (Columns menu above the table)"
                            }}
                            " " <button class="link small" on:click=move |_| change(session, move |p| crate::columns::reset(p, table))>"Reset"</button>
                        </p>
                    }
                }).collect_view()}
            </fieldset>
            <fieldset>
                <legend>"Default views"</legend>
                {move || {
                    let defaults = current().default_views;
                    if defaults.is_empty() {
                        view! { <p class="small muted">"None: pages open without filters. Make default in a page's Views menu."</p> }.into_any()
                    } else {
                        defaults.into_iter().map(|d| {
                            let page = d.page.clone();
                            let name = views.with(|v| v.iter().find(|v| v.view_id == d.view_id).map(|v| v.name.clone()))
                                .unwrap_or_else(|| "(deleted view)".to_string());
                            let page_name = match d.page.as_str() {
                                "map" => "Live view".to_string(),
                                "hosts" => "Hosts".to_string(),
                                "jobs" => "Jobs".to_string(),
                                other => other.to_string(),
                            };
                            view! {
                                <p class="small">{format!("{page_name}: {name}")}
                                    " " <button class="link small" on:click=move |_| {
                                        let page = page.clone();
                                        change(session, move |p| p.default_views.retain(|v| v.page != page));
                                    }>"Reset"</button>
                                </p>
                            }
                        }).collect_view().into_any()
                    }
                }}
            </fieldset>
            <div class="toolbar">
                <button on:click=move |_| change(session, reset_display)>"Reset the whole display"</button>
            </div>
        </section>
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
            ..prefs().map(|p| p.get_untracked()).unwrap_or_default()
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
        let credential = crate::client::credential(&response);
        save_token(Some(&credential));
        session.set_pending(&response.pending_step);
        session.token.set(Some(credential));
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
            let session_user = p.authenticated_by == "session";
            let sessions = local && session_user;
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
                    <StartPageChoice value=start_page />
                    <div class="toolbar"><button class="primary" on:click=save_preferences>"Save preferences"</button></div>
                </section>
                <DisplayCard />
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
                        totp=p.totp_enabled keys=p.security_keys.clone() webauthn=p.webauthn_available
                        reload=Callback::new(move |()| { load(); refresh_pending(session, 1500); }) />
                })}
                {(local && !password).then(|| view! {
                    <section class="card">
                        <h2>"Password"</h2>
                        <p class="muted">"Password login is disabled for this account at this security level (D19 level 3): use OIDC or an API token."</p>
                    </section>
                })}
                {session_user.then(|| view! {
                    <section class="card">
                        <h2>"Sessions"</h2>
                        <p class="muted small">{if reset > 0 {
                            view! { "Other sessions last signed out " {ux::when(reset * 1000)} "." }.into_any()
                        } else {
                            view! { "Sessions end on their own after a while; end the others if you lost a device or left a session open." }.into_any()
                        }}</p>
                        <SessionList />
                        {sessions.then(|| view! {
                            <div class="toolbar">
                                <button on:click=sign_out_others><icons::Icon name="logout" />"Sign out other sessions"</button>
                            </div>
                        })}
                    </section>
                })}
            }
        })}
        </div>
    }
}

/// D60: the caller's own open sessions; any but this one can be ended.
#[component]
fn SessionList() -> impl IntoView {
    let session = expect_context::<Session>();
    let list = RwSignal::new(None::<Vec<api::Session>>);
    let load = move || {
        spawn_local(async move {
            match client()
                .list_sessions(authed(api::ListSessionsRequest {}, &session.token()))
                .await
            {
                Ok(response) => list.set(Some(response.into_inner().sessions)),
                Err(status) => session.check(&status),
            }
        });
    };
    load();
    let end = move |id: String| {
        let request = api::RevokeSessionRequest {
            command_id: command_id("session"),
            session_id: id,
        };
        spawn_local(async move {
            match client()
                .revoke_session(authed(request, &session.token()))
                .await
            {
                Ok(_) => {
                    ux::toast("Session ended");
                    set_timeout(load, std::time::Duration::from_millis(1500));
                }
                Err(status) => {
                    session.check(&status);
                    ux::toast_error(status.message().to_string());
                }
            }
        });
    };
    view! {
        {move || match list.get() {
            None => view! { <p class="muted small">"Loading…"</p> }.into_any(),
            Some(items) if items.is_empty() => view! {
                <p class="muted small">"No session recorded yet."</p>
            }.into_any(),
            Some(items) => view! {
                <table class="table compact">
                    <thead><tr><th>"Client"</th><th>"Address"</th><th>"Signed in"</th><th>"Last used"</th><th></th></tr></thead>
                    <tbody>
                    {items.into_iter().map(|s| {
                        let id = s.id.clone();
                        view! {
                            <tr>
                                <td title=s.agent.clone()>{browser_name(&s.agent)}
                                    {s.current.then(|| view! { " " <span class="badge compliant">"this one"</span> })}</td>
                                <td>{s.address.clone()}</td>
                                <td>{ux::when(s.created_at * 1000)}</td>
                                <td>{if s.last_used > 0 { ux::when(s.last_used * 1000).into_any() } else { "—".into_any() }}</td>
                                <td>{(!s.current).then(|| view! {
                                    <button class="small" on:click=move |_| end(id.clone())>"End"</button>
                                })}</td>
                            </tr>
                        }
                    }).collect_view()}
                    </tbody>
                </table>
            }.into_any(),
        }}
    }
}

/// "Firefox on Linux" from a user-agent, else the agent itself.
pub fn browser_name(agent: &str) -> String {
    let browser = [
        ("Edg/", "Edge"),
        ("OPR/", "Opera"),
        ("Firefox/", "Firefox"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
        ("regencyctl", "regencyctl"),
    ]
    .iter()
    .find(|(mark, _)| agent.contains(mark))
    .map(|(_, name)| *name);
    let system = [
        ("Windows", "Windows"),
        ("Android", "Android"),
        ("iPhone", "iOS"),
        ("iPad", "iOS"),
        ("Mac OS", "macOS"),
        ("Linux", "Linux"),
    ]
    .iter()
    .find(|(mark, _)| agent.contains(mark))
    .map(|(_, name)| *name);
    match (browser, system) {
        (Some(browser), Some(system)) => format!("{browser} on {system}"),
        (Some(browser), None) => browser.to_string(),
        _ if agent.is_empty() => "unknown client".to_string(),
        _ => agent.chars().take(40).collect(),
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
                    crate::client::sign_out(session);
                    session.pending.set(None);
                }><icons::Icon name="logout" />"Log out"</button>
            </header>
            <ux::UxHost />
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

#[cfg(test)]
mod session_tests {
    use super::browser_name;

    #[test]
    fn sessions_name_their_browser_and_system() {
        assert_eq!(
            browser_name("Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0"),
            "Firefox on Linux"
        );
        assert_eq!(
            browser_name(
                "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 Chrome/131.0 Safari/537.36 Edg/131.0"
            ),
            "Edge on Windows"
        );
        assert_eq!(browser_name("regencyctl/0.12.0"), "regencyctl");
        assert_eq!(browser_name(""), "unknown client");
    }
}
