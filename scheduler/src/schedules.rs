//! Firing schedules of the owned shards (D3, D12, D16).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use regencylib::couch::Couch;
use regencylib::hashing::bucket;
use regencylib::messages::{change_key, change_key_prefix, recurring_key};
use regencylib::model::{Schedule, jobs_db, month_offset};
use regencylib::policy::{Principal, Resource, job_action};
use regencylib::recurrence::{Recurrence, Slot};
use regencylib::selector::{HostSelector, resolve_with_agents};
use regencylib::shard::Watchdog;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, debug, info, info_span, warn};

use crate::dispatch::{Attached, Body, Dispatcher, Plan};
use crate::state::State;

pub struct Skips(pub prometheus::IntCounterVec);

impl Skips {
    pub fn skip(&self, reason: &str) {
        self.0.with_label_values(&[reason]).inc();
    }
}

type TaskKey = dyn Fn(&str, Option<&str>) -> String + Send + Sync;

/// What a firing is: a time slot (interval, cron) or a revision (D50).
pub enum Firing<'a> {
    Slot {
        rev: &'a str,
        slot: Slot,
    },
    /// `created_at`: a rollout's own (D59), else now.
    Change {
        revision: &'a str,
        created_at: Option<DateTime<Utc>>,
    },
}

/// D50: on-change schedules, the revisions they saw and fired.
#[derive(Default)]
struct Changes {
    /// schedule id → (revision, since when it is the current one)
    seen: HashMap<String, (String, Instant)>,
    /// schedule id → revision fired (by this process or found in the jobs)
    fired: HashMap<String, String>,
}

impl Changes {
    /// The revision to fire now: settled for `settle` and not fired yet.
    fn due(&mut self, schedule_id: &str, revision: &str, settle: Duration) -> bool {
        if self.fired.get(schedule_id).is_some_and(|r| r == revision) {
            return false;
        }
        let entry = self
            .seen
            .entry(schedule_id.to_string())
            .or_insert_with(|| (revision.to_string(), Instant::now()));
        if entry.0 != revision {
            *entry = (revision.to_string(), Instant::now());
        }
        entry.1.elapsed() >= settle
    }
}

