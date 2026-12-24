//! Turning resolved hosts into published tasks (D4, D9, D16), shared by
//! schedules and `run` commands.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::StreamExt;
use lapin::BasicProperties;
use regencylib::amqp::Publisher;
use regencylib::assignment::{Assignments, Effective};
use regencylib::hashing::bucket;
use regencylib::messages::{JobState, LifecycleEvent, SCHEMA_VERSION, TaskEnvelope, TaskHeader};
use regencylib::model::{HostPause, Remediations};
use regencylib::repl::{self, RawTaskEnvelope, ReplAction, ReplRequest};
use regencylib::runbooks::{RunbookVersion, Runbooks};
use regencylib::selector::{DefaultPools, ResolvedHost};
use regencylib::topology::{self, EX_LIFECYCLE, EX_TASKS, TopologyConfig};
use regencylib::validate::reject_inline_secrets;
use regent_sdk::RawOptions;
use regent_sdk::engine::{EngineKind, EngineState};
use regent_sdk::runbook::{Runbook, RunbookCall};
use regent_sdk::task::{Mode, RegentTask};
use tracing::{debug, warn};

/// Tasks of one dispatch waiting for their publisher confirm at once.
const IN_FLIGHT: usize = 64;

/// What each host runs (D23, D30).
pub enum Body<'a> {
    /// One task per assignment of the host in `scope` (all of them when
    /// `None`), each running that assignment's final state. The host's
    /// effective state must be valid (D29).
    Assignments {
        assignments: &'a Assignments,
        scope: Option<&'a BTreeSet<String>>,
    },
    /// An ad hoc raw state, the same for every host, whatever its engine
    /// (D33: allowed, history only), with the runbooks it names (D63).
    AdHoc(&'a EngineState, &'a Attached),
    /// D64: a runbook run on its own on every host (an Apply, history only).
    Runbook(&'a RunbookCall, &'a Attached),
}

/// The runbooks a task carries, and their versions (D66).
#[derive(Debug, Clone, Default)]
pub struct Attached {
    pub runbooks: Vec<Runbook>,
    pub versions: Vec<RunbookVersion>,
}

impl Attached {
    pub fn current(runbooks: Vec<Runbook>, catalog: &Runbooks) -> Self {
        Self {
            versions: catalog.versions(&runbooks),
            runbooks,
        }
    }
}

/// One task to publish: a host and what it checks.
struct Item<'a> {
    target: &'a ResolvedHost,
    /// The host's pool, or the default pool of the state's engine when the
    /// host names none (an ad hoc state of another engine, D33).
    pool: String,
    state: EngineState,
    /// (assignment, revision); `None` for an ad hoc state.
    checked: Option<(String, String)>,
    attached: Attached,
    /// D64: the runbook run on its own instead of `state`.
    call: Option<RunbookCall>,
}

/// What to build for every host.
pub struct Plan<'a> {
    pub mode: Mode,
    pub body: Body<'a>,
    /// Job creation time (D8): slot start, or the command's issue time.
    pub created_at: DateTime<Utc>,
    /// Schedule id or command id (D10).
    pub origin: &'a str,
    /// Per-message TTL (recurring tasks: until the next slot, D4).
    pub ttl: Option<Duration>,
    /// Idempotency key of a host's task for an assignment (D30).
    pub key: &'a (dyn Fn(&str, Option<&str>) -> String + Sync),
    /// Called after each published task: firing a large schedule is slow but
    /// alive, which the shard watchdog (D3) must see.
    pub progress: &'a (dyn Fn() + Sync),
    /// D45: paused hosts (empty unless the plan is a pausable Apply); their
    /// tasks are recorded as skipped instead.
    pub pauses: HashMap<String, HostPause>,
    /// D45: an Apply confirmed on paused hosts.
    pub ignore_pause: bool,
    /// D63: host id → assignment (`""`: whole state) → failure counts.
    pub remediations: HashMap<String, BTreeMap<String, Remediations>>,
}

pub struct Dispatcher {
    pub publisher: Publisher,
    /// For disposable channels: a refused declaration closes its channel,
    /// which must never be the publisher's.
    connection: Arc<lapin::Connection>,
    pub topology: TopologyConfig,
    declared: Mutex<HashSet<String>>,
    pub published: prometheus::IntCounterVec,
    /// Pools of hosts naming none, per engine (D33).
    pub pools: DefaultPools,
}

impl Dispatcher {
    pub fn new(
        publisher: Publisher,
        connection: Arc<lapin::Connection>,
        topology: TopologyConfig,
        published: prometheus::IntCounterVec,
        pools: DefaultPools,
    ) -> Self {
        Self {
            publisher,
            connection,
            topology,
            declared: Mutex::new(HashSet::new()),
            published,
            pools,
        }
    }

