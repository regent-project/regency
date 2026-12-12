//! regency production frontend (D14): Leptos, client-side rendering, talking
//! gRPC-Web to api.

mod admin;
mod builder;
mod canvas;
mod catalog;
mod client;
mod config;
mod desired;
mod feeds;
mod graphedit;
mod hostdefs;
mod icons;
mod jobchart;
mod labelpicker;
mod schedules;
mod selectorinput;
mod team;
mod term;
mod ux;
// D26: the same label selectors as the services (regencylib), for previews
mod adhoc;
mod attention;
mod audit;
#[path = "../../regencylib/src/labels.rs"]
#[allow(dead_code)] // parts only the services use
mod labels;
mod live;
mod map;
mod mfa;
mod onboarding;
mod pages;
mod pause;
mod prefs;
mod repl;
mod runs;
mod secrets;

use leptos::prelude::*;
use leptos_router::components::{A, Redirect, Route, Router, Routes};
use leptos_router::hooks::{use_location, use_query_map};
use leptos_router::path;

use crate::client::{save_token, saved_token, storage};

/// Session shared by every page.
#[derive(Clone, Copy)]
pub struct Session {
    pub token: RwSignal<Option<String>>,
    /// D39: what the account must do before anything else
    /// (`change_password`, `set_up_second_factor`).
    pub pending: RwSignal<Option<String>>,
    /// D47: `WhoAmIResponse.apply` ("unattended", "request", "").
    pub apply: RwSignal<String>,
}

impl Session {
    pub fn token(&self) -> String {
        self.token.get_untracked().unwrap_or_default()
    }

    /// Unauthenticated answers drop the session (back to the login form).
    pub fn check(&self, status: &tonic::Status) {
        if status.code() == tonic::Code::Unauthenticated {
            save_token(None);
            self.token.set(None);
        }
    }

    /// D47: Apply buttons say "Request Apply" when the caller's Applies
    /// become approval requests (reactive).
    pub fn request_only(&self) -> bool {
        self.apply.with(|a| a == "request")
    }

    pub fn apply_label(&self) -> &'static str {
        if self.request_only() {
            "Request Apply"
        } else {
            "Apply"
        }
    }

    pub fn set_pending(&self, step: &str) {
        let step = (!step.is_empty()).then(|| step.to_string());
        if self.pending.get_untracked() != step {
            self.pending.set(step);
        }
    }
}

/// Colour theme: `light` or `dark`, the `data-theme` attribute of `<html>`
/// (first set by `index.html` from the saved choice or the system's).
/// Canvas drawings track it to re-read their colours.
#[derive(Clone, Copy)]
pub struct Theme(pub RwSignal<&'static str>);

impl Theme {
    pub const KEY: &'static str = "regency.theme";

    fn load() -> Self {
        let current = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.document_element())
            .and_then(|e| e.get_attribute("data-theme"));
        Self(RwSignal::new(match current.as_deref() {
            Some("dark") => "dark",
            _ => "light",
        }))
    }
}

/// Sidebar folded to icons, remembered by the browser.
const NAV_KEY: &str = "regency.nav";

#[component]
fn NavItem(href: &'static str, icon: &'static str, label: &'static str) -> impl IntoView {
    view! {
        <A href=href attr:title=label>
            <span class="nav-icon"><icons::Icon name=icon /></span>
            <span class="nav-label">{label}</span>
        </A>
    }
}

