//! App-wide interaction helpers (UX review of 2026-12-06):
//! toasts (A7), the styled confirmation dialog for every dangerous action
//! (B3), relative timestamps (A6), copy and export (A7, A9), sortable table
//! headers (A3), keyboard shortcuts (A11) and the About dialog (A8).
//!
//! Toasts and the confirmation live in thread-local signals so that any
//! event handler can raise them without a reactive owner at hand; `UxHost`
//! (mounted once by the app) draws them.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use js_sys::wasm_bindgen::JsCast;
use leptos::prelude::*;

use crate::client::format_ms;

const TOAST_MS: u64 = 4_000;
/// Relative times are refreshed this often.
const TICK_MS: u64 = 30_000;
pub const BOOK_URL: &str = "https://regent-project.github.io/regency/";

#[derive(Clone, PartialEq)]
pub struct Toast {
    id: u32,
    ok: bool,
    text: String,
}

/// A question asked before a dangerous or heavy action.
#[derive(Clone, PartialEq)]
pub struct Ask {
    pub title: String,
    pub text: String,
    /// The confirming button's label ("Delete", "Apply", …).
    pub action: String,
    /// Red confirming button: the action destroys data or changes hosts.
    pub danger: bool,
}

impl Ask {
    pub fn danger(title: impl Into<String>, text: impl Into<String>, action: &str) -> Self {
        Self {
            title: title.into(),
            text: text.into(),
            action: action.to_string(),
            danger: true,
        }
    }

    pub fn plain(title: impl Into<String>, text: impl Into<String>, action: &str) -> Self {
        Self {
            danger: false,
            ..Self::danger(title, text, action)
        }
    }
}

thread_local! {
    static TOASTS: Cell<Option<RwSignal<Vec<Toast>>>> = const { Cell::new(None) };
    static NEXT_TOAST: Cell<u32> = const { Cell::new(0) };
    static ASKING: Cell<Option<RwSignal<Option<Ask>>>> = const { Cell::new(None) };
    static ON_YES: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    static NOW: Cell<Option<RwSignal<f64>>> = const { Cell::new(None) };
    static SHORTCUTS_OPEN: Cell<Option<RwSignal<bool>>> = const { Cell::new(None) };
}

/// Opens the keyboard shortcuts list (same as the `?` key).
pub fn show_shortcuts() {
    if let Some(open) = SHORTCUTS_OPEN.get() {
        open.set(true);
    }
}

/// A short confirmation of an action's result, bottom right.
pub fn toast(text: impl Into<String>) {
    push_toast(true, text.into());
}

/// A refused or failed action.
pub fn toast_error(text: impl Into<String>) {
    push_toast(false, text.into());
}

fn push_toast(ok: bool, text: String) {
    let Some(toasts) = TOASTS.get() else { return };
    let id = NEXT_TOAST.get();
    NEXT_TOAST.set(id.wrapping_add(1));
    let _ = toasts.try_update(|t| {
        t.push(Toast { id, ok, text });
        // a burst never covers the page
        if t.len() > 4 {
            t.remove(0);
        }
    });
    set_timeout(
        move || {
            let _ = toasts.try_update(|t| t.retain(|toast| toast.id != id));
        },
        Duration::from_millis(if ok { TOAST_MS } else { TOAST_MS * 2 }),
    );
}

/// Asks `ask` in the styled dialog and runs `then` if the user confirms.
/// Replaces `window.confirm` everywhere (B3).
pub fn confirm_then(ask: Ask, then: impl FnOnce() + 'static) {
    let Some(asking) = ASKING.get() else { return };
    ON_YES.with(|f| *f.borrow_mut() = Some(Box::new(then)));
    asking.set(Some(ask));
}

fn answer(yes: bool) {
    let Some(asking) = ASKING.get() else { return };
    asking.set(None);
    let then = ON_YES.with(|f| f.borrow_mut().take());
    if yes && let Some(then) = then {
        then();
    }
}

/// `"just now"`, `"5 min ago"`, `"in 3 h"`, `"2 d ago"` … from Unix ms.
pub fn relative(ms: i64, now: f64) -> String {
    if ms <= 0 {
        return "—".to_string();
    }
    let delta = (now - ms as f64) / 1000.0;
    let (future, s) = (delta < 0.0, delta.abs());
    let text = if s < 45.0 {
        return "just now".to_string();
    } else if s < 3_600.0 {
        format!("{} min", (s / 60.0).round().max(1.0))
    } else if s < 86_400.0 {
        format!("{} h", (s / 3_600.0).round())
    } else if s < 30.0 * 86_400.0 {
        format!("{} d", (s / 86_400.0).round())
    } else {
        // far away: the date says more
        return format_ms(ms).get(..10).unwrap_or_default().to_string();
    };
    if future {
        format!("in {text}")
    } else {
        format!("{text} ago")
    }
}