    fn pool_for(&self, target: &ResolvedHost, state: &EngineState) -> String {
        if target.default_pool && state.kind() != target.engine {
            self.pools.of(state.kind()).to_string()
        } else {
            target.pool.clone()
        }
    }

    /// Declare a pool's queues the first time it is used, so tasks for a pool
    /// without any runner yet wait (until their TTL) instead of being
    /// unroutable.
    async fn ensure_pool(&self, pool: &str) -> Result<(), String> {
        if self.declared.lock().expect("pools lock").contains(pool) {
            return Ok(());
        }
        // on a disposable channel: a refusal (e.g. a pool this account may
        // not use) closes it, and must not close the publisher's
        let declared = async {
            let channel = self.connection.create_channel().await?;
            topology::declare_pool(&channel, &self.topology, pool).await?;
            let _ = channel.close(200, "declared".into()).await;
            Ok::<_, regencylib::amqp::AmqpError>(())
        };
        declared
            .await
            .map_err(|e| format!("cannot declare pool {pool}: {e}"))?;
        self.declared
            .lock()
            .expect("pools lock")
            .insert(pool.to_string());
        Ok(())
    }

    fn routing_key(&self, pool: &str, job: Mode, host_id: &str) -> String {
        match job {
            Mode::Assess => topology::assess_key(pool),
            Mode::Apply => {
                let partitions = self.topology.apply_partitions;
                topology::apply_key(pool, partitions, bucket(host_id, partitions))
            }
        }
    }

    /// The tasks of the targets: one per host and assignment in scope
    /// (D30), or one per host for an ad hoc state. Hosts without a valid
    /// effective state get none (D23, D29).
    fn items<'t>(&self, targets: &'t [ResolvedHost], plan: &Plan<'_>) -> Vec<Item<'t>> {
        let mut items = Vec::new();
        let (assignments, scope) = match &plan.body {
            Body::AdHoc(state, attached) => {
                return targets
                    .iter()
                    .map(|target| Item {
                        target,
                        pool: self.pool_for(target, state),
                        state: (*state).clone(),
                        checked: None,
                        attached: (*attached).clone(),
                        call: None,
                    })
                    .collect();
            }
            Body::Runbook(call, attached) => {
                // runbooks run on any host, whatever its engine (D63)
                return targets
                    .iter()
                    .map(|target| Item {
                        target,
                        pool: target.pool.clone(),
                        state: EngineState::Embedded(regent_sdk::DesiredState::new()),
                        checked: None,
                        attached: (*attached).clone(),
                        call: Some((*call).clone()),
                    })
                    .collect();
            }
            Body::Assignments { assignments, scope } => (*assignments, *scope),
        };
        // the same for every host (D30), composed once
        let mut finals: HashMap<String, Option<(EngineState, String, Attached)>> = HashMap::new();
        for target in targets {
            // D33: assignments of another engine are never run on the host
            for assignment in assignments.incompatible(&target.labels) {
                if scope.is_none_or(|scope| scope.contains(&assignment)) {
                    debug!(host_id = %target.host_id, assignment, "skipped: assignment of another engine");
                    self.published
                        .with_label_values(&["incompatible_engine"])
                        .inc();
                }
            }
            let effective = assignments.effective(&target.labels);
            match &effective {
                Effective::Ready {
                    layers: _,
                    state: _,
                    revision: _,
                } => {}
                Effective::Unassigned => {
                    debug!(host_id = %target.host_id, "host skipped: no assignment");
                    self.published.with_label_values(&["unassigned"]).inc();
                    continue;
                }
                Effective::Invalid { layers: _, reason } => {
                    warn!(host_id = %target.host_id, reason, "host skipped: invalid assignments (D29)");
                    self.published
                        .with_label_values(&["invalid_assignments"])
                        .inc();
                    continue;
                }
            }
            for assignment in effective.assignments() {
                if scope.is_some_and(|scope| !scope.contains(&assignment)) {
                    continue;
                }
                let entry = finals.entry(assignment.clone()).or_insert_with(|| {
                    assignments
                        .final_state(&assignment)
                        .and_then(|(state, revision)| {
                            let runbooks = assignments.runbooks().for_state(&state)?;
                            let attached = Attached::current(runbooks, assignments.runbooks());
                            Ok((state, revision, attached))
                        })
                        .inspect_err(|reason| warn!(assignment, reason, "assignment skipped"))
                        .ok()
                });
                if let Some((state, revision, attached)) = entry {
                    items.push(Item {
                        target,
                        pool: self.pool_for(target, state),
                        state: state.clone(),
                        checked: Some((assignment, revision.clone())),
                        attached: attached.clone(),
                        call: None,
                    });
                }
            }
        }
        items
    }

