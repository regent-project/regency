//! `run` commands (D10): any replica expands one into a task per host.
//! api authorized the command on the resolved hosts (D12, D16).

use std::collections::BTreeSet;

use lapin::message::Delivery;
use regencylib::amqp::Handled;
use regencylib::messages::{Command, CommandBody, RunCommand, run_key};
use regencylib::repl::{ReplAction, ReplRequest};
use regencylib::selector::resolve;
use regent_sdk::task::Mode;
use tracing::{Instrument, error, info, info_span, warn};

use crate::dispatch::{Body, Dispatcher, Plan};
use crate::state::State;

pub async fn handle(state: &State, dispatcher: &Dispatcher, delivery: Delivery) -> Handled {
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
                warn!(reason, "ad hoc run refused");
                return Handled::Ack;
            }
            Some(Ok(state)) => Some(state),
            None => None,
        };
        let body = match &ad_hoc {
            Some(ad_hoc) => Body::AdHoc(ad_hoc),
            None => Body::Assignments {
                assignments: &assignments,
                scope: (!scope.is_empty()).then_some(&scope),
            },
        };
        let (hostdefs, assignments) = state.hosts();
        let resolution = resolve(
            &run.selector,
            &hostdefs,
            &assignments,
            &dispatcher.pools,
            run.pool.as_deref(),
        );
        for host_id in resolution.conflicting.iter().chain(&resolution.unknown) {
            warn!(host_id = %host_id, "host skipped (conflicting definitions or unknown)");
        }
        let command_id = command.command_id.clone();
        let key =
            move |host: &str, assignment: Option<&str>| run_key(&command_id, host, assignment);
        let plan = Plan {
            mode: run.mode,
            body,
            created_at: command.issued_at,
            origin: &command.command_id,
            ttl: None,
            key: &key,
            progress: &|| {},
            pauses: state.pauses_for(run.mode, run.ignore_pause),
            ignore_pause: run.ignore_pause,
        };
        match dispatcher.dispatch(&resolution.targets, &plan).await {
            Ok(published) => {
                info!(published, ad_hoc = run.ad_hoc.is_some(), "run expanded");
                Handled::Ack
            }
            Err(e) => {
                // redelivered: same keys, duplicates dropped downstream
                warn!(error = %e, "run expansion failed, retried");
                Handled::Requeue
            }
        }
    }
    .instrument(span)
    .await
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
    let resolution = resolve(
        &run.selector,
        &hostdefs,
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
