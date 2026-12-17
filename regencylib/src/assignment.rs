//! Effective desired state of a host (D23, D27, D29): the final states of
//! every assignment whose selector matches its labels, added up.
//!
//! - An assignment stacks desired states like Helm values files: the
//!   first is the base, each next one overrides the previous ones (last
//!   wins). Attributes are matched by `Name`: a later attribute replaces the
//!   earlier one in its place; unnamed attributes are always added.
//! - Each final attribute keeps its origin (the state it comes from) and the
//!   states it overrides (blame).
//! - Suspected conflicts inside one stack (two attributes acting on the
//!   same thing differently, …) are warnings, never errors.
//! - A host's assignments add up, by priority (lower first) then name, like
//!   Salt's top file: an attribute identical to one of an earlier
//!   assignment (`Name` aside) is applied once; the same `Name` or the same
//!   target with another content is a conflict (no task), and so are two
//!   assignments with the same priority and name (ambiguous order).
//!
//! Shared by scheduler (tasks), api (UI) and agent gateway (regops).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use regent_sdk::Step;
use regent_sdk::engine::ansible::{AnsibleLayer, AnsibleSource, AnsibleState};
use regent_sdk::engine::{EngineKind, EngineState};
use regent_sdk::state::DesiredState;
use regent_sdk::state::attribute::Attribute;
use serde_json::{Map, Value};

use crate::hashing::stable_hash;
use crate::labels::HostLabels;
use crate::model::{
    AnsibleDesiredState, AssignmentDef, CatalogBody, CatalogItem, CatalogState, DesiredStateDef,
    SourceDef, SourceKind, Waiver, ambiguity_message,
};

/// One layer of an effective state: a desired state of an assignment's
/// stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    /// `{source_id}/{name}` of the assignment.
    pub assignment: String,
    /// `{source_id}/{name}` of the desired state.
    pub desired_state: String,
}

/// Where a final attribute comes from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Blame {
    /// Desired state the attribute comes from.
    pub origin: String,
    /// Earlier states whose attribute of the same `Name` it replaced,
    /// oldest first.
    pub overrides: Vec<String>,
    /// Assignment it comes from (empty for a stack composed alone).
    pub assignment: String,
    /// Later assignments declaring the same attribute (identical content),
    /// applied once (D29).
    pub also_in: Vec<String>,
}

/// A suspected conflict: allowed, shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub message: String,
    /// Positions of the final attributes involved.
    pub attributes: Vec<usize>,
}

/// The final state of a stack of embedded desired states.
#[derive(Debug, Clone)]
pub struct Composition {
    pub state: DesiredState,
    /// One per step of `state` (attribute or action).
    pub blame: Vec<Blame>,
    pub warnings: Vec<Warning>,
    /// D49: attributes left out by the assignment's `exclude`.
    pub waived: Vec<Waived>,
}

/// D49: an attribute an assignment leaves out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waived {
    pub rule: String,
    pub reason: String,
    pub assignment: String,
    /// Desired state the attribute came from; empty when no attribute of
    /// the stack has that `Name` (a waiver that waives nothing).
    pub origin: String,
}

/// The final state of a stack of Ansible desired states (D33): its roles in
/// stack order, run once each at their first place, and its vars merged
/// shallow, last wins (as Ansible does, and as regent-sdk runs it).
#[derive(Debug, Clone, PartialEq)]
pub struct AnsibleComposition {
    /// The Git source holding the roles.
    pub content: String,
    /// The stack as regent-sdk runs it, base first (empty for a playbook).
    pub layers: Vec<AnsibleLayer>,
    /// D48: the playbook run instead of a stack (`vars` are its extra vars).
    pub playbook: Option<String>,
    /// Each role once, in run order, with the desired state it comes from
    /// (its first place).
    pub roles: Vec<(String, Blame)>,
    pub vars: Map<String, Value>,
    /// Where each merged var comes from (`overrides`: earlier states
    /// setting it too).
    pub var_blame: BTreeMap<String, Blame>,
    pub warnings: Vec<Warning>,
}

/// The final state of an assignment's stack, per engine (D33).
#[derive(Debug, Clone)]
pub enum FinalState {
    Embedded(Composition),
    Ansible(AnsibleComposition),
}

impl FinalState {
    pub fn engine(&self) -> EngineKind {
        match self {
            FinalState::Embedded(_) => EngineKind::Embedded,
            FinalState::Ansible(_) => EngineKind::Ansible,
        }
    }

    pub fn warnings(&self) -> &[Warning] {
        match self {
            FinalState::Embedded(composition) => &composition.warnings,
            FinalState::Ansible(composition) => &composition.warnings,
        }
    }
}

/// A host's effective state, per engine: the added-up attributes of its
/// embedded assignments, or one Ansible composition per assignment (each
/// is its own run, D30).
#[derive(Debug, Clone)]
pub enum EffectiveState {
    Embedded(Composition),
    Ansible(Vec<(String, AnsibleComposition)>),
}

/// Effective desired state of one host.
#[derive(Debug, Clone)]
pub enum Effective {
    /// No assignment of the host's engine selects it: nothing to check
    /// (grey, no task).
    Unassigned,
    /// No effective state: conflicting or ambiguous assignments, or a state
    /// of a stack is unknown. No task.
    Invalid { layers: Vec<Layer>, reason: String },
    Ready {
        layers: Vec<Layer>,
        state: EffectiveState,
        /// Changes whenever an assignment, its stack or one of its states
        /// changes (and, for Ansible, the commit of the roles' source).
        revision: String,
    },
}

impl Effective {
    pub fn layers(&self) -> &[Layer] {
        match self {
            Effective::Unassigned => &[],
            Effective::Invalid { layers, reason: _ } => layers,
            Effective::Ready {
                layers,
                state: _,
                revision: _,
            } => layers,
        }
    }

    pub fn revision(&self) -> Option<&str> {
        match self {
            Effective::Ready {
                layers: _,
                state: _,
                revision,
            } => Some(revision),
            Effective::Unassigned
            | Effective::Invalid {
                layers: _,
                reason: _,
            } => None,
        }
    }

    /// The assignments involved (`{source_id}/{name}`), in order.
    pub fn assignments(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for layer in self.layers() {
            if out.last() != Some(&layer.assignment) {
                out.push(layer.assignment.clone());
            }
        }
        out
    }
}

/// What a Git source gives the Ansible states using its roles.
#[derive(Debug, Clone)]
struct ContentSource {
    def: Option<SourceDef>,
    /// Last synced commit (D33: [`SourceRevision`]).
    commit: Option<String>,
}

/// Assignments and desired states of the catalog, with their revisions.
#[derive(Debug, Clone, Default)]
pub struct Assignments {
    /// reference → (definition, revision)
    assignments: BTreeMap<String, (AssignmentDef, String)>,
    states: HashMap<String, (DesiredStateDef, String)>,
    sources: HashMap<String, ContentSource>,
}