    /// Publish the targets' tasks, then their `PENDING` (D7). Returns how many
    /// were published; stops at the first broker error (the caller retries:
    /// keys are deterministic, duplicates are harmless). Up to
    /// [`IN_FLIGHT`] tasks wait for their confirm at once: one at a time
    /// would cap a large schedule at a few dozen tasks per second.
    pub async fn dispatch(
        &self,
        targets: &[ResolvedHost],
        plan: &Plan<'_>,
    ) -> Result<usize, String> {
        let items = self.items(targets, plan);
        let pools: BTreeSet<&str> = items.iter().map(|item| item.pool.as_str()).collect();
        for pool in pools {
            self.ensure_pool(pool).await?;
        }
        let mut results =
            futures::stream::iter(items.into_iter().map(|i| self.dispatch_one(i, plan)))
                .buffer_unordered(IN_FLIGHT);
        let mut count = 0;
        while let Some(result) = results.next().await {
            if result? {
                count += 1;
                (plan.progress)();
            }
        }
        Ok(count)
    }

    /// D34: a REPL command, one task per host on its pool's REPL queue,
    /// with a short TTL (an unclaimed command expires, never runs late).
    /// Raw commands become [`RawTaskEnvelope`]s; Regent / Ansible ones ad hoc
    /// `RegentTask`s whose host lock waits are capped ([`repl::LOCK_WAIT`]).
    pub async fn dispatch_repl(
        &self,
        targets: &[ResolvedHost],
        request: &ReplRequest,
        mode: Mode,
        command_id: &str,
        created_at: DateTime<Utc>,
    ) -> Result<usize, String> {
        let state = request.engine_state();
        let pools: Vec<String> = targets
            .iter()
            .map(|target| match &state {
                Some(state) => self.pool_for(target, state),
                // raw: no engine, any runner of the host's pool
                None => target.pool.clone(),
            })
            .collect();
        for pool in pools.iter().collect::<BTreeSet<_>>() {
            self.ensure_pool(pool).await?;
        }
        let mut results = futures::stream::iter(targets.iter().zip(pools).map(|(target, pool)| {
            self.dispatch_repl_one(
                target,
                pool,
                request,
                state.as_ref(),
                mode,
                command_id,
                created_at,
            )
        }))
        .buffer_unordered(IN_FLIGHT);
        let mut count = 0;
        while let Some(result) = results.next().await {
            if result? {
                count += 1;
            }
        }
        Ok(count)
    }

    #[allow(clippy::too_many_arguments)] // one task's wiring
    async fn dispatch_repl_one(
        &self,
        target: &ResolvedHost,
        pool: String,
        request: &ReplRequest,
        state: Option<&EngineState>,
        mode: Mode,
        command_id: &str,
        created_at: DateTime<Utc>,
    ) -> Result<bool, String> {
        let info = &request.info;
        let key = repl::key(&info.session_id, command_id, &target.host_id);
        let (header, payload) = match (&request.action, state) {
            (ReplAction::Raw { line, pty }, _) => {
                // D9, again at the scheduler
                if let Err(reason) = reject_inline_secrets(&target.builder) {
                    warn!(host_id = %target.host_id, job_id = %key, reason, "REPL command not built");
                    self.published.with_label_values(&["refused"]).inc();
                    return Ok(false);
                }
                let envelope = RawTaskEnvelope {
                    header: TaskHeader {
                        schema_version: SCHEMA_VERSION,
                        sdk_version: regent_sdk::VERSION.to_string(),
                        job_id: key.clone(),
                        host_id: target.host_id.clone(),
                        mode: Mode::Apply,
                        created_at,
                        origin: info.session_id.clone(),
                        state_revision: None,
                        ad_hoc: true,
                        assignment: None,
                        engine: EngineKind::Embedded,
                        repl: Some(info.clone()),
                        runbook: None,
                        runbooks: Vec::new(),
                        ignore_pause: false,
                        route: target.route,
                    },
                    host: target.builder.clone(),
                    line: repl::line_in(line, info.cwd.as_deref()),
                    options: RawOptions {
                        pty: *pty,
                        timeout: info.timeout(),
                        interrupt_grace: repl::INTERRUPT_GRACE,
                    },
                };
                let payload = envelope.to_bytes().map_err(|e| e.to_string())?;
                (envelope.header, payload)
            }
            (_, Some(state)) => {
                let mut builder = target.builder.clone();
                builder.set_host_lock(repl::yielding_lock(builder.host_lock()));
                let task = RegentTask::from(builder, state.clone(), mode)
                    .with_idempotency_key(key.clone());
                if let Err(reason) = reject_inline_secrets(&task) {
                    warn!(host_id = %target.host_id, job_id = %key, reason, "REPL command not built");
                    self.published.with_label_values(&["refused"]).inc();
                    return Ok(false);
                }
                let envelope = TaskEnvelope::new(task, created_at, info.session_id.clone())
                    .repl(info.clone())
                    .routed(target.route);
                let payload = envelope.to_bytes().map_err(|e| e.to_string())?;
                (envelope.header, payload)
            }
            (_, None) => return Err("REPL command without a state".to_string()),
        };
        let properties = BasicProperties::default()
            .with_content_type("application/json".into())
            .with_expiration(repl::TTL.as_millis().to_string().into());
        let routing_key = topology::repl_key(&pool);
        self.publisher
            .publish(EX_TASKS, &routing_key, &payload, properties)
            .await
            .map_err(|e| e.to_string())?;
        let event = LifecycleEvent::for_task(&header, JobState::Pending);
        self.publisher
            .publish_json(
                EX_LIFECYCLE,
                &event.routing_key(),
                &event.to_bytes().map_err(|e| e.to_string())?,
            )
            .await
            .map_err(|e| e.to_string())?;
        debug!(host_id = %target.host_id, job_id = %key, pool = %pool, "REPL command published");
        self.published.with_label_values(&["repl"]).inc();
        Ok(true)
    }

