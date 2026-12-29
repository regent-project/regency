//! Every object named in the UI is a link to it: `?open=<id>` on its page
//! opens it above the list, and closing it goes back to where the link was.
//! Followed from another page, the item opens above that page, which stays
//! as it is: the URL keeps the page and names the item after `#`
//! (`/states#/assignments?open=infra/web`).

use leptos::prelude::*;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_location, use_navigate, use_query_map};
use leptos_router::location::Location;
use web_sys::wasm_bindgen::{JsCast, JsValue};

use crate::client::api;
use crate::pages::page_url;

/// How long an item may take to show up in its list before it is said missing.
const MISSING_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// Provided around a form that navigating away would lose: links open a tab.
#[derive(Clone, Copy)]
pub struct NewTab;

/// Provided around a page mounted for its open item only, with its path.
#[derive(Clone, Copy)]
struct Above(&'static str);

/// The pages whose items open with `?open=`.
fn page_of_items(path: &'static str) -> AnyView {
    match path {
        "/hosts" => view! { <crate::pages::HostDialog /> }.into_any(),
        "/states" => view! { <crate::catalog::DesiredStatesConfig /> }.into_any(),
        "/assignments" => view! { <crate::catalog::AssignmentsConfig /> }.into_any(),
        "/runbooks" => view! { <crate::runbooks::RunbooksTabs /> }.into_any(),
        "/schedules" => view! { <crate::schedules::Schedules /> }.into_any(),
        "/config/sources" => view! { <crate::config::SourcesConfig /> }.into_any(),
        "/config/services" => view! { <crate::config::ServicesConfig /> }.into_any(),
        "/config/users" => view! { <crate::admin::UsersConfig /> }.into_any(),
        "/config/policies" => view! { <crate::admin::PoliciesConfig /> }.into_any(),
        "/config/notifications" => view! { <crate::team::Notifications /> }.into_any(),
        _ => view! { <crate::secrets::SecretsPage /> }.into_any(),
    }
}

const PAGES_OF_ITEMS: [&str; 11] = [
    "/hosts",
    "/states",
    "/assignments",
    "/runbooks",
    "/schedules",
    "/config/sources",
    "/config/services",
    "/config/users",
    "/config/policies",
    "/config/notifications",
    "/config/secrets",
];

fn split(url: &str) -> (&str, &str) {
    url.split_once('?').unwrap_or((url, ""))
}

fn query_pairs(query: &str) -> Vec<(String, String)> {
    let Ok(params) = web_sys::UrlSearchParams::new_with_str(query) else {
        return Vec::new();
    };
    js_sys::try_iter(&params)
        .ok()
        .flatten()
        .into_iter()
        .flatten()
        .filter_map(|pair| {
            let pair: js_sys::Array = pair.ok()?.dyn_into().ok()?;
            Some((pair.get(0).as_string()?, pair.get(1).as_string()?))
        })
        .collect()
}

fn query_value(query: &str, key: &str) -> Option<String> {
    query_pairs(query)
        .into_iter()
        .find(|(k, value)| k == key && !value.is_empty())
        .map(|(_, value)| value)
}

/// The page and query of the item open above the page, from the URL's hash.
fn above(hash: &str) -> Option<(&'static str, &str)> {
    let (path, query) = split(hash.strip_prefix('#')?);
    let path = PAGES_OF_ITEMS.into_iter().find(|page| *page == path)?;
    Some((path, query))
}

/// A parameter of the calling page: the URL's, or its item's when it is
/// mounted above another page.
pub fn param(key: &'static str) -> Memo<Option<String>> {
    match use_context::<Above>() {
        Some(Above(page)) => {
            let hash = use_location().hash;
            Memo::new(move |_| {
                hash.with(|hash| {
                    above(hash)
                        .filter(|(path, _)| *path == page)
                        .and_then(|(_, query)| query_value(query, key))
                })
            })
        }
        None => {
            let query = use_query_map();
            Memo::new(move |_| query.with(|q| q.get(key)))
        }
    }
}

/// `url` with the item open above the page, for pages keeping their filters
/// in the URL.
pub fn keeping_item(url: &str, location: &Location) -> String {
    format!("{url}{}", location.hash.get_untracked())
}

/// Runs `then` a moment after the item open above the calling page closed:
/// it may have been changed there.
pub fn after_item(then: impl Fn() + 'static) {
    if use_context::<Above>().is_some() {
        return;
    }
    let hash = use_location().hash;
    let then = std::rc::Rc::new(then);
    let mounted = StoredValue::new(());
    Effect::new(move |was: Option<bool>| {
        let open = hash.with(|h| above(h).is_some());
        if was == Some(true) && !open {
            let then = then.clone();
            set_timeout(
                move || {
                    if mounted.try_get_value().is_some() {
                        then();
                    }
                },
                std::time::Duration::from_millis(1200),
            );
        }
        open
    });
}

/// Where a followed link leads.
pub struct Destination {
    pub url: String,
    /// The dialog holding the link is left.
    pub leaves: bool,
}

/// Where `href` leads from here: an item of another page opens above this one.
pub fn destination(ev: &web_sys::MouseEvent, href: &str, location: &Location) -> Destination {
    let (path, query) = split(href);
    if query_value(query, "open").is_none() || !PAGES_OF_ITEMS.contains(&path) {
        return Destination {
            url: href.to_string(),
            leaves: true,
        };
    }
    let within = ev
        .target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .is_some_and(|e| matches!(e.closest(".above"), Ok(Some(_))));
    let here = location.pathname.get_untracked();
    let search = location.search.get_untracked();
    if !within && here == path && query_value(&search, "tab") == query_value(query, "tab") {
        let mut pairs = query_pairs(&search);
        pairs.retain(|(key, _)| key != "open" && key != "tab");
        pairs.extend(query_pairs(query));
        let pairs: Vec<(&str, String)> = pairs
            .iter()
            .map(|(key, value)| (key.as_str(), value.clone()))
            .collect();
        return Destination {
            url: page_url(path, &pairs),
            leaves: true,
        };
    }
    Destination {
        url: above_here(href, location),
        leaves: within,
    }
}

/// The current page with the item `href` open above it.
fn above_here(href: &str, location: &Location) -> String {
    let here = location.pathname.get_untracked();
    match location.search.get_untracked() {
        search if search.is_empty() => format!("{here}#{href}"),
        search => format!("{here}?{search}#{href}"),
    }
}

/// Opens an item (its link) above the calling page, for what is not a link.
pub fn open_above() -> impl Fn(&str) + Clone + 'static {
    let navigate = use_navigate();
    let location = use_location();
    move |href| {
        navigate(
            &above_here(href, &location),
            NavigateOptions {
                scroll: false,
                ..Default::default()
            },
        );
    }
}

