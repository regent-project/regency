//! D59: rollouts in waves. The scheduler that receives a run (or fires a
//! schedule) with a wave plan records the rollout; the leader of the shard
//! of its origin (D3) then drives it wave by wave from its jobs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use regencylib::couch::Couch;
use regencylib::hashing::bucket;
use regencylib::messages::{Command, RunCommand};
use regencylib::model::{JobDoc, Schedule, jobs_db, month_offset};
use regencylib::policy::{FREEZE_BYPASS, Principal, Resource};
use regencylib::recurrence::Slot;
use regencylib::rollout::{
    self, Next, RolloutBody, RolloutDoc, RolloutEvent, RolloutState, WavePlan, WaveRecord,
};
use regencylib::selector::{ResolvedHost, resolve_with_agents};
use regencylib::shard::Watchdog;
use regencylib::topology::EX_LIFECYCLE;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, info, info_span, warn};

use crate::commands::{RunError, expand_run};
use crate::dispatch::Dispatcher;
use crate::schedules::{Firing, Skips, fire, schedule_targets};
use crate::state::State;

/// Rollouts known to this process (read from CouchDB, or started here and
/// not recorded yet).
pub type Active = Arc<Mutex<HashMap<String, RolloutDoc>>>;

const ROUND: Duration = Duration::from_secs(5);
/// Events published here are replayed on the stored doc until it shows
/// them (recorder lag).
const PENDING_FOR: chrono::TimeDelta = chrono::TimeDelta::minutes(10);

async fn publish(dispatcher: &Dispatcher, event: &RolloutEvent) -> Result<(), String> {
    dispatcher
        .publisher
        .publish_json(EX_LIFECYCLE, rollout::ROUTING_KEY, &event.to_bytes())
        .await
        .map_err(|e| e.to_string())
}

fn ordered(plan: &WavePlan, targets: &[ResolvedHost]) -> Vec<String> {
    plan.order(targets.iter().map(|t| {
        (
            t.host_id.clone(),
            plan.first
                .as_ref()
                .is_some_and(|first| first.matches(&t.labels)),
        )
    }))
}

#[allow(clippy::too_many_arguments)]
fn new_doc(
    rollout_id: String,
    origin: String,
    author: String,
    author_groups: BTreeSet<String>,
    created_at: DateTime<Utc>,
    plan: WavePlan,
    hosts: Vec<String>,
    body: RolloutBody,
) -> RolloutDoc {
    let (state, reason) = if hosts.is_empty() {
        (RolloutState::Completed, "no host selected".to_string())
    } else {
        (RolloutState::Running, String::new())
    };
    RolloutDoc {
        kind: "rollout".to_string(),
        job_prefix: format!("job:{}:", job_key_root(&body)),
        rollout_id,
        origin,
        author,
        author_groups,
        created_at,
        plan,
        hosts,
        body,
        state,
        reason,
        waves: Vec::new(),
        paused_until: None,
        controls: Vec::new(),
        updated_at: None,
    }
}

/// The task keys of a rollout's jobs all start with this.
fn job_key_root(body: &RolloutBody) -> String {
    match body {
        RolloutBody::Run {
            command_id,
            issued_at: _,
            run: _,
        } => format!("run:{command_id}"),
        RolloutBody::Schedule {
            schedule_id,
            rev,
            slot,
            revision,
        } => match (rev, slot, revision) {
            (Some(rev), Some(slot), _) => format!("rec:{schedule_id}:{rev}:{slot}"),
            (_, _, revision) => format!("chg:{schedule_id}:{}", revision.as_deref().unwrap_or("")),
        },
    }
}

async fn record_start(
    dispatcher: &Dispatcher,
    rollouts: &Active,
    doc: RolloutDoc,
) -> Result<(), String> {
    info!(
        rollout_id = %doc.rollout_id,
        hosts = doc.hosts.len(),
        waves = doc.planned_waves().len(),
        state = doc.state.as_str(),
        "rollout started"
    );
    publish(dispatcher, &RolloutEvent::Started(Box::new(doc.clone()))).await?;
    rollouts
        .lock()
        .expect("rollouts lock")
        .insert(doc.rollout_id.clone(), doc);
    Ok(())
}