/// A timestamp shown relative to now ("2 min ago"), the absolute time in
/// its tooltip; refreshed every 30 s. The other way round when the user
/// prefers absolute timestamps (D36).
pub fn when(ms: i64) -> impl IntoView + use<> {
    let now = NOW.get();
    let absolute = format_ms(ms);
    let ago = move || relative(ms, now.map_or_else(js_sys::Date::now, |n| n.get()));
    let shown = {
        let absolute = absolute.clone();
        move || {
            if crate::prefs::absolute_times() {
                absolute.clone()
            } else {
                ago()
            }
        }
    };
    let title = move || {
        if crate::prefs::absolute_times() {
            ago()
        } else {
            absolute.clone()
        }
    };
    view! { <time class="ts" title=title>{shown}</time> }
}

/// Copies `text` and says so.
pub fn copy_text(text: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let clipboard = js_sys::Reflect::get(&window, &"navigator".into())
        .and_then(|navigator| js_sys::Reflect::get(&navigator, &"clipboard".into()))
        .ok();
    let write = clipboard
        .as_ref()
        .and_then(|c| js_sys::Reflect::get(c, &"writeText".into()).ok())
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    match (clipboard, write) {
        (Some(clipboard), Some(write)) if write.call1(&clipboard, &text.into()).is_ok() => {
            toast("Copied to the clipboard")
        }
        _ => toast_error("The browser refused to copy (clipboard needs HTTPS or localhost)"),
    }
}

/// Saves `content` as a file named `name` (A9).
pub fn download(name: &str, mime: &str, content: &str) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let href = format!(
        "data:{mime};charset=utf-8,{}",
        js_sys::encode_uri_component(content)
    );
    let Ok(link) = document.create_element("a") else {
        return;
    };
    let _ = link.set_attribute("href", &href);
    let _ = link.set_attribute("download", name);
    if let Ok(click) = js_sys::Reflect::get(&link, &"click".into())
        && let Ok(click) = click.dyn_into::<js_sys::Function>()
    {
        let _ = click.call0(&link);
        toast(format!("Exported {name}"));
    }
}

/// One CSV line (RFC 4180 quoting).
pub fn csv_line<S: AsRef<str>>(fields: &[S]) -> String {
    let quoted: Vec<String> = fields
        .iter()
        .map(|f| {
            let f = f.as_ref();
            if f.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", f.replace('"', "\"\""))
            } else {
                f.to_string()
            }
        })
        .collect();
    quoted.join(",") + "\r\n"
}

/// `2026-12-07` for export file names.
pub fn today() -> String {
    format_ms(js_sys::Date::now() as i64)
        .get(..10)
        .unwrap_or_default()
        .to_string()
}

/// A table's sort: column key and direction (A3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sort {
    pub key: &'static str,
    pub desc: bool,
}

impl Sort {
    pub fn new(key: &'static str, desc: bool) -> Self {
        Self { key, desc }
    }

    /// Click on a column: sort by it, or flip its direction.
    pub fn toggled(self, key: &'static str) -> Self {
        if self.key == key {
            Self {
                key,
                desc: !self.desc,
            }
        } else {
            Self { key, desc: false }
        }
    }

    pub fn apply(self, ordering: std::cmp::Ordering) -> std::cmp::Ordering {
        if self.desc {
            ordering.reverse()
        } else {
            ordering
        }
    }
}

/// A clickable column header showing the sort's direction.
#[component]
pub fn SortTh(key: &'static str, label: &'static str, sort: RwSignal<Sort>) -> impl IntoView {
    let mark = move || {
        let s = sort.get();
        if s.key != key {
            "↕"
        } else if s.desc {
            "↓"
        } else {
            "↑"
        }
    };
    let aria = move || {
        let s = sort.get();
        if s.key != key {
            "none"
        } else if s.desc {
            "descending"
        } else {
            "ascending"
        }
    };
    view! {
        <th class="sortable" aria-sort=aria>
            <button type="button" class="th-sort" title=format!("Sort by {}", label.to_lowercase())
                class:sorted=move || sort.get().key == key
                on:click=move |_| sort.update(|s| *s = s.toggled(key))>
                {label} <span class="sort-mark" aria-hidden="true">{mark}</span>
            </button>
        </th>
    }
}

