//! Label selectors' pairs (D26): a selector as its matchers (key, operator,
//! value) and back, the chip text of one, and the "Matching hosts" list (how
//! many hosts a selector picks and why the others are left out). The field
//! that edits a selector is `crate::selectorinput`.

use leptos::prelude::*;

use crate::labels::{HOST, HostLabels, LabelSelector, Op};

const OPS: [&str; 4] = ["=", "!=", "=~", "!~"];

/// One matcher being edited (possibly incomplete).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub key: String,
    pub op: String,
    pub value: String,
}

impl Draft {
    fn complete(&self) -> bool {
        !self.key.is_empty() && !self.value.is_empty()
    }
}

fn op_text(op: Op) -> &'static str {
    match op {
        Op::Eq => "=",
        Op::Ne => "!=",
        Op::Re => "=~",
        Op::Nre => "!~",
    }
}

/// The rows of a selector.
pub fn drafts_of(selector: &LabelSelector) -> Vec<Draft> {
    selector
        .matchers
        .iter()
        .map(|m| Draft {
            key: m.key.clone(),
            op: op_text(m.op).to_string(),
            value: m.value.clone(),
        })
        .collect()
}

/// The selector text of the complete rows (written as is: a bad key or
/// regex shows up in the preview, which parses it).
pub fn text_of(drafts: &[Draft]) -> String {
    let parts: Vec<String> = drafts
        .iter()
        .filter(|d| d.complete())
        .map(|d| {
            let value = d.value.replace('\\', "\\\\").replace('"', "\\\"");
            let op = if OPS.contains(&d.op.as_str()) {
                d.op.as_str()
            } else {
                "="
            };
            format!("{}{op}\"{value}\"", d.key)
        })
        .collect();
    format!("{{{}}}", parts.join(", "))
}

/// How a matcher reads on its chip: `kind=~"web|api"`.
pub(crate) fn chip_text(draft: &Draft) -> String {
    let key = if draft.key.is_empty() {
        "?"
    } else {
        &draft.key
    };
    let value = if draft.value.is_empty() {
        "?"
    } else {
        &draft.value
    };
    format!("{key}{}\"{value}\"", draft.op)
}

/// The builder of a label selector stored as text in `selector`, with the
/// labels of `hosts` as suggestions. The filters read as chips on one
/// wrapping line; a click on a chip (or "+ Label filter") edits one
/// What a selector selects, for the "Matching hosts" panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MatchReport {
    /// Hosts of the catalog.
    pub total: usize,
    /// Hosts the selector selects (of the assignment's engine, D33).
    pub matching: usize,
    /// D33: hosts it selects that are bound to another engine.
    pub other_engine: usize,
    /// Hosts to list.
    pub rows: Vec<HostRow>,
    /// Rows left out beyond the limit.
    pub more: usize,
}

/// A host of the "Matching hosts" list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRow {
    pub id: String,
    /// Its labels `(key, value)`, the built-in `host` left out (it is the
    /// id); a label filtered on by the selector is flagged.
    pub labels: Vec<(String, String, bool)>,
    /// For a host that does not match (listed only when searched): the
    /// filter excluding it.
    pub excluded: Option<String>,
    /// D33: selected but bound to this other engine: never run.
    pub other_engine: Option<String>,
}

fn host_row(
    id: &str,
    labels: &HostLabels,
    selector: &LabelSelector,
    excluded: Option<String>,
    engine: Option<&str>,
) -> HostRow {
    let other_engine = engine
        .filter(|engine| labels.engine() != *engine)
        .map(|_| labels.engine().to_string());
    let used = |key: &str| selector.matchers.iter().any(|m| m.key == key);
    let labels = labels
        .iter()
        .filter(|(key, _)| key.as_str() != HOST)
        .flat_map(|(key, values)| {
            values
                .iter()
                .map(move |value| (key.clone(), value.clone(), used(key)))
        })
        .collect();
    HostRow {
        id: id.to_string(),
        labels,
        excluded,
        other_engine,
    }
}