/// A run command with a wave plan: record its rollout (hosts fixed now).
pub async fn start_run(
    state: &State,
    dispatcher: &Dispatcher,
    rollouts: &Active,
    command: &Command,
    run: &RunCommand,
    plan: &WavePlan,
) -> Result<(), String> {
    if rollouts
        .lock()
        .expect("rollouts lock")
        .contains_key(&command.command_id)
    {
        return Ok(());
    }
    let (hostdefs, assignments) = state.hosts();
    let resolution = resolve_with_agents(
        &run.selector,
        &hostdefs,
        &state.agents(),
        &assignments,
        &dispatcher.pools,
        run.pool.as_deref(),
    );
    let hosts = ordered(plan, &resolution.targets);
    let doc = new_doc(
        command.command_id.clone(),
        command.command_id.clone(),
        command.issued_by.clone(),
        run.author_groups.iter().cloned().collect(),
        command.issued_at,
        plan.clone(),
        hosts,
        RolloutBody::Run {
            command_id: command.command_id.clone(),
            issued_at: command.issued_at,
            run: run.clone(),
        },
    );
    record_start(dispatcher, rollouts, doc).await
}

/// A fire time of a schedule with a wave plan. A rollout of the same
/// schedule still going makes this one stop at once (never two at a time).
pub async fn start_schedule(
    state: &State,
    dispatcher: &Dispatcher,
    rollouts: &Active,
    schedule: &Schedule,
    firing: Firing<'_>,
    skips: &Skips,
) -> Result<(), String> {
    let Some(plan) = &schedule.waves else {
        return Ok(());
    };
    let (body, created_at) = match firing {
        Firing::Slot { rev, slot } => (
            RolloutBody::Schedule {
                schedule_id: schedule.schedule_id.clone(),
                rev: Some(rev.to_string()),
                slot: Some(slot.number),
                revision: None,
            },
            slot.start,
        ),
        Firing::Change {
            revision,
            created_at,
        } => (
            RolloutBody::Schedule {
                schedule_id: schedule.schedule_id.clone(),
                rev: None,
                slot: None,
                revision: Some(revision.to_string()),
            },
            created_at.unwrap_or_else(Utc::now),
        ),
    };
    let rollout_id = job_key_root(&body);
    let previous = {
        let known = rollouts.lock().expect("rollouts lock");
        if known.contains_key(&rollout_id) {
            return Ok(());
        }
        known
            .values()
            .find(|doc| doc.origin == schedule.schedule_id && doc.state.active())
            .map(|doc| doc.rollout_id.clone())
    };
    let targets = schedule_targets(state, dispatcher, schedule, skips).unwrap_or_default();
    let mut doc = new_doc(
        rollout_id,
        schedule.schedule_id.clone(),
        schedule.author.clone(),
        schedule.author_groups.iter().cloned().collect(),
        created_at,
        plan.clone(),
        ordered(plan, &targets),
        body,
    );
    if let Some(previous) = previous {
        skips.skip("rollout_running");
        doc.state = RolloutState::Stopped;
        doc.reason = format!("skipped: rollout {previous} of this schedule is still going");
    }
    record_start(dispatcher, rollouts, doc).await
}

