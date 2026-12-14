//! D51: what the agent gateway needs to send agents their desired state:
//! the catalog (assignments, desired states, host definitions), host
//! pauses (D45) and the agents' host docs (labels, channel), each followed
//! through CouchDB `_changes`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use regencylib::agent::HostStateUpdate;
use regencylib::assignment::Assignments;
use regencylib::couch::{Change, Couch, Since, follow};
use regencylib::model::{
    AgentChannel, AgentReport, CatalogItem, DB_CATALOG, DB_ORDERS, DB_STATE, HostDef, HostPause,
};
use regencylib::telemetry::Health;
use regent_sdk::engine::EngineState;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::warn;

#[derive(Default)]
struct Inner {
    catalog: HashMap<String, CatalogItem>,
    pauses: HashMap<String, HostPause>,
    agents: HashMap<String, AgentReport>,
    channels: HashMap<String, AgentChannel>,
    /// Rebuilt on the first read after a catalog change.
    cache: Option<Arc<Cached>>,
}

/// An assignment's final state and revision, or why it has none.
type FinalState = Result<(EngineState, String), String>;

/// What every host's state is computed from, built once per catalog
/// version.
struct Cached {
    assignments: Assignments,
    defs: HashMap<String, Vec<HostDef>>,
    /// Final states (the same for every host, D30).
    finals: Mutex<HashMap<String, FinalState>>,
}

pub struct Fleet {
    inner: RwLock<Inner>,
    /// Bumped on every change: watchers recompute their host's state.
    version: watch::Sender<u64>,
    catalog_loaded: AtomicBool,
    pauses_loaded: AtomicBool,
    hosts_loaded: AtomicBool,
}

