//! Runbooks of the catalog (D63, D64): names are unique fleet-wide. An
//! attribute's `Remediate: !Runbook { Name }` (or its liveness'
//! `OnFailure: !Runbook`) finds the runbook by its name, whatever the
//! source. Identical definitions from several sources count once (as host
//! definitions, D11); different ones are a clash: no task is built for a
//! state naming it until the sources agree.

use std::collections::BTreeMap;

use regent_sdk::engine::EngineState;
use regent_sdk::runbook::Runbook;

use crate::model::{CatalogBody, CatalogItem, RunbookDef};

/// One runbook name and its definitions.
#[derive(Debug, Clone)]
struct Named {
    /// `(source_id, definition, revision)`, by source.
    defs: Vec<(String, RunbookDef, String)>,
}

impl Named {
    fn clash(&self) -> bool {
        self.defs
            .windows(2)
            .any(|pair| pair[0].1.runbook != pair[1].1.runbook)
    }
}

/// The catalog's runbooks, by name.
#[derive(Debug, Clone, Default)]
pub struct Runbooks {
    by_name: BTreeMap<String, Named>,
}

impl Runbooks {
    pub fn from_catalog<'a>(items: impl IntoIterator<Item = &'a CatalogItem>) -> Self {
        let mut this = Self::default();
        for item in items {
            if let CatalogBody::Runbook(def) = &item.body {
                this.insert(def.clone(), item.revision.clone());
            }
        }
        this
    }

    pub fn insert(&mut self, def: RunbookDef, revision: String) {
        let def = requiring(def);
        let named = self
            .by_name
            .entry(def.name().to_string())
            .or_insert_with(|| Named { defs: Vec::new() });
        named.defs.retain(|(source, _, _)| source != &def.source_id);
        named.defs.push((def.source_id.clone(), def, revision));
        named.defs.sort_by(|a, b| a.0.cmp(&b.0));
    }

    /// The runbook named `name`: unknown, or defined differently by several
    /// sources, is an error.
    pub fn get(&self, name: &str) -> Result<&Runbook, String> {
        let named = self
            .by_name
            .get(name)
            .ok_or_else(|| format!("no runbook named {name}"))?;
        if named.clash() {
            return Err(clash_message(name, named));
        }
        named
            .defs
            .first()
            .map(|(_, def, _)| &def.runbook)
            .ok_or_else(|| format!("no runbook named {name}"))
    }

    /// `name@revision` of each source's definition (part of the revision of
    /// what names it).
    pub fn fingerprint(&self, name: &str) -> Result<Vec<String>, String> {
        self.get(name)?;
        Ok(self.by_name[name]
            .defs
            .iter()
            .map(|(source, _, revision)| format!("runbook:{source}/{name}@{revision}"))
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
            .filter(|(_, named)| named.clash())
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
        let def = &requiring(def.clone());
        self.by_name.get(def.name()).and_then(|named| {
            named
                .defs
                .iter()
                .find(|(source, other, _)| source != &def.source_id && other.runbook != def.runbook)
                .map(|(source, _, _)| format!("{source}/{}", def.name()))
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = &RunbookDef> {
        self.by_name
            .values()
            .flat_map(|named| named.defs.iter().map(|(_, def, _)| def))
    }
}

/// An input without a default is required, whatever the definition says
/// (regent-sdk does it by itself from 0.36.0).
fn requiring(mut def: RunbookDef) -> RunbookDef {
    for decl in def.runbook.inputs.values_mut() {
        decl.required = decl.default.is_none();
    }
    def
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

    fn def(source: &str, yaml: &str) -> RunbookDef {
        RunbookDef {
            source_id: source.to_string(),
            runbook: Runbook::from_yaml(yaml).unwrap(),
            description: String::new(),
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
    fn stored_scripts_are_inline() {
        let unloaded = def(
            "git",
            "Name: dump\nFrom: Host\nActions:\n  - Detail: !Script { Interpreter: Sh, File: dump.sh }\n",
        );
        assert!(unloaded.validate().unwrap_err().contains("File"));
        assert!(def("git", RECYCLE).validate().is_ok());
    }
}
