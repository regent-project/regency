//! D57: a table's columns, rows per page and default sort as the user chose
//! them (kept in their profile), and the *Columns* menu changing them in the
//! table's header. Display only: exports keep every column.

use leptos::prelude::*;

use crate::client::api;
use crate::ux::Sort;
use crate::{Session, icons, prefs};

/// A column a table can show.
pub struct Column {
    pub id: &'static str,
    pub label: &'static str,
    /// Its sort key, when the table sorts on it.
    pub sort: Option<&'static str>,
    /// Shown when the user chose nothing.
    pub default: bool,
    /// Always shown, first (the row's name).
    pub fixed: bool,
}

pub const LABEL_PREFIX: &str = "label:";

/// The label key of a label column (`label:env` → `env`).
pub fn label_key(id: &str) -> Option<&str> {
    id.strip_prefix(LABEL_PREFIX)
        .filter(|k| crate::labels::valid_key(k))
}

/// The column ids shown, in order: the user's choice (unknown ids
/// dropped, fixed columns first), else the table's defaults.
pub fn resolve(all: &[Column], chosen: Option<&[String]>) -> Vec<String> {
    let fixed = all.iter().filter(|c| c.fixed).map(|c| c.id.to_string());
    let rest: Vec<String> = match chosen {
        Some(ids) if !ids.is_empty() => ids
            .iter()
            .filter(|id| {
                label_key(id).is_some() || all.iter().any(|c| c.id == id.as_str() && !c.fixed)
            })
            .cloned()
            .collect(),
        _ => all
            .iter()
            .filter(|c| c.default && !c.fixed)
            .map(|c| c.id.to_string())
            .collect(),
    };
    let mut ids: Vec<String> = fixed.collect();
    for id in rest {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

fn chosen_of<'a>(p: &'a api::Preferences, table: &str) -> Option<&'a [String]> {
    p.columns
        .iter()
        .find(|c| c.table == table)
        .map(|c| c.columns.as_slice())
}

fn table_of<'a>(p: &'a api::Preferences, table: &str) -> Option<&'a api::TablePrefs> {
    p.tables.iter().find(|t| t.table == table)
}

/// The columns shown (tracked).
pub fn shown(table: &str, all: &[Column]) -> Vec<String> {
    prefs::read(|p| resolve(all, chosen_of(p, table))).unwrap_or_else(|| resolve(all, None))
}