/// Whether some job of this firing exists (this month or the previous
/// one): a former shard owner, or this one before a restart, fired it.
async fn already_fired(
    couch: &Couch,
    schedule_id: &str,
    revision: &str,
    now: DateTime<Utc>,
) -> Result<bool, String> {
    let start = format!("job:{}", change_key_prefix(schedule_id, revision));
    let end = format!("{start}\u{fff0}");
    for offset in [0, -1] {
        let db = jobs_db(&month_offset(now, offset));
        let found = couch
            .all_docs_range::<serde_json::Value>(&db, &start, &end, false, 1)
            .await
            .map_err(|e| e.to_string())?;
        if !found.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Fire due slots and changed revisions until `cancel`; ticks `watchdog`
/// every round.
#[allow(clippy::too_many_arguments)]
pub async fn fire_loop(
    state: State,
    dispatcher: Arc<Dispatcher>,
    couch: Couch,
    mut owned: watch::Receiver<BTreeSet<u32>>,
    shards: u32,
    settle: Duration,
    watchdog: Watchdog,
    cancel: CancellationToken,
    skips: Arc<Skips>,
    rollouts: crate::rollouts::Active,
) {
    // schedule id → (rev, slot) already fired by this process
    let mut fired: HashMap<String, (String, i64)> = HashMap::new();
    let mut changes = Changes::default();
    loop {
        watchdog.tick();
        let now = Utc::now();
        let shards_owned = owned.borrow_and_update().clone();
        if shards_owned.is_empty() {
            // a shard taken over later fires its current slot again: same
            // keys, duplicates dropped downstream (D3)
            fired.clear();
            changes = Changes::default();
        }
        let mut assignments = None;
        for (schedule, rev) in state.schedules() {
            if !schedule.enabled
                || !owned
                    .borrow()
                    .contains(&bucket(&schedule.schedule_id, shards))
            {
                continue;
            }
            if schedule.recurrence == Recurrence::OnChange {
                if !state.catalog_loaded() {
                    continue;
                }
                let Some(revision) = assignments
                    .get_or_insert_with(|| state.assignments())
                    .revision_of(&schedule.assignment)
                else {
                    continue;
                };
                if !changes.due(&schedule.schedule_id, &revision, settle) {
                    continue;
                }
                let span =
                    info_span!("fire", schedule_id = %schedule.schedule_id, revision = %revision);
                let result = async {
                    if already_fired(&couch, &schedule.schedule_id, &revision, now).await? {
                        return Ok(());
                    }
                    let firing = Firing::Change {
                        revision: &revision,
                        created_at: None,
                    };
                    if schedule.waves.is_some() && schedule.mode == regent_sdk::task::Mode::Apply {
                        return crate::rollouts::start_schedule(
                            &state,
                            &dispatcher,
                            &rollouts,
                            &schedule,
                            firing,
                            &skips,
                        )
                        .await;
                    }
                    fire(
                        &state,
                        &dispatcher,
                        &schedule,
                        firing,
                        &skips,
                        &watchdog,
                        None,
                    )
                    .await
                }
                .instrument(span)
                .await;
                match result {
                    Ok(()) => {
                        changes.fired.insert(schedule.schedule_id.clone(), revision);
                    }
                    Err(e) => {
                        warn!(schedule_id = %schedule.schedule_id, error = %e, "firing failed, retried next round")
                    }
                }
                watchdog.tick();
                continue;
            }
            let slot = match schedule.recurrence.slot_at(now) {
                Ok(slot) => slot,
                Err(e) => {
                    warn!(schedule_id = %schedule.schedule_id, error = %e, "schedule has an invalid recurrence");
                    continue;
                }
            };
            if slot.start > now
                || fired.get(&schedule.schedule_id) == Some(&(rev.clone(), slot.number))
            {
                continue;
            }
            let span = info_span!("fire", schedule_id = %schedule.schedule_id, slot = slot.number, rev = %rev);
            let firing = Firing::Slot { rev: &rev, slot };
            let fired_now =
                if schedule.waves.is_some() && schedule.mode == regent_sdk::task::Mode::Apply {
                    crate::rollouts::start_schedule(
                        &state,
                        &dispatcher,
                        &rollouts,
                        &schedule,
                        firing,
                        &skips,
                    )
                    .instrument(span)
                    .await
                } else {
                    fire(
                        &state,
                        &dispatcher,
                        &schedule,
                        firing,
                        &skips,
                        &watchdog,
                        None,
                    )
                    .instrument(span)
                    .await
                };
            match fired_now {
                Ok(()) => {
                    fired.insert(schedule.schedule_id.clone(), (rev, slot.number));
                }
                Err(e) => {
                    warn!(schedule_id = %schedule.schedule_id, error = %e, "firing failed, retried next round")
                }
            }
            watchdog.tick();
        }
        let live: BTreeSet<String> = state
            .schedules()
            .into_iter()
            .map(|(o, _)| o.schedule_id)
            .collect();
        fired.retain(|id, _| live.contains(id));
        changes.seen.retain(|id, _| live.contains(id));
        changes.fired.retain(|id, _| live.contains(id));
        // next round at the next second boundary
        let wait = 1000 - (Utc::now().timestamp_subsec_millis() as u64).min(999);
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(wait)) => {}
        }
    }
}

/// The hosts a fire time of `schedule` runs on: those its assignment (or,
/// for a runbook, its selector, D65) selects and its author may still run
/// it on (D12, D29). `None`: none.
pub fn schedule_targets(
    state: &State,
    dispatcher: &Dispatcher,
    schedule: &Schedule,
    skips: &Skips,
) -> Option<Vec<regencylib::selector::ResolvedHost>> {
    let targets = if schedule.assignment.is_empty() {
        schedule.targets()
    } else {
        let assignments = state.assignments();
        let Some(assignment) = assignments.get(&schedule.assignment) else {
            warn!(assignment = %schedule.assignment, "slot skipped: unknown assignment");
            skips.skip("unknown_assignment");
            return None;
        };
        HostSelector::assignment(assignment.reference())
    };
    let (hostdefs, all_assignments) = state.hosts();
    // D29: the hosts its selector matches; D30: each runs this assignment
    // only
    let resolution = resolve_with_agents(
        &targets,
        &hostdefs,
        &state.agents(),
        &all_assignments,
        &dispatcher.pools,
        schedule.pool.as_deref(),
    );
    for host_id in &resolution.conflicting {
        warn!(host_id = %host_id, "host skipped: conflicting definitions (D11)");
        skips.skip("conflicting_host");
    }
    for host_id in &resolution.unreachable {
        debug!(host_id = %host_id, "host skipped: agent-based, no channel accepting tasks (D51)");
        skips.skip("unreachable_agent");
    }
    for host_id in &resolution.unknown {
        warn!(host_id = %host_id, "host skipped: not in the catalog");
        skips.skip("unknown_host");
    }
    // D12: the author is re-checked at fire time
    let Some(mut author) = Principal::parse(&schedule.author) else {
        warn!(author = %schedule.author, "slot skipped: unreadable author");
        skips.skip("bad_author");
        return None;
    };
    author.groups = schedule.author_groups.clone();
    let authorizer = state.authorizer();
    let mut actions = vec![job_action(schedule.mode)];
    if schedule.runbook.is_some() {
        actions.push(regencylib::policy::RUNBOOK_RUN);
    }
    let resources = Resource::hosts(&hostdefs, &all_assignments);
    let (targets, denied): (Vec<_>, Vec<_>) = resolution.targets.into_iter().partition(|t| {
        let resource = resources
            .get(&t.host_id)
            .cloned()
            .unwrap_or_else(|| Resource::host_of(&t.host_id, [], &[]));
        actions
            .iter()
            .all(|action| authorizer.is_authorized(&author, action, &resource))
    });
    if !denied.is_empty() {
        warn!(
            principal = %schedule.author,
            denied = denied.len(),
            hosts = ?denied.iter().map(|t| t.host_id.as_str()).collect::<Vec<_>>(),
            "hosts skipped: the author may no longer run this schedule"
        );
        skips.skip("unauthorized");
    }
    Some(targets)
}