/// Keyboard shortcuts outside the REPL (A11).
const SHORTCUTS: &[(&str, &str)] = &[
    (
        "/",
        "Focus the page's search (find a host on the Live view)",
    ),
    ("?", "Show this list"),
    ("g then h", "Go to Hosts"),
    ("g then a", "Go to Needs attention"),
    ("g then j", "Go to Jobs"),
    ("g then l", "Go to the Live view"),
    ("Esc", "Close a dialog, drop the map's picks"),
];

/// Whether a key event comes from a field being typed in.
fn typing(event: &web_sys::KeyboardEvent) -> bool {
    event
        .target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .is_some_and(|e| {
            let tag = e.tag_name().to_ascii_uppercase();
            matches!(tag.as_str(), "INPUT" | "TEXTAREA" | "SELECT")
                || e.closest("[contenteditable], .terminal, .repl-panel")
                    .ok()
                    .flatten()
                    .is_some()
        })
}

/// Focuses the page's main search field: the element marked `data-search`.
fn focus_search() -> bool {
    let element = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector("[data-search]").ok().flatten());
    match element {
        Some(element) => {
            if let Ok(focus) = js_sys::Reflect::get(&element, &"focus".into())
                && let Ok(focus) = focus.dyn_into::<js_sys::Function>()
            {
                let _ = focus.call0(&element);
            }
            true
        }
        None => false,
    }
}

/// Creates the signals of toasts, the confirmation dialog and the clock
/// under the app's root owner, so they outlive the branches `UxHost` is
/// mounted in (signed in, pending step).
pub fn init() {
    TOASTS.set(Some(RwSignal::new(Vec::new())));
    ASKING.set(Some(RwSignal::new(None)));
    NOW.set(Some(RwSignal::new(js_sys::Date::now())));
}

/// Toasts, the confirmation dialog, the shortcuts list and the global key
/// handler. Mounted inside the router, by the signed-in app and by the
/// pending-step page.
#[component]
pub fn UxHost() -> impl IntoView {
    let (Some(toasts), Some(asking), Some(now)) = (TOASTS.get(), ASKING.get(), NOW.get()) else {
        return ().into_any();
    };
    if let Ok(handle) = set_interval_with_handle(
        move || {
            let _ = now.try_set(js_sys::Date::now());
        },
        Duration::from_millis(TICK_MS),
    ) {
        on_cleanup(move || handle.clear());
    }
    let shortcuts = RwSignal::new(false);
    SHORTCUTS_OPEN.set(Some(shortcuts));
    let navigate = leptos_router::hooks::use_navigate();
    // `g` pressed: the next key picks a page
    let go = StoredValue::new(false);
    let keys = window_event_listener(leptos::ev::keydown, move |ev| {
        if asking.with_untracked(Option::is_some) {
            match ev.key().as_str() {
                "Escape" => answer(false),
                "Enter" => {
                    ev.prevent_default();
                    answer(true)
                }
                _ => {}
            }
            return;
        }
        if ev.key() == "Escape" && shortcuts.get_untracked() {
            shortcuts.set(false);
            return;
        }
        if ev.ctrl_key() || ev.meta_key() || ev.alt_key() || typing(&ev) {
            return;
        }
        if go.get_value() {
            go.set_value(false);
            let to = match ev.key().as_str() {
                "h" => "/hosts",
                "a" => "/attention",
                "j" => "/jobs",
                "l" => "/",
                _ => return,
            };
            ev.prevent_default();
            navigate(to, Default::default());
            return;
        }
        match ev.key().as_str() {
            "/" => {
                if focus_search() {
                    ev.prevent_default();
                }
            }
            "?" => {
                ev.prevent_default();
                shortcuts.update(|s| *s = !*s);
            }
            "g" => go.set_value(true),
            _ => {}
        }
    });
    on_cleanup(move || keys.remove());
    view! {
        <div class="toasts" role="status" aria-live="polite">
            <For each=move || toasts.get() key=|t| t.id let:t>
                <div class="toast" class:bad=!t.ok>
                    <span>{t.text.clone()}</span>
                    <button class="toast-x" aria-label="Dismiss"
                        on:click=move |_| toasts.update(|all| all.retain(|x| x.id != t.id))>"×"</button>
                </div>
            </For>
        </div>
        {move || asking.get().map(|ask| view! {
            <div class="overlay" on:click=move |_| answer(false)>
                <div class="dialog confirm" role="alertdialog" aria-modal="true"
                    on:click=|ev| ev.stop_propagation()>
                    <h2>{ask.title.clone()}</h2>
                    <p>{ask.text.clone()}</p>
                    // D44: changes carry a change reference (asked by the settings or not)
                    {ask.danger.then(|| view! {
                        <label class="ticket-field" title="Kept in the audit log with this change, and with the next ones from this tab">
                            "Change reference "
                            <input placeholder="e.g. CHG-1234 (optional unless required)"
                                prop:value=move || crate::client::ticket().get()
                                on:change=move |ev| crate::client::set_ticket(&event_target_value(&ev)) />
                        </label>
                    })}
                    <div class="actions">
                        <button on:click=move |_| answer(false)>"Cancel"</button>
                        <button class=if ask.danger { "primary danger" } else { "primary" }
                            autofocus=true on:click=move |_| answer(true)>{ask.action.clone()}</button>
                    </div>
                </div>
            </div>
        })}
        <Show when=move || shortcuts.get()>
            <div class="overlay" on:click=move |_| shortcuts.set(false)>
                <div class="dialog" role="dialog" aria-modal="true" on:click=|ev| ev.stop_propagation()>
                    <h2>"Keyboard shortcuts"</h2>
                    <table class="shortcuts">
                        <tbody>
                            {SHORTCUTS.iter().map(|(key, what)| view! {
                                <tr><td><kbd>{*key}</kbd></td><td>{*what}</td></tr>
                            }).collect_view()}
                        </tbody>
                    </table>
                    <p class="muted small">"The REPL terminal has its own keys (type help there)."</p>
                    <div class="actions"><button on:click=move |_| shortcuts.set(false)>"Close"</button></div>
                </div>
            </div>
        </Show>
    }
    .into_any()
}

