//! What api follows (D1): `_changes` of `regency_state`, the current and
//! previous month's jobs databases, the catalog, accounts, policies and
//! `regency_collab` (D38). Kept
//! in memory (hosts, catalog, accounts, policies) or streamed (jobs), and fanned
//! out to subscriptions through broadcast channels.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::Utc;
use regencylib::assignment::Assignments;
use regencylib::couch::{Change, Couch, Since, follow};
use regencylib::model::{
    AssignmentDef, CatalogBody, CatalogItem, DB_CATALOG, DB_COLLAB, DB_ORDERS, DB_POLICIES,
    DB_SETTINGS, DB_STATE, DB_USERS, HostDef, HostDoc, HostPause, JobDoc, PolicyDoc, Preferences,
    ProfileDoc, SourceHeadDoc, UserDoc, jobs_db, month_offset,
};
use regencylib::policy::{Authorizer, Principal};
use regencylib::selector::{DefaultPools, HostSelector, conflicting_hosts, resolve};
use regencylib::telemetry::Health;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

#[derive(Clone, Debug)]
pub enum HostChange {
    Upsert(Box<HostDoc>),
    Removed(String),
}

#[derive(Default)]
struct Catalog {
    items: HashMap<String, CatalogItem>,
    hostdefs: Vec<HostDef>,
    assignment_defs: Vec<AssignmentDef>,
    conflicting: HashSet<String>,
    /// host id → (own labels, all labels with the built-in ones), all
    /// sources merged (D26)
    by_host: HashMap<
        String,
        (
            std::collections::BTreeMap<String, String>,
            regencylib::labels::HostLabels,
        ),
    >,
    assignments: Assignments,
    /// `items` changed since the derived fields were last rebuilt.
    dirty: bool,
}

pub struct View {
    pub couch: Couch,
    hosts: RwLock<HashMap<String, HostDoc>>,
    /// D28: the commit each Git source was last synchronized at.
    source_heads: RwLock<HashMap<String, SourceHeadDoc>>,
    catalog: RwLock<Catalog>,
    catalog_version: AtomicU64,
    users: RwLock<HashMap<String, UserDoc>>,
    /// D53: by SCIM id
    scim_groups: RwLock<HashMap<String, regencylib::model::ScimGroupDoc>>,
    /// D36: by principal (`User::"alice"`)
    profiles: RwLock<HashMap<String, Preferences>>,
    /// D60: by doc id (`session:{principal}:{id}`)
    sessions: RwLock<HashMap<String, regencylib::model::SessionDoc>>,
    policies: RwLock<HashMap<String, PolicyDoc>>,
    /// D21 instance statuses, by doc id.
    instances: RwLock<std::collections::BTreeMap<String, regencylib::central::InstanceStatus>>,
    authorizer: RwLock<Authorizer>,
    bootstrap_admin: String,
    pub host_changes: broadcast::Sender<HostChange>,
    pub job_changes: broadcast::Sender<JobDoc>,
    /// D38: comments, saved views, subscriptions, approvals.
    pub collab: crate::collab::CollabStore,
    /// D39: the settings document, for sign-in rules.
    settings: RwLock<regencylib::model::SettingsDoc>,
    /// D45: host id → pause (from `regency_schedules`).
    pauses: RwLock<HashMap<String, HostPause>>,
}

fn parse<T: serde::de::DeserializeOwned>(change: &Change) -> Option<T> {
    let doc = change.doc.as_ref()?;
    serde_json::from_value(doc.clone())
        .map_err(|e| warn!(doc_id = %change.id, error = %e, "unreadable document ignored"))
        .ok()
}

impl View {
    /// Every known instance (D21).
    pub fn instances(&self) -> Vec<regencylib::central::InstanceStatus> {
        self.instances
            .read()
            .expect("instances")
            .values()
            .cloned()
            .collect()
    }

    pub fn new(couch: Couch, bootstrap_admin: String) -> Arc<Self> {
        Arc::new(Self {
            couch,
            hosts: RwLock::default(),
            source_heads: RwLock::default(),
            catalog: RwLock::default(),
            catalog_version: AtomicU64::new(0),
            users: RwLock::default(),
            scim_groups: RwLock::default(),
            profiles: RwLock::default(),
            sessions: RwLock::default(),
            policies: RwLock::default(),
            instances: RwLock::default(),
            authorizer: RwLock::new(Authorizer::new(&[], Some(bootstrap_admin.clone()))),
            bootstrap_admin,
            host_changes: broadcast::channel(4096).0,
            job_changes: broadcast::channel(16384).0,
            collab: Default::default(),
            settings: RwLock::default(),
            pauses: RwLock::default(),
        })
    }