impl Assignments {
    pub fn from_catalog<'a>(items: impl IntoIterator<Item = &'a CatalogItem>) -> Self {
        let mut this = Self::default();
        let empty = || ContentSource {
            def: None,
            commit: None,
        };
        for item in items {
            match &item.body {
                CatalogBody::Assignment(def) => {
                    this.assignments
                        .insert(def.reference(), (def.clone(), item.revision.clone()));
                }
                CatalogBody::DesiredState(def) => {
                    this.states.insert(
                        format!("{}/{}", def.source_id, def.name),
                        (def.clone(), item.revision.clone()),
                    );
                }
                CatalogBody::Source(def) => {
                    this.sources
                        .entry(def.source_id.clone())
                        .or_insert_with(empty)
                        .def = Some(def.clone());
                }
                CatalogBody::SourceRevision(def) => {
                    this.sources
                        .entry(def.source_id.clone())
                        .or_insert_with(empty)
                        .commit = Some(item.revision.clone());
                }
                CatalogBody::Hostdef(_)
                | CatalogBody::Inventory(_)
                | CatalogBody::Labels(_)
                | CatalogBody::CollectorStatus(_)
                | CatalogBody::Credential(_) => {}
            }
        }
        this
    }

    pub fn get(&self, reference: &str) -> Option<&AssignmentDef> {
        self.assignments.get(reference).map(|(def, _)| def)
    }

    pub fn iter(&self) -> impl Iterator<Item = &AssignmentDef> {
        self.assignments.values().map(|(def, _)| def)
    }

    /// The engine of a desired state (`{source_id}/{name}`), if known.
    pub fn state_engine(&self, reference: &str) -> Option<EngineKind> {
        self.states
            .get(reference)
            .map(|(def, _)| def.state.engine())
    }

    /// D33: an assignment's engine, its states' (`None` while its base
    /// state is unknown; a stack mixing engines is invalid, see
    /// [`compose_refs`](Self::compose_refs)).
    pub fn engine_of(&self, reference: &str) -> Option<EngineKind> {
        let def = self.get(reference)?;
        self.state_engine(def.desired_states.first()?)
    }

    /// The assignments selecting a host, in their order (priority, then
    /// name), whatever their engine.
    pub fn matching(&self, labels: &HostLabels) -> Vec<&AssignmentDef> {
        let mut selected: Vec<&AssignmentDef> = self
            .iter()
            .filter(|def| def.selector.matches(labels))
            .collect();
        selected.sort_by(|a, b| a.order_key().cmp(&b.order_key()));
        selected
    }

    /// D33: whether an assignment can check a host bound to `engine` (its
    /// `engine` label). An assignment of unknown engine counts as
    /// compatible, so that its problem shows on the host.
    pub fn compatible(&self, reference: &str, engine: &str) -> bool {
        self.engine_of(reference)
            .is_none_or(|kind| kind.as_str() == engine)
    }

    /// D33: the assignments selecting a host that are bound to another
    /// engine than the host's: shown greyed, never run.
    pub fn incompatible(&self, labels: &HostLabels) -> Vec<String> {
        self.matching(labels)
            .into_iter()
            .map(AssignmentDef::reference)
            .filter(|reference| !self.compatible(reference, labels.engine()))
            .collect()
    }

    /// Final state of a stack of desired states (`{source_id}/{name}`,
    /// base first), e.g. an assignment being edited.
    pub fn compose_refs(&self, stack: &[String]) -> Result<FinalState, String> {
        let mut parts = Vec::with_capacity(stack.len());
        for reference in stack {
            let (def, _) = self
                .states
                .get(reference)
                .ok_or_else(|| format!("unknown desired state {reference}"))?;
            parts.push((reference.as_str(), def));
        }
        let Some((_, base)) = parts.first() else {
            return Err("an assignment needs at least one desired state".to_string());
        };
        let engine = base.state.engine();
        if let Some((reference, other)) = parts.iter().find(|(_, def)| def.state.engine() != engine)
        {
            return Err(format!(
                "the stack mixes engines: {} is {}, {reference} is {}",
                stack[0],
                engine.display_name(),
                other.state.engine().display_name()
            ));
        }
        match engine {
            EngineKind::Embedded => {
                let embedded: Vec<(&str, &DesiredState)> = parts
                    .iter()
                    .filter_map(|(reference, def)| Some((*reference, def.state.as_embedded()?)))
                    .collect();
                Ok(FinalState::Embedded(compose(&embedded)))
            }
            EngineKind::Ansible => {
                let ansible: Vec<(&str, &str, &AnsibleDesiredState)> = parts
                    .iter()
                    .filter_map(|(reference, def)| {
                        Some((*reference, def.source_id.as_str(), def.state.as_ansible()?))
                    })
                    .collect();
                compose_ansible(&ansible).map(FinalState::Ansible)
            }
        }
    }

    /// D49: an assignment's final state, its waivers applied (Regent engine
    /// only: Ansible content has its own switches, not mapped yet).
    pub fn compose_assignment(&self, def: &AssignmentDef) -> Result<FinalState, String> {
        match self.compose_refs(&def.desired_states)? {
            FinalState::Embedded(composition) => Ok(FinalState::Embedded(waive(
                composition,
                &def.reference(),
                &def.exclude,
            ))),
            FinalState::Ansible(_) if !def.exclude.is_empty() => Err(format!(
                "assignment {}: excluded rules are not supported for Ansible states yet",
                def.reference()
            )),
            ansible => Ok(ansible),
        }
    }

    /// The last synced commit of an Ansible composition's content source.
    fn content_commit(&self, content: &str) -> Result<&str, String> {
        self.sources
            .get(content)
            .and_then(|source| source.commit.as_deref())
            .ok_or_else(|| format!("source {content} holding the Ansible roles was never synced"))
    }

    /// D30: revision of one assignment, a hash of its own revision, of its
    /// states' revisions and, for Ansible, of its roles' commit (D33);
    /// `None` if it or one of its states is unknown, or its roles' source was
    /// never synced.
    pub fn revision_of(&self, reference: &str) -> Option<String> {
        Some(format!(
            "{:016x}",
            stable_hash(&self.fingerprint(reference).ok()?.join("\n"))
        ))
    }

    fn fingerprint(&self, reference: &str) -> Result<Vec<String>, String> {
        let (def, revision) = self
            .assignments
            .get(reference)
            .ok_or_else(|| format!("unknown assignment {reference}"))?;
        let mut fingerprint = vec![format!("{reference}@{revision}")];
        let mut contents = BTreeSet::new();
        for state in &def.desired_states {
            let (state_def, state_revision) = self.states.get(state).ok_or_else(|| {
                format!("assignment {reference} refers to unknown desired state {state}")
            })?;
            fingerprint.push(format!("{state}@{state_revision}"));
            if let Some(ansible) = state_def.state.as_ansible() {
                contents.insert(ansible.content_source(&state_def.source_id).to_string());
            }
        }
        for content in contents {
            let commit = self.content_commit(&content)?;
            fingerprint.push(format!("content:{content}@{commit}"));
        }
        Ok(fingerprint)
    }

    /// D30: what a task of one assignment runs on any host it selects
    /// (whose effective state is valid): its engine state and revision.
    pub fn final_state(&self, reference: &str) -> Result<(EngineState, String), String> {
        let def = self
            .get(reference)
            .ok_or_else(|| format!("unknown assignment {reference}"))?;
        let revision = format!(
            "{:016x}",
            stable_hash(&self.fingerprint(reference)?.join("\n"))
        );
        let state = match self.compose_assignment(def)? {
            FinalState::Embedded(composition) => EngineState::Embedded(composition.state),
            FinalState::Ansible(composition) => {
                EngineState::Ansible(self.ansible_state(&composition)?)
            }
        };
        Ok((state, revision))
    }

    /// The regent-sdk run of an Ansible composition: its roles' Git source
    /// at its last synced commit.
    pub fn ansible_state(&self, composition: &AnsibleComposition) -> Result<AnsibleState, String> {
        let content = &composition.content;
        let commit = self.content_commit(content)?;
        let source = self
            .sources
            .get(content)
            .and_then(|source| source.def.as_ref())
            .ok_or_else(|| format!("unknown source {content} holding the Ansible roles"))?;
        let repo = source
            .repo
            .clone()
            .filter(|_| source.kind == SourceKind::Git)
            .ok_or_else(|| {
                format!("source {content} holding the Ansible roles is not a Git source")
            })?;
        Ok(AnsibleState {
            source: AnsibleSource {
                repo,
                revision: commit.to_string(),
                path: source.path.clone().filter(|path| !path.is_empty()),
                credentials: source.credentials.clone(),
                inventory: source.ansible_inventory.clone(),
            },
            stack: composition.layers.clone(),
            playbook: composition.playbook.clone(),
            vars: match composition.playbook {
                Some(_) => composition.vars.clone(),
                None => Default::default(),
            },
        })
    }

    /// D23 + D33: what an ad hoc state runs: embedded as is; an Ansible role
    /// at its Git source's synced commit (it must name that source).
    pub fn ad_hoc_state(&self, state: &CatalogState) -> Result<EngineState, String> {
        match state {
            CatalogState::Embedded(state) => Ok(EngineState::Embedded(state.clone())),
            CatalogState::Ansible(ansible) => {
                let content = ansible
                    .content
                    .as_deref()
                    .ok_or("an ad hoc Ansible role names the Git source holding it (`Content`)")?;
                let composition = compose_ansible(&[("ad hoc", content, ansible)])?;
                self.ansible_state(&composition).map(EngineState::Ansible)
            }
        }
    }

    /// Effective state of a host, from its labels (own and built-in): the
    /// assignments of its engine selecting it (D33), added up.
    pub fn effective(&self, labels: &HostLabels) -> Effective {
        let engine = labels.engine();
        let selected: Vec<&AssignmentDef> = self
            .matching(labels)
            .into_iter()
            .filter(|def| self.compatible(&def.reference(), engine))
            .collect();
        if selected.is_empty() {
            return Effective::Unassigned;
        }
        let layers: Vec<Layer> = selected
            .iter()
            .flat_map(|def| {
                def.desired_states.iter().map(|state| Layer {
                    assignment: def.reference(),
                    desired_state: state.clone(),
                })
            })
            .collect();
        for pair in selected.windows(2) {
            if pair[0].ambiguous_with(pair[1]) {
                return Effective::Invalid {
                    layers,
                    reason: ambiguity_message(pair[0], pair[1]),
                };
            }
        }
        let mut fingerprint = Vec::new();
        let mut finals = Vec::with_capacity(selected.len());
        for def in &selected {
            match self.fingerprint(&def.reference()) {
                Ok(lines) => fingerprint.extend(lines),
                Err(reason) => return Effective::Invalid { layers, reason },
            }
            match self.compose_assignment(def) {
                Ok(composition) => finals.push((def.reference(), composition)),
                Err(reason) => {
                    return Effective::Invalid {
                        layers,
                        reason: format!("assignment {}: {reason}", def.reference()),
                    };
                }
            }
        }
        let revision = format!("{:016x}", stable_hash(&fingerprint.join("\n")));
        let added = if engine == EngineKind::Ansible.as_str() {
            let runs: Vec<(String, AnsibleComposition)> = finals
                .into_iter()
                .filter_map(|(reference, composition)| match composition {
                    FinalState::Ansible(composition) => Some((reference, composition)),
                    FinalState::Embedded(_) => None,
                })
                .collect();
            add_up_ansible(&runs).map(|()| EffectiveState::Ansible(runs))
        } else {
            let compositions: Vec<(String, Composition)> = finals
                .into_iter()
                .filter_map(|(reference, composition)| match composition {
                    FinalState::Embedded(composition) => Some((reference, composition)),
                    FinalState::Ansible(_) => None,
                })
                .collect();
            add_up(compositions).map(EffectiveState::Embedded)
        };
        match added {
            Ok(state) => Effective::Ready {
                layers,
                state,
                revision,
            },
            Err(conflicts) => Effective::Invalid {
                layers,
                reason: format!(
                    "conflicting assignments: {}; fix the assignments or their states",
                    conflicts.join("; ")
                ),
            },
        }
    }
}

