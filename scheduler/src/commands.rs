//! `run` commands (D10): any replica expands one into a task per host.
//! api authorized the command on the resolved hosts (D12, D16).

use std::collections::BTreeSet;

use lapin::message::Delivery;
use regencylib::amqp::Handled;
use regencylib::messages::{Command, CommandBody, RunCommand, run_key};
use regencylib::repl::{ReplAction, ReplRequest};
use regencylib::selector::resolve_with_agents;
use regent_sdk::task::Mode;
use tracing::{Instrument, error, info, info_span, warn};

use crate::dispatch::{Attached, Body, Dispatcher, Plan};
use crate::state::State;

pub async fn handle(
    state: &State,
    dispatcher: &Dispatcher,
    rollouts: &crate::rollouts::Active,
    delivery: Delivery,
) -> Handled {
    let command = match Command::from_bytes(&delivery.data) {
        Ok(command) => command,
        Err(e) => {
            error!(error = %e, "undecodable command, parked");
            return Handled::Reject;
        }
    };
    let CommandBody::Run(run) = &command.body else {
        return Handled::Ack;
    };
    let span = info_span!("run", command_id = %command.command_id, principal = %command.issued_by);
    async {
        if let Some(request) = &run.repl {
            return repl(state, dispatcher, &command, run, request).await;
        }
        // D59: a rollout, driven wave by wave by the owner of its shard
        if let Some(plan) = &run.waves
            && run.mode == Mode::Apply
            && run.ad_hoc.is_none()
            && run.runbook.is_none()
        {
            return match crate::rollouts::start_run(
                state, dispatcher, rollouts, &command, run, plan,
            )
            .await
            {
                Ok(()) => Handled::Ack,
                Err(e) => {
                    warn!(error = %e, "rollout not started, retried");
                    Handled::Requeue
                }
            };
        }
        match expand_run(
            state,
            dispatcher,
            &command.command_id,
            command.issued_at,
            run,
            None,
        )
        .await
        {
            Ok(published) => {
                info!(
                    published,
                    ad_hoc = run.ad_hoc.is_some(),
                    runbook = run.runbook.as_ref().map(|call| call.name.as_str()),
                    "run expanded"
                );
                Handled::Ack
            }
            Err(RunError::Refused(reason)) => {
                warn!(reason, "run refused");
                Handled::Ack
            }
            Err(RunError::Broker(e)) => {
                // redelivered: same keys, duplicates dropped downstream
                warn!(error = %e, "run expansion failed, retried");
                Handled::Requeue
            }
        }
    }
    .instrument(span)
    .await
}

pub enum RunError {
    Refused(String),
    Broker(String),
}

/// A run's tasks; `only`: the hosts of one wave (D59).
pub async fn expand_run(
    state: &State,
    dispatcher: &Dispatcher,
    command_id: &str,
    issued_at: chrono::DateTime<chrono::Utc>,
    run: &RunCommand,
    only: Option<&BTreeSet<String>>,
) -> Result<usize, RunError> {
    {
        let assignments = state.assignments();
        // D30: a run selecting assignments runs those only; otherwise every
        // assignment of each host
        let scope: BTreeSet<String> = run.selector.assignments.iter().cloned().collect();
        // D33: an ad hoc Ansible role runs at its Git source's synced commit
        let ad_hoc = match run
            .ad_hoc
            .as_ref()
            .map(|state| assignments.ad_hoc_state(state))
        {
            Some(Err(reason)) => {
                return Err(RunError::Refused(reason));
            }
            Some(Ok(state)) => Some(state),
            None => None,
        };
        // D66: as accepted by api; else (older api) found by name (D64)
        let runbooks = match (&run.runbook, &ad_hoc) {
            _ if !run.runbooks.is_empty() => Ok(run.runbooks.clone()),
            (Some(call), _) => assignments
                .runbooks()
                .get(&call.name)
                .map(|r| vec![r.clone()]),
            (None, Some(state)) => assignments.runbooks().for_state(state),
            (None, None) => Ok(Vec::new()),
        }
        .map_err(RunError::Refused)?;
        // an approved run may use a version that is no longer the catalog's
        let attached = if run.runbooks.is_empty() {
            Attached::current(runbooks, assignments.runbooks())
        } else {
            Attached {
                runbooks,
                versions: run.runbook_versions.clone(),
            }
        };
        let body = match (&run.runbook, &ad_hoc) {
            (Some(call), _) => Body::Runbook(call, &attached),
            (None, Some(ad_hoc)) => Body::AdHoc(ad_hoc, &attached),
            (None, None) => Body::Assignments {
                assignments: &assignments,
                scope: (!scope.is_empty()).then_some(&scope),
            },
        };
        let (hostdefs, assignments) = state.hosts();
        let resolution = resolve_with_agents(
            &run.selector,
            &hostdefs,
            &state.agents(),
            &assignments,
            &dispatcher.pools,
            run.pool.as_deref(),
        );
        for host_id in resolution.conflicting.iter().chain(&resolution.unknown) {
            warn!(host_id = %host_id, "host skipped (conflicting definitions or unknown)");
        }
        for host_id in &resolution.unreachable {
            warn!(host_id = %host_id, "host skipped: agent-based, no channel accepting tasks (D51)");
        }
        let targets: Vec<_> = resolution
            .targets
            .into_iter()
            .filter(|t| only.is_none_or(|only| only.contains(&t.host_id)))
            .collect();
        let owned_id = command_id.to_string();
        let key = move |host: &str, assignment: Option<&str>| run_key(&owned_id, host, assignment);
        let plan = Plan {
            mode: run.mode,
            body,
            created_at: issued_at,
            origin: command_id,
            ttl: None,
            key: &key,
            progress: &|| {},
            pauses: state.pauses_for(run.mode, run.ignore_pause),
            ignore_pause: run.ignore_pause,
            remediations: state.remediations(),
        };
        dispatcher
            .dispatch(&targets, &plan)
            .await
            .map_err(RunError::Broker)
    }
}

/// D34: a REPL command, one task per selected host (no assignment, no
/// effective state: the command itself).
async fn repl(
    state: &State,
    dispatcher: &Dispatcher,
    command: &Command,
    run: &RunCommand,
    request: &ReplRequest,
) -> Handled {
    let (hostdefs, assignments) = state.hosts();
    let resolution = resolve_with_agents(
        &run.selector,
        &hostdefs,
        &state.agents(),
        &assignments,
        &dispatcher.pools,
        run.pool.as_deref(),
    );
    for host_id in resolution.conflicting.iter().chain(&resolution.unknown) {
        warn!(host_id = %host_id, "host skipped (conflicting definitions or unknown)");
    }
    let mode = match request.action {
        ReplAction::Raw { line: _, pty: _ } => Mode::Apply,
        ReplAction::Regent(_) | ReplAction::Ansible(_) => run.mode,
    };
    match dispatcher
        .dispatch_repl(
            &resolution.targets,
            request,
            mode,
            &command.command_id,
            command.issued_at,
        )
        .await
    {
        Ok(published) => {
            info!(
                published,
                session_id = %request.info.session_id,
                kind = request.info.kind.as_str(),
                "REPL command expanded"
            );
            Handled::Ack
        }
        Err(e) => {
            warn!(error = %e, "REPL command expansion failed, retried");
            Handled::Requeue
        }
    }
}