    pub fn spawn(self: &Arc<Self>, health: &Health, cancel: &CancellationToken) {
        for (db, check) in [
            (DB_STATE, "hosts"),
            (DB_CATALOG, "catalog"),
            (DB_USERS, "users"),
            (DB_POLICIES, "policies"),
            (DB_COLLAB, "collab"),
            (DB_SETTINGS, "settings"),
            (DB_ORDERS, "pauses"),
        ] {
            health.register(check);
            let (view, health, cancel) = (self.clone(), health.clone(), cancel.clone());
            tokio::spawn(async move {
                let couch = view.couch.clone();
                follow(
                    &couch,
                    db,
                    Since::Start,
                    &cancel,
                    |change| view.apply(db, change),
                    || {
                        view.batch_applied(db);
                        health.ready(check)
                    },
                )
                .await;
            });
        }
        // D58: collected state keys go stale with time, not with a change
        let (view, stop) = (self.clone(), cancel.clone());
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = tick.tick() => view.refresh_collected(),
                }
            }
        });
        // jobs: current and previous month, re-evaluated every minute
        let (view, cancel) = (self.clone(), cancel.clone());
        tokio::spawn(async move {
            let mut followed: HashMap<String, CancellationToken> = HashMap::new();
            loop {
                let now = Utc::now();
                let wanted: HashSet<String> = [month_offset(now, 0), month_offset(now, -1)]
                    .iter()
                    .map(|m| jobs_db(m))
                    .collect();
                followed.retain(|db, token| {
                    let keep = wanted.contains(db);
                    if !keep {
                        token.cancel();
                    }
                    keep
                });
                for db in wanted {
                    if followed.contains_key(&db) {
                        continue;
                    }
                    let token = cancel.child_token();
                    followed.insert(db.clone(), token.clone());
                    let view = view.clone();
                    tokio::spawn(async move {
                        info!(db, "following jobs");
                        let couch = view.couch.clone();
                        follow(
                            &couch,
                            &db,
                            Since::Now,
                            &token,
                            |change| {
                                if !change.deleted
                                    && change.id.starts_with("job:")
                                    && let Some(job) = parse::<JobDoc>(&change)
                                {
                                    let _ = view.job_changes.send(job);
                                }
                            },
                            || {},
                        )
                        .await;
                    });
                }
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
            }
        });
    }

    fn apply(&self, db: &str, change: Change) {
        if change.id.starts_with("_design/") {
            return;
        }
        match db {
            DB_STATE if change.id.starts_with("instance:") => {
                let mut instances = self.instances.write().expect("instances");
                if change.deleted {
                    instances.remove(&change.id);
                } else if let Some(doc) = parse::<regencylib::central::InstanceDoc>(&change) {
                    instances.insert(change.id.clone(), doc.status);
                }
            }
            DB_STATE if change.id.starts_with("source_head:") => {
                let mut heads = self.source_heads.write().expect("source heads");
                if change.deleted {
                    heads.remove(&change.id);
                } else if let Some(doc) = parse::<SourceHeadDoc>(&change) {
                    heads.insert(change.id.clone(), doc);
                }
            }
            DB_STATE => {
                let Some(host_id) = change.id.strip_prefix("host:") else {
                    return;
                };
                if change.deleted {
                    self.hosts.write().expect("hosts").remove(host_id);
                    let _ = self
                        .host_changes
                        .send(HostChange::Removed(host_id.to_string()));
                } else if let Some(doc) = parse::<HostDoc>(&change) {
                    self.hosts
                        .write()
                        .expect("hosts")
                        .insert(host_id.to_string(), doc.clone());
                    let _ = self.host_changes.send(HostChange::Upsert(Box::new(doc)));
                }
            }
            DB_CATALOG => {
                let mut catalog = self.catalog.write().expect("catalog");
                catalog.items.remove(&change.id);
                if !change.deleted
                    && let Some(item) = parse::<CatalogItem>(&change)
                {
                    catalog.items.insert(change.id.clone(), item);
                }
                // derived fields: once per `_changes` batch (batch_applied),
                // not per change (quadratic on a large catalog's catch-up)
                catalog.dirty = true;
            }
            DB_USERS => {
                if change.id.starts_with("session:") {
                    let mut sessions = self.sessions.write().expect("sessions");
                    sessions.remove(&change.id);
                    if !change.deleted
                        && let Some(session) = parse::<regencylib::model::SessionDoc>(&change)
                    {
                        sessions.insert(change.id.clone(), session);
                    }
                    return;
                }
                if let Some(id) = change.id.strip_prefix("scim_group:") {
                    let mut groups = self.scim_groups.write().expect("scim groups");
                    groups.remove(id);
                    if !change.deleted
                        && let Some(group) = parse::<regencylib::model::ScimGroupDoc>(&change)
                    {
                        groups.insert(id.to_string(), group);
                    }
                    return;
                }
                if let Some(principal) = change.id.strip_prefix("profile:") {
                    let mut profiles = self.profiles.write().expect("profiles");
                    profiles.remove(principal);
                    if !change.deleted
                        && let Some(profile) = parse::<ProfileDoc>(&change)
                    {
                        profiles.insert(principal.to_string(), profile.preferences);
                    }
                    return;
                }
                let Some(name) = change.id.strip_prefix("user:") else {
                    return;
                };
                let mut users = self.users.write().expect("users");
                users.remove(name);
                if !change.deleted
                    && let Some(user) = parse::<UserDoc>(&change)
                {
                    users.insert(name.to_string(), user);
                }
            }
            DB_COLLAB => self.collab.apply(&change),
            DB_SETTINGS => {
                if change.id != regencylib::model::SETTINGS_DOC_ID {
                    return;
                }
                let settings = if change.deleted {
                    Default::default()
                } else {
                    match parse(&change) {
                        Some(settings) => settings,
                        None => return,
                    }
                };
                *self.settings.write().expect("settings") = settings;
            }
            DB_ORDERS => {
                let Some(host_id) = change.id.strip_prefix("pause:") else {
                    return;
                };
                {
                    let mut pauses = self.pauses.write().expect("pauses");
                    pauses.remove(host_id);
                    if !change.deleted
                        && let Some(pause) = parse::<HostPause>(&change)
                    {
                        pauses.insert(host_id.to_string(), pause);
                    }
                }
                // live views show the pause with the host's summary
                let doc = self.hosts.read().expect("hosts").get(host_id).cloned();
                if let Some(doc) = doc {
                    let _ = self.host_changes.send(HostChange::Upsert(Box::new(doc)));
                }
            }
            DB_POLICIES => {
                let mut policies = self.policies.write().expect("policies");
                policies.remove(&change.id);
                if !change.deleted
                    && let Some(policy) = parse::<PolicyDoc>(&change)
                {
                    policies.insert(change.id.clone(), policy);
                }
                let docs: Vec<PolicyDoc> = policies.values().cloned().collect();
                *self.authorizer.write().expect("authorizer") =
                    Authorizer::new(&docs, Some(self.bootstrap_admin.clone()));
            }
            _ => {}
        }
    }

    /// D58: merges collected labels again when the catalog has some (their
    /// state keys read `stale` once their source is not read any more).
    fn refresh_collected(&self) {
        {
            let mut catalog = self.catalog.write().expect("catalog");
            if !catalog
                .items
                .values()
                .any(|i| matches!(i.body, CatalogBody::CollectorStatus(_)))
            {
                return;
            }
            catalog.dirty = true;
        }
        self.batch_applied(DB_CATALOG);
    }

    /// After a batch of changes of `db`: rebuild what derives from it.
    fn batch_applied(&self, db: &str) {
        if db != DB_CATALOG {
            return;
        }
        let mut catalog = self.catalog.write().expect("catalog");
        if !catalog.dirty {
            return;
        }
        catalog.dirty = false;
        // D58: with the labels workload managers give them, as of now
        catalog.hostdefs =
            regencylib::wlm::hostdefs(catalog.items.values(), chrono::Utc::now().timestamp());
        catalog.assignment_defs = catalog
            .items
            .values()
            .filter_map(|i| match &i.body {
                CatalogBody::Assignment(d) => Some(d.clone()),
                _ => None,
            })
            .collect();
        catalog.conflicting = conflicting_hosts(&catalog.hostdefs).into_iter().collect();
        // D26: a host's labels, own and built-in
        let mut defs_of: HashMap<&str, Vec<&HostDef>> = HashMap::new();
        for def in &catalog.hostdefs {
            defs_of.entry(def.host_id.as_str()).or_default().push(def);
        }
        let by_host = defs_of
            .into_iter()
            .map(|(host_id, defs)| {
                let own: std::collections::BTreeMap<String, String> =
                    defs.iter().flat_map(|d| d.labels.clone()).collect();
                let labels = regencylib::selector::host_labels(host_id, &defs);
                (host_id.to_string(), (own, labels))
            })
            .collect();
        catalog.by_host = by_host;
        catalog.assignments = Assignments::from_catalog(catalog.items.values());
        self.catalog_version.fetch_add(1, Ordering::Relaxed);
    }

    pub fn authorizer(&self) -> Authorizer {
        self.authorizer.read().expect("authorizer").clone()
    }

    /// D39: one key of the settings document.
    pub fn setting(&self, key: &str) -> Option<serde_json::Value> {
        self.settings
            .read()
            .expect("settings")
            .values
            .get(key)
            .cloned()
    }

    /// D39: sign-in rules of the settings document.
    /// D66
    pub fn runbook_files_max_bytes(&self) -> u64 {
        self.settings
            .read()
            .expect("settings")
            .runbook_files_max_bytes()
    }

    pub fn identity(&self) -> regencylib::identity::IdentitySettings {
        regencylib::identity::IdentitySettings::from_doc(&self.settings.read().expect("settings"))
    }

    /// D44
    pub fn require_ticket(&self) -> bool {
        self.settings.read().expect("settings").require_ticket()
    }

    /// D60
    pub fn session_revoked(&self, principal: &str, id: &str) -> bool {
        self.sessions
            .read()
            .expect("sessions")
            .get(&regencylib::model::session_doc_id(principal, id))
            .is_some_and(|s| s.revoked_at.is_some())
    }

    /// D60: the principal's sessions still open, newest first.
    pub fn sessions_of(&self, principal: &str, now: i64) -> Vec<regencylib::model::SessionDoc> {
        let after = Principal::parse(principal)
            .and_then(|p| self.user(&p.name))
            .and_then(|u| u.sessions_after)
            .unwrap_or(0);
        let mut open: Vec<_> = self
            .sessions
            .read()
            .expect("sessions")
            .values()
            .filter(|s| {
                s.principal == principal
                    && s.revoked_at.is_none()
                    && s.expires_at > now
                    && s.created_at >= after
            })
            .cloned()
            .collect();
        open.sort_by_key(|s| std::cmp::Reverse(s.created_at));
        open
    }

    pub fn user(&self, name: &str) -> Option<UserDoc> {
        self.users.read().expect("users").get(name).cloned()
    }

    pub fn preferences(&self, principal: &str) -> Preferences {
        self.profiles
            .read()
            .expect("profiles")
            .get(principal)
            .cloned()
            .unwrap_or_default()
    }

    pub fn scim_groups(&self) -> Vec<regencylib::model::ScimGroupDoc> {
        let mut groups: Vec<_> = self
            .scim_groups
            .read()
            .expect("scim groups")
            .values()
            .cloned()
            .collect();
        groups.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        groups
    }

    pub fn scim_group(&self, id: &str) -> Option<regencylib::model::ScimGroupDoc> {
        self.scim_groups
            .read()
            .expect("scim groups")
            .get(id)
            .cloned()
    }

    pub fn user_by_scim_id(&self, id: &str) -> Option<UserDoc> {
        self.users
            .read()
            .expect("users")
            .values()
            .find(|u| u.scim.as_ref().is_some_and(|link| link.id == id))
            .cloned()
    }

    /// D53: names of the SCIM groups `user` is a member of.
    pub fn scim_group_names(&self, user: &UserDoc) -> Vec<String> {
        let Some(link) = &user.scim else {
            return Vec::new();
        };
        self.scim_groups
            .read()
            .expect("scim groups")
            .values()
            .filter(|g| g.members.contains(&link.id))
            .map(|g| g.display_name.clone())
            .collect()
    }

    pub fn users(&self) -> Vec<UserDoc> {
        self.users
            .read()
            .expect("users")
            .values()
            .cloned()
            .collect()
    }

    pub fn policies(&self) -> Vec<PolicyDoc> {
        self.policies
            .read()
            .expect("policies")
            .values()
            .cloned()
            .collect()
    }

    pub fn hosts(&self) -> Vec<HostDoc> {
        self.hosts
            .read()
            .expect("hosts")
            .values()
            .cloned()
            .collect()
    }

    pub fn catalog_items(&self) -> Vec<(String, CatalogItem)> {
        self.catalog
            .read()
            .expect("catalog")
            .items
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    pub fn catalog_item(&self, doc_id: &str) -> Option<CatalogItem> {
        self.catalog
            .read()
            .expect("catalog")
            .items
            .get(doc_id)
            .cloned()
    }

    pub fn hostdefs(&self) -> (Vec<HostDef>, Vec<AssignmentDef>) {
        let catalog = self.catalog.read().expect("catalog");
        (catalog.hostdefs.clone(), catalog.assignment_defs.clone())
    }

    /// The labels and sources of the host definitions that have more than
    /// their own (Ansible groups, D48; workload managers, D58), by doc id:
    /// `{"labels": {…}, "sources": […]}`, for clients matching selectors.
    pub fn computed_labels(&self) -> HashMap<String, serde_json::Value> {
        self.catalog
            .read()
            .expect("catalog")
            .hostdefs
            .iter()
            .filter(|def| {
                !def.collected_sources.is_empty()
                    || def.labels.contains_key(regencylib::labels::GROUP)
            })
            .map(|def| {
                (
                    format!("hostdef:{}:{}", def.source_id, def.host_id),
                    serde_json::json!({
                        "labels": def.labels,
                        "sources": def.collected_sources,
                    }),
                )
            })
            .collect()
    }

    /// D51: agent-based hosts (their host docs' agent part and channel).
    pub fn agents(&self) -> std::collections::BTreeMap<String, regencylib::selector::AgentHost> {
        self.hosts
            .read()
            .expect("hosts")
            .values()
            .filter_map(|host| {
                Some((
                    host.host_id.clone(),
                    regencylib::selector::AgentHost {
                        report: host.agent.clone()?,
                        channel: host.channel.clone(),
                    },
                ))
            })
            .collect()
    }

    pub fn catalog_version(&self) -> u64 {
        self.catalog_version.load(Ordering::Relaxed)
    }

    /// Labels, conflict flag and effective desired state (every assignment
    /// selecting it, D29) of a host, from the catalog (D11, D23).
    /// D45: the host's pause, if it holds now.
    pub fn pause_of(&self, host_id: &str) -> Option<HostPause> {
        self.pauses
            .read()
            .expect("pauses")
            .get(host_id)
            .filter(|pause| pause.is_active(Utc::now()))
            .cloned()
    }

    /// D45: every pause holding now.
    pub fn pauses(&self) -> Vec<HostPause> {
        let now = Utc::now();
        self.pauses
            .read()
            .expect("pauses")
            .values()
            .filter(|pause| pause.is_active(now))
            .cloned()
            .collect()
    }

    pub fn host_meta(&self, host_id: &str) -> crate::convert::HostMeta {
        let report = self
            .hosts
            .read()
            .expect("hosts")
            .get(host_id)
            .and_then(|h| h.agent.clone());
        let catalog = self.catalog.read().expect("catalog");
        let (labels, all_labels) = match &report {
            // D28: the agent's labels join the definitions' (which win)
            Some(report) => Self::agent_labels(&catalog, host_id, report),
            None => catalog.by_host.get(host_id).cloned().unwrap_or_else(|| {
                (
                    Default::default(),
                    regencylib::labels::HostLabels::new(
                        host_id,
                        std::iter::empty::<&str>(),
                        regent_sdk::engine::EngineKind::Embedded.as_str(),
                        &Default::default(),
                    ),
                )
            }),
        };
        let effective = catalog.assignments.effective(&all_labels);
        let incompatible = catalog.assignments.incompatible(&all_labels);
        let engine = all_labels.engine().to_string();
        let revisions = effective
            .assignments()
            .into_iter()
            .map(|a| {
                let revision = catalog.assignments.revision_of(&a);
                (a, revision)
            })
            .collect();
        let agent = report.as_ref().map(|report| {
            let head = self
                .source_heads
                .read()
                .expect("source heads")
                .values()
                .find(|h| h.serves(&report.repo, &report.branch))
                .cloned();
            let repo_status = match &head {
                None => "unknown",
                Some(h) if !report.revision.is_empty() && h.revision == report.revision => {
                    "up_to_date"
                }
                Some(_) => "behind",
            };
            // D33: embedded states only; D51: an agent taking its state from
            // regency (no repository) applies it per assignment, no drift
            let from_git = !report.repo.is_empty();
            let drift = match (&effective, &report.desired_state) {
                (
                    regencylib::assignment::Effective::Ready {
                        layers: _,
                        state: regencylib::assignment::EffectiveState::Embedded(composition),
                        revision: _,
                    },
                    Some(applied),
                ) if from_git => regencylib::assignment::drift(&composition.state, applied),
                _ => None,
            };
            crate::convert::AgentMeta {
                repo_status,
                repo_head: head
                    .as_ref()
                    .map(|h| h.revision.clone())
                    .unwrap_or_default(),
                repo_source: head.map(|h| h.source_id).unwrap_or_default(),
                drift,
            }
        });
        crate::convert::HostMeta {
            labels: labels.into_iter().collect(),
            conflicting: catalog.conflicting.contains(host_id),
            effective,
            revisions,
            agent,
            engine,
            incompatible,
            pause: self.pause_of(host_id),
        }
    }

    fn agent_labels(
        catalog: &Catalog,
        host_id: &str,
        report: &regencylib::model::AgentReport,
    ) -> (
        std::collections::BTreeMap<String, String>,
        regencylib::labels::HostLabels,
    ) {
        let defs: Vec<&HostDef> = catalog
            .hostdefs
            .iter()
            .filter(|d| d.host_id == host_id)
            .collect();
        regencylib::selector::agent_labels(host_id, &defs, report)
    }

    /// Cedar resource of a host (D12), the assignments selecting it
    /// computed from its definitions' and agent's labels (D28, D29).
    pub fn host_resource(&self, host_id: &str) -> regencylib::policy::Resource {
        let meta = self.host_meta(host_id);
        let catalog = self.catalog.read().expect("catalog");
        let mut sources: std::collections::BTreeSet<String> = catalog
            .hostdefs
            .iter()
            .filter(|d| d.host_id == host_id)
            .map(|d| d.source_id.clone())
            .collect();
        if let Some(report) = self
            .hosts
            .read()
            .expect("hosts")
            .get(host_id)
            .and_then(|h| h.agent.as_ref())
        {
            sources.insert(report.agent.clone());
        }
        regencylib::policy::Resource::Host {
            id: host_id.to_string(),
            assignments: meta.effective.assignments(),
            sources: sources.into_iter().collect(),
        }
    }

    /// Assignments and desired states of the catalog (D23).
    pub fn assignments(&self) -> Assignments {
        self.catalog.read().expect("catalog").assignments.clone()
    }

    /// Host ids a selector designates (empty selector: `None` = all).
    pub fn selected(&self, selector: &HostSelector) -> Option<HashSet<String>> {
        if selector.is_empty() {
            return None;
        }
        let catalog = self.catalog.read().expect("catalog");
        let resolution = resolve(
            selector,
            &catalog.hostdefs,
            &catalog.assignment_defs,
            &DefaultPools::default(),
            None,
        );
        let mut ids: HashSet<String> = selector.hosts.iter().cloned().collect();
        ids.extend(resolution.targets.into_iter().map(|t| t.host_id));
        ids.extend(resolution.conflicting);
        // D28: agent-based hosts, by their agent's labels
        for host in self.hosts.read().expect("hosts").values() {
            let Some(report) = &host.agent else { continue };
            let (_, labels) = Self::agent_labels(&catalog, &host.host_id, report);
            let assignments =
                regencylib::selector::assignments_of(&labels, &catalog.assignment_defs);
            if selector.matches(&host.host_id, &assignments, &labels) {
                ids.insert(host.host_id.clone());
            }
        }
        Some(ids)
    }
}