/// Drive the rollouts whose origin is in an owned shard, until `cancel`.
#[allow(clippy::too_many_arguments)]
pub async fn drive(
    state: State,
    dispatcher: Arc<Dispatcher>,
    couch: Couch,
    owned: watch::Receiver<BTreeSet<u32>>,
    shards: u32,
    rollouts: Active,
    watchdog: Watchdog,
    skips: Arc<Skips>,
    cancel: CancellationToken,
) {
    let mut driver = Driver {
        pending: HashMap::new(),
        dispatched: HashSet::new(),
    };
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(ROUND) => {}
        }
        let owned_now = owned.borrow().clone();
        if owned_now.is_empty() {
            driver.dispatched.clear();
            continue;
        }
        let now = Utc::now();
        let stored = match read_rollouts(&couch, now).await {
            Ok(stored) => stored,
            Err(e) => {
                warn!(error = %e, "rollouts not read, retried next round");
                continue;
            }
        };
        let docs = {
            let mut known = rollouts.lock().expect("rollouts lock");
            // started here, not recorded yet
            let unrecorded: Vec<RolloutDoc> = known
                .values()
                .filter(|doc| {
                    !stored.contains_key(&doc.rollout_id) && now - doc.created_at < PENDING_FOR
                })
                .cloned()
                .collect();
            *known = stored;
            for doc in unrecorded {
                known.entry(doc.rollout_id.clone()).or_insert(doc);
            }
            known.clone()
        };
        driver.pending.retain(|id, events| {
            events.retain(|(at, _)| now - *at < PENDING_FOR);
            !events.is_empty() && docs.contains_key(id)
        });
        for (id, mut doc) in docs {
            if !owned_now.contains(&bucket(&doc.origin, shards)) {
                continue;
            }
            driver.replay(&mut doc);
            if !doc.state.active() {
                continue;
            }
            let span = info_span!("rollout", rollout_id = %id);
            let result = driver
                .step(&state, &dispatcher, &couch, &skips, &watchdog, &doc, now)
                .instrument(span)
                .await;
            if let Err(e) = result {
                warn!(rollout_id = %id, error = %e, "rollout step failed, retried next round");
            }
            watchdog.tick();
        }
    }
}

async fn read_rollouts(
    couch: &Couch,
    now: DateTime<Utc>,
) -> Result<HashMap<String, RolloutDoc>, String> {
    let mut docs = HashMap::new();
    for offset in [-1, 0] {
        let db = jobs_db(&month_offset(now, offset));
        let stored = couch
            .all_docs_prefix::<RolloutDoc>(&db, "rollout:")
            .await
            .map_err(|e| e.to_string())?;
        for stored in stored {
            let mut doc = stored.doc;
            doc.updated_at = doc.updated_at.or(Some(doc.created_at));
            docs.insert(doc.rollout_id.clone(), doc);
        }
    }
    Ok(docs)
}

struct Driver {
    /// rollout id → events published here, with when
    pending: HashMap<String, Vec<(DateTime<Utc>, RolloutEvent)>>,
    /// (rollout id, wave index) whose tasks this process published
    dispatched: HashSet<(String, usize)>,
}

impl Driver {
    /// Apply the events the recorder has not written yet.
    fn replay(&mut self, doc: &mut RolloutDoc) {
        let written = doc.updated_at;
        if let Some(events) = self.pending.get_mut(&doc.rollout_id) {
            events.retain(|(at, _)| written.is_none_or(|written| *at > written));
            for (_, event) in events.iter() {
                doc.apply(event);
            }
        }
    }

