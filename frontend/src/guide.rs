//! D66: the documentation of a runbook (`Description`, `RunbookUrl`,
//! `Guide`), for people. Its Markdown comes from users and Git repositories:
//! raw HTML is shown as text, images are left out, and only `http` / `https`
//! links are kept.

use leptos::prelude::*;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde::Deserialize;

use crate::Session;
use crate::client::api;
use crate::config::{Entry, load_catalog_with};

fn is_web_url(url: &str) -> bool {
    let url = url.trim().to_ascii_lowercase();
    url.starts_with("https://") || url.starts_with("http://")
}

/// Safe to insert as is: pulldown-cmark escapes text and attributes, and no
/// other event than its own markup is left.
pub fn html_of(markdown: &str) -> String {
    let mut open_links = Vec::new();
    let events = Parser::new_ext(
        markdown,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    )
    .filter_map(|event| match event {
        Event::Html(raw) | Event::InlineHtml(raw) => Some(Event::Text(raw)),
        Event::Start(Tag::Image {
            link_type: _,
            dest_url: _,
            title: _,
            id: _,
        })
        | Event::End(TagEnd::Image) => None,
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => {
            let kept = is_web_url(&dest_url);
            open_links.push(kept);
            kept.then_some(Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }))
        }
        Event::End(TagEnd::Link) => open_links
            .pop()
            .unwrap_or(false)
            .then_some(Event::End(TagEnd::Link)),
        other => Some(other),
    });
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events);
    html.replace(
        "<a href=",
        "<a target=\"_blank\" rel=\"noopener noreferrer\" href=",
    )
}

#[component]
pub fn Guide(text: String) -> impl IntoView {
    (!text.trim().is_empty()).then(|| view! { <div class="guide" inner_html=html_of(&text)></div> })
}

/// What a runbook says to people, read from its YAML or its catalog item.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Documentation {
    pub description: Option<String>,
    pub runbook_url: Option<String>,
    pub guide: Option<String>,
    pub actions: Vec<Step>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Step {
    pub name: Option<String>,
    pub guide: Option<String>,
}

impl Documentation {
    pub fn of_item(item: &serde_json::Value) -> Self {
        Self::deserialize(&item["runbook"]).unwrap_or_default()
    }

    pub fn of_yaml(yaml: &str) -> Self {
        yaml_serde::from_str(yaml).unwrap_or_default()
    }
}

/// The external procedure of a runbook, as a link when it is one.
pub fn runbook_link(url: &str) -> AnyView {
    let url = url.trim().to_string();
    if is_web_url(&url) {
        view! { <a href=url.clone() target="_blank" rel="noopener noreferrer">{url.clone()}</a> }
            .into_any()
    } else {
        view! { <span>{url}</span> }.into_any()
    }
}

#[component]
pub fn DocumentationView(doc: Documentation) -> impl IntoView {
    let Documentation {
        description,
        runbook_url,
        guide,
        actions,
    } = doc;
    let steps = actions
        .into_iter()
        .enumerate()
        .filter_map(|(index, step)| {
            let guide = step.guide.filter(|g| !g.trim().is_empty())?;
            let name = step.name.unwrap_or_else(|| format!("Action {}", index + 1));
            Some(view! { <h4>{name}</h4><Guide text=guide /> })
        })
        .collect_view();
    view! {
        <div class="runbook-doc">
            {description.map(|text| view! { <p>{text}</p> })}
            {runbook_url.map(|url| view! { <p>"Documentation: " {runbook_link(&url)}</p> })}
            {guide.map(|text| view! { <Guide text /> })}
            {steps}
        </div>
    }
}

/// The failed actions of a run's log: runbook, action's index and name.
pub fn failed_actions(entries: &[api::LiveEntry]) -> Vec<(String, usize, String)> {
    let mut failed = Vec::new();
    let mut runbook = String::new();
    let mut names = std::collections::BTreeMap::new();
    for entry in entries {
        match entry.kind.as_str() {
            "runbook_started" => {
                runbook = entry.text.clone();
                names.clear();
            }
            "runbook_action_started" => {
                names.insert(entry.count, entry.text.clone());
            }
            "runbook_action_finished" if entry.return_code != Some(0) => {
                let name = names.get(&entry.count).cloned().unwrap_or_default();
                let action = (runbook.clone(), entry.count as usize, name);
                if !failed.contains(&action) {
                    failed.push(action);
                }
            }
            _ => {}
        }
    }
    failed
}

/// What to show for a failed action: the runbook may have changed since, so
/// a step is only trusted when its name still matches.
fn help_for(
    doc: &Documentation,
    index: usize,
    name: &str,
) -> Option<(Option<String>, Option<String>)> {
    let step = doc
        .actions
        .get(index)
        .filter(|step| step.name.as_deref().is_none_or(|current| current == name));
    let guide = step
        .and_then(|step| step.guide.clone())
        .or_else(|| doc.guide.clone());
    (guide.is_some() || doc.runbook_url.is_some()).then(|| (guide, doc.runbook_url.clone()))
}