/// The app's click handler for links to items; the router follows the others.
pub fn follow_items() -> impl Fn(web_sys::MouseEvent) + 'static {
    let navigate = use_navigate();
    let location = use_location();
    move |ev| {
        if ev.default_prevented() {
            return;
        }
        let Some(href) = followed(&ev) else { return };
        let to = destination(&ev, &href, &location);
        if to.url == href {
            return;
        }
        ev.prevent_default();
        navigate(
            &to.url,
            NavigateOptions {
                scroll: false,
                ..Default::default()
            },
        );
    }
}

/// The item open above the page: its own page, of which only the dialogs show.
#[component]
pub fn ItemAbove() -> impl IntoView {
    let hash = use_location().hash;
    let page = Memo::new(move |_| hash.with(|h| above(h).map(|(path, _)| path)));
    move || {
        page.get().map(|path| {
            view! {
                <leptos::context::Provider value=Above(path)>
                    <div class="above">{page_of_items(path)}</div>
                </leptos::context::Provider>
            }
        })
    }
}

fn open_url(path: &str, id: &str) -> String {
    page_url(path, &[("open", id.to_string())])
}

pub fn host_url(id: &str) -> String {
    open_url("/hosts", id)
}

/// The hosts a label selector selects.
pub fn hosts_url(selector: &str) -> String {
    let all = selector.trim() == "{}";
    let labels = if all { "" } else { selector };
    page_url("/hosts", &[("labels", labels.to_string())])
}

