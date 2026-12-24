//! Repository layout of a Git source (D11, D26), relative to the source's
//! `path`:
//!
//! - `hosts/<file>.yaml`: hosts, in regent-sdk inventory YAML (`Hosts`,
//!   `DefaultConnection`, `GlobalVars`), plus regency keys `Labels`,
//!   `Pool` and `Engine` (D33: `Embedded`, the default, or `Ansible`) at the
//!   top and on each host. Top-level values are copied into each host of
//!   the file (conveniences of the file: regency has no inventory
//!   defaults, D26); a host's own values win.
//! - `desired_states/<name>.yaml`: a regent-sdk `DesiredState`, or an
//!   Ansible role and its vars (`!Ansible` with `Role`, `Vars`; D33), the
//!   role coming from this source: `roles/`, `requirements.yml` and
//!   `collections/` sit next to these folders, as in an Ansible repository;
//! - `assignments/<name>.yaml` (D23, D27, D29): `Selector` (a label
//!   selector, `{env="prod", role=~"web|api"}`; `{}` = every host),
//!   `DesiredStates` (names of this source or `<source>/<name>`, base
//!   first, last wins; `DesiredState` for one) and `Priority` (integer,
//!   default 0: order among a host's assignments, lower first).
//! - `runbooks/<name>.yaml` (D63, D64): a regent-sdk runbook whose `Name`
//!   is the file's name; a script's `Entrypoint`, `Include` and `Exclude` are
//!   relative to `runbooks/` (e.g. `scripts/dump.ps1`), or with `Source`
//!   (D66) to that Git source's path. Runbook names are unique fleet-wide.
//! - `inventories/` is gone (D29): its files are errors.
//! - D50, only when the source turns them on (`sync`):
//!   `schedules/<name>.yaml` (`Assignment`, `Mode`, one of `Every` /
//!   `Cron` + `Timezone` / `OnChange: true`, `Pool`, `Enabled`) and
//!   `policies/<name>.cedar` (Cedar text). Their ids are
//!   `<source>.<name>`.
//!
//! Items are rejected when they carry inline credentials (D9) or break the
//! catalog's checks (names, label keys).

use std::collections::{BTreeMap, HashMap};

use regencylib::labels::LabelSelector;
use regencylib::model::{
    AssignmentDef, CatalogBody, CatalogItem, CatalogState, DesiredStateDef, HostDef, PolicyDoc,
    RunbookDef, Schedule, Waiver,
};
use regencylib::policy::Authorizer;
use regencylib::recurrence::{Recurrence, parse_duration};
use regencylib::validate::reject_inline_secrets;
use regent_sdk::engine::EngineKind;
use regent_sdk::hosts::managed_host::ManagedHostBuilder;
use regent_sdk::hosts::transports::Connection;
use regent_sdk::runbook::{Runbook, ScriptFile};
use regent_sdk::task::Mode;
use yaml_serde::Value;

/// Folders holding regency's own files.
const REGENCY_FOLDERS: [&str; 7] = [
    "hosts",
    "inventories",
    "desired_states",
    "assignments",
    "schedules",
    "policies",
    "runbooks",
];

/// A file of the tree: path relative to the source's `path`, content.
pub struct File {
    pub path: String,
    pub content: Vec<u8>,
    pub executable: bool,
}

fn take<T: serde::de::DeserializeOwned>(
    mapping: &mut yaml_serde::Mapping,
    key: &str,
) -> Result<Option<T>, String> {
    match mapping.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => yaml_serde::from_value(value)
            .map(Some)
            .map_err(|e| format!("{key}: {e}")),
    }
}

fn stem<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(dir)?.strip_prefix('/')?;
    if rest.contains('/') {
        return None;
    }
    rest.strip_suffix(".yaml")
        .or_else(|| rest.strip_suffix(".yml"))
}

/// `assignments/<name>.yaml` (D23, D27, D29): a selector, `DesiredStates`
/// base first (last wins) or `DesiredState` for one, a priority.
#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct AssignmentFile {
    selector: String,
    #[serde(default)]
    desired_states: Vec<String>,
    #[serde(default)]
    desired_state: Option<String>,
    #[serde(default)]
    priority: i32,
    /// D49: `- Rule: <attribute Name>` + `Reason:`.
    #[serde(default)]
    exclude: Vec<ExcludeEntry>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct ExcludeEntry {
    rule: String,
    #[serde(default)]
    reason: String,
}

