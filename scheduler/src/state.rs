//! In-memory copies of what the scheduler reads (D8: schedules and host
//! pauses (D45), catalog, policies), each following its database's `_changes`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use regencylib::assignment::Assignments;
use regencylib::couch::{Change, Couch, Since, follow};
use regencylib::model::{
    AssignmentDef, CatalogBody, CatalogItem, DB_CATALOG, DB_ORDERS, DB_POLICIES, HostDef,
    HostPause, PolicyDoc, Schedule,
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
        let mut hostdefs = Vec::new();
        let mut assignments = Vec::new();
        for item in inner.catalog.values() {
            match &item.body {
                CatalogBody::Hostdef(def) => hostdefs.push(def.clone()),
                CatalogBody::Assignment(def) => assignments.push(def.clone()),
                _ => {}
            }
        }
        (hostdefs, assignments)
    }

    /// Assignments and desired states at their latest revision (D11, D23).
    pub fn assignments(&self) -> Assignments {
        Assignments::from_catalog(self.inner.read().expect("state lock").catalog.values())
    }

    pub fn authorizer(&self) -> Authorizer {
        self.authorizer.read().expect("authorizer lock").clone()
    }
}
