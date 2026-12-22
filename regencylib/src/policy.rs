//! Cedar authorization (D12), embedded in api and scheduler.
//!
//! - Principals: `User`, `ServiceAccount`, members of `Group`s.
//! - Resources: `Source` ⊃ `Assignment` ⊃ `Host` (a host is in the
//!   assignments selecting it, D29), plus `DesiredState`,
//!   `Schedule`, `Settings` (singleton `Settings::"global"`, also the resource of
//!   user management) and `Policy`.
//! - Actions: `read`, and one per command (D10/D17): `assess` / `apply` (run
//!   and schedules, per resolved host, D16), `cancel`, `schedule.upsert`, …
//! - Shipped role templates (always loaded): groups `viewers`, `operators`
//!   (Assess, cancel), `enforcers` (+ Apply), `admins` (everything). D34:
//!   operators and enforcers get `repl.run` (REPL Regent / Ansible, with
//!   their own `assess` / `apply`); only admins get `repl.raw` (raw shell).
//!   D41: reading raw REPL output needs `repl.read_raw` (operators,
//!   enforcers, admins), not only `read` on the host.
//!   D37: `audit.read` (the audit log) is for admins only.
//!   D49: group `auditors`: read, the audit log and the compliance
//!   evidence export (`evidence.export`), nothing else.
//!   D38: everyone reads the activity stream (`activity.read`); operators
//!   and enforcers comment (`comment.write`) and share saved views
//!   (`view.share`); admins only moderate comments, approve Applies during
//!   a change freeze (`apply.approve`) and manage the notification rules
//!   (`notification.manage`).
//!   D47: an Apply runs at once with `apply.unattended` (enforcers,
//!   admins); with `apply.request` only it becomes an approval request.
//!   `freeze.bypass` (Apply at once during a change freeze) is granted by
//!   no shipped role, not even admins: a stored policy gives it (e.g. to
//!   CI service accounts).
//!   D64: `runbook.run` (a runbook run on its own on a host, with the
//!   Apply rights of D47) for enforcers and admins; `runbook.edit` (writing
//!   runbooks: code run on hosts, on their source) for admins only.
//!   D65: `hook.manage` (incoming webhooks) for admins only.
//!   D54: group `agents` (AI agents): read, Assess, comment, and Apply only
//!   as a request (`apply.request`). Principals carry `kind` (`human`,
//!   `ci`, `agent`, `integration`) for policy conditions.
//! - The bootstrap admin is always permitted (lockout guard).
//!
//! Live-view filtering evaluates each host once per subscription and caches
//! the decision (Cedar's partial evaluation is an experimental feature).

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use cedar_policy::{
    Context, Decision, Entities, Entity, EntityId, EntityTypeName, EntityUid, PolicyId, PolicySet,
    Request, RestrictedExpression, Schema, ValidationMode, Validator,
};

use crate::identity::ActorKind;

use crate::model::PolicyDoc;

/// Cedar schema (also shown by the web client's Policies page).
pub const SCHEMA: &str = include_str!("policy.cedarschema");