/// A name of this source, or already `<source>/<name>`.
fn qualify(source_id: &str, name: &str) -> String {
    if name.contains('/') {
        name.to_string()
    } else {
        format!("{source_id}/{name}")
    }
}

fn parse_assignment(source_id: &str, name: &str, text: &str) -> Result<AssignmentDef, String> {
    let file: AssignmentFile = yaml_serde::from_str(text).map_err(|e| {
        let e = e.to_string();
        if ["`Hosts`", "`Inventories`", "`Inventory`", "`Labels`", "`Selector`"]
            .iter()
            .any(|k| e.contains(k))
        {
            format!("{e} (since D29 an assignment selects its hosts by their labels: `Selector: '{{role=\"web\"}}'`, `{{}}` = every host)")
        } else {
            e
        }
    })?;
    if file.desired_state.is_some() && !file.desired_states.is_empty() {
        return Err("`DesiredState` and `DesiredStates` together: keep one".to_string());
    }
    let def = AssignmentDef {
        source_id: source_id.to_string(),
        name: name.to_string(),
        selector: LabelSelector::parse(&file.selector).map_err(|e| format!("Selector: {e}"))?,
        priority: file.priority,
        desired_states: file
            .desired_states
            .iter()
            .chain(&file.desired_state)
            .map(|state| qualify(source_id, state))
            .collect(),
        exclude: file
            .exclude
            .into_iter()
            .map(|entry| Waiver {
                rule: entry.rule,
                reason: entry.reason,
            })
            .collect(),
    };
    def.validate()?;
    Ok(def)
}

/// `runbooks/<name>.yaml` (D64): the files its scripts name (relative to
/// `runbooks/`) are read from `files`; those linked to a source (D66)
/// are read by that source's synchronization.
fn parse_runbook(
    source_id: &str,
    name: &str,
    text: &str,
    files: &[File],
) -> Result<RunbookDef, String> {
    let mut runbook = Runbook::from_yaml(text).map_err(|e| {
        let e = e.to_string();
        if e.contains("`File`") {
            format!("{e} (since regency 0.24.0 a script's `File` is `Entrypoint`)")
        } else {
            e
        }
    })?;
    if runbook.name != name {
        return Err(format!(
            "Name {:?} must be the file's name ({name})",
            runbook.name
        ));
    }
    let available: BTreeMap<&str, &File> = files
        .iter()
        .filter_map(|file| Some((file.path.strip_prefix("runbooks/")?, file)))
        .collect();
    for script in runbook.scripts_mut() {
        let Some(entrypoint) = script
            .entrypoint
            .clone()
            .filter(|_| script.source.is_none())
        else {
            continue;
        };
        let content = script
            .select(available.keys().copied())
            .map(|selected| {
                selected
                    .into_iter()
                    .map(|path| {
                        let file = available[path.as_str()];
                        let content = ScriptFile::new(file.content.clone(), file.executable);
                        (path, content)
                    })
                    .collect()
            })
            .and_then(|content| script.resolve(content));
        content.map_err(|e| format!("script {entrypoint}: {e} (paths are below runbooks/)"))?;
    }
    let def = RunbookDef {
        source_id: source_id.to_string(),
        runbook,
    };
    def.validate()?;
    Ok(def)
}

/// `desired_states/<name>.yaml`: embedded, or an Ansible role of this
/// source (D33: a Git source's states take their roles from it).
fn parse_state(text: &str) -> Result<CatalogState, String> {
    let state: CatalogState = yaml_serde::from_str(text).map_err(|e| e.to_string())?;
    if let CatalogState::Ansible(ansible) = &state {
        ansible.validate()?;
        if ansible.content.is_some() {
            return Err(
                "`Content`: a Git source's Ansible states take their roles from the source itself"
                    .to_string(),
            );
        }
    }
    Ok(state)
}