pub fn jobs_url(search: &str) -> String {
    page_url("/jobs", &[("q", search.to_string())])
}

/// Same, only those in `state` ([`crate::pages::WENT_WRONG`] included).
pub fn jobs_in_state_url(search: &str, state: &str) -> String {
    page_url(
        "/jobs",
        &[("q", search.to_string()), ("state", state.to_string())],
    )
}

pub fn source_url(id: &str) -> String {
    open_url("/config/sources", id)
}

pub fn state_url(reference: &str) -> String {
    open_url("/states", reference)
}

pub fn assignment_url(reference: &str) -> String {
    open_url("/assignments", reference)
}

/// By name, or `source/name` when several sources define it.
pub fn runbook_url(name: &str) -> String {
    open_url("/runbooks", name)
}

pub fn hook_url(id: &str) -> String {
    page_url(
        "/runbooks",
        &[("tab", "webhooks".to_string()), ("open", id.to_string())],
    )
}

pub fn schedule_url(id: &str) -> String {
    open_url("/schedules", id)
}

pub fn user_url(name: &str) -> String {
    open_url("/config/users", name)
}

pub fn policy_url(id: &str) -> String {
    open_url("/config/policies", id)
}

pub fn credential_url(reference: &str) -> String {
    open_url("/config/secrets", &format!("credential:{reference}"))
}

pub fn provider_url(name: &str) -> String {
    open_url("/config/secrets", &format!("provider:{name}"))
}

pub fn instance_url(service: &str, instance: &str) -> String {
    open_url("/config/services", &format!("{service}/{instance}"))
}

pub fn notification_url(name: &str) -> String {
    open_url("/config/notifications", name)
}

pub fn link(href: String, text: impl Into<String>) -> AnyView {
    let text: String = text.into();
    let item = split(&href).1.split('&').any(|p| p.starts_with("open="));
    let target = use_context::<NewTab>()
        .filter(|NewTab| !item)
        .map(|NewTab| "_blank");
    view! { <a href=href target=target>{text}</a> }.into_any()
}

pub fn host(id: &str) -> AnyView {
    link(host_url(id), id)
}

pub fn source(id: &str) -> AnyView {
    link(source_url(id), id)
}

pub fn state(reference: &str) -> AnyView {
    link(state_url(reference), reference)
}

pub fn assignment(reference: &str) -> AnyView {
    link(assignment_url(reference), reference)
}

pub fn runbook(name: &str) -> AnyView {
    link(runbook_url(name), name)
}

pub fn schedule(id: &str) -> AnyView {
    link(schedule_url(id), id)
}

/// A label selector: its hosts.
pub fn selector(text: &str) -> AnyView {
    let (href, text) = (hosts_url(text), text.to_string());
    view! { <a href=href title="Show these hosts"><code>{text}</code></a> }.into_any()
}

/// `items` as links, `separator` between them.
pub fn joined<S: AsRef<str>>(
    items: &[S],
    separator: &'static str,
    of: fn(&str) -> AnyView,
) -> Vec<AnyView> {
    let mut views = Vec::with_capacity(items.len() * 2);
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            views.push(view! { <span class="muted">{separator}</span> }.into_any());
        }
        views.push(of(item.as_ref()));
    }
    views
}

/// Labels, each leading to the hosts carrying it.
pub fn labels<'a>(pairs: impl IntoIterator<Item = (&'a String, &'a String)>) -> Vec<AnyView> {
    let mut pairs: Vec<_> = pairs.into_iter().collect();
    pairs.sort();
    let mut views = Vec::new();
    for (key, values) in pairs {
        let several = crate::labels::is_multi_valued(key);
        let values: Vec<&str> = if several {
            values.split(crate::labels::VALUES_SEPARATOR).collect()
        } else {
            vec![values]
        };
        for value in values {
            if !views.is_empty() {
                views.push(", ".into_any());
            }
            views.push(link(
                hosts_url(&format!("{{{key}={}}}", quoted(value))),
                format!("{key}={value}"),
            ));
        }
    }
    views
}

fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The label selector of exactly these hosts.
pub fn selector_of_hosts(ids: &[String]) -> String {
    if let [id] = ids {
        return format!("{{host={}}}", quoted(id));
    }
    let any: Vec<String> = ids.iter().map(|id| regex::escape(id)).collect();
    format!("{{host=~{}}}", quoted(&any.join("|")))
}

/// Hosts by name, the first ones when they are many, then all of them.
pub fn some_hosts(ids: &[String]) -> AnyView {
    const SHOWN: usize = 3;
    if ids.len() <= SHOWN {
        return joined(ids, ", ", host).into_any();
    }
    let shown = joined(&ids[..SHOWN], ", ", host);
    let all = link(
        hosts_url(&selector_of_hosts(ids)),
        crate::ux::count(ids.len(), "host"),
    );
    view! { {shown} ", … (" {all} ")" }.into_any()
}

/// Who did something: their account.
pub fn who(principal: &str) -> AnyView {
    let text = crate::team::who(principal);
    match principal.split_once("::") {
        Some((_, name)) => link(user_url(name.trim_matches('"')), text),
        None => text.into_any(),
    }
}

/// A webhook's id from its runs' origin, `hook.<id>.<window>.<host>`.
fn hook_of(origin: &str) -> Option<String> {
    let parts: Vec<&str> = origin.strip_prefix("hook.")?.split('.').collect();
    let window = parts
        .iter()
        .skip(1)
        .position(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))?
        + 1;
    Some(parts[..window].join("."))
}

/// What started a job: its schedule or webhook, else the jobs of the same run.
pub fn origin(job_id: &str, origin: &str) -> AnyView {
    let text = crate::pages::origin_label(origin);
    let scheduled = job_id.starts_with("rec:") || job_id.starts_with("chg:");
    if let Some(id) = crate::schedules::run_now_schedule(origin) {
        link(schedule_url(id), text)
    } else if scheduled {
        link(schedule_url(origin), text)
    } else if let Some(id) = hook_of(origin) {
        link(hook_url(&id), format!("webhook {id}"))
    } else {
        view! { <a href=jobs_url(origin) title="Every job of this run">{text}</a> }.into_any()
    }
}

/// The page of a document named by its id (`desired_state:infra/base`…).
pub fn doc_url(doc_id: &str) -> Option<String> {
    let (kind, rest) = doc_id.split_once(':')?;
    let reference = || rest.replacen(':', "/", 1);
    Some(match kind {
        "hostdef" => host_url(rest.split_once(':')?.1),
        "host" => host_url(rest),
        "source" => source_url(rest),
        "assignment" => assignment_url(&reference()),
        "desired_state" => state_url(&reference()),
        "runbook" => runbook_url(&reference()),
        "credential" => credential_url(&reference()),
        "schedule" => schedule_url(rest),
        "hook" => hook_url(rest),
        "job" => jobs_url(rest),
        _ => return None,
    })
}

/// Where the target of an audited command is; `None` once it is deleted.
fn target_url(action: &str, target: &str) -> Option<String> {
    if action.ends_with(".delete") && action != "host.delete" {
        return None;
    }
    match action.split_once('.').map_or(action, |(area, _)| area) {
        "catalog" | "comment" | "hook" => doc_url(target),
        "schedule" => Some(schedule_url(target)),
        "source" => Some(source_url(target)),
        "host" => target.split(' ').next().map(host_url),
        "user" | "login" if !target.contains(':') => {
            Some(user_url(target.split('.').next().unwrap_or(target)))
        }
        "policy" => Some(policy_url(target)),
        "subscription" if action == "subscription.upsert" => Some(notification_url(target)),
        "config" => Some("/config/services".to_string()),
        "settings" if target == "secret_providers" => Some("/config/secrets".to_string()),
        "settings" if target == "change_freeze" => Some("/approvals".to_string()),
        "settings" => Some("/config/settings".to_string()),
        "rollout" => Some("/rollouts".to_string()),
        "approval" if action == "approval.decide" => Some("/approvals".to_string()),
        "cancel" => Some(jobs_url(target)),
        _ => None,
    }
}