/// Shipped role templates (D12).
pub const TEMPLATES: &[(&str, &str)] = &[
    (
        "builtin-viewer",
        r#"permit(principal in Group::"viewers", action in [Action::"read", Action::"activity.read"], resource);"#,
    ),
    (
        "builtin-operator",
        r#"permit(principal in Group::"operators", action in [Action::"read", Action::"activity.read", Action::"repl.read_raw", Action::"assess", Action::"host.pause", Action::"cancel", Action::"repl.run", Action::"comment.write", Action::"view.share"], resource);"#,
    ),
    (
        "builtin-enforcer",
        r#"permit(principal in Group::"enforcers", action in [Action::"read", Action::"activity.read", Action::"repl.read_raw", Action::"assess", Action::"host.pause", Action::"apply.unattended", Action::"runbook.run", Action::"cancel", Action::"repl.run", Action::"comment.write", Action::"view.share"], resource);"#,
    ),
    (
        "builtin-agent",
        r#"permit(principal in Group::"agents", action in [Action::"read", Action::"activity.read", Action::"assess", Action::"apply.request", Action::"comment.write"], resource);"#,
    ),
    (
        "builtin-auditor",
        r#"permit(principal in Group::"auditors", action in [Action::"read", Action::"activity.read", Action::"audit.read", Action::"evidence.export"], resource);"#,
    ),
    (
        "builtin-admin",
        r#"permit(principal in Group::"admins", action, resource) unless { action == Action::"freeze.bypass" };"#,
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrincipalKind {
    User,
    ServiceAccount,
}

/// An authenticated caller.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Principal {
    pub kind: PrincipalKind,
    pub name: String,
    pub groups: Vec<String>,
    /// D54: Cedar's `principal.kind`.
    pub actor: ActorKind,
}

impl Principal {
    pub fn user(name: &str, groups: &[&str]) -> Self {
        Self {
            kind: PrincipalKind::User,
            name: name.to_string(),
            groups: groups.iter().map(|g| g.to_string()).collect(),
            actor: ActorKind::Human,
        }
    }

    /// `User::"alice"` (the form stored as `issued_by` / schedule `author`).
    pub fn display(&self) -> String {
        format!("{}::{:?}", self.type_name(), self.name)
    }

    fn type_name(&self) -> &'static str {
        match self.kind {
            PrincipalKind::User => "User",
            PrincipalKind::ServiceAccount => "ServiceAccount",
        }
    }

    /// Parse [`Principal::display`] (groups and a service account's kind are
    /// not part of it: integration).
    pub fn parse(text: &str) -> Option<Self> {
        let (kind, rest) = text.split_once("::")?;
        let kind = match kind {
            "User" => PrincipalKind::User,
            "ServiceAccount" => PrincipalKind::ServiceAccount,
            _ => return None,
        };
        let name: String = serde_json::from_str(rest).ok()?;
        Some(Self {
            kind,
            name,
            groups: Vec::new(),
            actor: match kind {
                PrincipalKind::User => ActorKind::Human,
                PrincipalKind::ServiceAccount => ActorKind::Integration,
            },
        })
    }
}

/// What an action applies to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Resource {
    /// A host with the assignments selecting it (`source/name`) and its
    /// sources.
    Host {
        id: String,
        assignments: Vec<String>,
        sources: Vec<String>,
    },
    Source(String),
    /// `source/name`.
    Assignment(String),
    /// `source/name`.
    DesiredState(String),
    Schedule(String),
    Settings,
    Policy(String),
}

fn uid(kind: &str, id: &str) -> EntityUid {
    EntityUid::from_type_name_and_id(
        EntityTypeName::from_str(kind).expect("valid type"),
        EntityId::new(id),
    )
}

fn source_of(reference: &str) -> Option<&str> {
    reference.split_once('/').map(|(s, _)| s)
}

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("invalid Cedar policy {id}: {details}")]
    Parse { id: String, details: String },
    #[error("Cedar policy {id} does not match the schema: {details}")]
    Validation { id: String, details: String },
}

/// Policy set + schema, evaluated in-process.
#[derive(Clone)]
pub struct Authorizer {
    schema: Schema,
    policies: PolicySet,
    bootstrap_admin: Option<String>,
}

impl Authorizer {
    /// Templates + `docs`. An invalid doc is skipped (logged): it was validated
    /// at acceptance, so this only happens across schema changes.
    pub fn new(docs: &[PolicyDoc], bootstrap_admin: Option<String>) -> Self {
        let schema = schema();
        let mut policies = PolicySet::new();
        let builtins = TEMPLATES
            .iter()
            .map(|(id, text)| (id.to_string(), text.to_string()));
        let stored = docs.iter().map(|d| (d.policy_id.clone(), d.text.clone()));
        for (id, text) in builtins.chain(stored) {
            match parse(&id, &text).and_then(|set| validate(&schema, &id, &set).map(|_| set)) {
                Ok(set) => {
                    for policy in set.policies() {
                        let _ = policies.add(policy.clone());
                    }
                }
                Err(e) => tracing::warn!(error = %e, "ignoring policy"),
            }
        }
        Self {
            schema,
            policies,
            bootstrap_admin,
        }
    }

    /// Check a policy text before accepting it (api, D12).
    pub fn validate_policy(id: &str, text: &str) -> Result<(), PolicyError> {
        let set = parse(id, text)?;
        validate(&schema(), id, &set)
    }

    pub fn is_bootstrap_admin(&self, principal: &Principal) -> bool {
        principal.kind == PrincipalKind::User
            && self.bootstrap_admin.as_deref() == Some(principal.name.as_str())
    }

