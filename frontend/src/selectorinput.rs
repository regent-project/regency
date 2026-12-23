//! A label selector typed as text, with autocompletion, like Grafana's code
//! editor for Loki stream selectors: `{env="prod", role=~"web|api"}`. What
//! is suggested follows the cursor: label keys at the start of a matcher,
//! operators after a key, the key's known values at a value (each with how
//! many hosts have it). Accepting fills in braces and quotes.

use std::collections::BTreeMap;

use leptos::prelude::*;

use crate::labelpicker::{Draft, chip_text, drafts_of, text_of};
use crate::labels::{HostLabels, LabelSelector};

/// At most this many suggestions are listed (typing narrows them).
const SHOWN: usize = 50;
const OPERATORS: [(&str, &str); 4] = [
    ("=", "equals"),
    ("!=", "differs from"),
    ("=~", "matches the regex"),
    ("!~", "does not match the regex"),
];

/// One suggestion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// What the list shows.
    pub label: String,
    /// Shown muted next to it (host count, operator meaning).
    pub detail: String,
    /// The text replacing `Completion::range`.
    pub insert: String,
    /// The cursor after inserting, relative to the start of `insert`.
    pub cursor: usize,
}

/// What to suggest at a cursor: the byte range of the text replaced by an
/// accepted item, and the items.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Completion {
    pub range: (usize, usize),
    pub items: Vec<Item>,
}

/// Where the cursor stands in a selector.
#[derive(Debug, PartialEq)]
enum Spot {
    /// Before the selector's `{`: typing a key starts one.
    Outside { start: usize },
    /// A key being typed (or about to be), from `start`.
    Key { start: usize },
    /// After a key: an operator, possibly partly typed from `start`.
    Op { key: String, start: usize },
    /// A value of `key` (from its opening quote at `start`, or where it
    /// starts when the quote is not typed yet).
    Value { key: String, start: usize },
    /// After a value or `}`: nothing to suggest.
    Done,
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Scan `text[..cursor]` to find what the cursor is at.
fn spot(text: &str, cursor: usize) -> Spot {
    let before = &text[..cursor];
    let Some(open) = before.find('{') else {
        let start = before
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_key_char(*c))
            .last()
            .map_or(cursor, |(i, _)| i);
        return Spot::Outside { start };
    };
    #[derive(PartialEq)]
    enum S {
        Key,
        AfterKey,
        Op,
        Value,
        InValue,
        AfterValue,
        Closed,
    }
    let mut state = S::Key;
    let (mut key_start, mut op_start, mut value_start) = (open + 1, 0, 0);
    let mut key = String::new();
    let mut escaped = false;
    for (i, c) in before[open + 1..].char_indices() {
        let i = i + open + 1;
        match state {
            S::Key if is_key_char(c) => {}
            S::Key | S::AfterKey if c.is_whitespace() => {
                if state == S::Key && i > key_start {
                    key = before[key_start..i].to_string();
                    state = S::AfterKey;
                } else if state == S::Key {
                    key_start = i + c.len_utf8();
                }
            }
            S::Key | S::AfterKey if matches!(c, '=' | '!' | '~') => {
                if state == S::Key {
                    key = before[key_start..i].to_string();
                }
                state = S::Op;
                op_start = i;
            }
            S::Key if c == '}' => state = S::Closed,
            S::Key | S::AfterKey => {}
            S::Op if matches!(c, '=' | '!' | '~') => {}
            S::Op | S::Value if c == '"' => {
                state = S::InValue;
                value_start = i;
            }
            S::Op | S::Value if c.is_whitespace() => {
                if state == S::Op {
                    state = S::Value;
                    value_start = i + c.len_utf8();
                }
            }
            S::Op | S::Value => {}
            S::InValue if escaped => escaped = false,
            S::InValue if c == '\\' => escaped = true,
            S::InValue if c == '"' => state = S::AfterValue,
            S::InValue => {}
            S::AfterValue if c == ',' => {
                state = S::Key;
                key_start = i + 1;
                key.clear();
            }
            S::AfterValue if c == '}' => state = S::Closed,
            S::AfterValue | S::Closed => {}
        }
    }
    match state {
        S::Key => {
            let start = before[key_start..]
                .char_indices()
                .find(|(_, c)| !c.is_whitespace())
                .map_or(cursor, |(i, _)| key_start + i);
            Spot::Key { start }
        }
        S::AfterKey => Spot::Op { key, start: cursor },
        S::Op => Spot::Op {
            key,
            start: op_start,
        },
        S::Value => Spot::Value {
            key,
            start: value_start.max(op_start),
        },
        S::InValue => Spot::Value {
            key,
            start: value_start,
        },
        S::AfterValue | S::Closed => Spot::Done,
    }
}

