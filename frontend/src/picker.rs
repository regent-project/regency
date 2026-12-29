//! Picking known things by name: a search field listing what is left to pick,
//! next to a "+", alone ([`ItemPicker`]) or after what is picked already
//! ([`MultiPicker`]); and the runner pools ([`PoolSelect`]).

use leptos::prelude::*;

use crate::Session;

/// The items of `known` (name, summary) that can still be picked, holding
/// every word of `search`.
pub fn addable(known: &[(String, String)], used: &[String], search: &str) -> Vec<(String, String)> {
    let search = search.to_lowercase();
    let words: Vec<&str> = search.split_whitespace().collect();
    known
        .iter()
        .filter(|(name, _)| !used.contains(name))
        .filter(|(name, summary)| {
            let text = format!("{name} {summary}").to_lowercase();
            words.iter().all(|word| text.contains(word))
        })
        .cloned()
        .collect()
}

/// The "+", the search field and its list, inside a `.selector-input`.
#[component]
pub fn ItemPicker(
    /// What can be picked: name, summary.
    #[prop(into)]
    known: Signal<Vec<(String, String)>>,
    #[prop(into)] used: Signal<Vec<String>>,
    #[prop(into)] add: Callback<String>,
    label: &'static str,
    /// Shown when nothing is left to pick.
    none: &'static str,
    #[prop(optional, into)] placeholder: Signal<String>,
    /// What is typed can be picked too, known or not.
    #[prop(optional)]
    free: bool,
    #[prop(optional)] disabled: bool,
) -> impl IntoView {
    let input = NodeRef::<leptos::html::Input>::new();
    let search = RwSignal::new(String::new());
    let open = RwSignal::new(false);
    let active = RwSignal::new(0_usize);
    let left = Memo::new(move |_| {
        search.with(|text| {
            used.with(|used| {
                let mut list = known.with(|known| addable(known, used, text));
                let typed = text.trim();
                if free
                    && !typed.is_empty()
                    && !used.iter().any(|u| u == typed)
                    && !list.iter().any(|(name, _)| name == typed)
                {
                    list.push((typed.to_string(), "new".to_string()));
                }
                list
            })
        })
    });
    let pick = move |name: String| {
        search.set(String::new());
        active.set(0);
        add.run(name);
    };
    // what is typed is kept, not lost with the focus
    let pick_typed = move || {
        let typed = search.get_untracked();
        for name in typed.split([',', '\n']).map(str::trim) {
            if !name.is_empty() && !used.with_untracked(|used| used.iter().any(|u| u == name)) {
                add.run(name.to_string());
            }
        }
        search.set(String::new());
        active.set(0);
    };
    view! {
        // the field next to it is what the keyboard reaches
        <button type="button" class="plus" disabled=disabled title=label aria-label=label tabindex="-1"
            // keeps the field's focus, and so its list open
            on:mousedown=move |ev| {
                ev.prevent_default();
                if let Some(el) = input.get_untracked() { let _ = el.focus(); }
                open.set(true);
            }>"+"</button>
        <input node_ref=input class="mono selector-pair" disabled=disabled spellcheck="false" autocomplete="off"
            aria-label=label placeholder=move || placeholder.get()
            prop:value=move || search.get()
            on:input=move |ev| { search.set(event_target_value(&ev)); active.set(0); open.set(true); }
            on:focus=move |_| { active.set(0); open.set(true); }
            on:click=move |_| open.set(true)
            // also sent while a dialog closes with the field in it
            on:blur=move |_| if !open.is_disposed() {
                if free && open.get_untracked() { pick_typed(); }
                open.set(false);
                search.set(String::new());
            }
            on:keydown=move |ev: web_sys::KeyboardEvent| {
                let count = left.with_untracked(Vec::len);
                match ev.key().as_str() {
                    "ArrowDown" if count > 0 => {
                        ev.prevent_default();
                        if open.get_untracked() { active.update(|a| *a = (*a + 1) % count); }
                        open.set(true);
                    }
                    "ArrowUp" if count > 0 => {
                        ev.prevent_default();
                        active.update(|a| *a = (*a + count - 1) % count);
                        open.set(true);
                    }
                    "," if free => {
                        ev.prevent_default();
                        pick_typed();
                    }
                    "Enter" if free && search.with_untracked(|s| s.contains(',')) => {
                        ev.prevent_default();
                        pick_typed();
                    }
                    "Enter" => {
                        ev.prevent_default();
                        if open.get_untracked()
                            && let Some((name, _)) = left.with_untracked(|l| l.get(active.get_untracked()).cloned())
                        {
                            pick(name);
                        }
                    }
                    "Escape" if open.get_untracked() => {
                        // closes the list, not the dialog around
                        ev.prevent_default();
                        open.set(false);
                    }
                    _ => {}
                }
            } />
        <Show when=move || open.get()>
            <ul class="selector-suggestions" role="listbox">
                {move || left.get().into_iter().enumerate().map(|(i, (name, summary))| {
                    let picked = name.clone();
                    view! {
                        <li role="option" class:active=move || active.get() == i
                            // before the field's blur
                            on:mousedown=move |ev| { ev.prevent_default(); pick(picked.clone()); }
                            on:mouseenter=move |_| active.set(i)>
                            <span class="mono">{name}</span>
                            <span class="muted">{summary}</span>
                        </li>
                    }
                }).collect_view()}
                <Show when=move || left.with(Vec::is_empty)>
                    <li class="hint muted">{none}</li>
                </Show>
            </ul>
        </Show>
    }
}