    pub fn is_authorized(&self, principal: &Principal, action: &str, resource: &Resource) -> bool {
        if self.is_bootstrap_admin(principal) {
            return true;
        }
        let mut entities: Vec<Entity> = Vec::new();
        let groups: HashSet<EntityUid> = principal.groups.iter().map(|g| uid("Group", g)).collect();
        for group in &groups {
            entities.push(Entity::new_no_attrs(group.clone(), HashSet::new()));
        }
        let principal_uid = uid(principal.type_name(), &principal.name);
        let Ok(principal_entity) = Entity::new(
            principal_uid.clone(),
            HashMap::from([(
                "kind".to_string(),
                RestrictedExpression::new_string(principal.actor.as_str().to_string()),
            )]),
            groups,
        ) else {
            return false;
        };
        entities.push(principal_entity);

        let resource_uid = match resource {
            Resource::Host {
                id,
                assignments,
                sources,
            } => {
                let mut parents = HashSet::new();
                let mut all_sources: HashSet<String> = sources.iter().cloned().collect();
                for assignment in assignments {
                    let source = source_of(assignment).unwrap_or_default().to_string();
                    let inv = uid("Assignment", assignment);
                    entities.push(Entity::new_no_attrs(
                        inv.clone(),
                        HashSet::from([uid("Source", &source)]),
                    ));
                    parents.insert(inv);
                    all_sources.insert(source);
                }
                for source in &all_sources {
                    let s = uid("Source", source);
                    entities.push(Entity::new_no_attrs(s.clone(), HashSet::new()));
                    parents.insert(s);
                }
                let host = uid("Host", id);
                entities.push(Entity::new_no_attrs(host.clone(), parents));
                host
            }
            Resource::Source(id) => {
                let s = uid("Source", id);
                entities.push(Entity::new_no_attrs(s.clone(), HashSet::new()));
                s
            }
            Resource::Assignment(reference) | Resource::DesiredState(reference) => {
                let kind = if matches!(resource, Resource::Assignment(_)) {
                    "Assignment"
                } else {
                    "DesiredState"
                };
                let source = uid("Source", source_of(reference).unwrap_or_default());
                entities.push(Entity::new_no_attrs(source.clone(), HashSet::new()));
                let item = uid(kind, reference);
                entities.push(Entity::new_no_attrs(item.clone(), HashSet::from([source])));
                item
            }
            Resource::Schedule(id) => uid("Schedule", id),
            Resource::Settings => uid("Settings", "global"),
            Resource::Policy(id) => uid("Policy", id),
        };
        let Ok(entities) = Entities::from_entities(entities, Some(&self.schema)) else {
            return false;
        };
        let Ok(request) = Request::new(
            principal_uid,
            uid("Action", action),
            resource_uid,
            Context::empty(),
            Some(&self.schema),
        ) else {
            return false;
        };
        cedar_policy::Authorizer::new()
            .is_authorized(&request, &self.policies, &entities)
            .decision()
            == Decision::Allow
    }
}

fn schema() -> Schema {
    Schema::from_cedarschema_str(SCHEMA)
        .expect("valid built-in schema")
        .0
}

fn parse(id: &str, text: &str) -> Result<PolicySet, PolicyError> {
    let parsed = PolicySet::from_str(text).map_err(|e| PolicyError::Parse {
        id: id.to_string(),
        details: e.to_string(),
    })?;
    // unique ids across documents: `<doc id>#<n>`
    let mut renamed = PolicySet::new();
    for (n, policy) in parsed.policies().enumerate() {
        let policy = policy.new_id(PolicyId::new(format!("{id}#{n}")));
        renamed.add(policy).map_err(|e| PolicyError::Parse {
            id: id.to_string(),
            details: e.to_string(),
        })?;
    }
    if parsed.templates().next().is_some() {
        return Err(PolicyError::Parse {
            id: id.to_string(),
            details: "Cedar templates are not supported, write plain policies".to_string(),
        });
    }
    Ok(renamed)
}

fn validate(schema: &Schema, id: &str, set: &PolicySet) -> Result<(), PolicyError> {
    let result = Validator::new(schema.clone()).validate(set, ValidationMode::Strict);
    if result.validation_passed() {
        Ok(())
    } else {
        Err(PolicyError::Validation {
            id: id.to_string(),
            details: result
                .validation_errors()
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
                .join("; "),
        })
    }
}

