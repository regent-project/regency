//! Scripts of runbooks linked to a Git source (D66): at each
//! synchronization of the source, and as soon as a link is saved, their
//! files are read from the fetched repository into the catalog
//! (`runbook_files:` items). A read that fails keeps the last good files.

use std::collections::BTreeMap;

use regencylib::model::{
    CatalogBody, CatalogItem, LinkedScript, RunbookFiles, ScriptFiles, ScriptLink, files_bytes,
};
use regent_sdk::runbook::ScriptAction;

/// The distinct links of one runbook to a source, in order.
pub type Links = Vec<(ScriptLink, ScriptAction)>;

/// The links to `source_id`, by runbook (`{source_id}/{name}`).
pub fn wanted<'a>(
    items: impl IntoIterator<Item = &'a CatalogItem>,
    source_id: &str,
) -> BTreeMap<String, Links> {
    let mut wanted: BTreeMap<String, Links> = BTreeMap::new();
    for item in items {
        let CatalogBody::Runbook(def) = &item.body else {
            continue;
        };
        for script in def.runbook.scripts() {
            let Some((source, link)) = ScriptLink::of(script) else {
                continue;
            };
            if source != source_id {
                continue;
            }
            let links = wanted.entry(def.reference()).or_default();
            if !links.iter().any(|(known, _)| *known == link) {
                links.push((link, script.clone()));
            }
        }
    }
    wanted
}

/// The files of a link and the commit they were read at.
pub type Read = Result<(String, ScriptFiles), String>;

/// What to store for `runbook`: what was read, or the last good files with
/// the error. `max_bytes` covers the runbook's links together.
pub fn merge(
    stored: Option<&RunbookFiles>,
    source_id: &str,
    runbook: &str,
    reads: Vec<(ScriptLink, Read)>,
    max_bytes: u64,
) -> RunbookFiles {
    let mut total = 0;
    let scripts = reads
        .into_iter()
        .map(|(link, read)| {
            let read = read.and_then(|(commit, files)| {
                total += files_bytes(&files);
                if total > max_bytes {
                    Err(format!(
                        "the runbook's files are over runbook_files_max_bytes ({max_bytes} bytes)"
                    ))
                } else {
                    Ok((commit, files))
                }
            });
            let last = stored.and_then(|stored| stored.script(&link)).cloned();
            match (read, last) {
                // the commit that brought these files, not the latest one
                (Ok((_, files)), Some(last)) if last.files == files => LinkedScript {
                    error: None,
                    ..last
                },
                (Ok((commit, files)), _) => LinkedScript {
                    link,
                    commit,
                    files,
                    error: None,
                },
                (Err(why), Some(last)) => LinkedScript {
                    error: Some(why),
                    ..last
                },
                (Err(why), None) => LinkedScript {
                    link,
                    commit: String::new(),
                    files: BTreeMap::new(),
                    error: Some(why),
                },
            }
        })
        .collect();
    RunbookFiles {
        source_id: source_id.to_string(),
        runbook: runbook.to_string(),
        scripts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regencylib::model::RunbookDef;
    use regent_sdk::Runbook;
    use regent_sdk::runbook::ScriptFile;

    fn link(entrypoint: &str) -> ScriptLink {
        ScriptLink {
            r#ref: None,
            entrypoint: entrypoint.to_string(),
            include: Vec::new(),
            exclude: Vec::new(),
        }
    }

    fn read(commit: &str, text: &str) -> Read {
        Ok((
            commit.to_string(),
            BTreeMap::from([(
                "a.sh".to_string(),
                ScriptFile::new(text.as_bytes().to_vec(), false),
            )]),
        ))
    }

    #[test]
    fn a_failed_read_keeps_the_last_good_files() {
        let step = |stored: Option<&RunbookFiles>, read: Read| {
            merge(stored, "tools", "api/purge", vec![(link("a.sh"), read)], 10)
        };
        let never = step(None, Err("a.sh not found".into()));
        assert!(never.scripts[0].files.is_empty());
        let first = step(Some(&never), read("c1", "one"));
        assert_eq!(first.scripts[0].error, None);
        let same = step(Some(&first), read("c2", "one"));
        assert_eq!(same, first, "a commit changing none of its files");
        let failed = step(Some(&first), Err("gone".into()));
        assert_eq!(failed.scripts[0].files, first.scripts[0].files);
        assert_eq!(failed.scripts[0].error.as_deref(), Some("gone"));
        assert_eq!(step(Some(&failed), read("c3", "one")), first);
        let too_large = step(Some(&first), read("c4", "more than ten"));
        assert_eq!(too_large.scripts[0].files, first.scripts[0].files);
        assert!(
            too_large.scripts[0]
                .error
                .as_ref()
                .unwrap()
                .contains("runbook_files_max_bytes")
        );
        let changed = step(Some(&first), read("c5", "two"));
        assert_eq!(changed.scripts[0].commit, "c5");
    }

    #[test]
    fn the_limit_covers_the_links_of_a_runbook_together() {
        let files = merge(
            None,
            "tools",
            "api/purge",
            vec![
                (link("a.sh"), read("c1", "123456")),
                (link("b.sh"), read("c1", "123456")),
            ],
            10,
        );
        assert_eq!(files.scripts[0].error, None);
        assert!(files.scripts[1].error.is_some());
    }

    #[test]
    fn links_are_gathered_by_runbook() {
        let item = CatalogItem {
            body: CatalogBody::Runbook(RunbookDef {
                source_id: "api".into(),
                runbook: Runbook::from_yaml(
                    "Name: purge\nFrom: Host\nActions:\n  - Detail: !Script { Interpreter: Sh, Source: tools, Entrypoint: a.sh }\n  - Detail: !Script { Interpreter: Sh, Source: tools, Entrypoint: a.sh, Args: [again] }\n  - Detail: !Script { Interpreter: Sh, Source: other, Entrypoint: b.sh }\n  - Detail: !Script { Interpreter: Sh, Inline: 'true' }\n",
                )
                .unwrap(),
            }),
            revision: "1".into(),
        };
        let found = wanted([&item], "tools");
        assert_eq!(found.keys().collect::<Vec<_>>(), ["api/purge"]);
        assert_eq!(found["api/purge"].len(), 1);
        assert_eq!(found["api/purge"][0].0, link("a.sh"));
        assert!(wanted([&item], "nobody").is_empty());
    }
}