impl Default for Fleet {
    fn default() -> Self {
        Self {
            inner: RwLock::default(),
            version: watch::channel(0).0,
            catalog_loaded: AtomicBool::new(false),
            pauses_loaded: AtomicBool::new(false),
            hosts_loaded: AtomicBool::new(false),
        }
    }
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

impl Fleet {
    pub fn spawn_followers(
        self: &Arc<Self>,
        couch: Couch,
        health: Health,
        cancel: CancellationToken,
    ) {
        for (db, check) in [
            (DB_CATALOG, "catalog"),
            (DB_ORDERS, "pauses"),
            (DB_STATE, "agents"),
        ] {
            health.register(check);
            let (fleet, couch, health, cancel) =
                (self.clone(), couch.clone(), health.clone(), cancel.clone());
            tokio::spawn(async move {
                follow(
                    &couch,
                    db,
                    Since::Start,
                    &cancel,
                    |change| fleet.apply(db, change),
                    || {
                        match db {
                            DB_CATALOG => &fleet.catalog_loaded,
                            DB_ORDERS => &fleet.pauses_loaded,
                            _ => &fleet.hosts_loaded,
                        }
                        .store(true, Ordering::Relaxed);
                        fleet.version.send_modify(|v| *v += 1);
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
        {
            let mut inner = self.inner.write().expect("fleet lock");
            match db {
                DB_CATALOG => {
                    inner.catalog.remove(&change.id);
                    if !change.deleted
                        && let Some(item) = parse::<CatalogItem>(&change)
                    {
                        inner.catalog.insert(change.id.clone(), item);
                    }
                    inner.cache = None;
                }
                DB_ORDERS => {
                    let Some(host_id) = change.id.strip_prefix("pause:") else {
                        return;
                    };
                    inner.pauses.remove(host_id);
                    if !change.deleted
                        && let Some(pause) = parse::<HostPause>(&change)
                    {
                        inner.pauses.insert(host_id.to_string(), pause);
                    }
                }
                _ => {
                    let Some(host_id) = change.id.strip_prefix("host:") else {
                        return;
                    };
                    let doc = change.doc.as_ref().filter(|_| !change.deleted);
                    let field = |name: &str| doc.and_then(|d| d.get(name)).cloned();
                    let agent = field("agent").and_then(|v| serde_json::from_value(v).ok());
                    let channel = field("channel").and_then(|v| serde_json::from_value(v).ok());
                    let (before_agent, before_channel) = (
                        inner.agents.get(host_id).cloned(),
                        inner.channels.get(host_id).cloned(),
                    );
                    if before_agent.as_ref().map(|a| &a.labels)
                        == agent.as_ref().map(|a: &AgentReport| &a.labels)
                        && before_agent.as_ref().map(|a| a.engine)
                            == agent.as_ref().map(|a: &AgentReport| a.engine)
                        && before_channel == channel
                    {
                        // a new report of an agent: nothing the state depends on
                        if let Some(agent) = agent {
                            inner.agents.insert(host_id.to_string(), agent);
                        }
                        return;
                    }
                    match agent {
                        Some(agent) => inner.agents.insert(host_id.to_string(), agent),
                        None => inner.agents.remove(host_id),
                    };
                    match channel {
                        Some(channel) => inner.channels.insert(host_id.to_string(), channel),
                        None => inner.channels.remove(host_id),
                    };
                }
            }
        }
        if self.loaded() {
            self.version.send_modify(|v| *v += 1);
        }
    }

    /// Every feed caught up once: before that, a host's state could miss
    /// assignments (and an agent would drop them).
    pub fn loaded(&self) -> bool {
        self.catalog_loaded.load(Ordering::Relaxed)
            && self.pauses_loaded.load(Ordering::Relaxed)
            && self.hosts_loaded.load(Ordering::Relaxed)
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.version.subscribe()
    }

    /// The engine an agent last reported (D33).
    pub fn agent_engine(&self, host_id: &str) -> Option<regent_sdk::engine::EngineKind> {
        self.inner
            .read()
            .expect("fleet lock")
            .agents
            .get(host_id)
            .map(|a| a.engine)
    }

    /// The channel recorded for `host_id` (D51), to announce a change only.
    pub fn channel(&self, host_id: &str) -> Option<AgentChannel> {
        self.inner
            .read()
            .expect("fleet lock")
            .channels
            .get(host_id)
            .cloned()
    }

    fn cached(&self) -> Arc<Cached> {
        if let Some(cache) = &self.inner.read().expect("fleet lock").cache {
            return cache.clone();
        }
        let mut inner = self.inner.write().expect("fleet lock");
        if let Some(cache) = &inner.cache {
            return cache.clone();
        }
        let mut defs: HashMap<String, Vec<HostDef>> = HashMap::new();
        // D58: with the labels workload managers give them
        for def in regencylib::wlm::hostdefs(inner.catalog.values(), chrono::Utc::now().timestamp())
        {
            defs.entry(def.host_id.clone()).or_default().push(def);
        }
        let cache = Arc::new(Cached {
            assignments: Assignments::from_catalog(inner.catalog.values()),
            defs,
            finals: Mutex::default(),
        });
        inner.cache = Some(cache.clone());
        cache
    }

    /// `host_id`'s desired state now. `live`: what the agent says of itself
    /// as it connects (its labels win over its last stored report).
    pub fn state_of(
        &self,
        host_id: &str,
        live: Option<&AgentReport>,
        run_log_max_bytes: u64,
    ) -> Result<HostStateUpdate, String> {
        let cache = self.cached();
        let (stored, pause) = {
            let inner = self.inner.read().expect("fleet lock");
            (
                inner.agents.get(host_id).cloned(),
                inner.pauses.get(host_id).cloned(),
            )
        };
        let defs: Vec<&HostDef> = cache.defs.get(host_id).into_iter().flatten().collect();
        let labels = match live.or(stored.as_ref()) {
            Some(report) => regencylib::selector::agent_labels(host_id, &defs, report).1,
            None => regencylib::selector::host_labels(host_id, &defs),
        };
        HostStateUpdate::of_with(
            &cache.assignments,
            &labels,
            pause,
            run_log_max_bytes,
            |reference| {
                cache
                    .finals
                    .lock()
                    .expect("finals lock")
                    .entry(reference.to_string())
                    .or_insert_with(|| cache.assignments.final_state(reference))
                    .clone()
            },
        )
    }
}