/// Compose a stack of Ansible desired states, base first (D33): each
/// `(reference, defining source, state)`. Every state must take its roles
/// from the same Git source.
pub fn compose_ansible(
    stack: &[(&str, &str, &AnsibleDesiredState)],
) -> Result<AnsibleComposition, String> {
    let Some((first, first_source, base)) = stack.first() else {
        return Err("an assignment needs at least one desired state".to_string());
    };
    let content = base.content_source(first_source).to_string();
    if let Some((reference, _, state)) = stack.iter().find(|(_, _, s)| s.playbook.is_some()) {
        if stack.len() > 1 {
            return Err(format!(
                "{reference} is a playbook: it runs alone, not in a stack of desired states"
            ));
        }
        let playbook = state.playbook.clone().unwrap_or_default();
        return Ok(AnsibleComposition {
            content,
            layers: Vec::new(),
            playbook: Some(playbook.clone()),
            roles: vec![(
                format!("playbook {playbook}"),
                Blame {
                    origin: reference.to_string(),
                    ..Blame::default()
                },
            )],
            vars: state.vars.clone(),
            var_blame: state
                .vars
                .keys()
                .map(|key| {
                    (
                        key.clone(),
                        Blame {
                            origin: reference.to_string(),
                            ..Blame::default()
                        },
                    )
                })
                .collect(),
            warnings: Vec::new(),
        });
    }
    let mut roles: Vec<(String, Blame)> = Vec::new();
    let mut vars = Map::new();
    let mut var_blame: BTreeMap<String, Blame> = BTreeMap::new();
    let mut warnings = Vec::new();
    for (reference, source, state) in stack {
        let own = state.content_source(source);
        if own != content {
            return Err(format!(
                "the stack takes roles from two sources: {first} from {content}, {reference} from {own}"
            ));
        }
        match roles.iter().position(|(role, _)| *role == state.role) {
            Some(position) => warnings.push(Warning {
                message: format!(
                    "role {} is in {} and {reference}: it runs once, at its first place",
                    state.role, roles[position].1.origin
                ),
                attributes: vec![position],
            }),
            None => roles.push((
                state.role.clone(),
                Blame {
                    origin: reference.to_string(),
                    ..Blame::default()
                },
            )),
        }
        for (key, value) in &state.vars {
            let overrides = match var_blame.get(key) {
                Some(earlier) => {
                    let mut overrides = earlier.overrides.clone();
                    overrides.push(earlier.origin.clone());
                    overrides
                }
                None => Vec::new(),
            };
            vars.insert(key.clone(), value.clone());
            var_blame.insert(
                key.clone(),
                Blame {
                    origin: reference.to_string(),
                    overrides,
                    ..Blame::default()
                },
            );
        }
    }
    Ok(AnsibleComposition {
        content,
        layers: stack.iter().map(|(_, _, state)| state.layer()).collect(),
        playbook: None,
        roles,
        vars,
        var_blame,
        warnings,
    })
}

/// D33 + D29: a host's Ansible assignments each run on their own; a role
/// in two of them must get the same merged vars, or the runs would undo
/// each other.
fn add_up_ansible(runs: &[(String, AnsibleComposition)]) -> Result<(), Vec<String>> {
    let mut conflicts = Vec::new();
    for (i, (first, a)) in runs.iter().enumerate() {
        for (second, b) in &runs[i + 1..] {
            let shared: Vec<&str> = a
                .roles
                .iter()
                .map(|(role, _)| role.as_str())
                .filter(|role| b.roles.iter().any(|(other, _)| other == role))
                .collect();
            if shared.is_empty() || a.vars == b.vars {
                continue;
            }
            let diff = difference(
                "",
                &Value::Object(a.vars.clone()),
                &Value::Object(b.vars.clone()),
            )
            .map(|d| format!(" ({d})"))
            .unwrap_or_default();
            conflicts.push(format!(
                "role {} runs in {first} and in {second} with other vars{diff}",
                shared.join(", ")
            ));
        }
    }
    if conflicts.is_empty() {
        Ok(())
    } else {
        Err(conflicts)
    }
}

/// An attribute's serde form without its `Name`: two attributes with the
/// same content are the same attribute, whatever their names (D29).
fn content(attribute: &Attribute) -> Option<Value> {
    let mut json = serde_json::to_value(attribute).ok()?;
    if let Some(object) = json.as_object_mut() {
        object.remove("Name");
    }
    Some(json)
}