/// `hosts/<file>.yaml`: the file's hosts, file-level values copied in.
fn parse_hosts(source_id: &str, text: &str) -> Result<Vec<HostDef>, String> {
    let mut root: Value = yaml_serde::from_str(text).map_err(|e| e.to_string())?;
    let mapping = root.as_mapping_mut().ok_or("a hosts file is a mapping")?;
    let _name: Option<String> = take(mapping, "Name")?;
    let pool: Option<String> = take(mapping, "Pool")?;
    let engine: Option<EngineKind> = take(mapping, "Engine")?;
    let labels: BTreeMap<String, String> = take(mapping, "Labels")?.unwrap_or_default();
    let default_connection: Option<Connection> = take(mapping, "DefaultConnection")?;
    let global_vars: Option<HashMap<String, String>> = take(mapping, "GlobalVars")?;
    let raw_hosts: Vec<Value> = take(mapping, "Hosts")?.unwrap_or_default();
    if let Some((key, _)) = mapping.iter().next() {
        return Err(format!("unknown key {key:?}"));
    }
    let mut defs = Vec::new();
    for mut raw in raw_hosts {
        let host = raw.as_mapping_mut().ok_or("each host is a mapping")?;
        let own_labels: BTreeMap<String, String> = take(host, "Labels")?.unwrap_or_default();
        let host_pool: Option<String> = take(host, "Pool")?;
        let host_engine: Option<EngineKind> = take(host, "Engine")?;
        let mut builder: ManagedHostBuilder =
            yaml_serde::from_value(raw).map_err(|e| format!("host: {e}"))?;
        if builder.connection.is_none()
            && let Some(method) = &default_connection
        {
            builder.set_connection(method.clone());
        }
        if let Some(global) = &global_vars {
            let mut vars = global.clone();
            if let Some(own) = &builder.host_vars {
                vars.extend(own.clone());
            }
            builder.set_host_vars(Some(vars));
        }
        let mut host_labels = labels.clone();
        host_labels.extend(own_labels);
        defs.push(HostDef {
            source_id: source_id.to_string(),
            host_id: builder.id.clone(),
            builder,
            labels: host_labels,
            pool: host_pool.or_else(|| pool.clone()),
            engine: host_engine.or(engine).unwrap_or(EngineKind::Embedded),
            groups: Vec::new(),
            collected_sources: Vec::new(),
            credential: None,
        });
    }
    Ok(defs)
}

/// Catalog items of a source (without the source doc itself), or the
/// per-file errors. `revision` is set to `sha` (the caller keeps the old
/// revision for unchanged items).
/// D48: `ansible_inventory` (the source's setting) gives the hosts defined
/// here their Ansible groups.
pub fn parse(
    source_id: &str,
    sha: &str,
    files: &[File],
    ansible_inventory: Option<&str>,
) -> (Vec<CatalogItem>, Vec<String>) {
    let mut items = Vec::new();
    let mut errors = Vec::new();
    let mut hosts: BTreeMap<String, (HostDef, String)> = BTreeMap::new();
    let item = |body| CatalogItem {
        body,
        revision: sha.to_string(),
    };
    for file in files {
        let text = match std::str::from_utf8(&file.content) {
            Ok(text) => text,
            Err(_) => {
                errors.push(format!("{}: not UTF-8", file.path));
                continue;
            }
        };
        if let Some(name) = stem(&file.path, "desired_states") {
            match parse_state(text) {
                Ok(state) => items.push(item(CatalogBody::DesiredState(DesiredStateDef {
                    source_id: source_id.to_string(),
                    name: name.to_string(),
                    state,
                }))),
                Err(e) => errors.push(format!("{}: {e}", file.path)),
            }
        } else if let Some(name) = stem(&file.path, "runbooks") {
            match parse_runbook(source_id, name, text, files) {
                Ok(def) => items.push(item(CatalogBody::Runbook(def))),
                Err(e) => errors.push(format!("{}: {e}", file.path)),
            }
        } else if let Some(name) = stem(&file.path, "assignments") {
            match parse_assignment(source_id, name, text) {
                Ok(def) => items.push(item(CatalogBody::Assignment(def))),
                Err(e) => errors.push(format!("{}: {e}", file.path)),
            }
        } else if stem(&file.path, "inventories").is_some() {
            errors.push(format!(
                "{}: inventories are gone (D29): give each assignment its `Selector` and delete inventories/",
                file.path
            ));
        } else if stem(&file.path, "hosts").is_some() {
            match parse_hosts(source_id, text) {
                Ok(defs) => {
                    for def in defs {
                        match hosts.get(&def.host_id) {
                            Some((existing, first)) => {
                                if serde_json::to_value(existing).ok()
                                    != serde_json::to_value(&def).ok()
                                {
                                    errors.push(format!(
                                        "{}: host {} is also defined, differently, in {first}",
                                        file.path, def.host_id
                                    ));
                                }
                            }
                            None => {
                                hosts.insert(def.host_id.clone(), (def, file.path.clone()));
                            }
                        }
                    }
                }
                Err(e) => errors.push(format!("{}: {e}", file.path)),
            }
        }
    }
    if let Some(inventory) = ansible_inventory.map(|i| i.trim_matches('/')) {
        let folder = format!("{inventory}/");
        let first = inventory.split('/').next().unwrap_or_default();
        if REGENCY_FOLDERS.contains(&first) && files.iter().any(|f| f.path.starts_with(&folder)) {
            errors.push(format!(
                "Ansible inventory {inventory}: a regency folder ({}), not read as an inventory",
                REGENCY_FOLDERS.join(", ")
            ));
        } else {
            match crate::inventory::host_groups(inventory, files) {
                Ok(groups) => {
                    for (def, _) in hosts.values_mut() {
                        if let Some(groups) = groups.get(&def.host_id) {
                            def.groups = groups.iter().cloned().collect();
                        }
                    }
                }
                Err(e) => errors.extend(e),
            }
        }
    }
    items.extend(
        hosts
            .into_values()
            .map(|(def, _)| item(CatalogBody::Hostdef(def))),
    );
    items.retain(
        |i| match reject_inline_secrets(i).and_then(|()| i.validate()) {
            Ok(()) => true,
            Err(reason) => {
                errors.push(format!("{}: {reason}", i.doc_id()));
                false
            }
        },
    );
    (items, errors)
}