/// The masthead's fleet counts: hosts per state. States needing action link
/// to the Needs attention page (`/attention?state=…`), the others to the
/// Hosts page filtered on that state (`/hosts?state=…`); the one shown is
/// marked. Each pill keeps its state's name (B4): only the less important
/// parts of the masthead give way on narrow screens.
#[component]
fn FleetStats() -> impl IntoView {
    let feeds = expect_context::<feeds::Feeds>();
    // in legend order, coloured like the map's dots
    let fleet = Memo::new(move |_| {
        let mut counts = feeds.fleet();
        counts.sort_by_key(|(state, _)| (map::tone(state).rank(), state.clone()));
        counts
    });
    let location = use_location();
    let query = use_query_map();
    let shown_state = Memo::new(move |_| {
        matches!(location.pathname.get().as_str(), "/hosts" | "/attention")
            .then(|| query.with(|q| q.get("state")))
            .flatten()
    });
    view! {
    <div class="stats" title="Hosts by state">
        <A href="/hosts" attr:class="stats-label" attr:title="All hosts">"Fleet"</A>
        <span class="stats-total">
            {move || if feeds.ready.get() {
                format!("{} hosts", fleet.with(|c| c.iter().map(|(_, n)| n).sum::<usize>()))
            } else {
                "loading…".to_string()
            }}
        </span>
        // each state: a link to the Hosts page filtered on it
        {move || fleet.get().into_iter().map(|(state, n)| {
            let page = if attention::needs_attention(&state) { "/attention" } else { "/hosts" };
            let href = format!("{page}?state={}", js_sys::encode_uri_component(&state));
            let title = format!("Show the {} hosts", state.replace('_', " "));
            let current = {
                let state = state.clone();
                move || shown_state.get().as_deref() == Some(state.as_str())
            };
            let style = format!("--tone: {}", map::tone(&state).css());
            view! {
                <A href=href attr:class=move || if current() { "stats-count current" } else { "stats-count" }
                    attr:title=title attr:style=style>
                    <i class="dot" aria-hidden="true"></i>
                    <span class="state">{state.replace('_', " ")}</span>
                    <b class="n">{n}</b>
                </A>
            }
        }).collect::<Vec<_>>()}
        <Show when=move || feeds.error.with(Option::is_some)>
            <span class="stats-warning" title=move || feeds.error.get().unwrap_or_default()><icons::Icon name="warning" />"Reconnecting…"</span>
        </Show>
    </div>    }
}

/// The signed-in user (avatar + name) and a dropdown with "Log out".
#[component]
fn UserMenu() -> impl IntoView {
    let session = expect_context::<Session>();
    let open = RwSignal::new(false);
    let about = RwSignal::new(false);
    view! {
        <Show when=move || about.get()>
            <ux::AboutDialog on_close=Callback::new(move |()| about.set(false)) />
        </Show>
        <div class="user-menu">
            <button class="user" aria-haspopup="menu" aria-expanded=move || open.get().to_string()
                on:click=move |_| open.update(|o| *o = !*o)>
                <pages::WhoAmI />
                <icons::Icon name="chevron-down" />
            </button>
            <Show when=move || open.get()>
                // a click anywhere else closes the menu
                <div class="menu-backdrop" on:click=move |_| open.set(false)></div>
                <div class="dropdown" role="menu">
                    <A href="/profile" attr:role="menuitem" on:click=move |_| open.set(false)>
                        <icons::Icon name="user" />"Profile and preferences"</A>
                    <div class="dropdown-sep"></div>
                    <a role="menuitem" href=ux::BOOK_URL target="_blank" rel="noopener"
                        on:click=move |_| open.set(false)><icons::Icon name="book" />"Documentation ↗"</a>
                    <button role="menuitem" on:click=move |_| { open.set(false); about.set(true); }>
                        <icons::Icon name="info" />"About regency"</button>
                    <button role="menuitem" title="Or press ? anywhere" on:click=move |_| {
                        open.set(false);
                        ux::show_shortcuts();
                    }><icons::Icon name="keyboard" />"Keyboard shortcuts"</button>
                    <div class="dropdown-sep"></div>
                    <button role="menuitem" on:click=move |_| {
                        save_token(None);
                        session.token.set(None);
                    }><icons::Icon name="logout" />"Log out"</button>
                </div>
            </Show>
        </div>
    }
}