/// Next to a run's log: the guide of each action that failed, else of its
/// runbook.
#[component]
pub fn FailedActionGuides(#[prop(into)] entries: Signal<Vec<api::LiveEntry>>) -> impl IntoView {
    let session = expect_context::<Session>();
    let failed = Memo::new(move |_| entries.with(|entries| failed_actions(entries)));
    let runbooks = RwSignal::new(Vec::<Entry>::new());
    let ignored = RwSignal::new(None::<String>);
    Effect::new(move |loaded: Option<bool>| {
        if loaded == Some(true) || failed.with(Vec::is_empty) {
            return loaded == Some(true);
        }
        load_catalog_with(session, "runbook", runbooks, ignored);
        true
    });
    move || {
        failed
            .get()
            .into_iter()
            .filter_map(|(runbook, index, name)| {
                let doc = runbooks.with(|list| {
                    list.iter()
                        .find(|e| e.item["runbook"]["Name"].as_str() == Some(runbook.as_str()))
                        .map(|e| Documentation::of_item(&e.item))
                })?;
                let (guide, url) = help_for(&doc, index, &name)?;
                let step = if name.is_empty() {
                    format!("action {}", index + 1)
                } else {
                    name
                };
                Some(view! {
                    <div class="failed-step">
                        <strong>{format!("{runbook}, {step} failed")}</strong>
                        {url.map(|url| view! { <p>"Documentation: " {runbook_link(&url)}</p> })}
                        {guide.map(|text| view! { <Guide text /> })}
                    </div>
                })
            })
            .collect_view()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_carries_no_html_nor_script() {
        let html = html_of(
            "# When\n\n**careful** <script>alert(1)</script> <img src=x onerror=alert(1)>\n\n\
             <div onclick=\"x()\">block</div>\n\n\
             [doc](https://wiki/x) [bad](javascript:alert(1)) [data](data:text/html,x) ![i](https://t/p.png)\n",
        );
        assert!(html.contains("<h1>When</h1>") && html.contains("<strong>careful</strong>"));
        for tag in [
            "<script",
            "<img",
            "<div",
            "javascript:",
            "data:text",
            "p.png",
        ] {
            assert!(!html.contains(tag), "{tag}: {html}");
        }
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains(
            "<a target=\"_blank\" rel=\"noopener noreferrer\" href=\"https://wiki/x\">doc</a>"
        ));
        assert!(html.contains("bad") && !html.contains("</a> bad</a>"));
    }

    #[test]
    fn a_link_cannot_leave_its_attribute() {
        let html = html_of("[x](<https://a/\"onmouseover=alert(1)>)");
        assert!(!html.contains("\"onmouseover"), "{html}");
    }

    #[test]
    fn documentation_is_read_from_the_approved_yaml() {
        let doc = Documentation::of_yaml(
            "Name: purge\nDescription: old logs\nRunbookUrl: https://wiki/purge\nFrom: Host\nInputs:\n  Days: { Type: Number }\nActions:\n- Name: purge\n  Guide: check df\n  Detail: !Script\n    Interpreter: !Other { Program: perl }\n    Inline: x\n",
        );
        assert_eq!(doc.description.as_deref(), Some("old logs"));
        assert_eq!(doc.actions[0].guide.as_deref(), Some("check df"));
    }

    #[test]
    fn the_guide_of_the_failed_action_is_shown() {
        let entry = |kind: &str, count: u64, text: &str, code: Option<i64>| api::LiveEntry {
            kind: kind.into(),
            count,
            text: text.into(),
            return_code: code,
            ..Default::default()
        };
        let log = [
            entry("runbook_started", 0, "purge", None),
            entry("runbook_action_started", 0, "stop", None),
            entry("runbook_action_finished", 0, "", Some(0)),
            entry("runbook_action_started", 1, "clean", None),
            entry("runbook_action_finished", 1, "", Some(2)),
        ];
        let failed = failed_actions(&log);
        assert_eq!(failed, [("purge".to_string(), 1, "clean".to_string())]);
        let step = |name: &str, guide: &str| Step {
            name: Some(name.into()),
            guide: Some(guide.into()),
        };
        let mut doc = Documentation {
            guide: Some("general".into()),
            actions: vec![step("stop", "a"), step("clean", "b")],
            ..Default::default()
        };
        assert_eq!(help_for(&doc, 1, "clean").unwrap().0.unwrap(), "b");
        doc.actions[1].name = Some("renamed".into());
        assert_eq!(help_for(&doc, 1, "clean").unwrap().0.unwrap(), "general");
        assert!(help_for(&Documentation::default(), 0, "x").is_none());
    }
}