/// D44: the tab's change reference in the masthead: set, changed or
/// cleared here; sent with every request.
#[component]
pub fn TicketChip() -> impl IntoView {
    let editing = RwSignal::new(false);
    let ticket = crate::client::ticket();
    view! {
        {move || if editing.get() {
            view! {
                <input class="ticket-input" autofocus=true placeholder="Change reference"
                    prop:value=move || ticket.get_untracked()
                    on:change=move |ev| {
                        crate::client::set_ticket(&event_target_value(&ev));
                        editing.set(false);
                    }
                    on:blur=move |_| editing.set(false) />
            }.into_any()
        } else if ticket.with(String::is_empty) {
            view! {
                <button class="small ticket-chip" title="Give a change reference (e.g. a change number): it goes with the changes you make from this tab, into the audit log"
                    on:click=move |_| editing.set(true)>"+ Change ref"</button>
            }.into_any()
        } else {
            view! {
                <span class="chip active ticket-chip" title="Change reference sent with your changes from this tab (audit log)">
                    <button class="chip-text" on:click=move |_| editing.set(true)>{move || ticket.get()}</button>
                    <button class="chip-x" aria-label="Clear the change reference" on:click=move |_| crate::client::set_ticket("")>"×"</button>
                </span>
            }.into_any()
        }}
    }
}

/// D44: api refused a command without a change reference.
pub fn ticket_required(status: &tonic::Status) -> bool {
    status.code() == tonic::Code::FailedPrecondition
        && status.message().starts_with("ticket required")
}