/// Per-subscription cache of decisions (live-view filtering).
#[derive(Default)]
pub struct DecisionCache(HashMap<(&'static str, Resource), bool>);

impl DecisionCache {
    /// `read`
    pub fn allowed(
        &mut self,
        authorizer: &Authorizer,
        principal: &Principal,
        resource: &Resource,
    ) -> bool {
        self.allowed_to(authorizer, principal, "read", resource)
    }

    pub fn allowed_to(
        &mut self,
        authorizer: &Authorizer,
        principal: &Principal,
        action: &'static str,
        resource: &Resource,
    ) -> bool {
        *self
            .0
            .entry((action, resource.clone()))
            .or_insert_with(|| authorizer.is_authorized(principal, action, resource))
    }
}

impl Resource {
    /// The `Host` resource of `host_id` with the assignments selecting it
    /// (computed from its labels, D29) and its sources (D11 hierarchy).
    pub fn host(
        host_id: &str,
        hostdefs: &[crate::model::HostDef],
        assignments: &[crate::model::AssignmentDef],
    ) -> Self {
        Self::host_of(
            host_id,
            hostdefs.iter().filter(|d| d.host_id == host_id),
            assignments,
        )
    }

    /// Every host's resource at once: [`Resource::host`] scans all the
    /// definitions, which is quadratic over a fleet.
    pub fn hosts(
        hostdefs: &[crate::model::HostDef],
        assignments: &[crate::model::AssignmentDef],
    ) -> std::collections::HashMap<String, Resource> {
        let mut by_host: std::collections::HashMap<&str, Vec<&crate::model::HostDef>> =
            std::collections::HashMap::new();
        for def in hostdefs {
            by_host.entry(def.host_id.as_str()).or_default().push(def);
        }
        by_host
            .into_iter()
            .map(|(id, defs)| (id.to_string(), Self::host_of(id, defs, assignments)))
            .collect()
    }

    /// The resource of a host from its definitions (all of `host_id`).
    pub fn host_of<'a>(
        host_id: &str,
        defs: impl IntoIterator<Item = &'a crate::model::HostDef>,
        assignments: &[crate::model::AssignmentDef],
    ) -> Self {
        let defs: Vec<&crate::model::HostDef> = defs.into_iter().collect();
        let labels = crate::selector::host_labels(host_id, &defs);
        let sources: std::collections::BTreeSet<String> =
            defs.iter().map(|d| d.source_id.clone()).collect();
        Resource::Host {
            id: host_id.to_string(),
            assignments: crate::selector::assignments_of(&labels, assignments)
                .into_iter()
                .collect(),
            sources: sources.into_iter().collect(),
        }
    }
}

/// Cedar action of a job run at once (D12, D47).
pub fn job_action(job: regent_sdk::task::Mode) -> &'static str {
    match job {
        regent_sdk::task::Mode::Assess => "assess",
        regent_sdk::task::Mode::Apply => APPLY_UNATTENDED,
    }
}

/// D47
pub const APPLY_UNATTENDED: &str = "apply.unattended";
pub const APPLY_REQUEST: &str = "apply.request";
pub const FREEZE_BYPASS: &str = "freeze.bypass";
pub const HOOK_MANAGE: &str = "hook.manage";
/// D45
pub const HOST_PAUSE: &str = "host.pause";
/// D64
pub const RUNBOOK_RUN: &str = "runbook.run";
pub const RUNBOOK_EDIT: &str = "runbook.edit";

#[cfg(test)]
mod tests {
    use super::*;

    fn host(id: &str, assignment: &str) -> Resource {
        Resource::Host {
            id: id.into(),
            assignments: vec![assignment.into()],
            sources: vec![],
        }
    }