/// Why `labels` fails `matcher`: the matcher and the host's values.
fn excluded_by(matcher: &crate::labels::Matcher, labels: &HostLabels) -> String {
    let has = match labels.values_of(&matcher.key) {
        Some(values) if !values.is_empty() => format!(
            "has {}",
            values
                .iter()
                .map(|v| format!("{}=\"{v}\"", matcher.key))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => format!("no {} label", matcher.key),
    };
    format!("{matcher} ({has})")
}

/// The matching hosts whose id contains `search` (case-insensitive), then,
/// when searching, the non-matching ones with the filter excluding them; at
/// most `limit` rows. `engine`: the assignment's engine (D33), whose
/// selected hosts of another engine are counted apart.
pub fn match_report(
    selector: &LabelSelector,
    hosts: &[(String, HostLabels)],
    search: &str,
    limit: usize,
    engine: Option<&str>,
) -> MatchReport {
    let needle = search.trim().to_lowercase();
    let found = |id: &str| needle.is_empty() || id.to_lowercase().contains(&needle);
    let mut matching_rows = Vec::new();
    let mut excluded_rows = Vec::new();
    let mut matching = 0;
    let mut other_engine = 0;
    for (id, labels) in hosts {
        let failed = selector.matchers.iter().find(|m| !m.matches(labels));
        match failed {
            None => {
                if engine.is_some_and(|engine| labels.engine() != engine) {
                    other_engine += 1;
                } else {
                    matching += 1;
                }
                if found(id) {
                    matching_rows.push(host_row(id, labels, selector, None, engine));
                }
            }
            Some(matcher) if !needle.is_empty() && found(id) => {
                let reason = excluded_by(matcher, labels);
                excluded_rows.push(host_row(id, labels, selector, Some(reason), engine));
            }
            Some(_) => {}
        }
    }
    let mut rows = matching_rows;
    rows.extend(excluded_rows);
    let more = rows.len().saturating_sub(limit);
    rows.truncate(limit);
    MatchReport {
        total: hosts.len(),
        matching,
        other_engine,
        rows,
        more,
    }
}

/// Rows shown at once in the panel (search to find the others).
const LISTED: usize = 300;

/// "Matching hosts": how many hosts the selector (`selector`, as text)
/// selects, and a searchable list of them, so particular hosts can be
/// checked; a searched host that does not match shows the filter excluding
/// it.
#[component]
pub fn MatchingHosts(
    #[prop(into)] selector: Signal<String>,
    #[prop(into)] hosts: Signal<Vec<(String, HostLabels)>>,
    /// D33: the assignment's engine label value; hosts of another engine
    /// are listed greyed.
    #[prop(optional, into)]
    engine: MaybeProp<String>,
    /// The hosts have to be picked: no filter is no host yet.
    #[prop(optional)]
    picked: bool,
    /// The fleet's size, when `hosts` is already a part of it.
    #[prop(optional, into)]
    total: MaybeProp<usize>,
) -> impl IntoView {
    let search = RwSignal::new(String::new());
    let report = Memo::new(move |_| {
        let engine = engine.get();
        let text = selector.get();
        if picked && text.trim().is_empty() {
            return Err("No host picked");
        }
        LabelSelector::parse(&text)
            .map_err(|_| "No valid selector")
            .map(|parsed| {
                hosts.with(|h| match_report(&parsed, h, &search.get(), LISTED, engine.as_deref()))
            })
    });
    view! {
        <aside class="matching-hosts">
            <div class="matching-head">
                {move || match report.get() {
                    // the selector field says what is wrong (once applied)
                    Err(why) => view! { <p class="muted small">{why}</p> }.into_any(),
                    Ok(r) => view! {
                        <p class="matching-count"><strong>{r.matching}</strong>
                            <span class="muted">{format!(" of {}", crate::ux::count(total.get().unwrap_or(r.total), "host"))}</span>
                            {(r.other_engine > 0).then(|| view! {
                                <span class="muted" title="Never run: bound to another engine">
                                    {format!(", {} of another engine", r.other_engine)}</span>
                            })}</p>
                    }.into_any(),
                }}
                <input type="search" placeholder="Search a host…" spellcheck="false"
                    prop:value=move || search.get() on:input=move |ev| search.set(event_target_value(&ev)) />
            </div>
            {move || report.get().ok().map(|r| {
                let searching = !search.with(|s| s.trim().is_empty());
                let empty = r.rows.is_empty();
                view! {
                    <ul class="matching-list">
                        {r.rows.into_iter().map(|row| {
                            let matches = row.excluded.is_none();
                            let other = row.other_engine.clone();
                            let labels = row.labels.into_iter().map(|(key, value, used)| view! {
                                <span class="label-chip" class:used=used
                                    title=if used { "filtered on by the selector" } else { "" }>
                                    <span class="k">{key}</span>"="<span class="v">{value}</span></span>
                            }).collect_view();
                            view! {
                                <li class:match=matches class:no-match=!matches class:other-engine=other.is_some()
                                    title=match (&other, matches) {
                                        (Some(engine), true) => format!("bound to {engine}: never run by this assignment"),
                                        (_, true) => "matches the selector".to_string(),
                                        (_, false) => "does not match the selector".to_string(),
                                    }>
                                    <span class="mark" aria-label=if matches { "matches" } else { "does not match" }>
                                        {if matches { "✓" } else { "✗" }}</span>
                                    <a class="host" href=crate::links::host_url(&row.id)>{row.id.clone()}</a>
                                    <span class="labels">{labels}</span>
                                    {row.excluded.map(|reason| view! { <span class="reason">{format!("excluded by {reason}")}</span> })}
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                    {(empty && searching).then(|| view! { <p class="muted small">"No match"</p> })}
                    {(r.more > 0).then(|| view! { <p class="muted small">{format!("+{} more: search to narrow", r.more)}</p> })}
                }
            })}
        </aside>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn host(id: &str, labels: &[(&str, &str)]) -> (String, HostLabels) {
        let labels: BTreeMap<String, String> = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        (
            id.to_string(),
            HostLabels::new(id, ["ui"], "embedded", &labels),
        )
    }

    #[test]
    fn rows_and_text_round_trip() {
        let selector =
            LabelSelector::parse(r#"{env="prod", role=~"web|api", tier!~"d\"b"}"#).unwrap();
        let drafts = drafts_of(&selector);
        assert_eq!(drafts.len(), 3);
        assert_eq!(drafts[1].op, "=~");
        assert_eq!(LabelSelector::parse(&text_of(&drafts)).unwrap(), selector);
        // incomplete rows are left out
        let mut more = drafts.clone();
        more.push(Draft {
            key: "team".into(),
            op: "=".into(),
            value: String::new(),
        });
        more.push(Draft {
            key: String::new(),
            op: "=".into(),
            value: "x".into(),
        });
        assert_eq!(text_of(&more), text_of(&drafts));
        assert_eq!(text_of(&[]), "{}");
    }

    #[test]
    fn matching_report_lists_and_explains() {
        let hosts = [
            host("web-01", &[("env", "prod"), ("role", "web")]),
            host("web-02", &[("env", "staging"), ("role", "web")]),
            host("db-01", &[("env", "prod"), ("role", "db")]),
            host("lab", &[]),
        ];
        let selector = LabelSelector::parse(r#"{env="prod", role=~"web|db"}"#).unwrap();
        let all = match_report(&selector, &hosts, "", 10, None);
        assert_eq!((all.total, all.matching), (4, 2));
        let ids: Vec<&str> = all.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["web-01", "db-01"]);
        assert!(all.rows.iter().all(|r| r.excluded.is_none()));
        // labels shown with each host, built-in host left out, filtered ones flagged
        assert_eq!(
            all.rows[0].labels,
            [
                ("engine".to_string(), "embedded".to_string(), false),
                ("env".to_string(), "prod".to_string(), true),
                ("role".to_string(), "web".to_string(), true),
                ("source".to_string(), "ui".to_string(), false),
            ]
        );
        // searching shows the non-matching ones too, with the reason
        let web = match_report(&selector, &hosts, "WEB", 10, None);
        assert_eq!(web.matching, 2, "the count ignores the search");
        assert_eq!(
            (web.rows[0].id.as_str(), web.rows[0].excluded.as_deref()),
            ("web-01", None)
        );
        assert_eq!(web.rows[1].id, "web-02");
        assert_eq!(
            web.rows[1].excluded.as_deref(),
            Some(r#"env="prod" (has env="staging")"#)
        );
        let lab = match_report(&selector, &hosts, "lab", 10, None);
        assert_eq!(
            lab.rows[0].excluded.as_deref(),
            Some(r#"env="prod" (no env label)"#)
        );
        let limited = match_report(&LabelSelector::all(), &hosts, "", 3, None);
        assert_eq!((limited.rows.len(), limited.more), (3, 1));
    }
}