/// Help / About (A8): the book and the versions of this web client and of
/// the api serving it.
#[component]
pub fn AboutDialog(on_close: Callback<()>) -> impl IntoView {
    let session = expect_context::<crate::Session>();
    let api_versions = RwSignal::new(None::<Result<Vec<String>, String>>);
    crate::pages::spawn_scoped(async move {
        use crate::client::{api, authed, client};
        let result = client()
            .list_instances(authed(api::ListInstancesRequest {}, &session.token()))
            .await;
        let value = match result {
            Ok(response) => {
                let mut versions: Vec<String> = response
                    .into_inner()
                    .instances
                    .into_iter()
                    .filter(|i| i.service == "api")
                    .map(|i| i.version)
                    .collect();
                versions.sort();
                versions.dedup();
                Ok(versions)
            }
            Err(status) => {
                session.check(&status);
                Err(status.message().to_string())
            }
        };
        let _ = api_versions.try_set(Some(value));
    });
    let api_text = move || match api_versions.get() {
        None => "…".to_string(),
        Some(Ok(v)) if v.is_empty() => "unknown".to_string(),
        Some(Ok(v)) => v.join(", "),
        Some(Err(e)) => format!("unknown ({e})"),
    };
    view! {
        <div class="overlay" on:click=move |_| on_close.run(())>
            <div class="dialog" role="dialog" aria-modal="true" on:click=|ev| ev.stop_propagation()>
                <h2>"About regency"</h2>
                <dl>
                    <dt>"Web client"</dt><dd>{env!("CARGO_PKG_VERSION")}</dd>
                    <dt>"api"</dt><dd>{api_text}</dd>
                </dl>
                <p><a href=BOOK_URL target="_blank" rel="noopener">"Documentation (the regency book) ↗"</a></p>
                <p class="muted small">"Press ? anywhere for the keyboard shortcuts."</p>
                <div class="actions"><button on:click=move |_| on_close.run(())>"Close"</button></div>
            </div>
        </div>
    }
}

/// A line of a diff: kept, removed or added.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Line<'a> {
    Same(&'a str),
    Removed(&'a str),
    Added(&'a str),
}

/// Line diff of `before` → `after` (longest common subsequence; catalog
/// items are small).
pub fn diff_lines<'a>(before: &'a str, after: &'a str) -> Vec<Line<'a>> {
    let (a, b): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, Vec::with_capacity(n + m));
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            out.push(Line::Same(a[i]));
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[i][j + 1] >= lcs[i + 1][j]) {
            out.push(Line::Added(b[j]));
            j += 1;
        } else {
            out.push(Line::Removed(a[i]));
            i += 1;
        }
    }
    out
}

/// What an edit changes, as a unified diff (A5).
pub fn diff_view(before: &str, after: &str) -> impl IntoView + use<> {
    labelled_diff(before, after, "Changes since opened", true)
}

pub fn labelled_diff(before: &str, after: &str, label: &str, open: bool) -> impl IntoView + use<> {
    let lines = diff_lines(before, after);
    let (added, removed) = lines.iter().fold((0, 0), |(a, r), l| match l {
        Line::Added(_) => (a + 1, r),
        Line::Removed(_) => (a, r + 1),
        Line::Same(_) => (a, r),
    });
    let rows: Vec<_> = lines
        .into_iter()
        .map(|line| {
            let (class, mark, text) = match line {
                Line::Same(t) => ("same", " ", t),
                Line::Removed(t) => ("removed", "-", t),
                Line::Added(t) => ("added", "+", t),
            };
            view! { <div class=format!("diff-line {class}")><span class="diff-mark">{mark}</span>{text.to_string()}</div> }
        })
        .collect();
    view! {
        <details class="diff" open=open>
            <summary>{format!("{label}: +{added} −{removed}")}</summary>
            <pre class="diff-body">{rows}</pre>
        </details>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_keep_common_lines() {
        let d = diff_lines("a\nb\nc", "a\nx\nc\nd");
        assert_eq!(
            d,
            [
                Line::Same("a"),
                Line::Added("x"),
                Line::Removed("b"),
                Line::Same("c"),
                Line::Added("d")
            ]
        );
    }

    #[test]
    fn csv_quotes_only_when_needed() {
        assert_eq!(csv_line(&["a", "b c"]), "a,b c\r\n");
        assert_eq!(
            csv_line(&["x,y", "say \"hi\""]),
            "\"x,y\",\"say \"\"hi\"\"\"\r\n"
        );
    }

    #[test]
    fn relative_times_read_naturally() {
        let now = 10_000_000_000.0;
        let ago = |s: f64| relative((now - s * 1000.0) as i64, now);
        assert_eq!(ago(10.0), "just now");
        assert_eq!(ago(120.0), "2 min ago");
        assert_eq!(ago(3.0 * 3600.0), "3 h ago");
        assert_eq!(ago(-7200.0), "in 2 h");
        assert_eq!(ago(2.0 * 86_400.0), "2 d ago");
        assert_eq!(relative(0, now), "—");
    }

    #[test]
    fn sort_flips_on_the_same_column() {
        let s = Sort::new("host", false);
        assert_eq!(s.toggled("host"), Sort::new("host", true));
        assert_eq!(s.toggled("state"), Sort::new("state", false));
    }
}