/// Add up the final states of a host's assignments, in order (D29):
/// identical attributes once, conflicts as errors.
fn add_up(compositions: Vec<(String, Composition)>) -> Result<Composition, Vec<String>> {
    let mut steps: Vec<Step> = Vec::new();
    let mut blame: Vec<Blame> = Vec::new();
    let mut warnings = Vec::new();
    let mut contents: Vec<Option<Value>> = Vec::new();
    let mut conflicts = Vec::new();
    let mut waived = Vec::new();
    for (assignment, composition) in compositions {
        waived.extend(composition.waived);
        let earlier = steps.len();
        let mut position = Vec::with_capacity(composition.state.steps.len());
        for (step, mut why) in composition.state.steps.into_iter().zip(composition.blame) {
            let attribute = match step {
                Step::Attribute(attribute) => attribute,
                action @ Step::Action(_) => {
                    // D46: actions are never merged nor in conflict
                    why.assignment = assignment.clone();
                    position.push(steps.len());
                    steps.push(action);
                    blame.push(why);
                    contents.push(None);
                    continue;
                }
            };
            let own = content(&attribute);
            if let Some(same) = (0..earlier).find(|&i| own.is_some() && contents[i] == own) {
                blame[same].also_in.push(assignment.clone());
                position.push(same);
                continue;
            }
            let name = attribute.name.as_deref().filter(|n| !n.is_empty());
            let clash = (0..earlier).find_map(|i| {
                let other = steps[i].as_attribute()?;
                let what = if name.is_some() && other.name.as_deref() == name {
                    format!("attribute {}", name.unwrap_or_default())
                } else {
                    let (Some(a), Some(b)) = (&own, &contents[i]) else {
                        return None;
                    };
                    let (na, da) = a.get("Detail")?.as_object()?.iter().next()?;
                    let (nb, db) = b.get("Detail")?.as_object()?.iter().next()?;
                    let (ta, tb) = (target(na, da)?, target(nb, db)?);
                    if na != nb || ta != tb {
                        return None;
                    }
                    if ta.is_empty() {
                        na.clone()
                    } else {
                        format!("{na} {ta}")
                    }
                };
                let diff = match (&own, &contents[i]) {
                    (Some(a), Some(b)) => difference("", b, a),
                    _ => None,
                }
                .map(|d| format!(" ({d})"))
                .unwrap_or_default();
                Some(format!(
                    "{what} is set by {} ({}) and differently by {assignment} ({}){diff}",
                    blame[i].assignment,
                    label(other, i),
                    label(&attribute, steps.len()),
                ))
            });
            if let Some(clash) = clash {
                conflicts.push(clash);
            }
            why.assignment = assignment.clone();
            position.push(steps.len());
            steps.push(Step::Attribute(attribute));
            blame.push(why);
            contents.push(own);
        }
        for warning in composition.warnings {
            warnings.push(Warning {
                message: warning.message,
                attributes: warning.attributes.iter().map(|&i| position[i]).collect(),
            });
        }
    }
    if !conflicts.is_empty() {
        return Err(conflicts);
    }
    let state = DesiredState { steps };
    Ok(Composition {
        state,
        blame,
        warnings,
        waived,
    })
}

/// Compose a stack of desired states, base first (last wins).
pub fn compose(stack: &[(&str, &DesiredState)]) -> Composition {
    let mut result: Vec<(Step, Blame)> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut warnings = Vec::new();
    for (origin, state) in stack {
        for step in &state.steps {
            let attribute = match step {
                Step::Attribute(attribute) => attribute,
                // D46: an action keeps its place, never overridden
                Step::Action(_) => {
                    result.push((
                        step.clone(),
                        Blame {
                            origin: origin.to_string(),
                            ..Blame::default()
                        },
                    ));
                    continue;
                }
            };
            let named = attribute.name.as_ref().filter(|n| !n.is_empty());
            match named.and_then(|n| by_name.get(n).copied()) {
                Some(position) => {
                    let (previous, blame) = &result[position];
                    let mut overrides = blame.overrides.clone();
                    overrides.push(blame.origin.clone());
                    let (before, after) =
                        (previous.as_attribute().and_then(nature), nature(attribute));
                    if before != after {
                        warnings.push(Warning {
                            message: format!(
                                "attribute {} is a {} in {}, overridden by a {} in {origin}: is that intended?",
                                named.map(String::as_str).unwrap_or_default(),
                                before.as_deref().unwrap_or("?"),
                                blame.origin,
                                after.as_deref().unwrap_or("?"),
                            ),
                            attributes: vec![position],
                        });
                    }
                    result[position] = (
                        Step::Attribute(attribute.clone()),
                        Blame {
                            origin: origin.to_string(),
                            overrides,
                            ..Blame::default()
                        },
                    );
                }
                None => {
                    if let Some(name) = named {
                        by_name.insert(name.clone(), result.len());
                    }
                    result.push((
                        Step::Attribute(attribute.clone()),
                        Blame {
                            origin: origin.to_string(),
                            ..Blame::default()
                        },
                    ));
                }
            }
        }
    }
    let steps: Vec<Step> = result.iter().map(|(step, _)| step.clone()).collect();
    warnings.extend(suspected_conflicts(&steps, |i| result[i].1.origin.as_str()));
    let state = DesiredState { steps };
    Composition {
        state,
        blame: result.into_iter().map(|(_, blame)| blame).collect(),
        warnings,
        waived: Vec::new(),
    }
}

/// D49: leave an assignment's excluded attributes out of its composition.
/// Warnings pointing at them are dropped, the others renumbered.
pub fn waive(composition: Composition, assignment: &str, exclude: &[Waiver]) -> Composition {
    if exclude.is_empty() {
        return composition;
    }
    let Composition {
        state,
        blame,
        warnings,
        mut waived,
    } = composition;
    let mut kept = DesiredState::new();
    let mut kept_blame = Vec::new();
    let mut position = Vec::with_capacity(blame.len());
    let mut found = BTreeSet::new();
    for (step, why) in state.steps.into_iter().zip(blame) {
        let name = step
            .as_attribute()
            .and_then(|a| a.name.as_deref())
            .unwrap_or_default();
        match exclude.iter().find(|w| !name.is_empty() && w.rule == name) {
            Some(waiver) => {
                found.insert(waiver.rule.clone());
                waived.push(Waived {
                    rule: waiver.rule.clone(),
                    reason: waiver.reason.clone(),
                    assignment: assignment.to_string(),
                    origin: why.origin,
                });
                position.push(None);
            }
            None => {
                position.push(Some(kept.steps.len()));
                kept.steps.push(step);
                kept_blame.push(why);
            }
        }
    }
    for waiver in exclude.iter().filter(|w| !found.contains(&w.rule)) {
        waived.push(Waived {
            rule: waiver.rule.clone(),
            reason: waiver.reason.clone(),
            assignment: assignment.to_string(),
            origin: String::new(),
        });
    }
    let warnings = warnings
        .into_iter()
        .filter_map(|warning| {
            let attributes: Option<Vec<usize>> =
                warning.attributes.iter().map(|&i| position[i]).collect();
            Some(Warning {
                message: warning.message,
                attributes: attributes?,
            })
        })
        .collect();
    Composition {
        state: kept,
        blame: kept_blame,
        warnings,
        waived,
    }
}

/// The nature of an attribute (`Service`, `Apt`, …): its detail's tag.
fn nature(attribute: &Attribute) -> Option<String> {
    let json = serde_json::to_value(attribute).ok()?;
    json.get("Detail")?.as_object()?.keys().next().cloned()
}

/// What an attribute acts on, within its nature: `None` when unknown (no
/// check).
fn target(nature: &str, detail: &Value) -> Option<String> {
    // enum details (Service { State: {...} }, Docker states, …): look one
    // level down too
    let inner = detail
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.values().next())
        .filter(|v| v.is_object());
    let field = |key: &str| {
        detail
            .get(key)
            .or_else(|| inner.and_then(|i| i.get(key)))
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
    };
    match nature {
        // one per host
        "Hostname" => Some(String::new()),
        "LineInFile" => Some(format!("{} in {}", field("Line")?, field("FilePath")?)),
        "Template" => field("Destination"),
        // a restart or reload goes with a running state: not the same thing
        "Service" if detail.get("Action").is_some() => Some(format!("{} (action)", field("Name")?)),
        "Debug" | "Ping" | "Command" => None,
        _ => ["Name", "Package", "FilePath", "Destination", "Path"]
            .into_iter()
            .find_map(field),
    }
}

