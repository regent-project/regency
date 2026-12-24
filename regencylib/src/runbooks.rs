//! Runbooks of the catalog (D63, D64): names are unique fleet-wide. An
//! attribute's `Remediate: !Runbook { Name }` (or its liveness'
//! `OnFailure: !Runbook`) finds the runbook by its name, whatever the
//! source. Identical definitions from several sources count once (as host
//! definitions, D11); different ones are a clash: no task is built for a
//! state naming it until the sources agree. Scripts linked to a Git source
//! (D66) get the files sourcesync read for them.

use std::collections::BTreeMap;
use std::sync::Arc;

use regent_sdk::engine::EngineState;
use regent_sdk::runbook::Runbook;
use serde::{Deserialize, Serialize};

use crate::model::{
    CatalogBody, CatalogItem, LinkedScript, RunbookDef, RunbookFiles, ScriptLink, split_ref,
};

/// D66: which version of a runbook ran.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RunbookVersion {
    pub name: String,
    /// Hash of what runs: actions, inputs, scripts and their files. The
    /// documentation and the commits are left out.
    pub revision: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<ScriptVersion>,
}

/// A script taken from a Git source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ScriptVersion {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    pub entrypoint: String,
    /// The commit its files were first read at.
    pub commit: String,
}

fn revision_of(runbook: &Runbook) -> String {
    let content =
        serde_json::to_string(&runbook.clone().without_documentation()).unwrap_or_default();
    format!("{:016x}", crate::hashing::stable_hash(&content))
}

/// One runbook name and its definitions.
#[derive(Debug, Clone, Default)]
struct Named {
    /// `(source_id, definition, revision)`, by source.
    defs: Vec<(String, Arc<RunbookDef>, String)>,
    /// D66: revisions of the linked files the first definition uses.
    linked: Vec<String>,
    /// The runbook with the files of its linked scripts, or why it cannot run.
    ready: Option<Result<(Arc<Runbook>, RunbookVersion), String>>,
}

/// The catalog's runbooks, by name.
#[derive(Debug, Clone, Default)]
pub struct Runbooks {
    by_name: BTreeMap<String, Named>,
    /// D66: `(linked source, runbook reference)` → its files, revision.
    files: BTreeMap<(String, String), (Arc<RunbookFiles>, String)>,
}