/// Several names, in no particular order.
#[component]
pub fn MultiPicker(
    #[prop(into)] values: Signal<Vec<String>>,
    #[prop(into)] set: Callback<Vec<String>>,
    #[prop(into)] known: Signal<Vec<(String, String)>>,
    label: &'static str,
    none: &'static str,
    /// What an empty list means.
    every: &'static str,
    #[prop(optional)] free: bool,
    #[prop(optional)] disabled: bool,
) -> impl IntoView {
    view! {
        <div class="selector-input state-picker">
            <div class="selector-box">
                <For each=move || values.get() key=|v| v.clone() let:value>
                    {
                        let gone = value.clone();
                        view! {
                            <span class="chip">
                                <span class="chip-text">{value.clone()}</span>
                                <button type="button" class="chip-x" title="Remove" aria-label=format!("Remove {value}")
                                    on:click=move |_| set.run(values.get_untracked().into_iter().filter(|v| *v != gone).collect())>"×"</button>
                            </span>
                        }
                    }
                </For>
                <ItemPicker known label none free disabled used=values
                    placeholder=Signal::derive(move || if values.with(Vec::is_empty) { every.to_string() } else { String::new() })
                    add=move |name: String| {
                        let mut all = values.get_untracked();
                        all.push(name);
                        set.run(all);
                    } />
            </div>
        </div>
    }
}

const OTHER: &str = "+other";

/// A runner pool among those of the live runners, or another one by name;
/// `every` is what no pool means.
#[component]
pub fn PoolSelect(
    #[prop(into)] value: Signal<String>,
    #[prop(into)] set: Callback<String>,
    every: &'static str,
) -> impl IntoView {
    let known = known_pools();
    let names = Memo::new(move |_| {
        let mut names: Vec<String> =
            known.with(|k| k.iter().map(|(name, _)| name.clone()).collect());
        let value = value.get();
        if !value.is_empty() && !names.contains(&value) {
            names.push(value);
        }
        names
    });
    let choose = move |ev: web_sys::Event| {
        let mut chosen = event_target_value(&ev);
        if chosen == OTHER {
            let asked = web_sys::window()
                .and_then(|w| w.prompt_with_message("Runner pool").ok().flatten())
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty());
            chosen = asked.unwrap_or_else(|| value.get_untracked());
            // the select still shows "Another pool…"
            if let Some(select) = ev.target() {
                let _ = js_sys::Reflect::set(&select, &"value".into(), &chosen.as_str().into());
            }
        }
        set.run(chosen);
    };
    view! {
        <select aria-label="Runner pool" on:change=choose>
            <option value="" selected=move || value.with(String::is_empty)>{every}</option>
            <For each=move || names.get() key=|n| n.clone() let:name>
                {
                    let (id, text) = (name.clone(), name.clone());
                    view! { <option value=id selected=move || value.with(|v| *v == name)>{text}</option> }
                }
            </For>
            <option value=OTHER>"Another pool…"</option>
        </select>
    }
}

/// The pools having runners, read once.
pub fn known_pools() -> Signal<Vec<(String, String)>> {
    let session = expect_context::<Session>();
    let instances = RwSignal::new(Vec::new());
    crate::config::load_instances(session, instances, RwSignal::new(None));
    Signal::derive(move || {
        instances.with(|i| {
            crate::providers::runner_pools(i)
                .into_keys()
                .map(|pool| (pool, String::new()))
                .collect()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_to_pick_by_every_word() {
        let known: Vec<(String, String)> =
            [("git/web", "nginx"), ("git/db", "postgres"), ("ui/web", "")]
                .map(|(n, s)| (n.to_string(), s.to_string()))
                .to_vec();
        let names = |used: &[&str], text: &str| {
            let used: Vec<String> = used.iter().map(|u| u.to_string()).collect();
            addable(&known, &used, text)
                .into_iter()
                .map(|(n, _)| n)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&["git/web"], ""), ["git/db", "ui/web"]);
        assert_eq!(names(&[], "WEB nginx"), ["git/web"]);
        assert!(names(&[], "mail").is_empty());
    }
}