/// D50: `schedules/<name>.yaml`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct ScheduleFile {
    #[serde(default)]
    assignment: Option<String>,
    /// D65: the hosts of a runbook schedule, instead of `Assignment`.
    #[serde(default)]
    selector: Option<regencylib::labels::LabelSelector>,
    /// D65: run this runbook (an Apply).
    #[serde(default)]
    runbook: Option<regent_sdk::RunbookCall>,
    /// Assess by default; Apply for a runbook.
    #[serde(default)]
    mode: Option<Mode>,
    #[serde(default)]
    every: Option<String>,
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    on_change: bool,
    #[serde(default)]
    pool: Option<String>,
    #[serde(default = "enabled")]
    enabled: bool,
    /// D59
    #[serde(default)]
    waves: Option<regencylib::rollout::WavePlan>,
}

fn enabled() -> bool {
    true
}

/// The id of a schedule or policy defined by a source's file.
pub fn owned_id(source_id: &str, name: &str) -> String {
    format!("{source_id}.{name}")
}

/// Author left empty: the source's `run_as`, set by the caller.
fn parse_schedule(source_id: &str, name: &str, text: &str) -> Result<Schedule, String> {
    let file: ScheduleFile = yaml_serde::from_str(text).map_err(|e| e.to_string())?;
    let recurrence = match (&file.every, &file.cron, file.on_change) {
        (Some(every), None, false) => Recurrence::Every {
            seconds: parse_duration(every.trim())
                .ok_or_else(|| format!("Every: `{every}`: e.g. 15m, 1h30m, 1d"))?,
        },
        (None, Some(cron), false) => Recurrence::Cron {
            expression: cron.trim().to_string(),
            timezone: file.timezone.clone().unwrap_or_else(|| "UTC".to_string()),
        },
        (None, None, true) => Recurrence::OnChange,
        _ => return Err("give one of `Every`, `Cron` or `OnChange: true`".to_string()),
    };
    if file.timezone.is_some() && file.cron.is_none() {
        return Err("`Timezone` goes with `Cron`".to_string());
    }
    recurrence.validate().map_err(|e| e.to_string())?;
    let mode = match (&file.runbook, file.mode) {
        (Some(_), Some(Mode::Assess)) => {
            return Err("a `Runbook` schedule is an Apply (leave `Mode` out)".to_string());
        }
        (Some(_), _) => Mode::Apply,
        (None, mode) => mode.unwrap_or(Mode::Assess),
    };
    if let Some(plan) = &file.waves {
        if mode != Mode::Apply {
            return Err("`Waves` are for `Mode: Apply` only".to_string());
        }
        plan.validate()?;
    }
    let schedule = Schedule {
        schedule_id: owned_id(source_id, name),
        recurrence,
        assignment: file
            .assignment
            .as_deref()
            .map(|assignment| qualify(source_id, assignment))
            .unwrap_or_default(),
        selector: file.selector,
        runbook: file.runbook,
        mode,
        pool: file.pool.filter(|p| !p.trim().is_empty()),
        author: String::new(),
        author_groups: Vec::new(),
        enabled: file.enabled,
        source: Some(source_id.to_string()),
        waves: file.waves,
    };
    let mut checked = schedule.clone();
    checked.author = source_id.to_string();
    checked.validate()?;
    Ok(schedule)
}