/// The end of a token continuing after the cursor (the rest of a key, an
/// operator, or a quoted value with its closing quote).
fn token_end(text: &str, cursor: usize, spot: &Spot) -> usize {
    let after = &text[cursor..];
    let len = match spot {
        Spot::Outside { .. } | Spot::Key { .. } => {
            after.find(|c: char| !is_key_char(c)).unwrap_or(after.len())
        }
        Spot::Op { .. } => after
            .find(|c: char| !matches!(c, '=' | '!' | '~'))
            .unwrap_or(after.len()),
        Spot::Value { .. } => match after.find('"') {
            // the rest of this value and its closing quote
            Some(i) if !after[..i].contains([',', '}']) => i + 1,
            _ => 0,
        },
        Spot::Done => 0,
    };
    cursor + len
}

/// Counts of hosts per key and per (key, value).
fn counts(hosts: &[(String, HostLabels)]) -> BTreeMap<String, (usize, BTreeMap<String, usize>)> {
    let mut counts: BTreeMap<String, (usize, BTreeMap<String, usize>)> = BTreeMap::new();
    for (_, labels) in hosts {
        for (key, values) in labels.iter() {
            let entry = counts.entry(key.clone()).or_default();
            entry.0 += 1;
            for value in values {
                *entry.1.entry(value.clone()).or_default() += 1;
            }
        }
    }
    counts
}

fn hosts_text(n: usize) -> String {
    format!("{n} host{}", if n == 1 { "" } else { "s" })
}