/// "Needs attention" in the menu, with its count (A1).
#[component]
fn AttentionNav() -> impl IntoView {
    let feeds = expect_context::<feeds::Feeds>();
    let count = Memo::new(move |_| {
        feeds.hosts.with(|hosts| {
            hosts
                .values()
                .filter(|h| !attention::reasons(h).is_empty())
                .count()
        })
    });
    view! {
        <A href="/attention" attr:title="Hosts needing action">
            <span class="nav-icon"><icons::Icon name="warning" /></span>
            <span class="nav-label">"Needs attention"</span>
            <Show when=move || { count.get() > 0 }>
                <span class="nav-count">{move || count.get()}</span>
            </Show>
        </A>
    }
}

/// D38: approvals, with the number waiting for the user.
#[component]
fn ApprovalsNav() -> impl IntoView {
    let team = expect_context::<team::Team>();
    let count = Memo::new(move |_| {
        team.approvals
            .with(|a| a.iter().filter(|a| a.can_decide).count())
    });
    view! {
        <A href="/approvals" attr:title="Applies waiting for approval (change freeze)">
            <span class="nav-icon"><icons::Icon name="stamp" /></span>
            <span class="nav-label">"Approvals"</span>
            <Show when=move || { count.get() > 0 }>
                <span class="nav-count">{move || count.get()}</span>
            </Show>
        </A>
    }
}