    async fn emit(
        &mut self,
        dispatcher: &Dispatcher,
        doc: &RolloutDoc,
        event: RolloutEvent,
    ) -> Result<(), String> {
        publish(dispatcher, &event).await?;
        self.pending
            .entry(doc.rollout_id.clone())
            .or_default()
            .push((Utc::now(), event));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn step(
        &mut self,
        state: &State,
        dispatcher: &Dispatcher,
        couch: &Couch,
        skips: &Skips,
        watchdog: &Watchdog,
        doc: &RolloutDoc,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        let jobs = read_jobs(couch, doc).await?;
        // a wave started by a former owner (or before a restart): publish
        // its tasks again, same keys
        if let Some((index, wave)) = doc.waves.iter().enumerate().next_back()
            && wave.counts.is_none()
            && !self.dispatched.contains(&(doc.rollout_id.clone(), index))
        {
            let hosts: BTreeSet<String> = wave
                .hosts
                .iter()
                .filter(|h| !wave.skipped.contains_key(*h))
                .cloned()
                .collect();
            dispatch_wave(state, dispatcher, skips, watchdog, doc, &hosts).await?;
            self.dispatched.insert((doc.rollout_id.clone(), index));
        }
        let frozen = frozen(state, doc, now);
        let waves = doc.waves.len();
        let decided = |state: RolloutState, reason: String, paused_until| RolloutEvent::State {
            rollout_id: doc.rollout_id.clone(),
            created_at: doc.created_at,
            waves,
            state,
            reason,
            paused_until,
        };
        match rollout::progress(doc, &jobs, now, frozen.as_deref()) {
            Next::Wait => Ok(()),
            Next::EndWave { index, counts } => {
                info!(
                    wave = index + 1,
                    ok = counts.ok,
                    failed = counts.failed,
                    skipped = counts.skipped,
                    "wave ended"
                );
                let event = RolloutEvent::WaveEnded {
                    rollout_id: doc.rollout_id.clone(),
                    created_at: doc.created_at,
                    index,
                    at: now,
                    counts,
                };
                self.emit(dispatcher, doc, event).await
            }
            Next::Stop { reason } => {
                warn!(reason, "rollout stopped");
                self.emit(
                    dispatcher,
                    doc,
                    decided(RolloutState::Stopped, reason, None),
                )
                .await
            }
            Next::Pause { until } => {
                self.emit(
                    dispatcher,
                    doc,
                    decided(RolloutState::Paused, String::new(), Some(until)),
                )
                .await
            }
            Next::WaitForContinue { reason } => {
                info!(reason, "rollout waiting");
                self.emit(
                    dispatcher,
                    doc,
                    decided(RolloutState::Waiting, reason, None),
                )
                .await
            }
            Next::Complete => {
                info!("rollout completed");
                self.emit(
                    dispatcher,
                    doc,
                    decided(RolloutState::Completed, String::new(), None),
                )
                .await
            }
            Next::StartWave { index, hosts } => {
                let skipped = still_eligible(state, dispatcher, skips, doc, &hosts);
                let run: BTreeSet<String> = hosts
                    .iter()
                    .filter(|h| !skipped.contains_key(*h))
                    .cloned()
                    .collect();
                info!(
                    wave = index + 1,
                    hosts = run.len(),
                    skipped = skipped.len(),
                    "wave starting"
                );
                let event = RolloutEvent::WaveStarted {
                    rollout_id: doc.rollout_id.clone(),
                    created_at: doc.created_at,
                    index,
                    wave: WaveRecord {
                        hosts,
                        started_at: now,
                        skipped,
                        ended_at: None,
                        counts: None,
                    },
                };
                self.emit(dispatcher, doc, event).await?;
                dispatch_wave(state, dispatcher, skips, watchdog, doc, &run).await?;
                self.dispatched.insert((doc.rollout_id.clone(), index));
                Ok(())
            }
        }
    }
}

/// The rollout's jobs, by host.
async fn read_jobs(
    couch: &Couch,
    doc: &RolloutDoc,
) -> Result<BTreeMap<String, Vec<JobDoc>>, String> {
    let db = jobs_db(&regencylib::model::month_of(doc.created_at));
    let stored = couch
        .all_docs_prefix::<JobDoc>(&db, &doc.job_prefix)
        .await
        .map_err(|e| e.to_string())?;
    let mut jobs: BTreeMap<String, Vec<JobDoc>> = BTreeMap::new();
    for stored in stored {
        jobs.entry(stored.doc.host_id.clone())
            .or_default()
            .push(stored.doc);
    }
    Ok(jobs)
}

/// A change freeze holds the next wave of a run without `freeze.bypass`
/// (schedules keep running during a freeze, D38).
fn frozen(state: &State, doc: &RolloutDoc, now: DateTime<Utc>) -> Option<String> {
    if !matches!(
        doc.body,
        RolloutBody::Run {
            command_id: _,
            issued_at: _,
            run: _
        }
    ) {
        return None;
    }
    let freeze = state.freeze(now)?;
    let bypass = author(doc).is_some_and(|author| {
        state
            .authorizer()
            .is_authorized(&author, FREEZE_BYPASS, &Resource::Settings)
    });
    (!bypass).then_some(freeze)
}

fn author(doc: &RolloutDoc) -> Option<Principal> {
    let mut author = Principal::parse(&doc.author)?;
    author.groups = doc.author_groups.iter().cloned().collect();
    Some(author)
}

/// Hosts of the next wave that will not run, with why: no longer selected,
/// or the author may no longer apply there (D12, D47).
fn still_eligible(
    state: &State,
    dispatcher: &Dispatcher,
    skips: &Skips,
    doc: &RolloutDoc,
    hosts: &[String],
) -> BTreeMap<String, String> {
    let selected: BTreeSet<String> = match &doc.body {
        RolloutBody::Run {
            command_id: _,
            issued_at: _,
            run,
        } => {
            let (hostdefs, assignments) = state.hosts();
            let resolution = resolve_with_agents(
                &run.selector,
                &hostdefs,
                &state.agents(),
                &assignments,
                &dispatcher.pools,
                run.pool.as_deref(),
            );
            let Some(author) = author(doc) else {
                return hosts
                    .iter()
                    .map(|h| (h.clone(), "unreadable author".to_string()))
                    .collect();
            };
            let authorizer = state.authorizer();
            let resources = Resource::hosts(&hostdefs, &assignments);
            let mut skipped = BTreeMap::new();
            let selected = resolution
                .targets
                .into_iter()
                .filter(|t| {
                    let resource = resources
                        .get(&t.host_id)
                        .cloned()
                        .unwrap_or_else(|| Resource::host_of(&t.host_id, [], &[]));
                    let allowed = authorizer.is_authorized(
                        &author,
                        regencylib::policy::APPLY_UNATTENDED,
                        &resource,
                    );
                    if !allowed && hosts.contains(&t.host_id) {
                        skipped.insert(t.host_id.clone(), "author no longer allowed".to_string());
                    }
                    allowed
                })
                .map(|t| t.host_id)
                .collect::<BTreeSet<_>>();
            for host in hosts {
                if !selected.contains(host) && !skipped.contains_key(host) {
                    skipped.insert(host.clone(), "no longer selected".to_string());
                }
            }
            return skipped;
        }
        RolloutBody::Schedule {
            schedule_id,
            rev: _,
            slot: _,
            revision: _,
        } => match state
            .schedules()
            .into_iter()
            .find(|(s, _)| &s.schedule_id == schedule_id)
        {
            Some((schedule, _)) => schedule_targets(state, dispatcher, &schedule, skips)
                .unwrap_or_default()
                .into_iter()
                .map(|t| t.host_id)
                .collect(),
            None => BTreeSet::new(),
        },
    };
    hosts
        .iter()
        .filter(|h| !selected.contains(*h))
        .map(|h| (h.clone(), "no longer selected".to_string()))
        .collect()
}

async fn dispatch_wave(
    state: &State,
    dispatcher: &Dispatcher,
    skips: &Skips,
    watchdog: &Watchdog,
    doc: &RolloutDoc,
    hosts: &BTreeSet<String>,
) -> Result<(), String> {
    if hosts.is_empty() {
        return Ok(());
    }
    match &doc.body {
        RolloutBody::Run {
            command_id,
            issued_at,
            run,
        } => match expand_run(state, dispatcher, command_id, *issued_at, run, Some(hosts)).await {
            Ok(_) => Ok(()),
            Err(RunError::Refused(reason)) | Err(RunError::Broker(reason)) => Err(reason),
        },
        RolloutBody::Schedule {
            schedule_id,
            rev,
            slot,
            revision,
        } => {
            let Some((schedule, _)) = state
                .schedules()
                .into_iter()
                .find(|(s, _)| &s.schedule_id == schedule_id)
            else {
                warn!(schedule_id, "wave not run: the schedule no longer exists");
                return Ok(());
            };
            let firing = match (rev, slot, revision) {
                (Some(rev), Some(number), _) => Firing::Slot {
                    rev,
                    slot: Slot {
                        number: *number,
                        start: doc.created_at,
                        end: doc.created_at,
                    },
                },
                (_, _, Some(revision)) => Firing::Change {
                    revision,
                    created_at: Some(doc.created_at),
                },
                _ => return Err("rollout of an unreadable schedule firing".to_string()),
            };
            fire(
                state,
                dispatcher,
                &schedule,
                firing,
                skips,
                watchdog,
                Some(hosts),
            )
            .await
        }
    }
}