/// First difference between two JSON values, as `path: a vs b`.
fn difference(path: &str, a: &Value, b: &Value) -> Option<String> {
    if a == b {
        return None;
    }
    if let (Value::Object(x), Value::Object(y)) = (a, b) {
        let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
        // a different enum variant ({"Started": ..} vs {"Stopped": ..})
        if x.len() == 1 && y.len() == 1 && x.keys().ne(y.keys()) {
            return Some(format!(
                "{path}: {} vs {}",
                x.keys().next()?,
                y.keys().next()?
            ));
        }
        for key in keys {
            let (u, v) = (
                x.get(key).unwrap_or(&Value::Null),
                y.get(key).unwrap_or(&Value::Null),
            );
            let sub = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            if let Some(found) = difference(&sub, u, v) {
                return Some(found);
            }
        }
        return None;
    }
    let show = |v: &Value| match v {
        Value::Null => "(unset)".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    Some(format!("{path}: {} vs {}", show(a), show(b)))
}

fn label(attribute: &Attribute, position: usize) -> String {
    match attribute.name.as_deref().filter(|n| !n.is_empty()) {
        Some(name) => format!("attribute {name}"),
        None => format!("attribute #{}", position + 1),
    }
}

/// Attributes of one final state that likely contradict each other.
fn suspected_conflicts<'a>(steps: &[Step], origin: impl Fn(usize) -> &'a str) -> Vec<Warning> {
    let forms: Vec<Option<(String, Value, String)>> = steps
        .iter()
        .map(|step| {
            let json = serde_json::to_value(step.as_attribute()?).ok()?;
            let (nature, detail) = json.get("Detail")?.as_object()?.iter().next()?;
            let target = target(nature, detail)?;
            Some((nature.clone(), detail.clone(), target))
        })
        .collect();
    let mut warnings = Vec::new();
    for i in 0..steps.len() {
        let Some((nature, detail, target)) = &forms[i] else {
            continue;
        };
        for j in i + 1..steps.len() {
            let Some((other_nature, other_detail, other_target)) = &forms[j] else {
                continue;
            };
            if nature != other_nature || target != other_target {
                continue;
            }
            let (Some(a), Some(b)) = (steps[i].as_attribute(), steps[j].as_attribute()) else {
                continue;
            };
            let (a, b) = (label(a, i), label(b, j));
            let what = if target.is_empty() {
                nature.clone()
            } else {
                format!("{nature} {target}")
            };
            let message = match difference("", detail, other_detail) {
                Some(diff) => format!(
                    "{what}: {a} ({}) and {b} ({}) disagree ({diff}): is that normal?",
                    origin(i),
                    origin(j)
                ),
                None => format!(
                    "{what} is set twice: {a} ({}) and {b} ({}) are identical",
                    origin(i),
                    origin(j)
                ),
            };
            warnings.push(Warning {
                message,
                attributes: vec![i, j],
            });
        }
    }
    warnings
}

/// Whether an applied attribute (or part of one) is the wanted one, the
/// wanted one's Tera templates read as patterns: the agent applies its state
/// rendered (regops renders it on the host, with its own variables), while
/// the assignment's holds the templates. `{{ expr }}` matches any text, the
/// same text wherever the same expression appears in the attribute
/// (`bound`); a `{% … %}` block matches anything.
fn same_attribute(wanted: &Value, applied: &Value, bound: &mut HashMap<String, String>) -> bool {
    match (wanted, applied) {
        (Value::Object(w), Value::Object(a)) => {
            w.len() == a.len()
                && w.iter()
                    .all(|(k, wv)| a.get(k).is_some_and(|av| same_attribute(wv, av, bound)))
        }
        (Value::Array(w), Value::Array(a)) => {
            w.len() == a.len()
                && w.iter()
                    .zip(a)
                    .all(|(wv, av)| same_attribute(wv, av, bound))
        }
        (Value::String(w), Value::String(a)) if w.contains("{{") || w.contains("{%") => {
            template_matches(w, a, bound)
        }
        _ => wanted == applied,
    }
}

/// `template` (Tera) read as a pattern matches `text`; see [`same_attribute`].
fn template_matches(template: &str, text: &str, bound: &mut HashMap<String, String>) -> bool {
    // literal text and placeholders: Some(expression) for {{ }}, None for {% %}
    let mut pattern = String::from("(?s)^");
    let mut holes: Vec<Option<String>> = Vec::new();
    let mut rest = template;
    loop {
        let next = [("{{", "}}"), ("{%", "%}")]
            .into_iter()
            .filter_map(|(open, close)| rest.find(open).map(|at| (at, open, close)))
            .min_by_key(|(at, _, _)| *at);
        let Some((at, open, close)) = next else {
            pattern.push_str(&regex::escape(rest));
            break;
        };
        let Some(end) = rest[at + 2..].find(close) else {
            pattern.push_str(&regex::escape(rest));
            break;
        };
        pattern.push_str(&regex::escape(&rest[..at]));
        pattern.push_str("(.*?)");
        let inner = rest[at + 2..at + 2 + end].trim_matches(['-', ' ']).trim();
        holes.push((open == "{{").then(|| inner.split_whitespace().collect::<Vec<_>>().join(" ")));
        rest = &rest[at + 2 + end + 2..];
    }
    pattern.push('$');
    let Ok(re) = regex::Regex::new(&pattern) else {
        return template == text;
    };
    let Some(found) = re.captures(text) else {
        return false;
    };
    for (i, hole) in holes.iter().enumerate() {
        let (Some(expression), Some(value)) = (hole, found.get(i + 1)) else {
            continue;
        };
        match bound.get(expression) {
            Some(known) if known != value.as_str() => return false,
            Some(_) => {}
            None => {
                bound.insert(expression.clone(), value.as_str().to_string());
            }
        }
    }
    true
}

