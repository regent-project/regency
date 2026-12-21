//! In-memory copies of what the scheduler reads (D8: schedules and host
//! pauses (D45), catalog, policies), each following its database's `_changes`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use regencylib::assignment::Assignments;
use regencylib::couch::{Change, Couch, Since, follow};
use regencylib::model::{
    AssignmentDef, CatalogBody, CatalogItem, DB_CATALOG, DB_ORDERS, DB_POLICIES, HostDef,
    HostPause, PolicyDoc, Remediations, Schedule,
};
use regencylib::policy::Authorizer;
use regencylib::telemetry::Health;
use regent_sdk::task::Mode;
use tokio_util::sync::CancellationToken;
use tracing::warn;

#[derive(Default)]
struct Inner {
    /// schedule id → (schedule, CouchDB `_rev`)
    schedules: HashMap<String, (Schedule, String)>,
    /// D45: host id → pause (also in `regency_schedules`).
    pauses: HashMap<String, HostPause>,
    catalog: HashMap<String, CatalogItem>,
    policies: HashMap<String, PolicyDoc>,
    /// D59: the change freeze in force, if any.
    freeze: Option<regencylib::collab::ChangeFreeze>,
    /// D51: agent-based hosts (host docs' agent part and channel).
    agents: std::collections::BTreeMap<String, regencylib::selector::AgentHost>,
    /// D63: host id → assignment (or `""`) → remediation failure counts.
    remediations: HashMap<String, std::collections::BTreeMap<String, Remediations>>,
}

#[derive(Clone)]
pub struct State {
    inner: Arc<RwLock<Inner>>,
    authorizer: Arc<RwLock<Authorizer>>,
    bootstrap_admin: String,
    /// The catalog feed caught up once (D50: no revision is trusted before).
    catalog_loaded: Arc<AtomicBool>,
}

fn parse<T: serde::de::DeserializeOwned>(change: &Change) -> Option<T> {
    let doc = change.doc.as_ref()?;
    match serde_json::from_value(doc.clone()) {
        Ok(value) => Some(value),
        Err(e) => {
            warn!(doc_id = %change.id, error = %e, "unreadable document ignored");
            None
        }
    }
}

impl State {
    pub fn new(bootstrap_admin: String) -> Self {
        Self {
            inner: Arc::default(),
            authorizer: Arc::new(RwLock::new(Authorizer::new(
                &[],
                Some(bootstrap_admin.clone()),
            ))),
            bootstrap_admin,
            catalog_loaded: Arc::default(),
        }
    }

    pub fn catalog_loaded(&self) -> bool {
        self.catalog_loaded.load(Ordering::Relaxed)
    }

    pub fn spawn_followers(&self, couch: &Couch, health: &Health, cancel: &CancellationToken) {
        for (db, check) in [
            (DB_ORDERS, "schedules"),
            (DB_CATALOG, "catalog"),
            (DB_POLICIES, "policies"),
            (regencylib::model::DB_SETTINGS, "settings"),
            (regencylib::model::DB_STATE, "agents"),
        ] {
            health.register(check);
            let (state, couch, health, cancel) =
                (self.clone(), couch.clone(), health.clone(), cancel.clone());
            tokio::spawn(async move {
                follow(
                    &couch,
                    db,
                    Since::Start,
                    &cancel,
                    |change| state.apply(db, change),
                    || {
                        if db == DB_CATALOG {
                            state.catalog_loaded.store(true, Ordering::Relaxed);
                        }
                        health.ready(check)
                    },
                )
                .await;
            });
        }
    }