/// Quote a value for the selector (`"` and `\` escaped).
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The suggestions at `cursor` (a byte offset) in `text`.
pub fn complete(text: &str, cursor: usize, hosts: &[(String, HostLabels)]) -> Completion {
    let cursor = cursor.min(text.len());
    let mut spot = spot(text, cursor);
    // a known key fully typed: what comes next is its operator
    if let Spot::Key { start } = spot
        && cursor > start
        && text[cursor..]
            .chars()
            .next()
            .is_none_or(|c| !is_key_char(c))
        && hosts
            .iter()
            .any(|(_, l)| l.values_of(&text[start..cursor]).is_some())
    {
        spot = Spot::Op {
            key: text[start..cursor].to_string(),
            start: cursor,
        };
    }
    let end = token_end(text, cursor, &spot);
    let counts = counts(hosts);
    let has_close = text[cursor..].contains('}');
    let (start, items) = match &spot {
        Spot::Outside { start } | Spot::Key { start } => {
            let typed = &text[*start..cursor];
            let outside = matches!(spot, Spot::Outside { .. });
            let items = counts
                .iter()
                .filter(|(key, _)| key.starts_with(typed))
                .map(|(key, (n, _))| {
                    // outside the braces: open them (and close them)
                    // braces closed for the user, as Loki's editor does
                    let close = if has_close { "" } else { "}" };
                    let insert = if outside {
                        format!("{{{key}{close}")
                    } else {
                        format!("{key}{close}")
                    };
                    let cursor = if outside { key.len() + 1 } else { key.len() };
                    Item {
                        label: key.clone(),
                        detail: hosts_text(*n),
                        insert,
                        cursor,
                    }
                })
                .collect();
            (*start, items)
        }
        Spot::Op { key, start } => {
            let typed = &text[*start..cursor];
            let known = counts.contains_key(key);
            let items = OPERATORS
                .iter()
                .filter(|(op, _)| op.starts_with(typed))
                .map(|(op, meaning)| Item {
                    label: (*op).to_string(),
                    detail: (*meaning).to_string(),
                    // the value's quotes come with it, the cursor between them
                    insert: format!("{op}\"\""),
                    cursor: op.len() + 1,
                })
                .collect::<Vec<_>>();
            (
                *start,
                if key.is_empty() && !known {
                    Vec::new()
                } else {
                    items
                },
            )
        }
        Spot::Value { key, start } => {
            let typed = text[*start..cursor].trim_start_matches('"');
            let items = counts
                .get(key)
                .map(|(_, values)| {
                    values
                        .iter()
                        .filter(|(value, _)| value.contains(typed))
                        .map(|(value, n)| {
                            let insert = quoted(value);
                            Item {
                                label: value.clone(),
                                detail: hosts_text(*n),
                                cursor: insert.len(),
                                insert,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            (*start, items)
        }
        Spot::Done => (cursor, Vec::new()),
    };
    let mut items: Vec<Item> = items;
    items.truncate(SHOWN);
    Completion {
        range: (start, end.max(cursor)),
        items,
    }
}

/// Apply an accepted item: the new text and the cursor (byte offsets).
pub fn accept(text: &str, completion: &Completion, item: &Item) -> (String, usize) {
    let (start, end) = completion.range;
    let mut out = String::with_capacity(text.len() + item.insert.len());
    out.push_str(&text[..start]);
    out.push_str(&item.insert);
    out.push_str(&text[end..]);
    (out, start + item.cursor)
}

/// UTF-16 offset (the DOM's selection) → byte offset in `text`.
fn byte_of(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units >= utf16 {
            return i;
        }
        units += c.len_utf16();
    }
    text.len()
}

/// Byte offset → UTF-16 offset.
fn utf16_of(text: &str, byte: usize) -> u32 {
    text[..byte.min(text.len())].encode_utf16().count() as u32
}

/// Completion of one pair being typed (no braces shown: the engine runs on
/// it wrapped in them).
pub fn complete_pair(pair: &str, cursor: usize, hosts: &[(String, HostLabels)]) -> Completion {
    let cursor = cursor.min(pair.len());
    let wrapped = format!("{{{pair}}}");
    let c = complete(&wrapped, cursor + 1, hosts);
    let shift = |at: usize| at.saturating_sub(1).min(pair.len());
    Completion {
        range: (shift(c.range.0), shift(c.range.1)),
        items: c.items,
    }
}

/// The pairs of a text typed or pasted in the field: `env="prod"`, several
/// separated by commas, a whole selector with its braces, or a value left
/// unquoted (`env=prod`).
pub fn pairs_of(text: &str) -> Result<Vec<Draft>, String> {
    let text = text.trim().trim_end_matches(',').trim();
    let inner = text
        .strip_prefix('{')
        .and_then(|t| t.strip_suffix('}'))
        .unwrap_or(text);
    let parse = |t: &str| LabelSelector::parse(&format!("{{{t}}}")).map(|s| drafts_of(&s));
    match parse(inner) {
        Ok(pairs) => Ok(pairs),
        Err(e) => {
            // one pair with its value unquoted
            let op = ["!=", "=~", "!~", "="]
                .into_iter()
                .filter_map(|op| inner.find(op).map(|i| (i, op)))
                .min_by_key(|(i, op)| (*i, usize::MAX - op.len()));
            match op {
                Some((i, op)) if !inner[i + op.len()..].trim().starts_with('"') => {
                    let value = inner[i + op.len()..].trim();
                    let quoted = format!("{}{op}{}", inner[..i].trim(), quoted(value));
                    parse(&quoted).map_err(|_| e)
                }
                _ => Err(e),
            }
        }
    }
}

/// The selector field, like Grafana's stream selector in its log view: the
/// pairs already set as chips (click: edit, ×: remove), then the pair being
/// typed, with autocompletion (keys, operators, values from `hosts`, each
/// with its host count). A pair becomes a chip once set (a value picked, or
/// Enter); only then the selector changes. No braces are shown.
/// `empty`: the selector without any pair (`""`: none; `"{}"`: every host).
/// `labels`: the field edits a host's own labels, not a selector: `=` only,
/// no built-in key, one value per key (a key set again replaces it).
#[component]
pub fn SelectorInput(
    selector: Signal<String>,
    set_selector: Callback<String>,
    #[prop(into)] hosts: Signal<Vec<(String, HostLabels)>>,
    #[prop(optional)] empty: &'static str,
    #[prop(optional)] labels: bool,
) -> impl IntoView {
    let input = NodeRef::<leptos::html::Input>::new();
    // the pairs set: those of the selector
    let chips = Memo::new(move |_| {
        LabelSelector::parse(&selector.get())
            .map(|s| drafts_of(&s))
            .unwrap_or_default()
    });
    let write = move |pairs: Vec<Draft>| {
        set_selector.run(if pairs.is_empty() {
            empty.to_string()
        } else {
            text_of(&pairs)
        })
    };
    // the pair being typed, its cursor (bytes), the suggestions
    let draft = RwSignal::new(String::new());
    let cursor = RwSignal::new(0usize);
    let open = RwSignal::new(false);
    let active = RwSignal::new(0usize);
    // shown once the user validates a pair that is not one (never mid-typing)
    let error = RwSignal::new(None::<String>);
    let completion = Memo::new(move |_| {
        if !open.get() {
            return Completion::default();
        }
        let text = draft.get();
        let mut completion = hosts.with(|hosts| complete_pair(&text, cursor.get(), hosts));
        if labels {
            completion.items.retain(own_label_item);
        }
        completion
    });
    let read_cursor = move || {
        if let Some(el) = input.get_untracked() {
            let text = el.value();
            let at = el.selection_start().ok().flatten().unwrap_or(0) as usize;
            cursor.set(byte_of(&text, at));
        }
    };
    let set_field = move |text: &str, at: usize| {
        draft.set(text.to_string());
        cursor.set(at);
        if let Some(el) = input.get_untracked() {
            el.set_value(text);
            let _ = el.focus();
            let caret = utf16_of(text, at);
            let _ = el.set_selection_range(caret, caret);
        }
    };
    // the pair typed, set: it becomes a chip (`quiet`: no error if it is not
    // a pair yet)
    let commit = move |quiet: bool| -> bool {
        let text = draft.get_untracked();
        if text.trim().is_empty() {
            return true;
        }
        match pairs_of(&text).and_then(|pairs| {
            if labels {
                own_labels(&pairs)?;
            }
            Ok(pairs)
        }) {
            Ok(pairs) if !pairs.is_empty() => {
                let mut all = chips.get_untracked();
                if labels {
                    all.retain(|chip| pairs.iter().all(|p| p.key != chip.key));
                }
                all.extend(pairs);
                write(all);
                set_field("", 0);
                error.set(None);
                true
            }
            Ok(_) => true,
            Err(e) => {
                if !quiet {
                    error.set(Some(e));
                }
                false
            }
        }
    };
    let take = move |item: Item| {
        let text = draft.get_untracked();
        let done = completion.with_untracked(|c| accept(&text, c, &item));
        set_field(&done.0, done.1);
        active.set(0);
        // a value picked: the pair is set
        if item.insert.starts_with('"') {
            commit(true);
        }
    };
    let edit = move |index: usize| {
        let mut all = chips.get_untracked();
        if index >= all.len() {
            return;
        }
        let pair = all.remove(index);
        // the pair being typed, if complete, stays as a chip
        commit(true);
        write(all);
        let text = text_of(&[pair]);
        let text = text
            .trim_start_matches('{')
            .trim_end_matches('}')
            .to_string();
        let at = text.len();
        set_field(&text, at);
        open.set(false);
    };
    let remove = move |index: usize| {
        let mut all = chips.get_untracked();
        if index < all.len() {
            all.remove(index);
            write(all);
        }
    };
    view! {
        <div class="selector-input">
            <div class="selector-box" on:click=move |_| { if let Some(el) = input.get_untracked() { let _ = el.focus(); } }>
                {move || chips.get().into_iter().enumerate().map(|(index, pair)| view! {
                    <span class="chip">
                        <button type="button" class="chip-text" title=if labels { "Edit this label" } else { "Edit this filter" }
                            on:click=move |ev| { ev.stop_propagation(); edit(index); }>{chip_text(&pair)}</button>
                        <button type="button" class="chip-x"
                            title=if labels { "Remove this label" } else { "Remove this filter" }
                            aria-label=if labels { "Remove this label" } else { "Remove this filter" }
                            on:click=move |ev| { ev.stop_propagation(); remove(index); }>"×"</button>
                    </span>
                }).collect_view()}
                <input node_ref=input class="mono selector-pair" spellcheck="false" autocomplete="off"
                    placeholder=move || match (labels, chips.with(Vec::is_empty)) {
                        (true, true) => r#"labels, e.g. env="prod""#,
                        (true, false) => "+ label",
                        (false, true) => r#"label filter, e.g. env="prod""#,
                        (false, false) => "+ filter",
                    }
                    on:input=move |ev| {
                        draft.set(event_target_value(&ev));
                        read_cursor();
                        error.set(None);
                        open.set(true);
                        active.set(0);
                    }
                    on:focus=move |_| { read_cursor(); open.set(true); }
                    on:click=move |_| { read_cursor(); open.set(true); }
                    on:keyup=move |ev: web_sys::KeyboardEvent| {
                        if matches!(ev.key().as_str(), "ArrowLeft" | "ArrowRight" | "Home" | "End") {
                            read_cursor();
                        }
                    }
                    // leaving the field sets what was typed, when it is a pair
                    on:blur=move |_| {
                        // also sent while a dialog closes with the field in it
                        if !draft.is_disposed() {
                            open.set(false);
                            commit(false);
                        }
                    }
                    on:keydown=move |ev: web_sys::KeyboardEvent| {
                        let count = completion.with_untracked(|c| c.items.len());
                        match ev.key().as_str() {
                            "ArrowDown" if count > 0 => {
                                ev.prevent_default();
                                active.update(|a| *a = (*a + 1) % count);
                            }
                            "ArrowUp" if count > 0 => {
                                ev.prevent_default();
                                active.update(|a| *a = (*a + count - 1) % count);
                            }
                            "Enter" | "Tab" if count > 0 && open.get_untracked() => {
                                ev.prevent_default();
                                let item = completion.with_untracked(|c| c.items.get(active.get_untracked()).cloned());
                                if let Some(item) = item {
                                    take(item);
                                }
                            }
                            // the user validates the pair typed
                            "Enter" => {
                                ev.prevent_default();
                                open.set(false);
                                commit(false);
                            }
                            // an empty field: the last chip back for editing
                            "Backspace" if draft.with_untracked(String::is_empty) => {
                                let last = chips.with_untracked(Vec::len);
                                if last > 0 {
                                    ev.prevent_default();
                                    edit(last - 1);
                                }
                            }
                            "Escape" if open.get_untracked() => {
                                // closes the suggestions, not the dialog around
                                ev.prevent_default();
                                open.set(false);
                            }
                            " " if ev.ctrl_key() => {
                                ev.prevent_default();
                                read_cursor();
                                open.set(true);
                            }
                            _ => {}
                        }
                    } />
            </div>
            <Show when=move || completion.with(|c| !c.items.is_empty())>
                <ul class="selector-suggestions" role="listbox">
                    {move || completion.get().items.into_iter().enumerate().map(|(i, item)| {
                        let (label, detail) = (item.label.clone(), item.detail.clone());
                        view! {
                            <li role="option" class:active=move || active.get() == i
                                // before the field's blur
                                on:mousedown=move |ev| { ev.prevent_default(); take(item.clone()); }
                                on:mouseenter=move |_| active.set(i)>
                                <span class="mono">{label}</span>
                                <span class="muted">{detail}</span>
                            </li>
                        }
                    }).collect_view()}
                </ul>
            </Show>
            {move || error.get().map(|e| view! { <p class="error small">{e}</p> })}
        </div>
    }
}

/// Labels mode: a suggestion a host's own label can use (no operator but
/// `=`, no built-in key).
fn own_label_item(item: &Item) -> bool {
    if OPERATORS.iter().any(|(op, _)| *op == item.label) {
        return item.label == "=";
    }
    // values are inserted with their quote, keys without
    item.insert.starts_with('"')
        || crate::labels::check_user_labels(&BTreeMap::from([(item.label.clone(), String::new())]))
            .is_ok()
}

/// Labels mode: pairs a host's own labels can be.
fn own_labels(pairs: &[Draft]) -> Result<(), String> {
    for pair in pairs {
        if pair.op != "=" {
            return Err(format!(
                "{}: a label is key=\"value\" ({} is for filters)",
                pair.key, pair.op
            ));
        }
        crate::labels::check_user_labels(&BTreeMap::from([(
            pair.key.clone(),
            pair.value.clone(),
        )]))?;
    }
    Ok(())
}

/// A host's own labels from the field's text (labels mode).
pub fn labels_of_text(text: &str) -> Result<BTreeMap<String, String>, String> {
    let text = text.trim();
    if text.is_empty() || text == "{}" {
        return Ok(BTreeMap::new());
    }
    let pairs = drafts_of(&LabelSelector::parse(text)?);
    own_labels(&pairs)?;
    Ok(pairs.into_iter().map(|d| (d.key, d.value)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Vec<(String, HostLabels)> {
        let host = |id: &str, labels: &[(&str, &str)]| {
            let labels: BTreeMap<String, String> = labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            (
                id.to_string(),
                HostLabels::new(id, ["git"], "embedded", &labels),
            )
        };
        vec![
            host("web-01", &[("env", "prod"), ("role", "web")]),
            host("web-02", &[("env", "prod"), ("role", "web")]),
            host("db-01", &[("env", "staging"), ("role", "db")]),
        ]
    }

    fn labels(c: &Completion) -> Vec<&str> {
        c.items.iter().map(|i| i.label.as_str()).collect()
    }

    /// Accept the first suggestion containing `label` at the end of `text`.
    fn pick(text: &str, label: &str) -> (String, usize) {
        let c = complete(text, text.len(), &hosts());
        let item = c.items.iter().find(|i| i.label == label).expect(label);
        accept(text, &c, item)
    }

    #[test]
    fn empty_text_suggests_keys_and_opens_the_braces() {
        let c = complete("", 0, &hosts());
        assert!(labels(&c).contains(&"env"));
        assert!(labels(&c).contains(&"host"), "built-in labels too");
        let env = c.items.iter().find(|i| i.label == "env").unwrap();
        assert_eq!(env.detail, "3 hosts");
        assert_eq!(pick("", "env"), ("{env}".to_string(), 4));
        assert_eq!(pick("en", "env"), ("{env}".to_string(), 4));
    }

    #[test]
    fn a_selector_typed_by_completion_alone() {
        // as typed in the field: the cursor follows each accepted item
        let at_cursor = |text: &str, at: usize, label: &str| {
            let c = complete(text, at, &hosts());
            let item = c
                .items
                .iter()
                .find(|i| i.label == label)
                .expect(label)
                .clone();
            accept(text, &c, &item)
        };
        let (text, at) = pick("{", "role");
        assert_eq!(
            (text.as_str(), at),
            ("{role}", 5),
            "the brace closed for the user"
        );
        // after the key: the operators, the value's quotes with them
        let (text, at) = at_cursor(&text, at, "=~");
        assert_eq!((text.as_str(), at), (r#"{role=~""}"#, 8));
        // in the quotes: the key's values, with their host counts
        let c = complete(&text, at, &hosts());
        assert_eq!(labels(&c), ["db", "web"]);
        assert_eq!(c.items[1].detail, "2 hosts");
        let (text, at) = accept(&text, &c, &c.items[1]);
        assert_eq!((text.as_str(), at), (r#"{role=~"web"}"#, 12));
        assert!(LabelSelector::parse(&text).is_ok());
        // a second matcher, typed after `, `
        let text = format!("{}, {}", &text[..at], &text[at..]);
        let (text, at) = at_cursor(&text, at + 2, "env");
        assert_eq!((text.as_str(), at), (r#"{role=~"web", env}"#, 17));
        let (text, at) = at_cursor(&text, at, "=");
        let (text, _) = at_cursor(&text, at, "prod");
        assert_eq!(text, r#"{role=~"web", env="prod"}"#);
        assert!(LabelSelector::parse(&text).is_ok());
    }

    #[test]
    fn suggestions_follow_the_cursor_and_narrow_as_typed() {
        // a key partly typed; once complete, its operators
        assert_eq!(labels(&complete("{ro", 3, &hosts())), ["role"]);
        assert_eq!(
            labels(&complete("{role", 5, &hosts())),
            ["=", "!=", "=~", "!~"]
        );
        // an operator partly typed
        let c = complete("{env!", 5, &hosts());
        assert_eq!(labels(&c), ["!=", "!~"]);
        // a value partly typed: by substring
        let c = complete(r#"{env="sta"#, 9, &hosts());
        assert_eq!(labels(&c), ["staging"]);
        // the cursor inside an earlier matcher, the rest of the text kept
        let text = r#"{env="prod", role="web"}"#;
        let c = complete(text, 7, &hosts()); // in "prod"
        assert_eq!(labels(&c), ["prod"]);
        let staging = complete(text, 6, &hosts());
        let item = staging.items.iter().find(|i| i.label == "staging").unwrap();
        assert_eq!(
            accept(text, &staging, item).0,
            r#"{env="staging", role="web"}"#
        );
        // after a complete value or the closing brace: nothing
        assert!(complete(r#"{env="prod""#, 11, &hosts()).items.is_empty());
        assert!(complete(r#"{env="prod"}"#, 12, &hosts()).items.is_empty());
    }

    #[test]
    fn values_are_quoted_and_offsets_survive_non_ascii() {
        assert_eq!(quoted(r#"a"b\c"#), r#""a\"b\\c""#);
        let text = "{é=\"x\"}";
        assert_eq!(byte_of(text, 2), 3);
        assert_eq!(utf16_of(text, 3), 2);
    }

    #[test]
    fn pairs_typed_or_pasted() {
        let keys = |t: &str| {
            pairs_of(t).map(|p| {
                p.iter()
                    .map(|d| format!("{}{}{}", d.key, d.op, d.value))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(keys(r#"env="prod""#).unwrap(), ["env=prod"]);
        assert_eq!(keys("env=prod").unwrap(), ["env=prod"], "unquoted value");
        assert_eq!(keys("role=~web|api").unwrap(), ["role=~web|api"]);
        assert_eq!(
            keys(r#"{env="prod", role!="db"}"#).unwrap(),
            ["env=prod", "role!=db"],
            "a pasted selector"
        );
        assert_eq!(keys(r#"env="prod","#).unwrap(), ["env=prod"]);
        assert!(pairs_of("env").is_err());
        assert!(pairs_of("en").is_err());
    }

    #[test]
    fn labels_mode_takes_own_labels_only() {
        let c = complete_pair("", 0, &hosts());
        let keys: Vec<&str> = c
            .items
            .iter()
            .filter(|i| own_label_item(i))
            .map(|i| i.label.as_str())
            .collect();
        assert!(keys.contains(&"env"));
        assert!(!keys.contains(&"host") && !keys.contains(&"engine"));
        let ops = complete_pair("env", 3, &hosts());
        let ops: Vec<&str> = ops
            .items
            .iter()
            .filter(|i| own_label_item(i))
            .map(|i| i.label.as_str())
            .collect();
        assert_eq!(ops, ["="]);
        assert_eq!(
            labels_of_text(r#"{env="prod", role="web"}"#).unwrap(),
            BTreeMap::from([
                ("env".to_string(), "prod".to_string()),
                ("role".to_string(), "web".to_string())
            ])
        );
        assert!(labels_of_text("").unwrap().is_empty());
        assert!(labels_of_text(r#"{env!="prod"}"#).is_err());
        assert!(labels_of_text(r#"{host="a"}"#).is_err());
        assert!(own_labels(&pairs_of("slurm_state=idle").unwrap()).is_err());
    }

    #[test]
    fn a_pair_completes_without_braces() {
        // keys, then operators, then values; the braces never show
        assert!(labels(&complete_pair("", 0, &hosts())).contains(&"env"));
        let c = complete_pair("en", 2, &hosts());
        assert_eq!(labels(&c), ["engine", "env"]);
        let (text, at) = accept("en", &c, &c.items[1]);
        assert_eq!((text.as_str(), at), ("env", 3));
        let c = complete_pair(&text, at, &hosts());
        let item = c.items.iter().find(|i| i.label == "=").unwrap().clone();
        let (text, at) = accept(&text, &c, &item);
        assert_eq!((text.as_str(), at), (r#"env="""#, 5));
        let c = complete_pair(&text, at, &hosts());
        let item = c.items.iter().find(|i| i.label == "prod").unwrap().clone();
        let (text, _) = accept(&text, &c, &item);
        assert_eq!(text, r#"env="prod""#);
        assert_eq!(pairs_of(&text).unwrap().len(), 1);
    }
}