    #[test]
    fn templates_give_roles() {
        let authz = Authorizer::new(&[], Some("admin".into()));
        let viewer = Principal::user("v", &["viewers"]);
        let operator = Principal::user("o", &["operators"]);
        let enforcer = Principal::user("e", &["enforcers"]);
        let nobody = Principal::user("n", &[]);
        let h = host("web-01", "git/web");
        assert!(authz.is_authorized(&viewer, "read", &h));
        assert!(!authz.is_authorized(&viewer, "assess", &h));
        assert!(authz.is_authorized(&operator, "assess", &h));
        assert!(!authz.is_authorized(&operator, "apply.unattended", &h));
        assert!(authz.is_authorized(&enforcer, "apply.unattended", &h));
        assert!(!authz.is_authorized(&operator, RUNBOOK_RUN, &h));
        assert!(authz.is_authorized(&enforcer, RUNBOOK_RUN, &h));
        let source = Resource::Source("git".into());
        assert!(!authz.is_authorized(&enforcer, RUNBOOK_EDIT, &source));
        assert!(!authz.is_authorized(&enforcer, "apply.request", &h));
        assert!(!authz.is_authorized(&enforcer, "freeze.bypass", &Resource::Settings));
        // D34: the REPL's engine modes follow assess / apply; raw is admin only
        assert!(!authz.is_authorized(&viewer, "repl.run", &h));
        assert!(authz.is_authorized(&operator, "repl.run", &h));
        assert!(authz.is_authorized(&enforcer, "repl.run", &h));
        assert!(!authz.is_authorized(&enforcer, "repl.raw", &h));
        let admin = Principal::user("a", &["admins"]);
        assert!(authz.is_authorized(&admin, "repl.raw", &h));
        // D41
        assert!(!authz.is_authorized(&viewer, "repl.read_raw", &h));
        assert!(authz.is_authorized(&operator, "repl.read_raw", &h));
        assert!(authz.is_authorized(&enforcer, "repl.read_raw", &h));
        assert!(authz.is_authorized(&admin, "repl.read_raw", &h));
        // D47: nobody bypasses a change freeze unless a policy says so
        assert!(authz.is_authorized(&admin, "apply.request", &h));
        assert!(!authz.is_authorized(&admin, "freeze.bypass", &Resource::Settings));
        assert!(authz.is_authorized(&admin, HOOK_MANAGE, &Resource::Settings));
        assert!(!authz.is_authorized(&enforcer, HOOK_MANAGE, &Resource::Settings));
        // D37
        assert!(authz.is_authorized(&admin, "audit.read", &Resource::Settings));
        assert!(!authz.is_authorized(&enforcer, "audit.read", &Resource::Settings));
        assert!(!authz.is_authorized(&enforcer, "evidence.export", &Resource::Settings));
        assert!(authz.is_authorized(&admin, "evidence.export", &Resource::Settings));
        assert!(!authz.is_authorized(&nobody, "read", &h));
        assert!(authz.is_authorized(
            &Principal::user("admin", &[]),
            "settings.set",
            &Resource::Settings
        ));
    }

    #[test]
    fn stored_policies_follow_the_hierarchy() {
        let doc = PolicyDoc {
            policy_id: "web-team".into(),
            text: r#"permit(principal == User::"alice", action == Action::"apply.unattended", resource in Assignment::"git/web");"#.into(),
            description: String::new(),
            source: None,
        };
        Authorizer::validate_policy(&doc.policy_id, &doc.text).unwrap();
        let authz = Authorizer::new(&[doc], None);
        let alice = Principal::user("alice", &[]);
        assert!(authz.is_authorized(&alice, "apply.unattended", &host("web-01", "git/web")));
        assert!(!authz.is_authorized(&alice, "apply.unattended", &host("db-01", "git/db")));
    }

    #[test]
    fn agents_only_request_applies_and_kinds_reach_conditions() {
        let authz = Authorizer::new(&[], None);
        let mut agent = Principal::user("bot", &["agents"]);
        agent.kind = PrincipalKind::ServiceAccount;
        agent.actor = ActorKind::Agent;
        let h = host("web-01", "git/web");
        assert!(authz.is_authorized(&agent, "assess", &h));
        assert!(authz.is_authorized(&agent, "apply.request", &h));
        assert!(!authz.is_authorized(&agent, "apply.unattended", &h));
        let doc = PolicyDoc {
            policy_id: "no-agent-apply".into(),
            text: r#"permit(principal in Group::"enforcers", action, resource);
forbid(principal, action == Action::"apply.unattended", resource) when { principal.kind == "agent" };"#
                .into(),
            description: String::new(),
            source: None,
        };
        Authorizer::validate_policy(&doc.policy_id, &doc.text).unwrap();
        let authz = Authorizer::new(&[doc], None);
        let mut enforcing_agent = agent.clone();
        enforcing_agent.groups = vec!["enforcers".into()];
        assert!(!authz.is_authorized(&enforcing_agent, "apply.unattended", &h));
        let mut ci = enforcing_agent.clone();
        ci.actor = ActorKind::Ci;
        assert!(authz.is_authorized(&ci, "apply.unattended", &h));
        assert!(authz.is_authorized(
            &Principal::user("e", &["enforcers"]),
            "apply.unattended",
            &h
        ));
    }

    #[test]
    fn invalid_policies_are_refused() {
        assert!(Authorizer::validate_policy("x", "permit(").is_err());
        assert!(
            Authorizer::validate_policy(
                "x",
                r#"permit(principal, action == Action::"fly", resource);"#
            )
            .is_err()
        );
    }

    #[test]
    fn principal_display_roundtrip() {
        let p = Principal::user("al\"ice", &["g"]);
        let back = Principal::parse(&p.display()).unwrap();
        assert_eq!(back.name, "al\"ice");
        assert_eq!(back.kind, PrincipalKind::User);
    }
}