fn cedar_stem(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("policies/")?;
    if rest.contains('/') {
        return None;
    }
    rest.strip_suffix(".cedar")
}

/// D50: the schedules and policies of a source's tree, with the problems
/// of the files left out.
pub fn parse_owned(
    source_id: &str,
    files: &[File],
) -> (Vec<Schedule>, Vec<PolicyDoc>, Vec<String>) {
    let mut schedules = Vec::new();
    let mut policies = Vec::new();
    let mut errors = Vec::new();
    for file in files {
        let schedule = stem(&file.path, "schedules");
        let policy = cedar_stem(&file.path);
        if schedule.is_none() && policy.is_none() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&file.content) else {
            errors.push(format!("{}: not UTF-8", file.path));
            continue;
        };
        if let Some(name) = schedule {
            match parse_schedule(source_id, name, text) {
                Ok(schedule) => schedules.push(schedule),
                Err(e) => errors.push(format!("{}: {e}", file.path)),
            }
        } else if let Some(name) = policy {
            let policy_id = owned_id(source_id, name);
            if policy_id.starts_with("builtin-") {
                errors.push(format!("{}: builtin-* ids are reserved", file.path));
                continue;
            }
            match Authorizer::validate_policy(&policy_id, text) {
                Ok(()) => policies.push(PolicyDoc {
                    policy_id,
                    text: text.to_string(),
                    description: format!("from {}", file.path),
                    source: Some(source_id.to_string()),
                }),
                Err(e) => errors.push(format!("{}: {e}", file.path)),
            }
        }
    }
    (schedules, policies, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D49: every shipped baseline pack (`packs/<pack>/desired_states`)
    /// reads as a Regent desired state with the pinned SDK, every attribute
    /// named, each name once per pack.
    #[test]
    fn baseline_packs_parse() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs");
        let mut files = 0;
        for pack in std::fs::read_dir(&root).unwrap() {
            let pack = pack.unwrap().path();
            if !pack.is_dir() {
                continue;
            }
            let dir = pack.join("desired_states");
            let mut names = std::collections::HashMap::new();
            for file in std::fs::read_dir(&dir).unwrap() {
                let path = file.unwrap().path();
                let text = std::fs::read_to_string(&path).unwrap();
                let state = parse_state(&text).unwrap_or_else(|e| panic!("{path:?}: {e}"));
                let state = state.as_embedded().expect("Regent engine");
                assert!(state.attributes().next().is_some(), "{path:?}");
                for attribute in state.attributes() {
                    let name = attribute.name.clone().expect("named");
                    let stem = path.file_stem().unwrap().to_string_lossy().to_string();
                    if let Some(other) = names.insert(name.clone(), stem.clone()) {
                        // a rule shared by two family variants of one section
                        let (a, b) = (other.rsplit_once('-'), stem.rsplit_once('-'));
                        assert!(
                            other != stem && a.zip(b).is_some_and(|(a, b)| a.0 == b.0),
                            "{name} in {other} and {stem}"
                        );
                    }
                }
                files += 1;
            }
        }
        assert!(files >= 15, "{files} pack files");
    }
    use std::collections::BTreeSet;

    fn file(path: &str, content: &str) -> File {
        File {
            path: path.to_string(),
            content: content.as_bytes().to_vec(),
            executable: false,
        }
    }

    #[test]
    fn schedules_and_policies_of_a_source() {
        let files = [
            file(
                "schedules/web-nightly.yaml",
                "Assignment: web\nMode: Apply\nCron: \"0 3 * * *\"\nTimezone: Europe/Paris\n",
            ),
            file(
                "schedules/web-sync.yaml",
                "Assignment: other/db\nOnChange: true\n",
            ),
            file(
                "schedules/both.yaml",
                "Assignment: web\nEvery: 5m\nOnChange: true\n",
            ),
            file(
                "policies/web-team.cedar",
                r#"permit(principal in Group::"web", action == Action::"assess", resource);"#,
            ),
            file(
                "policies/broken.cedar",
                "permit(principal, action, nothing);",
            ),
            file("policies/notes.txt", "not a policy"),
        ];
        let (schedules, policies, errors) = parse_owned("git", &files);
        assert_eq!(schedules.len(), 2, "{errors:?}");
        let nightly = &schedules[0];
        assert_eq!(nightly.schedule_id, "git.web-nightly");
        assert_eq!(nightly.assignment, "git/web");
        assert_eq!(nightly.mode, Mode::Apply);
        assert_eq!(nightly.source.as_deref(), Some("git"));
        assert_eq!(schedules[1].recurrence, Recurrence::OnChange);
        assert_eq!(schedules[1].assignment, "other/db");
        assert_eq!(policies.len(), 1);
        assert_eq!(policies[0].policy_id, "git.web-team");
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors.iter().any(|e| e.starts_with("schedules/both.yaml")));
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("policies/broken.cedar"))
        );
    }

    #[test]
    fn runbook_schedules_target_a_selector_or_an_assignment() {
        let files = [
            file(
                "schedules/purge.yaml",
                "Selector: '{role=\"web\"}'\nRunbook: { Name: purge-logs, Inputs: { Days: 7 } }\nEvery: 1d\n",
            ),
            file(
                "schedules/warm.yaml",
                "Assignment: web\nRunbook: { Name: warm-cache }\nCron: \"0 6 * * *\"\n",
            ),
            file(
                "schedules/assess-runbook.yaml",
                "Assignment: web\nRunbook: { Name: x }\nMode: Assess\nEvery: 1h\n",
            ),
            file(
                "schedules/selector-state.yaml",
                "Selector: '{role=\"web\"}'\nEvery: 1h\n",
            ),
            file(
                "schedules/on-change-selector.yaml",
                "Selector: '{}'\nRunbook: { Name: x }\nOnChange: true\n",
            ),
        ];
        let (schedules, _, errors) = parse_owned("git", &files);
        assert_eq!(schedules.len(), 2, "{errors:?}");
        let purge = schedules
            .iter()
            .find(|schedule| schedule.schedule_id == "git.purge")
            .unwrap();
        assert_eq!(purge.mode, Mode::Apply);
        assert!(purge.assignment.is_empty());
        assert_eq!(
            purge.selector.as_ref().unwrap().to_string(),
            "{role=\"web\"}"
        );
        assert_eq!(purge.runbook.as_ref().unwrap().name, "purge-logs");
        let warm = schedules
            .iter()
            .find(|schedule| schedule.schedule_id == "git.warm")
            .unwrap();
        assert_eq!(warm.assignment, "git/web");
        assert_eq!(errors.len(), 3, "{errors:?}");
    }

    #[test]
    fn runbooks_load_their_scripts() {
        let files = [
            file(
                "runbooks/recycle.yaml",
                "Name: recycle\nDescription: Dump, then recycle\nFrom: Host\nActions:\n  - Detail: !Script { Interpreter: Sh, Entrypoint: scripts/dump.sh, Include: ['scripts/lib/*'] }\n",
            ),
            file("runbooks/scripts/dump.sh", "echo dump\n"),
            file("runbooks/scripts/lib/common.sh", "true\n"),
            file(
                "runbooks/linked.yaml",
                "Name: linked\nFrom: Host\nActions:\n  - Detail: !Script { Interpreter: Sh, Source: tools, Entrypoint: x.sh }\n",
            ),
            file(
                "runbooks/former.yaml",
                "Name: former\nFrom: Host\nActions:\n  - Detail: !Script { Interpreter: Sh, File: scripts/dump.sh }\n",
            ),
            file(
                "runbooks/misnamed.yaml",
                "Name: other\nFrom: Host\nActions:\n  - Detail: !Command { Cmd: 'true' }\n",
            ),
            file(
                "runbooks/missing.yaml",
                "Name: missing\nFrom: Runner\nActions:\n  - Detail: !Script { Interpreter: Sh, Entrypoint: nowhere.sh }\n",
            ),
            file(
                "runbooks/escape.yaml",
                "Name: escape\nFrom: Host\nActions:\n  - Detail: !Script { Interpreter: Sh, Entrypoint: ../secrets.sh }\n",
            ),
        ];
        let (items, errors) = parse("git", "sha1", &files, None);
        let runbooks: Vec<&RunbookDef> = items
            .iter()
            .filter_map(|item| match &item.body {
                CatalogBody::Runbook(def) => Some(def),
                _ => None,
            })
            .collect();
        let names: Vec<&str> = runbooks.iter().map(|def| def.name()).collect();
        assert_eq!(names, ["recycle", "linked"], "{errors:?}");
        let recycle = &runbooks[0].runbook;
        assert_eq!(recycle.description.as_deref(), Some("Dump, then recycle"));
        let files = &recycle.scripts().next().unwrap().files;
        assert_eq!(
            files.keys().collect::<Vec<_>>(),
            ["scripts/dump.sh", "scripts/lib/common.sh"]
        );
        assert_eq!(files["scripts/dump.sh"].text(), Some("echo dump\n"));
        assert!(!runbooks[1].runbook.is_resolved());
        assert_eq!(errors.len(), 4, "{errors:?}");
        for expected in [
            "must be the file's name",
            "nowhere.sh not found",
            "without . or ..",
            "is `Entrypoint`",
        ] {
            assert!(
                errors.iter().any(|e| e.contains(expected)),
                "{expected}: {errors:?}"
            );
        }
    }

    #[test]
    fn parses_hosts_inventories_and_states() {
        let files = [
            file(
                "hosts/web.yaml",
                r#"
Pool: dmz
Labels: { role: web }
DefaultConnection: !Ssh2
  AuthMethod: !UsernamePassword
    SecRef: web_creds
    Provider: files
Hosts:
  - Id: web-01
    Endpoint: 10.0.0.1:22
    Labels: { env: prod }
  - Id: web-02
    Endpoint: 10.0.0.2:22
    Pool: edge
"#,
            ),
            file("desired_states/base.yaml", "Attributes: []\n"),
            file(
                "assignments/front.yaml",
                "Selector: '{role=\"web\"}'\nPriority: 10\nDesiredStates: [base, other/web]\n",
            ),
            file("README.md", "ignored"),
            file("hosts/nested/x.yaml", "ignored"),
        ];
        let (items, errors) = parse("git1", "abc", &files, None);
        assert!(errors.is_empty(), "{errors:?}");
        let ids: BTreeSet<String> = items.iter().map(CatalogItem::doc_id).collect();
        assert_eq!(
            ids,
            BTreeSet::from(
                [
                    "hostdef:git1:web-01",
                    "hostdef:git1:web-02",
                    "desired_state:git1:base",
                    "assignment:git1:front"
                ]
                .map(String::from)
            )
        );
        let host = |id: &str| {
            items
                .iter()
                .find_map(|i| match &i.body {
                    CatalogBody::Hostdef(d) if d.host_id == id => Some(d.clone()),
                    _ => None,
                })
                .unwrap()
        };
        let web01 = host("web-01");
        assert_eq!(web01.labels.get("role").map(String::as_str), Some("web"));
        assert_eq!(web01.labels.get("env").map(String::as_str), Some("prod"));
        assert_eq!(web01.pool.as_deref(), Some("dmz"));
        assert!(web01.builder.connection.is_some(), "file default copied");
        assert_eq!(host("web-02").pool.as_deref(), Some("edge"));
        let front = items
            .iter()
            .find_map(|i| match &i.body {
                CatalogBody::Assignment(d) => Some(d),
                _ => None,
            })
            .unwrap();
        assert_eq!(front.desired_states, ["git1/base", "other/web"]);
        assert_eq!(front.selector.to_string(), r#"{role="web"}"#);
        assert_eq!(front.priority, 10);
    }

    #[test]
    fn refuses_inline_credentials_former_layouts_and_bad_files() {
        let files = [
            file(
                "hosts/raw.yaml",
                "Hosts:\n  - Id: h\n    Endpoint: localhost\n    Connection: !Localhost\n      UserKind: !RawUser\n        Username: u\n        Password: p\n",
            ),
            file("desired_states/broken.yaml", "Attributes: 3\n"),
            file(
                "inventories/old.yaml",
                "Hosts:\n  - Id: x\n    Endpoint: x:22\n",
            ),
            file(
                "assignments/bad.yaml",
                "Selector: '{env=prod}'\nDesiredState: base\n",
            ),
            file("assignments/old.yaml", "DesiredState: base\nHosts: [a]\n"),
            file(
                "hosts/reserved.yaml",
                "Hosts:\n  - Id: r\n    Endpoint: r:22\n    Labels: { host: other }\n",
            ),
            file(
                "assignments/inventory.yaml",
                "DesiredState: base\nInventory: web\n",
            ),
            file(
                "assignments/empty.yaml",
                "DesiredStates: []\nSelector: '{}'\n",
            ),
        ];
        let (items, errors) = parse("git1", "abc", &files, None);
        assert!(
            items.is_empty(),
            "{:?}",
            items.iter().map(CatalogItem::doc_id).collect::<Vec<_>>()
        );
        assert_eq!(errors.len(), 8, "{errors:?}");
        assert!(
            errors
                .iter()
                .any(|e| e.contains("D29") && e.contains("inventories are gone"))
        );
        assert!(errors.iter().any(|e| e.contains("Selector: ")));
        assert!(
            errors
                .iter()
                .any(|e| e.contains("at least one desired state"))
        );
        assert!(errors.iter().any(|e| e.contains("D9")));
        assert!(
            errors
                .iter()
                .any(|e| e.contains("selects its hosts by their labels"))
        );
        assert!(errors.iter().any(|e| e.contains("built in")));
    }

    #[test]
    fn engines_and_ansible_states() {
        let files = [
            file(
                "hosts/play.yaml",
                "Engine: Ansible\nHosts:\n  - Id: a\n    Endpoint: a:22\n  - Id: b\n    Endpoint: b:22\n    Engine: Embedded\n",
            ),
            file(
                "desired_states/web.yaml",
                "!Ansible\nRole: nginx\nVars: { port: 8080 }\n",
            ),
            file(
                "desired_states/elsewhere.yaml",
                "!Ansible\nRole: nginx\nContent: other\n",
            ),
            file("desired_states/norole.yaml", "!Ansible\nVars: {}\n"),
        ];
        let (items, errors) = parse("git1", "abc", &files, None);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(
            errors
                .iter()
                .any(|e| e.contains("elsewhere") && e.contains("Content"))
        );
        let engines: BTreeMap<String, EngineKind> = items
            .iter()
            .filter_map(|i| match &i.body {
                CatalogBody::Hostdef(d) => Some((d.host_id.clone(), d.engine)),
                _ => None,
            })
            .collect();
        assert_eq!(engines["a"], EngineKind::Ansible);
        assert_eq!(engines["b"], EngineKind::Embedded);
        let web = items
            .iter()
            .find_map(|i| match &i.body {
                CatalogBody::DesiredState(d) if d.name == "web" => d.state.as_ansible().cloned(),
                _ => None,
            })
            .unwrap();
        assert_eq!(web.role, "nginx");
        assert_eq!(web.vars["port"], 8080);
    }

    #[test]
    fn ansible_inventory_groups_and_playbooks() {
        let files = [
            file(
                "hosts/all.yaml",
                "Engine: Ansible\nHosts:\n  - Id: web1\n    Endpoint: web1:22\n  - Id: db1\n    Endpoint: db1:22\n",
            ),
            file(
                "ansible/inventory/hosts",
                "[web]\nweb1\n[prod:children]\nweb\n[db]\ndb1\nghost\n",
            ),
            file(
                "desired_states/site.yaml",
                "!Ansible\nPlaybook: site.yml\nVars: { release: 3 }\n",
            ),
            file(
                "desired_states/both.yaml",
                "!Ansible\nRole: nginx\nPlaybook: site.yml\n",
            ),
        ];
        let (items, errors) = parse("git1", "abc", &files, Some("ansible/inventory"));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("not both"), "{errors:?}");
        let groups: BTreeMap<String, Vec<String>> = items
            .iter()
            .filter_map(|i| match &i.body {
                CatalogBody::Hostdef(d) => Some((d.host_id.clone(), d.groups.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(groups["web1"], ["prod", "web"]);
        assert_eq!(groups["db1"], ["db"]);
        assert!(!groups.contains_key("ghost"));
        let site = items
            .iter()
            .find_map(|i| match &i.body {
                CatalogBody::DesiredState(d) if d.name == "site" => d.state.as_ansible().cloned(),
                _ => None,
            })
            .unwrap();
        assert_eq!(site.playbook.as_deref(), Some("site.yml"));
        assert_eq!(site.vars["release"], 3);

        let (_, errors) = parse(
            "git1",
            "abc",
            &[file("hosts/x", "[web]\nweb1\n")],
            Some("hosts"),
        );
        assert!(
            errors.iter().any(|e| e.contains("regency folder")),
            "{errors:?}"
        );
    }
}