impl Runbooks {
    pub fn from_catalog<'a>(items: impl IntoIterator<Item = &'a CatalogItem>) -> Self {
        let mut this = Self::default();
        for item in items {
            match &item.body {
                CatalogBody::Runbook(def) => this.insert(def.clone(), item.revision.clone()),
                CatalogBody::RunbookFiles(files) => {
                    this.insert_files(files.clone(), item.revision.clone())
                }
                CatalogBody::Source(_)
                | CatalogBody::Inventory(_)
                | CatalogBody::Hostdef(_)
                | CatalogBody::DesiredState(_)
                | CatalogBody::Assignment(_)
                | CatalogBody::SourceRevision(_)
                | CatalogBody::Labels(_)
                | CatalogBody::CollectorStatus(_)
                | CatalogBody::Credential(_) => {}
            }
        }
        this
    }

    pub fn insert(&mut self, def: RunbookDef, revision: String) {
        let name = def.name().to_string();
        let named = self.by_name.entry(name.clone()).or_default();
        named.defs.retain(|(source, _, _)| source != &def.source_id);
        named
            .defs
            .push((def.source_id.clone(), Arc::new(def), revision));
        named.defs.sort_by(|a, b| a.0.cmp(&b.0));
        self.refresh(&name);
    }

    /// D66
    pub fn insert_files(&mut self, files: RunbookFiles, revision: String) {
        let runbook = files.runbook.clone();
        self.files.insert(
            (files.source_id.clone(), runbook.clone()),
            (Arc::new(files), revision),
        );
        if let Some((_, name)) = split_ref(&runbook) {
            self.refresh(name);
        }
    }

    fn refresh(&mut self, name: &str) {
        let Some(named) = self.by_name.get_mut(name) else {
            return;
        };
        named.linked.clear();
        let Some((_, def, _)) = named.defs.first() else {
            return;
        };
        let clash = named
            .defs
            .iter()
            .any(|(_, other, _)| !other.runs_the_same(def));
        if clash {
            named.ready = Some(Err(clash_message(name, named)));
            return;
        }
        let sources = def.linked_sources();
        if sources.is_empty() {
            let version = RunbookVersion {
                name: name.to_string(),
                revision: revision_of(&def.runbook),
                scripts: Vec::new(),
            };
            named.ready = Some(Ok((Arc::new(def.runbook.clone()), version)));
            return;
        }
        let reference = def.reference();
        let files: BTreeMap<&str, &RunbookFiles> = sources
            .iter()
            .filter_map(|source| {
                let (files, revision) = self.files.get(&(source.clone(), reference.clone()))?;
                named
                    .linked
                    .push(format!("runbook_files:{source}/{reference}@{revision}"));
                Some((source.as_str(), files.as_ref()))
            })
            .collect();
        named.ready = Some(link(def, &files).map(|(runbook, scripts)| {
            let version = RunbookVersion {
                name: name.to_string(),
                revision: revision_of(&runbook),
                scripts,
            };
            (Arc::new(runbook), version)
        }));
    }

    /// The runbook named `name`, with the files of its linked scripts:
    /// unknown, defined differently by several sources, or linked to files
    /// never read is an error.
    pub fn get(&self, name: &str) -> Result<&Runbook, String> {
        self.ready(name).map(|(runbook, _)| runbook.as_ref())
    }

    pub fn version(&self, name: &str) -> Result<&RunbookVersion, String> {
        self.ready(name).map(|(_, version)| version)
    }

    /// The current versions of `runbooks`, which this catalog gave.
    pub fn versions(&self, runbooks: &[Runbook]) -> Vec<RunbookVersion> {
        runbooks
            .iter()
            .filter_map(|runbook| self.version(&runbook.name).ok().cloned())
            .collect()
    }

    /// What was read for each linked script of `def`, in order.
    pub fn linked_scripts<'a>(
        &'a self,
        def: &'a RunbookDef,
    ) -> impl Iterator<Item = (&'a str, ScriptLink, Option<&'a LinkedScript>)> {
        def.runbook.scripts().filter_map(|script| {
            let (source, link) = ScriptLink::of(script)?;
            let read = self
                .files
                .get(&(source.to_string(), def.reference()))
                .and_then(|(files, _)| files.script(&link));
            Some((source, link, read))
        })
    }

    fn ready(&self, name: &str) -> Result<&(Arc<Runbook>, RunbookVersion), String> {
        match self
            .by_name
            .get(name)
            .and_then(|named| named.ready.as_ref())
        {
            Some(Ok(ready)) => Ok(ready),
            Some(Err(why)) => Err(why.clone()),
            None => Err(format!("no runbook named {name}")),
        }
    }

    /// `name@revision` of each source's definition and of its linked files
    /// (part of the revision of what names it).
    pub fn fingerprint(&self, name: &str) -> Result<Vec<String>, String> {
        self.get(name)?;
        let named = &self.by_name[name];
        Ok(named
            .defs
            .iter()
            .map(|(source, _, revision)| format!("runbook:{source}/{name}@{revision}"))
            .chain(named.linked.iter().cloned())
            .collect())
    }

    /// The runbooks a state calls, for its task: an embedded state's
    /// (`DesiredState::runbook_names`); none for other engines (D63:
    /// Ansible is unchanged).
    pub fn for_state(&self, state: &EngineState) -> Result<Vec<Runbook>, String> {
        let EngineState::Embedded(state) = state else {
            return Ok(Vec::new());
        };
        state
            .runbook_names()
            .iter()
            .map(|name| self.get(name).cloned())
            .collect()
    }

    /// Names defined differently by several sources, with their sources.
    pub fn clashes(&self) -> Vec<(String, Vec<String>)> {
        self.by_name
            .iter()
            .filter(|(_, named)| {
                named.defs.first().is_some_and(|(_, first, _)| {
                    named
                        .defs
                        .iter()
                        .any(|(_, def, _)| !def.runs_the_same(first))
                })
            })
            .map(|(name, named)| {
                (
                    name.clone(),
                    named.defs.iter().map(|(s, _, _)| s.clone()).collect(),
                )
            })
            .collect()
    }

    /// Another source's definition of `def`'s name that differs from it
    /// (api refuses saving it: names are unique fleet-wide, D64).
    pub fn clashing_with(&self, def: &RunbookDef) -> Option<String> {
        self.by_name.get(def.name()).and_then(|named| {
            named
                .defs
                .iter()
                .find(|(source, other, _)| source != &def.source_id && !other.runs_the_same(def))
                .map(|(source, _, _)| format!("{source}/{}", def.name()))
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = &RunbookDef> {
        self.by_name
            .values()
            .flat_map(|named| named.defs.iter().map(|(_, def, _)| def.as_ref()))
    }
}

fn link(
    def: &RunbookDef,
    files: &BTreeMap<&str, &RunbookFiles>,
) -> Result<(Runbook, Vec<ScriptVersion>), String> {
    let mut runbook = def.runbook.clone();
    let mut versions = Vec::new();
    for script in runbook.scripts_mut() {
        let Some((source, link)) =
            ScriptLink::of(script).map(|(source, link)| (source.to_string(), link))
        else {
            continue;
        };
        let read = files
            .get(source.as_str())
            .and_then(|files| files.script(&link));
        let missing = |why: &str| {
            format!(
                "runbook {}: script {} of source {source}: {why}",
                def.name(),
                link.entrypoint
            )
        };
        match read {
            Some(read) if !read.files.is_empty() => {
                script
                    .resolve(read.files.clone())
                    .map_err(|e| missing(&e))?;
                versions.push(ScriptVersion {
                    source: source.clone(),
                    r#ref: link.r#ref.clone(),
                    entrypoint: link.entrypoint.clone(),
                    commit: read.commit.clone(),
                });
            }
            Some(read) => {
                return Err(missing(read.error.as_deref().unwrap_or("not read yet")));
            }
            None => return Err(missing("not read yet")),
        }
    }
    Ok((runbook, versions))
}

fn clash_message(name: &str, named: &Named) -> String {
    let sources: Vec<&str> = named.defs.iter().map(|(s, _, _)| s.as_str()).collect();
    format!(
        "runbook {name} is defined differently by sources {} (names are unique fleet-wide)",
        sources.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use regent_sdk::DesiredState;
    use regent_sdk::runbook::ScriptFile;

    fn def(source: &str, yaml: &str) -> RunbookDef {
        RunbookDef {
            source_id: source.to_string(),
            runbook: Runbook::from_yaml(yaml).unwrap(),
        }
    }

    const RECYCLE: &str =
        "Name: recycle\nFrom: Host\nActions:\n  - Detail: !Command { Cmd: 'true' }\n";
    const OTHER: &str =
        "Name: recycle\nFrom: Host\nActions:\n  - Detail: !Command { Cmd: 'false' }\n";

    fn state() -> EngineState {
        EngineState::Embedded(
            DesiredState::from_raw_yaml(
                "Attributes:\n  - Name: app\n    Become: !None\n    Detail: !CommandCheck { Cmd: 'true' }\n    Remediate: !Runbook { Name: recycle }\n",
            )
            .unwrap(),
        )
    }

    #[test]
    fn names_are_unique_fleet_wide() {
        let mut runbooks = Runbooks::default();
        assert_eq!(
            runbooks.for_state(&state()).unwrap_err(),
            "no runbook named recycle"
        );
        runbooks.insert(def("git", RECYCLE), "1".into());
        assert_eq!(runbooks.for_state(&state()).unwrap().len(), 1);
        runbooks.insert(def("api", RECYCLE), "2".into());
        assert!(runbooks.clashes().is_empty(), "identical: counted once");
        assert_eq!(runbooks.fingerprint("recycle").unwrap().len(), 2);
        let other = def("api", OTHER);
        assert_eq!(
            runbooks.clashing_with(&other).as_deref(),
            Some("git/recycle")
        );
        runbooks.insert(other, "3".into());
        assert_eq!(
            runbooks.clashes(),
            [(
                "recycle".to_string(),
                vec!["api".to_string(), "git".to_string()]
            )]
        );
        assert!(
            runbooks
                .for_state(&state())
                .unwrap_err()
                .contains("defined differently by sources api, git")
        );
    }

    #[test]
    fn stored_scripts_have_their_content_or_a_link() {
        let script = |keys: &str| {
            def(
                "git",
                &format!(
                    "Name: dump\nFrom: Host\nActions:\n  - Detail: !Script {{ Interpreter: Sh, Entrypoint: dump.sh{keys} }}\n"
                ),
            )
        };
        assert!(script("").validate().unwrap_err().contains("Source"));
        assert!(script(", Source: tools").validate().is_ok());
        assert!(script(", Source: 'a/b'").validate().is_err());
        assert!(def("git", RECYCLE).validate().is_ok());
        let mut forged = script(", Source: tools");
        for script in forged.runbook.scripts_mut() {
            script.files.insert(
                "dump.sh".to_string(),
                ScriptFile::new(b"rm -rf /".to_vec(), true),
            );
        }
        assert!(
            forged
                .validate()
                .unwrap_err()
                .contains("not from the runbook")
        );
    }

    fn read(link: &RunbookDef, text: &str, error: Option<&str>) -> CatalogItem {
        let (source, wanted) = ScriptLink::of(link.runbook.scripts().next().unwrap()).unwrap();
        let mut files = BTreeMap::new();
        if !text.is_empty() {
            files.insert(
                wanted.entrypoint.clone(),
                ScriptFile::new(text.as_bytes().to_vec(), true),
            );
        }
        RunbookFiles {
            source_id: source.to_string(),
            runbook: link.reference(),
            scripts: vec![LinkedScript {
                link: wanted,
                commit: "c1".to_string(),
                files,
                error: error.map(String::from),
            }],
        }
        .into_item()
    }

    #[test]
    fn a_linked_script_runs_the_files_read_for_its_link() {
        const LINKED: &str = "Name: recycle\nFrom: Host\nActions:\n  - Detail: !Script { Interpreter: Sh, Source: tools, Entrypoint: a.sh }\n";
        let linked = def("api", LINKED);
        let item = |def: &RunbookDef| CatalogItem {
            body: CatalogBody::Runbook(def.clone()),
            revision: "1".to_string(),
        };
        let not_read = Runbooks::from_catalog(&[item(&linked)]);
        assert!(
            not_read
                .get("recycle")
                .unwrap_err()
                .contains("not read yet")
        );
        assert!(not_read.fingerprint("recycle").is_err());

        let failed =
            Runbooks::from_catalog(&[item(&linked), read(&linked, "", Some("a.sh not found"))]);
        assert!(
            failed
                .get("recycle")
                .unwrap_err()
                .contains("a.sh not found")
        );

        // in any order; a failure after a good read keeps the files
        let good = read(&linked, "echo 1", None);
        let stale = read(&linked, "echo 1", Some("branch gone"));
        assert_eq!(good.revision, stale.revision);
        let ready = Runbooks::from_catalog(&[stale, item(&linked)]);
        let runbook = ready.get("recycle").unwrap();
        assert!(runbook.is_resolved());
        let lines = ready.fingerprint("recycle").unwrap();
        assert_eq!(lines.len(), 2);
        let changed = Runbooks::from_catalog(&[read(&linked, "echo 2", None), item(&linked)]);
        assert_ne!(changed.fingerprint("recycle").unwrap(), lines);
        let version = ready.version("recycle").unwrap();
        assert_eq!(
            version.scripts,
            [ScriptVersion {
                source: "tools".to_string(),
                r#ref: None,
                entrypoint: "a.sh".to_string(),
                commit: "c1".to_string(),
            }]
        );
        assert_ne!(
            changed.version("recycle").unwrap().revision,
            version.revision
        );
        assert_eq!(
            ready.versions(std::slice::from_ref(runbook)),
            std::slice::from_ref(version)
        );

        // the link was edited: the former files are not used
        let edited = def("api", &LINKED.replace("a.sh", "b.sh"));
        let runbooks = Runbooks::from_catalog(&[good, item(&edited)]);
        assert!(
            runbooks
                .get("recycle")
                .unwrap_err()
                .contains("not read yet")
        );
    }

    #[test]
    fn documentation_makes_no_clash() {
        let mut runbooks = Runbooks::default();
        runbooks.insert(def("git", RECYCLE), "1".into());
        let documented = def("api", &format!("Guide: careful\n{RECYCLE}"));
        assert_eq!(runbooks.clashing_with(&documented), None);
        runbooks.insert(documented, "2".into());
        assert!(runbooks.clashes().is_empty());
        assert!(runbooks.get("recycle").is_ok());
    }

    #[test]
    fn a_description_stored_apart_is_kept() {
        let mut stored = serde_json::to_value(def("git", RECYCLE)).unwrap();
        stored["description"] = "when hung".into();
        let read: RunbookDef = serde_json::from_value(stored).unwrap();
        assert_eq!(read.runbook.description.as_deref(), Some("when hung"));
        assert!(read.runs_the_same(&def("git", RECYCLE)));
    }
}
