//! D57: the sidebar as the user arranged it (kept in their profile):
//! entries hidden, reordered within their section, pages and saved views
//! pinned under *Favorites*. Display only: a hidden page's URL still works.

use leptos::prelude::*;
use leptos_router::components::A;

use crate::client::api;
use crate::{Session, icons, prefs};

pub struct NavEntry {
    pub href: &'static str,
    pub icon: &'static str,
    pub label: &'static str,
}

const fn entry(href: &'static str, icon: &'static str, label: &'static str) -> NavEntry {
    NavEntry { href, icon, label }
}

pub const SECTIONS: &[(&str, &[NavEntry])] = &[
    (
        "Menu",
        &[
            entry("/", "dashboard", "Live view"),
            entry("/attention", "warning", "Needs attention"),
            entry("/hosts", "server", "Hosts"),
            entry("/states", "clipboard", "States"),
            entry("/assignments", "layers", "Assignments"),
            entry("/runbooks", "runbook", "Runbooks"),
        ],
    ),
    (
        "Activity",
        &[
            entry("/activity", "activity", "Activity"),
            entry("/approvals", "stamp", "Approvals"),
            entry("/jobs", "clock", "Jobs"),
            entry("/schedules", "calendar", "Schedules"),
            entry("/rollouts", "layers", "Rollouts"),
            entry("/repl", "terminal", "REPL"),
        ],
    ),
    (
        "Administration",
        &[
            entry("/config/sources", "branch", "Sources"),
            entry("/config/services", "box", "Services"),
            entry("/config/users", "users", "Users"),
            entry("/config/policies", "key", "Policies"),
            entry("/config/secrets", "lock", "Secrets"),
            entry("/config/notifications", "bell", "Notifications"),
            entry("/config/audit", "audit", "Audit log"),
            entry("/config/evidence", "audit", "Evidence"),
            entry("/config/security", "shield", "Security"),
            entry("/config/settings", "sliders", "Settings"),
        ],
    ),
];

/// A section's entries in the user's order: those listed in `order` first,
/// as listed, then the others in their usual place.
pub fn arranged<'a>(entries: &'a [NavEntry], order: &[String]) -> Vec<&'a NavEntry> {
    let mut list: Vec<&NavEntry> = order
        .iter()
        .filter_map(|href| entries.iter().find(|e| e.href == href.as_str()))
        .collect();
    for e in entries {
        if !list.iter().any(|l| l.href == e.href) {
            list.push(e);
        }
    }
    list
}

/// Moves `href` one place up or down among its section's entries and
/// returns the whole order to keep.
pub fn moved(order: &[String], entries: &[NavEntry], href: &str, by: isize) -> Vec<String> {
    let mut section: Vec<String> = arranged(entries, order)
        .into_iter()
        .map(|e| e.href.to_string())
        .collect();
    if let Some(at) = section.iter().position(|h| h == href) {
        let to = at as isize + by;
        if to >= 0 && (to as usize) < section.len() {
            section.swap(at, to as usize);
        }
    }
    let mut kept: Vec<String> = order
        .iter()
        .filter(|h| !entries.iter().any(|e| e.href == h.as_str()))
        .cloned()
        .collect();
    kept.extend(section);
    kept
}

fn sidebar_of(p: &api::Preferences) -> api::SidebarPrefs {
    p.sidebar.clone().unwrap_or_default()
}

fn edit(session: Session, f: impl FnOnce(&mut api::SidebarPrefs)) {
    prefs::change(session, |p| {
        let mut sidebar = sidebar_of(p);
        f(&mut sidebar);
        p.sidebar = Some(sidebar);
    });
}

fn link(e: &NavEntry) -> AnyView {
    match e.href {
        "/attention" => view! { <crate::AttentionNav /> }.into_any(),
        "/approvals" => view! { <crate::ApprovalsNav /> }.into_any(),
        _ => view! { <crate::NavItem href=e.href icon=e.icon label=e.label /> }.into_any(),
    }
}

/// The current page with its query, to pin.
fn here() -> Option<String> {
    let location = web_sys::window()?.location();
    let path = location.pathname().ok()?;
    let search = location.search().unwrap_or_default();
    Some(format!("{path}{search}"))
}

/// The usual label of a page, for a new pin.
fn label_of(path: &str) -> String {
    let route = path.split('?').next().unwrap_or(path);
    SECTIONS
        .iter()
        .flat_map(|(_, entries)| entries.iter())
        .find(|e| e.href == route)
        .map_or_else(|| route.to_string(), |e| e.label.to_string())
}

/// Pins `path` under Favorites (asking for its name).
pub fn pin(session: Session, path: String, label: String) {
    let label = web_sys::window()
        .and_then(|w| {
            w.prompt_with_message_and_default("Name in the sidebar", &label)
                .ok()
                .flatten()
        })
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty());
    let Some(label) = label else { return };
    edit(session, move |s| {
        s.pinned.retain(|p| p.path != path);
        s.pinned.push(api::PinnedEntry { label, path });
    });
    crate::ux::toast("Pinned to the sidebar");
}