/// A run's selection as api words it: `assignments a,b; hosts c; selector {…}`.
pub fn selection(text: &str) -> Vec<AnyView> {
    let mut views = Vec::new();
    for part in text.split("; ") {
        if !views.is_empty() {
            views.push("; ".into_any());
        }
        let list = |rest: &str| rest.split(',').map(str::to_string).collect::<Vec<_>>();
        views.push(match part.split_once(' ') {
            Some(("assignments", rest)) => joined(&list(rest), ", ", assignment).into_any(),
            Some(("hosts", rest)) => some_hosts(&list(rest)),
            Some(("selector", rest)) => selector(rest),
            _ => part.to_string().into_any(),
        });
    }
    views
}

/// A run as api words it: `apply: assignments a,b`, `runbook x: hosts c`.
pub fn run(text: &str) -> AnyView {
    let Some((what, on)) = text.split_once(": ") else {
        return text.to_string().into_any();
    };
    let what = match what.split_once(' ') {
        Some(("runbook", name)) => view! { "runbook " {runbook(name)} }.into_any(),
        _ => what.to_string().into_any(),
    };
    view! { {what} ": " {selection(on)} }.into_any()
}

/// The target of an audited command, linked to it.
pub fn target(action: &str, target: &str) -> AnyView {
    if matches!(action, "run" | "approval.request") {
        return run(target);
    }
    match target_url(action, target) {
        Some(href) if !target.is_empty() => link(href, target),
        _ => target.to_string().into_any(),
    }
}

/// A job's work: its mode, and the runbook or assignment it is about.
pub fn job(job: &api::JobSummary) -> AnyView {
    let label = crate::desired::job_label(job.mode);
    if !job.runbook.is_empty() {
        return view! { "Runbook " {runbook(&job.runbook)} }.into_any();
    }
    let of = crate::map::job_assignment(job, &Default::default()).map(assignment);
    view! { {label} {of.map(|of| view! { " " {of} })} }.into_any()
}

/// The *Source* of what regency holds itself unless a Git source defines it.
pub fn defined_by(git_source: &str) -> AnyView {
    if git_source.is_empty() {
        return "—".into_any();
    }
    view! { {source(git_source)} " " <span class="badge">"git"</span> }.into_any()
}

/// Whether a list's filter keeps `reference`: `infra/` is one source's items.
pub fn kept(filter: &str, reference: &str, text: &str) -> bool {
    let filter = filter.trim().to_lowercase();
    if filter.ends_with('/') {
        reference.to_lowercase().starts_with(&filter)
    } else {
        filter.is_empty()
            || reference.to_lowercase().contains(&filter)
            || text.to_lowercase().contains(&filter)
    }
}

/// A list's filter follows `?q=`.
pub fn filter_from_url(filter: RwSignal<String>) {
    let query = param("q");
    Effect::new(move |_| {
        if let Some(q) = query.get() {
            filter.set(q);
        }
    });
}

/// Whether the previous history entry is a page of the running app: going
/// back from an address opened directly would leave it.
fn can_go_back() -> bool {
    let previous = || {
        let get = |of: &JsValue, key: &str| js_sys::Reflect::get(of, &key.into()).ok();
        let navigation =
            get(&web_sys::window()?.into(), "navigation").filter(JsValue::is_object)?;
        let index = get(&get(&navigation, "currentEntry")?, "index")?.as_f64()?;
        let entries: js_sys::Function = get(&navigation, "entries")?.dyn_into().ok()?;
        let entries: js_sys::Array = entries.call0(&navigation).ok()?.dyn_into().ok()?;
        let entry = entries.get((index >= 1.0).then_some(index as u32 - 1)?);
        get(&entry, "sameDocument")?.as_bool()
    };
    previous().unwrap_or(false)
}