    fn apply(&self, db: &str, change: Change) {
        if change.id.starts_with("_design/") {
            return;
        }
        let mut inner = self.inner.write().expect("state lock");
        match db {
            DB_ORDERS => {
                if let Some(host_id) = change.id.strip_prefix("pause:") {
                    inner.pauses.remove(host_id);
                    if !change.deleted
                        && let Some(pause) = parse::<HostPause>(&change)
                    {
                        inner.pauses.insert(host_id.to_string(), pause);
                    }
                    return;
                }
                let Some(schedule_id) = change.id.strip_prefix("schedule:") else {
                    return;
                };
                inner.schedules.remove(schedule_id);
                if !change.deleted
                    && let Some(schedule) = parse::<Schedule>(&change)
                {
                    let rev = change
                        .doc
                        .as_ref()
                        .and_then(|d| d["_rev"].as_str())
                        .unwrap_or_default()
                        .to_string();
                    inner
                        .schedules
                        .insert(schedule_id.to_string(), (schedule, rev));
                }
            }
            DB_CATALOG => {
                inner.catalog.remove(&change.id);
                if !change.deleted
                    && let Some(item) = parse::<CatalogItem>(&change)
                {
                    inner.catalog.insert(change.id.clone(), item);
                }
            }
            regencylib::model::DB_SETTINGS => {
                if change.id == regencylib::model::SETTINGS_DOC_ID {
                    inner.freeze = parse::<regencylib::model::SettingsDoc>(&change).and_then(|s| {
                        regencylib::collab::ChangeFreeze::from_value(
                            s.values.get(regencylib::collab::CHANGE_FREEZE_KEY),
                        )
                    });
                }
            }
            regencylib::model::DB_STATE => {
                let Some(host_id) = change.id.strip_prefix("host:") else {
                    return;
                };
                let doc = change.doc.as_ref().filter(|_| !change.deleted);
                let field = |name: &str| doc.and_then(|d| d.get(name)).cloned();
                let report = field("agent").and_then(|v| serde_json::from_value(v).ok());
                let channel = field("channel").and_then(|v| serde_json::from_value(v).ok());
                match field("remediations").and_then(|v| serde_json::from_value(v).ok()) {
                    Some(remediations) => {
                        inner.remediations.insert(host_id.to_string(), remediations);
                    }
                    None => {
                        inner.remediations.remove(host_id);
                    }
                }
                match report {
                    Some(report) => {
                        inner.agents.insert(
                            host_id.to_string(),
                            regencylib::selector::AgentHost { report, channel },
                        );
                    }
                    None => {
                        inner.agents.remove(host_id);
                    }
                }
            }
            DB_POLICIES => {
                inner.policies.remove(&change.id);
                if !change.deleted
                    && let Some(policy) = parse::<PolicyDoc>(&change)
                {
                    inner.policies.insert(change.id.clone(), policy);
                }
                let docs: Vec<PolicyDoc> = inner.policies.values().cloned().collect();
                *self.authorizer.write().expect("authorizer lock") =
                    Authorizer::new(&docs, Some(self.bootstrap_admin.clone()));
            }
            _ => {}
        }
    }

    /// D59: the reason of the change freeze in force now.
    pub fn freeze(&self, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
        self.inner
            .read()
            .expect("state lock")
            .freeze
            .as_ref()
            .filter(|f| f.active_at(now))
            .map(|f| f.reason.clone())
    }

    pub fn schedules(&self) -> Vec<(Schedule, String)> {
        self.inner
            .read()
            .expect("state lock")
            .schedules
            .values()
            .cloned()
            .collect()
    }

    /// D45: the pauses holding now, for a pausable Apply (empty otherwise).
    pub fn pauses_for(&self, mode: Mode, ignore_pause: bool) -> HashMap<String, HostPause> {
        if mode != Mode::Apply || ignore_pause {
            return HashMap::new();
        }
        let now = chrono::Utc::now();
        self.inner
            .read()
            .expect("state lock")
            .pauses
            .iter()
            .filter(|(_, pause)| pause.is_active(now))
            .map(|(host, pause)| (host.clone(), pause.clone()))
            .collect()
    }

    /// Host definitions and assignments of the whole catalog.
    pub fn hosts(&self) -> (Vec<HostDef>, Vec<AssignmentDef>) {
        let inner = self.inner.read().expect("state lock");
        // D58: with the labels workload managers give them, as of now
        let hostdefs =
            regencylib::wlm::hostdefs(inner.catalog.values(), chrono::Utc::now().timestamp());
        let mut assignments = Vec::new();
        for item in inner.catalog.values() {
            if let CatalogBody::Assignment(def) = &item.body {
                assignments.push(def.clone());
            }
        }
        (hostdefs, assignments)
    }

    /// D51: agent-based hosts.
    pub fn agents(&self) -> std::collections::BTreeMap<String, regencylib::selector::AgentHost> {
        self.inner.read().expect("state lock").agents.clone()
    }

    /// D63: every host's remediation failure counts, per assignment.
    pub fn remediations(
        &self,
    ) -> HashMap<String, std::collections::BTreeMap<String, Remediations>> {
        self.inner.read().expect("state lock").remediations.clone()
    }

    /// Assignments and desired states at their latest revision (D11, D23).
    pub fn assignments(&self) -> Assignments {
        Assignments::from_catalog(self.inner.read().expect("state lock").catalog.values())
    }

    pub fn authorizer(&self) -> Authorizer {
        self.authorizer.read().expect("authorizer lock").clone()
    }
}