/// The sidebar's `<nav>`: Favorites, then each section as arranged.
#[component]
pub fn NavMenu() -> impl IntoView {
    let session = expect_context::<Session>();
    let customizing = RwSignal::new(false);
    let sidebar = Memo::new(move |_| prefs::read(sidebar_of).unwrap_or_default());
    view! {
        <nav class:customizing=move || customizing.get()>
            {move || {
                let s = sidebar.get();
                let editing = customizing.get();
                (!s.pinned.is_empty() || editing).then(|| {
                    let pins = s.pinned.into_iter().map(|p| {
                        let path = p.path.clone();
                        view! {
                            <div class="nav-row">
                                <A href=p.path.clone() attr:title=p.path.clone()>
                                    <span class="nav-icon"><icons::Icon name="bookmark" /></span>
                                    <span class="nav-label">{p.label.clone()}</span>
                                </A>
                                {editing.then(|| view! {
                                    <button class="nav-tool" title="Unpin" aria-label="Unpin"
                                        on:click=move |_| {
                                            let path = path.clone();
                                            edit(session, move |s| s.pinned.retain(|p| p.path != path));
                                        }><icons::Icon name="close" /></button>
                                })}
                            </div>
                        }
                    }).collect_view();
                    view! {
                        <div class="nav-section">"Favorites"</div>
                        {pins}
                        {editing.then(|| view! {
                            <button class="nav-add" title="Pin this page, with its filters"
                                on:click=move |_| if let Some(path) = here() {
                                    let label = label_of(&path);
                                    pin(session, path, label);
                                }>
                                <span class="nav-icon"><icons::Icon name="pin" /></span>
                                <span class="nav-label">"Pin this page"</span>
                            </button>
                        })}
                    }
                })
            }}
            {move || {
                let s = sidebar.get();
                let editing = customizing.get();
                SECTIONS.iter().map(|(title, entries)| {
                    let list = arranged(entries, &s.order);
                    let count = list.len();
                    let rows = list.into_iter().enumerate().filter_map(|(at, e)| {
                        let hidden = s.hidden.iter().any(|h| h == e.href);
                        if hidden && !editing {
                            return None;
                        }
                        let href = e.href;
                        let order = s.order.clone();
                        let order_down = s.order.clone();
                        Some(view! {
                            <div class="nav-row" class:nav-hidden=hidden>
                                {link(e)}
                                {editing.then(|| view! {
                                    <button class="nav-tool" title="Move up" disabled=at == 0
                                        on:click=move |_| {
                                            let order = moved(&order, entries, href, -1);
                                            edit(session, move |s| s.order = order);
                                        }>"↑"</button>
                                    <button class="nav-tool" title="Move down" disabled=at + 1 == count
                                        on:click=move |_| {
                                            let order = moved(&order_down, entries, href, 1);
                                            edit(session, move |s| s.order = order);
                                        }>"↓"</button>
                                    <button class="nav-tool" title=if hidden { "Show" } else { "Hide (the page stays reachable by its address)" }
                                        on:click=move |_| edit(session, move |s| {
                                            if hidden {
                                                s.hidden.retain(|h| h != href);
                                            } else {
                                                s.hidden.push(href.to_string());
                                            }
                                        })>
                                        {if hidden { view! { <icons::Icon name="eye-off" /> } } else { view! { <icons::Icon name="eye" /> } }}
                                    </button>
                                })}
                            </div>
                        })
                    }).collect::<Vec<_>>();
                    (!rows.is_empty()).then(|| view! {
                        <div class="nav-section">{*title}</div>
                        {rows}
                    })
                }).collect_view()
            }}
            <div class="nav-customize">
                <button class="nav-add" title="Hide, reorder and pin sidebar entries (kept in your profile)"
                    on:click=move |_| customizing.update(|c| *c = !*c)>
                    <span class="nav-icon"><icons::Icon name="edit" /></span>
                    <span class="nav-label">{move || if customizing.get() { "Done" } else { "Customize" }}</span>
                </button>
                <Show when=move || customizing.get()>
                    <button class="nav-add" title="Back to the usual sidebar"
                        on:click=move |_| edit(session, |s| {
                            s.hidden.clear();
                            s.order.clear();
                        })>
                        <span class="nav-label muted">"Reset order and hidden"</span>
                    </button>
                </Show>
            </div>
        </nav>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_entries_come_first_the_others_keep_their_place() {
        let (_, menu) = SECTIONS[0];
        let order = vec!["/hosts".to_string(), "/gone".to_string()];
        let hrefs: Vec<_> = arranged(menu, &order).iter().map(|e| e.href).collect();
        assert_eq!(
            hrefs,
            [
                "/hosts",
                "/",
                "/attention",
                "/states",
                "/assignments",
                "/runbooks"
            ]
        );
    }

    #[test]
    fn moving_keeps_other_sections_order() {
        let (_, menu) = SECTIONS[0];
        let order = vec!["/jobs".to_string()];
        let order = moved(&order, menu, "/hosts", -1);
        assert_eq!(order[0], "/jobs");
        let menu_order: Vec<_> = arranged(menu, &order).iter().map(|e| e.href).collect();
        assert_eq!(
            menu_order,
            [
                "/",
                "/hosts",
                "/attention",
                "/states",
                "/assignments",
                "/runbooks"
            ]
        );
        assert_eq!(moved(&order, menu, "/", -1), order);
    }
}