/// How an agent-based host's applied state (D28, the agent's `DesiredState`
/// as serde JSON) differs from its assignment's final state: `None` when
/// they are the same. Attributes are paired by `Name`, unnamed ones by
/// content; templates of the final state match their rendered values
/// ([`same_attribute`]).
pub fn drift(final_state: &DesiredState, applied: &Value) -> Option<String> {
    let wanted: Vec<Value> = final_state
        .attributes()
        .filter_map(|a| serde_json::to_value(a).ok())
        .collect();
    // D46: actions are no state, never a drift
    let got: Vec<Value> = applied["Attributes"]
        .as_array()
        .map(|steps| {
            steps
                .iter()
                .filter(|step| step.get("Action").is_none())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let name = |v: &Value| {
        v["Name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .map(str::to_string)
    };
    let label = |v: &Value| {
        name(v).unwrap_or_else(|| {
            v["Detail"]
                .as_object()
                .and_then(|o| o.keys().next().cloned())
                .map(|nature| format!("an unnamed {nature}"))
                .unwrap_or_else(|| "an unnamed attribute".to_string())
        })
    };
    let mut used = vec![false; got.len()];
    let (mut missing, mut different) = (Vec::new(), Vec::new());
    for w in &wanted {
        let found = got.iter().enumerate().position(|(i, g)| {
            !used[i]
                && match name(w) {
                    Some(n) => name(g).as_deref() == Some(n.as_str()),
                    None => name(g).is_none() && same_attribute(w, g, &mut HashMap::new()),
                }
        });
        match found {
            Some(i) => {
                used[i] = true;
                if !same_attribute(w, &got[i], &mut HashMap::new()) {
                    different.push(label(w));
                }
            }
            None => missing.push(label(w)),
        }
    }
    let extra: Vec<String> = got
        .iter()
        .zip(&used)
        .filter(|(_, u)| !**u)
        .map(|(g, _)| label(g))
        .collect();
    let list = |what: &str, items: &[String]| {
        (!items.is_empty()).then(|| {
            let shown: Vec<&str> = items.iter().take(3).map(String::as_str).collect();
            let more = items.len().saturating_sub(3);
            format!(
                "{} {what} ({}{})",
                items.len(),
                shown.join(", "),
                if more > 0 {
                    format!(", +{more}")
                } else {
                    String::new()
                }
            )
        })
    };
    let parts: Vec<String> = [
        list("missing", &missing),
        list("different", &different),
        list("not in the assignment", &extra),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CatalogState;

    fn state(yaml: &str) -> DesiredState {
        yaml_serde::from_str(yaml).unwrap()
    }

    fn line(name: Option<&str>, text: &str) -> String {
        let name = name.map(|n| format!("    Name: {n}\n")).unwrap_or_default();
        format!(
            "  - Become: !None\n{name}    Detail: !LineInFile\n      FilePath: /etc/motd\n      State: !Present {{}}\n      Line: !Raw {text}\n"
        )
    }

    fn service(name: &str, unit: &str, status: &str) -> String {
        format!(
            "  - Become: !None\n    Name: {name}\n    Detail: !Service\n      Name: {unit}\n      State: {status}\n      Enabled: true\n"
        )
    }

    fn catalog(
        assignments: Vec<(&str, &str, Vec<&str>)>,
        states: Vec<(&str, DesiredState)>,
    ) -> Vec<CatalogItem> {
        let mut out = Vec::new();
        for (name, selector, stack) in assignments {
            out.push(CatalogItem {
                body: CatalogBody::Assignment(AssignmentDef {
                    source_id: "s".into(),
                    name: name.into(),
                    selector: crate::labels::LabelSelector::parse(selector).unwrap(),
                    priority: 0,
                    desired_states: stack.iter().map(|s| format!("s/{s}")).collect(),
                    exclude: Vec::new(),
                }),
                revision: "1".into(),
            });
        }
        for (name, expected) in states {
            out.push(CatalogItem {
                body: CatalogBody::DesiredState(DesiredStateDef {
                    source_id: "s".into(),
                    name: name.into(),
                    state: expected.into(),
                }),
                revision: "1".into(),
            });
        }
        out
    }

    fn host(labels: &[(&str, &str)]) -> HostLabels {
        let labels: BTreeMap<String, String> = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        HostLabels::new("h", ["s"], "embedded", &labels)
    }

    /// The marker word of each attribute, in order.
    fn embedded(state: &EffectiveState) -> &Composition {
        match state {
            EffectiveState::Embedded(composition) => composition,
            EffectiveState::Ansible(_) => panic!("not embedded"),
        }
    }

    fn embedded_state(state: &EngineState) -> &DesiredState {
        state.as_embedded().expect("embedded")
    }

    /// D49: an excluded rule leaves the final state, kept as waived; one
    /// matching nothing is listed with no origin.
    #[test]
    fn waivers_leave_rules_out() {
        let base = state(&format!(
            "Attributes:\n{}{}",
            line(Some("motd"), "generic"),
            line(Some("banner"), "web")
        ));
        let mut items = catalog(vec![("base", "{}", vec!["base"])], vec![("base", base)]);
        let CatalogBody::Assignment(def) = &mut items[0].body else {
            panic!("assignment first");
        };
        def.exclude = vec![
            Waiver {
                rule: "motd".into(),
                reason: "CAB-12".into(),
            },
            Waiver {
                rule: "typo".into(),
                reason: "x".into(),
            },
        ];
        let assignments = Assignments::from_catalog(&items);
        let Effective::Ready {
            layers: _,
            state,
            revision: _,
        } = assignments.effective(&host(&[]))
        else {
            panic!("not ready");
        };
        let composition = embedded(&state);
        assert_eq!(texts(&composition.state), ["web"]);
        assert_eq!(composition.blame.len(), 1);
        let waived: Vec<(&str, &str)> = composition
            .waived
            .iter()
            .map(|w| (w.rule.as_str(), w.origin.as_str()))
            .collect();
        assert_eq!(waived, [("motd", "s/base"), ("typo", "")]);
        let (final_state, _) = assignments.final_state("s/base").unwrap();
        assert_eq!(embedded_state(&final_state).steps.len(), 1);
        let mut bad = match &items[0].body {
            CatalogBody::Assignment(def) => def.clone(),
            _ => unreachable!(),
        };
        bad.exclude[0].reason = " ".into();
        assert!(bad.validate().is_err());
    }

    fn texts(state: &DesiredState) -> Vec<&'static str> {
        state
            .attributes()
            .map(|a| {
                let json = serde_json::to_string(a).unwrap();
                ["generic", "always", "pool", "extra", "web", "prod"]
                    .into_iter()
                    .find(|w| json.contains(&format!("\"{w}\"")))
                    .unwrap_or("?")
            })
            .collect()
    }

    #[test]
    fn last_state_wins_with_blame() {
        let base = state(&format!(
            "Attributes:\n{}{}{}",
            line(Some("motd"), "generic"),
            line(None, "always"),
            line(Some("ntp"), "pool")
        ));
        let web = state(&format!(
            "Attributes:\n{}{}",
            line(Some("motd"), "web"),
            line(None, "extra")
        ));
        let prod = state(&format!("Attributes:\n{}", line(Some("motd"), "prod")));
        let items = catalog(
            vec![("web", r#"{role="web"}"#, vec!["base", "web", "prod"])],
            vec![("base", base), ("web", web), ("prod", prod)],
        );
        let assignments = Assignments::from_catalog(&items);
        let Effective::Ready {
            layers,
            state,
            revision,
        } = assignments.effective(&host(&[("role", "web")]))
        else {
            panic!("not ready");
        };
        let Composition {
            state,
            blame,
            warnings: _,
            waived: _,
        } = embedded(&state);
        assert_eq!(layers.len(), 3);
        assert_eq!(texts(state), ["prod", "always", "pool", "extra"]);
        assert_eq!(blame[0].origin, "s/prod");
        assert_eq!(blame[0].overrides, ["s/base", "s/web"]);
        assert_eq!(blame[3].origin, "s/web");
        assert!(blame[1].overrides.is_empty());

        // another order, another state and revision
        let other = assignments
            .compose_refs(&["s/prod".into(), "s/web".into(), "s/base".into()])
            .unwrap();
        let FinalState::Embedded(other) = other else {
            panic!("not embedded");
        };
        assert_eq!(texts(&other.state)[0], "generic");
        assert!(!revision.is_empty());
        assert!(assignments.compose_refs(&["s/nope".into()]).is_err());

        assert!(matches!(
            assignments.effective(&host(&[("role", "db")])),
            Effective::Unassigned
        ));
    }

    #[test]
    fn assignments_add_up_in_priority_order() {
        let base = state(&format!(
            "Attributes:\n{}{}",
            line(Some("motd"), "generic"),
            service("sshd", "sshd", "Started")
        ));
        // the same sshd attribute under another (typo'd) name: applied once
        let web = state(&format!(
            "Attributes:\n{}{}",
            line(Some("banner"), "web"),
            service("sshd-typo", "sshd", "Started")
        ));
        let mut items = catalog(
            vec![
                ("web", r#"{role="web"}"#, vec!["web"]),
                ("base", "{}", vec!["base"]),
            ],
            vec![("base", base), ("web", web)],
        );
        // base runs first: lower priority
        if let CatalogBody::Assignment(def) = &mut items[1].body {
            def.priority = -10;
        }
        let assignments = Assignments::from_catalog(&items);
        let effective = assignments.effective(&host(&[("role", "web")]));
        assert_eq!(effective.assignments(), ["s/base", "s/web"]);
        let Effective::Ready {
            layers: _,
            state,
            revision: _,
        } = &effective
        else {
            panic!("not ready: {effective:?}");
        };
        let Composition {
            state,
            blame,
            warnings: _,
            waived: _,
        } = embedded(state);
        assert_eq!(texts(state), ["generic", "?", "web"]);
        assert_eq!(blame[1].assignment, "s/base");
        assert_eq!(blame[1].also_in, ["s/web"]);
        assert_eq!(blame[2].assignment, "s/web");
        // without the label: base only
        assert_eq!(assignments.effective(&host(&[])).assignments(), ["s/base"]);
        // same priority: by name
        if let CatalogBody::Assignment(def) = &mut items[1].body {
            def.priority = 0;
            def.name = "zz".into();
        }
        let assignments = Assignments::from_catalog(&items);
        assert_eq!(
            assignments
                .effective(&host(&[("role", "web")]))
                .assignments(),
            ["s/web", "s/zz"]
        );
    }

    #[test]
    fn one_assignment_runs_its_own_final_state() {
        let base = state(&format!(
            "Attributes:\n{}{}",
            line(Some("motd"), "generic"),
            line(None, "always")
        ));
        let web = state(&format!("Attributes:\n{}", line(Some("motd"), "web")));
        let extra = state(&format!("Attributes:\n{}", line(None, "extra")));
        let mut items = catalog(
            vec![
                ("base", "{}", vec!["base"]),
                ("web", r#"{role="web"}"#, vec!["base", "web"]),
                ("extra", "{}", vec!["extra"]),
            ],
            vec![("base", base), ("web", web), ("extra", extra)],
        );
        let assignments = Assignments::from_catalog(&items);
        let (web_state, web_rev) = assignments.final_state("s/web").unwrap();
        assert_eq!(texts(embedded_state(&web_state)), ["web", "always"]);
        let (extra_state, extra_rev) = assignments.final_state("s/extra").unwrap();
        assert_eq!(texts(embedded_state(&extra_state)), ["extra"]);
        assert_ne!(web_rev, extra_rev);
        assert!(assignments.final_state("s/nope").is_err());
        // a change to one of its states changes its revision, not the others'
        for item in &mut items {
            if let CatalogBody::DesiredState(def) = &item.body
                && def.name == "web"
            {
                item.revision = "2".into();
            }
        }
        let changed = Assignments::from_catalog(&items);
        assert_ne!(changed.revision_of("s/web").unwrap(), web_rev);
        assert_eq!(changed.revision_of("s/extra").unwrap(), extra_rev);
    }

    #[test]
    fn conflicts_between_assignments_block() {
        let on = state(&format!(
            "Attributes:\n{}",
            service("httpd", "httpd", "Started")
        ));
        let off = state(&format!(
            "Attributes:\n{}",
            service("web-off", "httpd", "Stopped")
        ));
        let renamed = state(&format!("Attributes:\n{}", line(Some("httpd"), "x")));
        let items = catalog(
            vec![
                ("a", "{}", vec!["on"]),
                ("b", r#"{off="1"}"#, vec!["off"]),
                ("c", r#"{named="1"}"#, vec!["renamed"]),
            ],
            vec![("on", on), ("off", off), ("renamed", renamed)],
        );
        let assignments = Assignments::from_catalog(&items);
        // same target, other content
        match assignments.effective(&host(&[("off", "1")])) {
            Effective::Invalid { reason, layers } => {
                assert!(reason.contains("Service httpd"), "{reason}");
                assert!(reason.contains("s/a") && reason.contains("s/b"), "{reason}");
                assert_eq!(layers.len(), 2);
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
        // same Name, other content
        match assignments.effective(&host(&[("named", "1")])) {
            Effective::Invalid { reason, .. } => {
                assert!(reason.contains("attribute httpd"), "{reason}")
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert!(matches!(
            assignments.effective(&host(&[])),
            Effective::Ready { .. }
        ));
    }

    #[test]
    fn same_priority_and_name_is_ambiguous() {
        let base = state(&format!("Attributes:\n{}", line(Some("motd"), "a")));
        let mut items = catalog(vec![("web", "{}", vec!["base"])], vec![("base", base)]);
        let mut other = items[0].clone();
        if let CatalogBody::Assignment(def) = &mut other.body {
            def.source_id = "t".into();
        }
        items.push(other);
        let assignments = Assignments::from_catalog(&items);
        match assignments.effective(&host(&[])) {
            Effective::Invalid { reason, .. } => {
                assert!(reason.contains("ambiguous"), "{reason}")
            }
            other => panic!("expected ambiguous, got {other:?}"),
        }
    }

    #[test]
    fn contradictions_are_warned() {
        let base = state(&format!(
            "Attributes:\n{}",
            service("httpd", "httpd", "Started")
        ));
        let maintenance = state(&format!(
            "Attributes:\n{}{}",
            service("httpd-off", "httpd", "Stopped"),
            service("sshd", "sshd", "Started")
        ));
        let c = compose(&[("s/base", &base), ("s/maint", &maintenance)]);
        assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
        let message = &c.warnings[0].message;
        assert!(
            message.contains("httpd") && message.contains("Started"),
            "{message}"
        );
        assert!(message.contains("Stopped"), "{message}");
        assert_eq!(c.warnings[0].attributes, [0, 1]);

        // an override by Name is no conflict
        let off = state(&format!(
            "Attributes:\n{}",
            service("httpd", "httpd", "Stopped")
        ));
        let c = compose(&[("s/base", &base), ("s/off", &off)]);
        assert!(c.warnings.is_empty(), "{:?}", c.warnings);
        assert_eq!(c.blame[0].overrides, ["s/base"]);

        // an override changing the nature is
        let other = state(&format!("Attributes:\n{}", line(Some("httpd"), "x")));
        let c = compose(&[("s/base", &base), ("s/other", &other)]);
        assert_eq!(c.warnings.len(), 1);
        assert!(
            c.warnings[0].message.contains("Service"),
            "{:?}",
            c.warnings
        );

        // the same line twice under two names
        let twice = state(&format!(
            "Attributes:\n{}{}",
            line(Some("a"), "same"),
            line(Some("b"), "same")
        ));
        let c = compose(&[("s/twice", &twice)]);
        assert_eq!(c.warnings.len(), 1);
        assert!(
            c.warnings[0].message.contains("identical"),
            "{:?}",
            c.warnings
        );
    }

    #[test]
    fn drift_of_an_applied_state() {
        let final_state = state(&format!(
            "Attributes:\n{}{}",
            line(Some("motd"), "web"),
            line(None, "always")
        ));
        let same = serde_json::to_value(&final_state).unwrap();
        assert_eq!(drift(&final_state, &same), None);
        let other = state(&format!(
            "Attributes:\n{}{}",
            line(Some("motd"), "old"),
            line(Some("ntp"), "pool")
        ));
        let report = drift(&final_state, &serde_json::to_value(&other).unwrap()).unwrap();
        assert!(
            report.contains("1 missing (an unnamed LineInFile)"),
            "{report}"
        );
        assert!(report.contains("1 different (motd)"), "{report}");
        assert!(report.contains("1 not in the assignment (ntp)"), "{report}");
    }

    #[test]
    fn rendered_templates_are_no_drift() {
        let wanted = |file: &str, line: &str| {
            state(&format!(
                "Attributes:\n  - Name: motd\n    Become: !None\n    Detail: !LineInFile\n      FilePath: \"{file}\"\n      State: !Present\n        Create: true\n      Line: !Raw \"{line}\"\n"
            ))
        };
        let template = wanted(
            "/srv/{{ host }}/motd",
            "hello {{host}} {% if x %}x{% endif %}",
        );
        let applied = |file: &str, line: &str| serde_json::to_value(wanted(file, line)).unwrap();
        assert_eq!(
            drift(&template, &applied("/srv/web-01/motd", "hello web-01 x")),
            None
        );
        // the same variable with two values, a changed literal part
        assert!(drift(&template, &applied("/srv/web-01/motd", "hello web-02 x")).is_some());
        assert!(drift(&template, &applied("/etc/web-01/motd", "hello web-01 x")).is_some());
        assert!(template_matches("a {{ b", "a {{ b", &mut HashMap::new()));
        assert!(!template_matches("a {{ b", "a c", &mut HashMap::new()));
    }

    fn ansible(role: &str, vars: &str) -> DesiredStateDef {
        DesiredStateDef {
            source_id: "s".into(),
            name: role.into(),
            state: yaml_serde::from_str(&format!("!Ansible\nRole: {role}\nVars: {vars}\n"))
                .unwrap(),
        }
    }

    fn ansible_catalog(
        assignments: Vec<(&str, &str, Vec<&str>)>,
        states: Vec<DesiredStateDef>,
        commit: Option<&str>,
    ) -> Vec<CatalogItem> {
        let mut items = catalog(assignments, Vec::new());
        for def in states {
            items.push(CatalogItem {
                body: CatalogBody::DesiredState(def),
                revision: "1".into(),
            });
        }
        items.push(CatalogItem {
            body: CatalogBody::Source(SourceDef {
                source_id: "s".into(),
                kind: SourceKind::Git,
                repo: Some("https://git.example.com/infra.git".into()),
                branch: None,
                path: Some("fleet".into()),
                poll_interval_sec: 300,
                credentials: None,
                sync: Default::default(),
                collector: None,
                ansible_inventory: None,
            }),
            revision: "1".into(),
        });
        if let Some(commit) = commit {
            items.push(CatalogItem {
                body: CatalogBody::SourceRevision(crate::model::SourceRevision {
                    source_id: "s".into(),
                }),
                revision: commit.into(),
            });
        }
        items
    }

    fn ansible_host(labels: &[(&str, &str)]) -> HostLabels {
        let labels: BTreeMap<String, String> = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        HostLabels::new("h", ["s"], "ansible", &labels)
    }

    #[test]
    fn a_playbook_runs_alone_with_the_source_inventory() {
        let playbook = |name: &str, vars: &str| DesiredStateDef {
            source_id: "s".into(),
            name: name.into(),
            state: yaml_serde::from_str(&format!("!Ansible\nPlaybook: {name}.yml\nVars: {vars}\n"))
                .unwrap(),
        };
        let mut items = ansible_catalog(
            vec![
                ("site", "{group=\"prod\"}", vec!["site"]),
                ("mixed", "{host=\"other\"}", vec!["common", "site"]),
                ("again", "{group=\"web\"}", vec!["site2"]),
            ],
            vec![
                playbook("site", "{release: 3}"),
                ansible("common", "{}"),
                DesiredStateDef {
                    name: "site2".into(),
                    ..playbook("site", "{release: 4}")
                },
            ],
            Some("c0ffee"),
        );
        for item in &mut items {
            if let CatalogBody::Source(source) = &mut item.body {
                source.ansible_inventory = Some("inventory".into());
            }
        }
        let assignments = Assignments::from_catalog(&items);
        let (state, _) = assignments.final_state("s/site").unwrap();
        let EngineState::Ansible(run) = state else {
            panic!("not Ansible");
        };
        assert_eq!(run.playbook.as_deref(), Some("site.yml"));
        assert!(run.stack.is_empty());
        assert_eq!(run.vars["release"], 3);
        assert_eq!(run.source.inventory.as_deref(), Some("inventory"));
        let error = assignments.final_state("s/mixed").unwrap_err();
        assert!(error.contains("runs alone"), "{error}");
        // D48: the group label (several values) selects; the same playbook
        // with other vars in two assignments of a host conflicts
        let web = {
            let labels =
                BTreeMap::from([(crate::labels::GROUP.to_string(), "prod,web".to_string())]);
            HostLabels::new("h", ["s"], "ansible", &labels)
        };
        let selected = |labels: &HostLabels| -> Vec<String> {
            assignments
                .matching(labels)
                .iter()
                .map(|def| def.reference())
                .collect()
        };
        assert_eq!(selected(&web), ["s/again", "s/site"]);
        assert!(selected(&ansible_host(&[])).is_empty());
        match assignments.effective(&web) {
            Effective::Invalid { layers: _, reason } => {
                assert!(reason.contains("playbook site.yml"), "{reason}")
            }
            _ => panic!("same playbook, other vars: a conflict"),
        }
    }

    #[test]
    fn ansible_stack_merges_vars_last_wins() {
        let items = ansible_catalog(
            vec![("web", "{}", vec!["common", "nginx", "tuning"])],
            vec![
                ansible("common", "{ntp: a, port: 1}"),
                ansible("nginx", "{port: 8080}"),
                DesiredStateDef {
                    name: "tuning".into(),
                    ..ansible("nginx", "{workers: 4}")
                },
            ],
            Some("c0ffee"),
        );
        let assignments = Assignments::from_catalog(&items);
        assert_eq!(assignments.engine_of("s/web"), Some(EngineKind::Ansible));
        let FinalState::Ansible(composition) = assignments
            .compose_refs(&assignments.get("s/web").unwrap().desired_states)
            .unwrap()
        else {
            panic!("not Ansible");
        };
        let roles: Vec<&str> = composition.roles.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(roles, ["common", "nginx"]);
        assert_eq!(composition.warnings.len(), 1, "nginx twice runs once");
        assert_eq!(composition.vars["port"], 8080);
        assert_eq!(composition.var_blame["port"].origin, "s/nginx");
        assert_eq!(composition.var_blame["port"].overrides, ["s/common"]);
        let (state, revision) = assignments.final_state("s/web").unwrap();
        let EngineState::Ansible(run) = state else {
            panic!("not Ansible");
        };
        assert_eq!(run.source.revision, "c0ffee");
        assert_eq!(run.source.path.as_deref(), Some("fleet"));
        assert_eq!(run.stack.len(), 3);
        // a new commit of the roles' source: a new revision (D33)
        let moved = ansible_catalog(
            vec![("web", "{}", vec!["common", "nginx", "tuning"])],
            vec![
                ansible("common", "{ntp: a, port: 1}"),
                ansible("nginx", "{port: 8080}"),
                DesiredStateDef {
                    name: "tuning".into(),
                    ..ansible("nginx", "{workers: 4}")
                },
            ],
            Some("beef"),
        );
        assert_ne!(
            Assignments::from_catalog(&moved)
                .final_state("s/web")
                .unwrap()
                .1,
            revision
        );
        // never synced: no task
        let unsynced = ansible_catalog(
            vec![("web", "{}", vec!["common"])],
            vec![ansible("common", "{}")],
            None,
        );
        let unsynced = Assignments::from_catalog(&unsynced);
        assert!(
            unsynced
                .final_state("s/web")
                .unwrap_err()
                .contains("never synced")
        );
        assert!(matches!(
            unsynced.effective(&ansible_host(&[])),
            Effective::Invalid {
                layers: _,
                reason: _
            }
        ));
    }

    #[test]
    fn engines_bind_assignments_and_hosts() {
        let mut items = ansible_catalog(
            vec![
                ("play", "{}", vec!["common"]),
                ("mixed", r#"{role="mixed"}"#, vec!["common", "plain"]),
            ],
            vec![ansible("common", "{}")],
            Some("c0ffee"),
        );
        items.extend(catalog(
            vec![("attrs", "{}", vec!["plain"])],
            vec![("plain", state("Attributes: []\n"))],
        ));
        let assignments = Assignments::from_catalog(&items);
        assert_eq!(assignments.engine_of("s/attrs"), Some(EngineKind::Embedded));
        // an embedded host: the Ansible assignments are incompatible
        let embedded_host = host(&[]);
        assert_eq!(assignments.incompatible(&embedded_host), ["s/play"]);
        assert_eq!(
            assignments.effective(&embedded_host).assignments(),
            ["s/attrs"]
        );
        // an Ansible host: the embedded one is
        let ansible_host_labels = ansible_host(&[]);
        assert_eq!(assignments.incompatible(&ansible_host_labels), ["s/attrs"]);
        let Effective::Ready {
            layers: _,
            state: EffectiveState::Ansible(runs),
            revision: _,
        } = assignments.effective(&ansible_host_labels)
        else {
            panic!("not an Ansible effective state");
        };
        assert_eq!(runs.len(), 1);
        // a stack mixing engines is invalid
        let reason = match assignments.effective(&ansible_host(&[("role", "mixed")])) {
            Effective::Invalid { layers: _, reason } => reason,
            other => panic!("not invalid: {other:?}"),
        };
        assert!(reason.contains("mixes engines"), "{reason}");
    }

    #[test]
    fn same_role_in_two_assignments() {
        let items = ansible_catalog(
            vec![("a", "{}", vec!["common"]), ("b", "{}", vec!["common_too"])],
            vec![
                ansible("common", "{ntp: a}"),
                DesiredStateDef {
                    name: "common_too".into(),
                    ..ansible("common", "{ntp: a}")
                },
            ],
            Some("c0ffee"),
        );
        let same = Assignments::from_catalog(&items);
        assert!(matches!(
            same.effective(&ansible_host(&[])),
            Effective::Ready {
                layers: _,
                state: _,
                revision: _
            }
        ));
        let items = ansible_catalog(
            vec![("a", "{}", vec!["common"]), ("b", "{}", vec!["common_too"])],
            vec![
                ansible("common", "{ntp: a}"),
                DesiredStateDef {
                    name: "common_too".into(),
                    ..ansible("common", "{ntp: b}")
                },
            ],
            Some("c0ffee"),
        );
        match Assignments::from_catalog(&items).effective(&ansible_host(&[])) {
            Effective::Invalid { layers: _, reason } => {
                assert!(
                    reason.contains("role common runs in s/a and in s/b"),
                    "{reason}"
                )
            }
            other => panic!("not invalid: {other:?}"),
        }
    }

    #[test]
    fn roles_come_from_one_source() {
        let mut other = ansible("nginx", "{}");
        if let CatalogState::Ansible(state) = &mut other.state {
            state.content = Some("elsewhere".into());
        }
        let stack = [(
            "s/common",
            "s",
            &AnsibleDesiredState {
                role: "common".into(),
                playbook: None,
                vars: Map::new(),
                content: None,
            },
        )];
        assert_eq!(compose_ansible(&stack).unwrap().content, "s");
        let CatalogState::Ansible(nginx) = &other.state else {
            unreachable!()
        };
        let error = compose_ansible(&[stack[0], ("s/nginx", "s", nginx)]).unwrap_err();
        assert!(error.contains("two sources"), "{error}");
    }
}