    /// One task, then its `PENDING` once the task's publish is confirmed.
    /// `Ok(false)`: refused (D9).
    async fn dispatch_one(&self, item: Item<'_>, plan: &Plan<'_>) -> Result<bool, String> {
        let Item {
            target,
            pool,
            state: desired_state,
            checked,
            attached: Attached { runbooks, versions },
            call,
        } = item;
        let key = (plan.key)(&target.host_id, checked.as_ref().map(|(a, _)| a.as_str()));
        let task = match call {
            Some(call) => RegentTask::runbook(target.builder.clone(), call, runbooks),
            None => {
                let task = RegentTask::from(target.builder.clone(), desired_state, plan.mode)
                    .with_runbooks(runbooks);
                // D63: counts of earlier Applies; an ad hoc state has none
                match &checked {
                    Some((assignment, _)) if plan.mode == Mode::Apply => {
                        let history = plan
                            .remediations
                            .get(&target.host_id)
                            .and_then(|by| by.get(assignment.as_str()))
                            .map(|r| r.history.clone())
                            .unwrap_or_default();
                        task.with_remediation_history(history)
                    }
                    Some(_) | None => task,
                }
            }
        }
        .with_idempotency_key(key.clone());
        // D9, again at the scheduler
        if let Err(reason) = reject_inline_secrets(&task) {
            warn!(host_id = %target.host_id, job_id = %key, reason, "task not built");
            self.published.with_label_values(&["refused"]).inc();
            return Ok(false);
        }
        let envelope = TaskEnvelope::new(task, plan.created_at, plan.origin)
            .checking(checked)
            .with_runbook_versions(versions)
            .ignoring_pause(plan.ignore_pause)
            .routed(target.route);
        if let Some(pause) = plan.pauses.get(&target.host_id) {
            let mut event = LifecycleEvent::for_task(&envelope.header, JobState::Cancelled);
            event.details = Some(format!("skipped: {}", pause.describe()));
            self.publisher
                .publish_json(
                    EX_LIFECYCLE,
                    &event.routing_key(),
                    &event.to_bytes().map_err(|e| e.to_string())?,
                )
                .await
                .map_err(|e| e.to_string())?;
            debug!(host_id = %target.host_id, job_id = %key, "Apply skipped: host paused");
            self.published.with_label_values(&["paused"]).inc();
            return Ok(false);
        }
        let payload = envelope.to_bytes().map_err(|e| e.to_string())?;
        let mut properties =
            BasicProperties::default().with_content_type("application/json".into());
        if let Some(ttl) = plan.ttl {
            properties = properties.with_expiration(ttl.as_millis().max(1).to_string().into());
        }
        let routing_key = self.routing_key(&pool, plan.mode, &target.host_id);
        self.publisher
            .publish(EX_TASKS, &routing_key, &payload, properties)
            .await
            .map_err(|e| e.to_string())?;
        let event = LifecycleEvent::for_task(&envelope.header, JobState::Pending);
        self.publisher
            .publish_json(
                EX_LIFECYCLE,
                &event.routing_key(),
                &event.to_bytes().map_err(|e| e.to_string())?,
            )
            .await
            .map_err(|e| e.to_string())?;
        debug!(host_id = %target.host_id, job_id = %key, pool = %pool, routing_key, "task published");
        self.published.with_label_values(&["published"]).inc();
        Ok(true)
    }
}