/// Rows per page (tracked).
pub fn page_size(table: &str, default: usize) -> usize {
    prefs::read(|p| table_of(p, table).map(|t| t.page_size as usize))
        .flatten()
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

/// Parses a sort preference (`-seen`) against the table's sort keys.
pub fn parse_sort(all: &[Column], text: &str) -> Option<Sort> {
    let (desc, key) = match text.strip_prefix('-') {
        Some(key) => (true, key),
        None => (false, text),
    };
    all.iter()
        .filter_map(|c| c.sort)
        .find(|k| *k == key)
        .map(|key| Sort::new(key, desc))
}

pub fn sort_text(sort: Sort) -> String {
    if sort.desc {
        format!("-{}", sort.key)
    } else {
        sort.key.to_string()
    }
}

/// Sets `sort` to the user's default once the profile is read (until the
/// user sorts by hand).
pub fn follow_default_sort(table: &'static str, all: &'static [Column], sort: RwSignal<Sort>) {
    let applied = StoredValue::new(false);
    Effect::new(move |_| {
        if applied.get_value() || !prefs::loaded() {
            return;
        }
        applied.set_value(true);
        if let Some(default) =
            prefs::read(|p| table_of(p, table).and_then(|t| parse_sort(all, &t.sort))).flatten()
        {
            sort.set(default);
        }
    });
}

fn set_columns(p: &mut api::Preferences, table: &str, ids: Option<Vec<String>>) {
    p.columns.retain(|c| c.table != table);
    if let Some(columns) = ids {
        p.columns.push(api::TableColumns {
            table: table.to_string(),
            columns,
        });
    }
}

fn update_table(p: &mut api::Preferences, table: &str, f: impl FnOnce(&mut api::TablePrefs)) {
    if !p.tables.iter().any(|t| t.table == table) {
        p.tables.push(api::TablePrefs {
            table: table.to_string(),
            ..Default::default()
        });
    }
    if let Some(entry) = p.tables.iter_mut().find(|t| t.table == table) {
        f(entry);
    }
    p.tables.retain(|t| t.page_size > 0 || !t.sort.is_empty());
}

/// The text of a column header.
pub fn header(all: &[Column], id: &str) -> String {
    match label_key(id) {
        Some(key) => key.to_string(),
        None => all
            .iter()
            .find(|c| c.id == id)
            .map_or(id, |c| c.label)
            .to_string(),
    }
}

const PAGE_SIZES: [usize; 6] = [50, 100, 200, 500, 1000, 0];

/// The *Columns* menu of a table's toolbar: columns shown and their order,
/// label columns (when `label_keys` is given), rows per page, default sort.
#[component]
pub fn ColumnsMenu(
    table: &'static str,
    all: &'static [Column],
    /// Label keys offered as columns; empty = the table has none.
    #[prop(into)]
    label_keys: Signal<Vec<String>>,
    /// The table's sort, when it sorts.
    #[prop(optional)]
    sort: Option<RwSignal<Sort>>,
    default_page: usize,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let open = RwSignal::new(false);
    let new_key = RwSignal::new(String::new());
    let ids = Memo::new(move |_| shown(table, all));
    let save = move |list: Vec<String>| {
        prefs::change(session, |p| set_columns(p, table, Some(list)));
    };
    let toggle = move |id: String, on: bool| {
        let mut list = ids.get_untracked();
        if on {
            if !list.contains(&id) {
                list.push(id);
            }
        } else {
            list.retain(|c| c != &id);
        }
        save(list);
    };
    let shift = move |id: String, by: isize| {
        let mut list = ids.get_untracked();
        let fixed = all.iter().filter(|c| c.fixed).count();
        if let Some(at) = list.iter().position(|c| c == &id) {
            let to = at as isize + by;
            if to >= fixed as isize && (to as usize) < list.len() {
                list.swap(at, to as usize);
                save(list);
            }
        }
    };
    let add_label = move |_| {
        let key = new_key.get_untracked().trim().to_string();
        if !crate::labels::valid_key(&key) {
            crate::ux::toast_error("Not a label key");
            return;
        }
        new_key.set(String::new());
        toggle(format!("{LABEL_PREFIX}{key}"), true);
    };
    let rows = move || page_size(table, default_page);
    view! {
        <span class="columns-menu">
            <button class="small" title="Columns, rows per page and default sort (kept in your profile)"
                on:click=move |_| open.update(|o| *o = !*o)>
                <icons::Icon name="sliders" />" Columns"
            </button>
            <Show when=move || open.get()>
                <div class="popover columns-popover">
                    <ul class="column-list">
                        {move || {
                            let list = ids.get();
                            let fixed = all.iter().filter(|c| c.fixed).count();
                            let shown_items = list.clone().into_iter().enumerate().map(|(at, id)| {
                                let movable = at >= fixed;
                                let (up, down, off) = (id.clone(), id.clone(), id.clone());
                                let last = at + 1 == list.len();
                                view! {
                                    <li>
                                        <label class="inline">
                                            <input type="checkbox" checked=true disabled=!movable
                                                on:change=move |_| toggle(off.clone(), false) />
                                            {header(all, &id)}
                                            {label_key(&id).map(|_| view! { <span class="muted small">" (label)"</span> })}
                                        </label>
                                        <span class="spacer"></span>
                                        {movable.then(|| view! {
                                            <button class="link small" title="Move up" disabled=at == fixed
                                                on:click=move |_| shift(up.clone(), -1)>"↑"</button>
                                            <button class="link small" title="Move down" disabled=last
                                                on:click=move |_| shift(down.clone(), 1)>"↓"</button>
                                        })}
                                    </li>
                                }
                            }).collect_view();
                            let hidden_items = all.iter()
                                .filter(|c| !list.iter().any(|id| id == c.id))
                                .map(|c| {
                                    let id = c.id.to_string();
                                    view! {
                                        <li class="muted">
                                            <label class="inline">
                                                <input type="checkbox" checked=false
                                                    on:change=move |_| toggle(id.clone(), true) />
                                                {c.label}
                                            </label>
                                        </li>
                                    }
                                }).collect_view();
                            view! { {shown_items} {hidden_items} }
                        }}
                    </ul>
                    <Show when=move || label_keys.with(|k| !k.is_empty())>
                        <div class="toolbar">
                            <input type="text" list=format!("label-keys-{table}") placeholder="label key, e.g. env"
                                prop:value=move || new_key.get() on:input=move |ev| new_key.set(event_target_value(&ev)) />
                            <datalist id=format!("label-keys-{table}")>
                                {move || label_keys.get().into_iter().map(|k| view! { <option value=k /> }).collect_view()}
                            </datalist>
                            <button class="small" on:click=add_label>"Add label column"</button>
                        </div>
                    </Show>
                    <hr />
                    <label>"Rows per page"
                        <select on:change=move |ev| {
                            let n: u32 = event_target_value(&ev).parse().unwrap_or(0);
                            prefs::change(session, |p| update_table(p, table, |t| t.page_size = n));
                        }>
                            {PAGE_SIZES.iter().map(|n| {
                                let n = *n;
                                let text = if n == 0 { format!("Default ({default_page})") } else { n.to_string() };
                                let selected = move || {
                                    let current = prefs::read(|p| table_of(p, table).map(|t| t.page_size as usize)).flatten().unwrap_or(0);
                                    current == n
                                };
                                view! { <option value=n.to_string() prop:selected=selected>{text}</option> }
                            }).collect_view()}
                        </select>
                    </label>
                    <p class="small muted">{move || format!("{} rows shown at a time.", rows())}</p>
                    <div class="toolbar">
                        {sort.map(|sort| view! {
                            <button class="small" title="Open this table sorted as it is now"
                                on:click=move |_| {
                                    let text = sort_text(sort.get_untracked());
                                    prefs::change(session, |p| update_table(p, table, |t| t.sort = text));
                                    crate::ux::toast("Default sort kept");
                                }>"Keep this sort as default"</button>
                        })}
                        <button class="small" title="Back to the table's own columns, rows and sort"
                            on:click=move |_| prefs::change(session, |p| {
                                set_columns(p, table, None);
                                p.tables.retain(|t| t.table != table);
                            })>"Reset"</button>
                    </div>
                </div>
            </Show>
        </span>
    }
}

/// D57 tables personalized from the Profile's Display card.
pub const TABLES: [(&str, &str); 3] = [
    ("hosts", "Hosts"),
    ("jobs", "Jobs"),
    ("attention", "Needs attention"),
];

/// Whether the user changed anything of `table`.
pub fn customized(p: &api::Preferences, table: &str) -> bool {
    chosen_of(p, table).is_some_and(|c| !c.is_empty()) || table_of(p, table).is_some()
}

/// Forgets every choice made for `table`.
pub fn reset(p: &mut api::Preferences, table: &str) {
    set_columns(p, table, None);
    p.tables.retain(|t| t.table != table);
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &[Column] = &[
        Column {
            id: "host",
            label: "Host",
            sort: Some("host"),
            default: true,
            fixed: true,
        },
        Column {
            id: "state",
            label: "State",
            sort: Some("state"),
            default: true,
            fixed: false,
        },
        Column {
            id: "address",
            label: "Address",
            sort: None,
            default: false,
            fixed: false,
        },
    ];

    #[test]
    fn the_user_choice_keeps_fixed_columns_first_and_drops_unknown_ones() {
        assert_eq!(resolve(ALL, None), ["host", "state"]);
        let chosen = ["address", "gone", "label:env", "label:1x", "host"].map(String::from);
        assert_eq!(
            resolve(ALL, Some(&chosen)),
            ["host", "address", "label:env"]
        );
        assert_eq!(resolve(ALL, Some(&[])), ["host", "state"]);
    }

    #[test]
    fn sorts_read_back_on_known_keys_only() {
        let sort = parse_sort(ALL, "-state").unwrap();
        assert_eq!((sort.key, sort.desc), ("state", true));
        assert_eq!(sort_text(sort), "-state");
        assert!(parse_sort(ALL, "address").is_none());
    }
}