/// Publish a fire time's tasks; `only`: the hosts of one wave (D59: then
/// no TTL, a rollout outlasts its slot).
pub async fn fire(
    state: &State,
    dispatcher: &Dispatcher,
    schedule: &Schedule,
    firing: Firing<'_>,
    skips: &Skips,
    watchdog: &Watchdog,
    only: Option<&BTreeSet<String>>,
) -> Result<(), String> {
    let Some(targets) = schedule_targets(state, dispatcher, schedule, skips) else {
        return Ok(());
    };
    let targets: Vec<_> = targets
        .into_iter()
        .filter(|t| only.is_none_or(|only| only.contains(&t.host_id)))
        .collect();
    if targets.is_empty() {
        info!("fired with no target");
        return Ok(());
    }
    let assignments = state.assignments();
    let scope = std::collections::BTreeSet::from([schedule.assignment.clone()]);
    let schedule_id = schedule.schedule_id.as_str();
    // D50: a revision's tasks keep no TTL (like runs): a newer revision
    // fires on its own
    let (created_at, ttl, key): (_, _, Box<TaskKey>) = match firing {
        Firing::Slot { rev, slot } => {
            let ttl = (slot.end - Utc::now())
                .to_std()
                .unwrap_or(Duration::from_millis(1));
            let ttl = if only.is_some() { None } else { Some(ttl) };
            let rev = rev.to_string();
            let schedule_id = schedule_id.to_string();
            (
                slot.start,
                ttl,
                Box::new(move |host: &str, _: Option<&str>| {
                    recurring_key(&schedule_id, &rev, slot.number, host)
                }),
            )
        }
        Firing::Change {
            revision,
            created_at,
        } => {
            let revision = revision.to_string();
            let schedule_id = schedule_id.to_string();
            (
                created_at.unwrap_or_else(Utc::now),
                None,
                Box::new(move |host: &str, _: Option<&str>| {
                    change_key(&schedule_id, &revision, host)
                }),
            )
        }
    };
    // D65: the runbook as it is now, its defaults and declarations
    // applied at each fire time
    let runbook = match &schedule.runbook {
        Some(call) => match assignments.runbooks().get(&call.name).and_then(|runbook| {
            runbook
                .resolve_inputs(&call.inputs)
                .map(|inputs| {
                    (
                        regent_sdk::RunbookCall {
                            name: call.name.clone(),
                            inputs,
                        },
                        Attached::current(vec![runbook.clone()], assignments.runbooks()),
                    )
                })
                .map_err(|e| e.to_string())
        }) {
            Ok(found) => Some(found),
            Err(reason) => {
                warn!(runbook = %call.name, reason, "slot skipped: the runbook cannot run");
                skips.skip("runbook_unusable");
                return Ok(());
            }
        },
        None => None,
    };
    let body = match &runbook {
        Some((call, attached)) => Body::Runbook(call, attached),
        None => Body::Assignments {
            assignments: &assignments,
            scope: Some(&scope),
        },
    };
    let plan = Plan {
        mode: schedule.mode,
        body,
        created_at,
        origin: &schedule.schedule_id,
        ttl,
        key: &key,
        progress: &|| watchdog.tick(),
        pauses: state.pauses_for(schedule.mode, false),
        ignore_pause: false,
        remediations: state.remediations(),
    };
    let published = dispatcher.dispatch(&targets, &plan).await?;
    info!(
        published,
        ttl_ms = ttl.map(|t| t.as_millis() as u64),
        "fired"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_revision_fires_once_after_it_settled() {
        let mut changes = Changes::default();
        assert!(!changes.due("s", "r1", Duration::from_secs(60)));
        assert!(changes.due("s", "r1", Duration::ZERO));
        changes.fired.insert("s".into(), "r1".into());
        assert!(!changes.due("s", "r1", Duration::ZERO));
        // a newer revision restarts the wait
        assert!(!changes.due("s", "r2", Duration::from_secs(60)));
        assert!(changes.due("s", "r2", Duration::ZERO));
    }
}