#[component]
fn App() -> impl IntoView {
    let session = Session {
        token: RwSignal::new(saved_token()),
        pending: RwSignal::new(None),
        apply: RwSignal::new(String::new()),
    };
    provide_context(session);
    if session.token.get_untracked().is_some() {
        prefs::refresh_pending(session, 0);
    }
    let theme = Theme::load();
    provide_context(theme);
    // live feeds of every host and of the last hour's jobs, for the
    // masthead and the pages (run by feeds::FeedsRunner once logged in)
    let feeds = feeds::Feeds::new();
    provide_context(feeds);
    // D38: activity stream, approvals, change freeze
    provide_context(team::Team::new());
    let nav_folded = RwSignal::new(
        storage()
            .and_then(|s| s.get_item(NAV_KEY).ok().flatten())
            .is_some_and(|v| v == "folded"),
    );
    let fold_nav = move |_| {
        let folded = !nav_folded.get_untracked();
        if let Some(storage) = storage() {
            let _ = storage.set_item(NAV_KEY, if folded { "folded" } else { "open" });
        }
        nav_folded.set(folded);
    };
    view! {
        <Show when=move || session.token.get().is_some() fallback=pages::Login>
            <Router>
                <Show when=move || session.pending.get().is_none() fallback=prefs::PendingStepPage>
                <div class="app" class:nav-folded=move || nav_folded.get()>
                <aside class="sidebar">
                    <A href="/" attr:class="sidebar-brand" attr:title="regency">
                        <img src="/regent-logo.png" alt="" /><span class="nav-label">"regency"</span>
                    </A>
                    <nav>
                        <div class="nav-section">"Menu"</div>
                        <NavItem href="/" icon="dashboard" label="Live view" />
                        <AttentionNav />
                        <NavItem href="/hosts" icon="server" label="Hosts" />
                        <NavItem href="/states" icon="clipboard" label="States" />
                        <NavItem href="/assignments" icon="layers" label="Assignments" />
                        <div class="nav-section">"Activity"</div>
                        <NavItem href="/activity" icon="activity" label="Activity" />
                        <ApprovalsNav />
                        <NavItem href="/jobs" icon="clock" label="Jobs" />
                        <NavItem href="/schedules" icon="calendar" label="Schedules" />
                        <NavItem href="/repl" icon="terminal" label="REPL" />
                        <div class="nav-section">"Administration"</div>
                        <NavItem href="/config/sources" icon="branch" label="Sources" />
                        <NavItem href="/config/services" icon="box" label="Services" />
                        <NavItem href="/config/users" icon="users" label="Users" />
                        <NavItem href="/config/policies" icon="key" label="Policies" />
                        <NavItem href="/config/secrets" icon="lock" label="Secrets" />
                        <NavItem href="/config/notifications" icon="bell" label="Notifications" />
                        <NavItem href="/config/audit" icon="audit" label="Audit log" />
                        <NavItem href="/config/security" icon="shield" label="Security" />
                        <NavItem href="/config/settings" icon="sliders" label="Settings" />
                    </nav>
                    <div class="sidebar-foot">
                        <a href=ux::BOOK_URL target="_blank" rel="noopener" title="The regency book (documentation)">
                            <span class="nav-icon"><icons::Icon name="book" /></span><span class="nav-label">"Help"</span>
                        </a>
                        <span class="nav-label muted small" title="Version of this web client">{concat!("v", env!("CARGO_PKG_VERSION"))}</span>
                    </div>
                </aside>
                <div class="content">
                <header class="topbar">
                    <button class="icon-button" title="Fold the menu" aria-label="Fold the menu" on:click=fold_nav>
                        <icons::Icon name="menu" />
                    </button>
                    <feeds::FeedsRunner />
                    <FleetStats />
                    <div class="stats jobs-stats">
                        <A href="/jobs" attr:class="stats-label" attr:title="All jobs">"Jobs in progress"</A>
                        <jobchart::JobChart jobs=feeds.jobs compact=true />
                    </div>
                    <team::TeamRunner />
                    <team::Presence />
                    <span class="spacer"></span>
                    <ux::TicketChip />
                    <button class="icon-button round" title="Light / dark theme (kept in your profile)" aria-label="Light / dark theme"
                        on:click=move |_| prefs::toggle_theme(session, theme)>
                        {move || if theme.0.get() == "dark" {
                            view! { <icons::Icon name="sun" /> }.into_any()
                        } else {
                            view! { <icons::Icon name="moon" /> }.into_any()
                        }}
                    </button>
                    <UserMenu />
                </header>
                <ux::UxHost />
                <prefs::PrefsLoader />
                <main>
                    <Routes fallback=|| view! { <p>"Not found."</p> }>
                        <Route path=path!("/") view=map::Map />
                        <Route path=path!("/attention") view=attention::Attention />
                        <Route path=path!("/profile") view=prefs::ProfilePage />
                        <Route path=path!("/hosts") view=pages::Hosts />
                        <Route path=path!("/hosts/:id") view=pages::HostPage />
                        // D29: inventories are gone, assignments select their hosts
                        <Route path=path!("/inventories") view=catalog::AssignmentsConfig />
                        <Route path=path!("/states") view=catalog::DesiredStatesConfig />
                        <Route path=path!("/assignments") view=catalog::AssignmentsConfig />
                        <Route path=path!("/jobs") view=pages::Jobs />
                        <Route path=path!("/activity") view=team::ActivityPage />
                        <Route path=path!("/approvals") view=team::ApprovalsPage />
                        <Route path=path!("/schedules") view=schedules::Schedules />
                        <Route path=path!("/repl") view=repl::ReplSessions />
                        // host definitions are on the Hosts pages now
                        <Route path=path!("/config") view=|| view! { <Redirect path="/hosts" /> } />
                        <Route path=path!("/config/hosts") view=|| view! { <Redirect path="/hosts" /> } />
                        // former addresses (bookmarks)
                        <Route path=path!("/config/inventories") view=catalog::AssignmentsConfig />
                        <Route path=path!("/config/desired-states") view=catalog::DesiredStatesConfig />
                        <Route path=path!("/config/assignments") view=catalog::AssignmentsConfig />
                        <Route path=path!("/config/sources") view=config::SourcesConfig />
                        <Route path=path!("/config/services") view=config::ServicesConfig />
                        <Route path=path!("/config/users") view=admin::UsersConfig />
                        <Route path=path!("/config/policies") view=admin::PoliciesConfig />
                        <Route path=path!("/config/notifications") view=team::Notifications />
                        <Route path=path!("/config/audit") view=audit::AuditLog />
                        <Route path=path!("/config/secrets") view=secrets::SecretsPage />
                        <Route path=path!("/config/security") view=config::SecurityConfig />
                        <Route path=path!("/config/settings") view=config::SettingsConfig />
                    </Routes>
                </main>
                </div>
                </div>
                </Show>
            </Router>
        </Show>
    }
}

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}