/// Opens the item `?open=<prefix><id>` names once its list is there (`open`
/// answers whether it found it), and closes it with the URL. Closed by the
/// user, the page left through the link comes back.
pub fn open_from_url(
    what: &'static str,
    prefix: &'static str,
    open: impl Fn(&str) -> bool + 'static,
    is_open: impl Fn() -> bool + 'static,
    close: impl Fn() + 'static,
) {
    let query = use_query_map();
    let within = use_context::<Above>().is_some();
    let asked = param("open");
    let wanted = Memo::new(move |_| {
        asked
            .get()
            .and_then(|id| id.strip_prefix(prefix).map(str::to_string))
            .filter(|id| !id.is_empty())
    });
    let shown = StoredValue::new(None::<String>);
    Effect::new(move |_| {
        let Some(id) = wanted.get() else {
            if shown.get_value().is_some() {
                shown.set_value(None);
                close();
            }
            return;
        };
        if shown.get_value().as_ref() != Some(&id) && open(&id) {
            shown.set_value(Some(id));
        }
    });
    let navigate = use_navigate();
    let location = use_location();
    let leave = move || {
        if can_go_back()
            && let Some(history) = web_sys::window().and_then(|w| w.history().ok())
        {
            let _ = history.back();
            return;
        }
        let rest: Vec<(String, String)> = query.with_untracked(|q| {
            q.clone()
                .into_iter()
                .filter(|(key, _)| within || key != "open")
                .map(|(key, value)| (key.to_string(), value))
                .collect()
        });
        let rest: Vec<(&str, String)> = rest.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        navigate(
            &page_url(&location.pathname.get_untracked(), &rest),
            NavigateOptions {
                replace: true,
                scroll: false,
                ..Default::default()
            },
        );
    };
    let give_up = leave.clone();
    Effect::new(move |_| {
        let Some(id) = wanted.get() else { return };
        let give_up = give_up.clone();
        set_timeout(
            move || {
                let still = wanted.try_get_untracked().flatten().as_ref() == Some(&id);
                if still && shown.try_get_value().flatten().as_ref() != Some(&id) {
                    crate::ux::toast_error(format!("No {what} {id}"));
                    if within {
                        give_up();
                    }
                }
            },
            MISSING_AFTER,
        );
    });
    Effect::new(move |was: Option<bool>| {
        let now = is_open();
        let closed = was == Some(true) && !now;
        if closed && wanted.get_untracked().is_some() && shown.get_value().is_some() {
            leave();
        }
        now
    });
}

/// The page a click leads to when it is a plain click on a link of the app.
pub fn followed(ev: &web_sys::MouseEvent) -> Option<String> {
    if ev.ctrl_key() || ev.meta_key() || ev.shift_key() || ev.alt_key() {
        return None;
    }
    let element: web_sys::Element = ev.target()?.dyn_into().ok()?;
    let link = element.closest("a[href]").ok()??;
    let href = link.get_attribute("href")?;
    let same_tab = link.get_attribute("target").is_none_or(|t| t.is_empty());
    (same_tab && href.starts_with('/')).then_some(href)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hook_is_read_from_its_runs_origin() {
        assert_eq!(
            hook_of("hook.disk-full.2943.web-01").as_deref(),
            Some("disk-full")
        );
        assert_eq!(
            hook_of("hook.disk.full.2943.web.example.org").as_deref(),
            Some("disk.full")
        );
        assert_eq!(hook_of("ui-run-1-2"), None);
    }

    #[test]
    fn a_source_filter_keeps_its_own_items() {
        assert!(kept("infra/", "infra/web", ""));
        assert!(!kept("infra/", "ui/web", "uses infra/base"));
        assert!(kept("base", "ui/web", "uses infra/base"));
        assert!(kept("", "ui/web", ""));
    }

    #[test]
    fn hosts_make_a_selector() {
        assert_eq!(selector_of_hosts(&["a".into()]), r#"{host="a"}"#);
        assert_eq!(
            selector_of_hosts(&["a.x".into(), "b".into()]),
            r#"{host=~"a\\.x|b"}"#
        );
    }
}
