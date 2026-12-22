//! Running one task (D4, D7, D9).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lapin::BasicProperties;
use lapin::message::Delivery;
use regencylib::amqp::AmqpError;
use regencylib::amqp::{Handled, Publisher};
use regencylib::control::{Cancels, Pauses};
use regencylib::live::RawForwarder;
use regencylib::live::{LiveLink, RunLogLimit};
use regencylib::messages::Route;
use regencylib::messages::{
    JobState, LifecycleEvent, MessageError, TaskEnvelope, TaskHeader, encode_report,
    raw_report_envelope, report_envelope, report_routing_key, set_checked, set_run_log,
};
use regencylib::repl;
use regencylib::repl::RawTaskEnvelope;
use regencylib::topology::{EX_AGENTS, EX_LIFECYCLE, EX_OUTCOMES};
use regencylib::validate::reject_inline_secrets;
use regent_sdk::engine::EngineSettings;
use regent_sdk::hosts::live::RunLog;
use regent_sdk::hosts::raw::RawExit;
use regent_sdk::task::{Mode, RegentTaskReport};
use regent_sdk::{RawResult, RegentError};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, error, info, info_span, warn};

pub struct Metrics {
    pub tasks: prometheus::IntCounterVec,
    pub running: prometheus::IntGauge,
}

pub struct Executor {
    pub publisher: Publisher,
    /// D62: local + declared providers, current.
    pub secrets: crate::providers::Providers,
    pub cancels: Cancels,
    /// D45: hosts whose queued Applies are skipped.
    pub pauses: Pauses,
    /// Cancelled on connection loss or at the end of the shutdown grace:
    /// running tasks stop and are handed back (never recorded as cancelled).
    pub stop_tasks: CancellationToken,
    pub instance: String,
    pub pool: String,
    pub metrics: Arc<Metrics>,
    /// D19 external level: minimum security of host connections.
    pub host_level: regencylib::security::Level,
    /// D24: where live updates go (`None`: live views off).
    pub live: Option<LiveLink>,
    /// D24: size limit of the log kept with each report (0 = none).
    pub run_log_limit: RunLogLimit,
    /// D4: one Apply at a time per host within this runner.
    host_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// D33: regent-sdk's engine settings, given to every task.
    pub engine_settings: EngineSettings,
    /// D51: tasks of agent-based hosts waiting for their agent's answers.
    pub agents: Arc<crate::agents::Waiters>,
    /// D51: longest wait for an agent's answer before the task is handed
    /// back (the host answers a redelivery from its memory).
    pub agent_wait: Duration,
}

impl Executor {
    #[allow(clippy::too_many_arguments)] // plain wiring, called once
    pub fn new(
        publisher: Publisher,
        secrets: crate::providers::Providers,
        cancels: Cancels,
        pauses: Pauses,
        stop_tasks: CancellationToken,
        instance: String,
        pool: String,
        metrics: Arc<Metrics>,
        host_level: regencylib::security::Level,
        live: Option<LiveLink>,
        run_log_limit: RunLogLimit,
        engine_settings: EngineSettings,
        agents: Arc<crate::agents::Waiters>,
        agent_wait: Duration,
    ) -> Self {
        Self {
            publisher,
            secrets,
            cancels,
            pauses,
            stop_tasks,
            instance,
            pool,
            metrics,
            host_level,
            live,
            run_log_limit,
            host_locks: Mutex::new(HashMap::new()),
            engine_settings,
            agents,
            agent_wait,
        }
    }

    fn host_lock(&self, host_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.host_locks.lock().expect("host locks");
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks.entry(host_id.to_string()).or_default().clone()
    }

    async fn lifecycle(
        &self,
        envelope: &TaskHeader,
        state: JobState,
        details: Option<String>,
    ) -> Result<(), String> {
        let mut event = LifecycleEvent::for_task(envelope, state);
        event.details = details;
        let bytes = event.to_bytes().map_err(|e| e.to_string())?;
        self.publisher
            .publish_json(EX_LIFECYCLE, &event.routing_key(), &bytes)
            .await
            .map_err(|e| e.to_string())
    }

    async fn report(
        &self,
        envelope: &TaskHeader,
        result: &RegentTaskReport,
        run_log: Option<&RunLog>,
    ) -> Result<(), String> {
        let bytes = result.to_proto_bytes().map_err(|e| e.to_string())?;
        let mut message = report_envelope(
            bytes,
            Vec::new(),
            envelope.created_at,
            &envelope.origin,
            &format!("runner/{}", self.instance),
        );
        set_checked(&mut message, envelope);
        if let Some(run_log) = run_log {
            // a log that cannot be encoded is not worth losing the report
            if let Err(e) = set_run_log(&mut message, run_log) {
                warn!(error = %e, "run log not kept");
            }
        }
        let payload = encode_report(&message).map_err(|e| e.to_string())?;
        self.publisher
            .publish(
                EX_OUTCOMES,
                match envelope.repl {
                    Some(_) => repl::ROUTING_KEY,
                    None => report_routing_key(result.mode()),
                },
                &payload,
                BasicProperties::default().with_content_type("application/x-protobuf".into()),
            )
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn handle(&self, delivery: Delivery) -> Handled {
        let envelope = match TaskEnvelope::from_bytes(&delivery.data) {
            Ok(envelope) => envelope,
            Err(MessageError::Sdk(_)) if TaskHeader::from_bytes(&delivery.data).is_ok() => {
                let header = TaskHeader::from_bytes(&delivery.data).expect("checked");
                return self.refuse_other_sdk(header).await;
            }
            Err(e) => {
                error!(error = %e, routing_key = %delivery.routing_key, "undecodable task, dead-lettered");
                self.metrics
                    .tasks
                    .with_label_values(&["?", "undecodable"])
                    .inc();
                return Handled::Reject;
            }
        };
        let job = match envelope.task.mode() {
            Mode::Assess => "assess",
            Mode::Apply => "apply",
        };
        let span = info_span!(
            "task",
            job_id = envelope.task.idempotency_key(),
            host_id = envelope.task.host_id(),
            job,
            origin = %envelope.header.origin,
            pool = %self.pool,
            redelivered = delivery.redelivered,
        );
        self.run(envelope, job).instrument(span).await
    }

    async fn run(&self, envelope: TaskEnvelope, job: &'static str) -> Handled {
        let key = envelope.task.idempotency_key().to_string();
        // D7: queued and cancelled → not run
        if self.cancels.is_cancelled(&key) {
            return self.skip_cancelled(&envelope.header, job).await;
        }
        if let Some(pause) = self.pause_of(&envelope) {
            return self.skip_paused(&envelope.header, job, &pause).await;
        }
        // D9: never run a task carrying inline credentials; D19: nor one whose
        // host connection is weaker than this runner's external level
        // (an agent-based host is reached over its agent's mTLS channel)
        let refusal =
            reject_inline_secrets(&envelope.task).and_then(|()| match envelope.header.route {
                Route::Direct => regencylib::security::check_host(
                    self.host_level,
                    envelope.task.managed_host_builder(),
                ),
                Route::Agent => Ok(()),
            });
        if let Err(reason) = refusal {
            warn!(reason, "task refused");
            let now = chrono::Utc::now();
            let result = RegentTaskReport::from(
                key.clone(),
                envelope.task.host_id().to_string(),
                envelope.task.mode(),
                now,
                now,
                Err(RegentError::WrongInitialization(reason)),
            );
            return self
                .finish(&envelope.header, &result, None, job, "refused")
                .await;
        }
        // D4: a second Apply for a busy host waits here; D34: a REPL task
        // waits a little only, then reports the host busy (it yields)
        let host_lock = self.host_lock(envelope.task.host_id());
        let _host_guard = if envelope.task.mode() == Mode::Apply {
            let wait = match envelope.header.repl {
                Some(_) => repl::LOCK_WAIT,
                None => Duration::MAX,
            };
            tokio::select! {
                guard = tokio::time::timeout(wait, host_lock.lock()) => match guard {
                    Ok(guard) => Some(guard),
                    Err(_) => {
                        let now = chrono::Utc::now();
                        let result = RegentTaskReport::from(
                            key.clone(),
                            envelope.task.host_id().to_string(),
                            envelope.task.mode(),
                            now,
                            now,
                            Err(RegentError::HostBusy(
                                "a regular job is applying on this host".to_string(),
                            )),
                        );
                        return self.finish(&envelope.header, &result, None, job, "host_busy").await;
                    }
                },
                _ = self.stop_tasks.cancelled() => return Handled::Requeue,
            }
        } else {
            None
        };
        // a pause that came while this Apply waited for the host
        if let Some(pause) = self.pause_of(&envelope) {
            return self.skip_paused(&envelope.header, job, &pause).await;
        }
        let token = self.stop_tasks.child_token();
        let Some(_running) = self.cancels.start(&key, token.clone()) else {
            return self.skip_cancelled(&envelope.header, job).await;
        };
        if envelope.header.route == Route::Agent {
            return self.run_on_agent(&envelope, token, job).await;
        }
        if let Err(e) = self
            .lifecycle(
                &envelope.header,
                JobState::Running,
                Some(format!("runner/{}", self.instance)),
            )
            .await
        {
            warn!(error = %e, "cannot publish RUNNING, handing the task back");
            return Handled::Requeue;
        }
        info!("task started");
        let started = Instant::now();
        self.metrics.running.inc();
        let mut task = envelope.task.clone();
        task.set_engine_settings(self.engine_settings.clone());
        // D24: live view (stream) and log (with the report)
        let log_limit = self.run_log_limit.get();
        let collector = if self.live.is_some() || log_limit > 0 {
            let (sink, collector) = regencylib::live::start(self.live.clone(), log_limit);
            task.enable_live(Some(sink));
            Some(collector)
        } else {
            None
        };
        // D34: a REPL command stops at its time limit (only it, not `token`:
        // a stop of `token` itself means the runner is stopping)
        let run_token = token.child_token();
        let limit = envelope.header.repl.as_ref().map(|info| {
            let run_token = run_token.clone();
            let timeout = info.timeout();
            tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                run_token.cancel();
            })
        });
        let result = task
            .run_with_cancellation(Some(self.secrets.get()), run_token)
            .await;
        if let Some(limit) = limit {
            limit.abort();
        }
        task.disable_live(); // drops the sink: the collector ends
        let run_log = match collector {
            Some(collector) => collector.await.ok().filter(|_| log_limit > 0),
            None => None,
        };
        self.metrics.running.dec();
        if token.is_cancelled() && !self.cancels.is_cancelled(&key) {
            // connection lost or shutdown: another runner takes it (D4)
            warn!(
                duration_ms = started.elapsed().as_millis() as u64,
                "task stopped (runner stopping), handed back"
            );
            return Handled::Requeue;
        }
        let summary = regencylib::model::HostState::of_result(&result);
        info!(
            duration_ms = started.elapsed().as_millis() as u64,
            compliance = %summary.compliance,
            error = summary.error.as_deref().unwrap_or(""),
            "task finished"
        );
        self.finish(
            &envelope.header,
            &result,
            run_log.as_ref(),
            job,
            &summary.compliance,
        )
        .await
    }

    /// D51: the task of an agent-based host, run by its agent. The agent
    /// gateway publishes its report (through the agent's spool), so `Done`
    /// is the ack (D4); a host not connected fails at once.
    async fn run_on_agent(
        &self,
        envelope: &TaskEnvelope,
        token: CancellationToken,
        job: &'static str,
    ) -> Handled {
        let header = &envelope.header;
        let key = header.job_id.clone();
        let unreachable = |reason: String| {
            let now = chrono::Utc::now();
            RegentTaskReport::from(
                key.clone(),
                header.host_id.clone(),
                header.mode,
                now,
                now,
                Err(RegentError::HostUnreachable(reason)),
            )
        };
        let message = match regencylib::agent::run_task(
            header,
            &envelope.task,
            self.live.is_some(),
            self.run_log_limit.get(),
        ) {
            Ok(message) => message,
            Err(e) => {
                error!(error = %e, "task not encodable for its agent, dead-lettered");
                return Handled::Reject;
            }
        };
        let mut answers = self.agents.register(&key);
        let _registered = Unregister(&self.agents, &key);
        let sent = async {
            let bytes = regencylib::agent::encode(&message)?;
            let properties =
                regencylib::agent::properties(&header.host_id, Some(&self.instance), Some(header))?;
            self.publisher
                .publish(EX_AGENTS, &header.host_id, &bytes, properties)
                .await
                .map_err(|e| match e {
                    AmqpError::Unroutable {
                        exchange: _,
                        routing_key: _,
                    } => UNROUTABLE.to_string(),
                    other => other.to_string(),
                })
        };
        match sent.await {
            Ok(()) => {}
            Err(e) if e == UNROUTABLE => {
                info!("agent-based host not connected");
                let result = unreachable(regencylib::agent::NOT_CONNECTED.to_string());
                return self.finish(header, &result, None, job, "unreachable").await;
            }
            Err(e) => {
                warn!(error = %e, "cannot send the task to its agent, handing it back");
                return Handled::Requeue;
            }
        }
        info!("task sent to its agent");
        self.metrics.running.inc();
        let _running = Running(&self.metrics.running);
        let deadline = tokio::time::sleep(self.agent_wait);
        tokio::pin!(deadline);
        let mut cancel_sent = false;
        // D65: `From: Runner` runbooks the agent asks this runner to run
        let mut runbooks = futures::stream::FuturesUnordered::new();
        loop {
            let answer = tokio::select! {
                answer = answers.recv() => answer,
                Some(reply) = futures::StreamExt::next(&mut runbooks), if !runbooks.is_empty() => {
                    if let Some(reply) = reply {
                        self.send_to_agent(&header.host_id, &reply, "runbook report").await;
                    }
                    continue;
                }
                _ = token.cancelled(), if !cancel_sent => {
                    if !self.cancels.is_cancelled(&key) {
                        // runner stopping: the agent goes on, a redelivery
                        // finds the host's memory of the key
                        return Handled::Requeue;
                    }
                    cancel_sent = true;
                    self.send_cancel(&header.host_id, &key).await;
                    continue;
                }
                _ = self.stop_tasks.cancelled() => return Handled::Requeue,
                _ = &mut deadline => {
                    warn!(wait_sec = self.agent_wait.as_secs(), "no answer from the agent, handing the task back");
                    return Handled::Requeue;
                }
            };
            let Some(answer) = answer else {
                return Handled::Requeue;
            };
            if answer.has_accepted() {
                let details = if answer.accepted().already_done() {
                    "agent (already done)"
                } else {
                    "agent"
                };
                if let Err(e) = self
                    .lifecycle(header, JobState::Running, Some(details.to_string()))
                    .await
                {
                    warn!(error = %e, "cannot publish RUNNING");
                }
            } else if answer.has_refused() {
                let refused = answer.refused();
                let message = refused.message().to_string();
                let result = if message == regencylib::agent::NOT_CONNECTED {
                    unreachable(message.clone())
                } else {
                    let now = chrono::Utc::now();
                    RegentTaskReport::from(
                        key.clone(),
                        header.host_id.clone(),
                        header.mode,
                        now,
                        now,
                        Err(RegentError::WrongInitialization(format!(
                            "refused by the host's agent ({:?}): {message}",
                            refused.reason()
                        ))),
                    )
                };
                warn!(reason = %message, "task refused by the agent");
                return self.finish(header, &result, None, job, "refused").await;
            } else if answer.has_runner_runbook() {
                runbooks.push(self.runner_runbook(
                    &envelope.task,
                    answer.runner_runbook().to_owned(),
                    token.child_token(),
                ));
            } else if answer.has_done() {
                info!("task done by its agent");
                self.metrics.tasks.with_label_values(&[job, "agent"]).inc();
                return Handled::Ack;
            }
        }
    }

    async fn send_cancel(&self, host_id: &str, key: &str) {
        self.send_to_agent(host_id, &regencylib::agent::cancel(key), "cancel")
            .await;
    }

    async fn send_to_agent(
        &self,
        host_id: &str,
        message: &regent_sdk::proto::GatewayMessage,
        what: &str,
    ) {
        let sent = async {
            let bytes = regencylib::agent::encode(message)?;
            let properties = regencylib::agent::properties(host_id, Some(&self.instance), None)?;
            self.publisher
                .publish(EX_AGENTS, host_id, &bytes, properties)
                .await
                .map_err(|e| e.to_string())
        };
        match sent.await {
            Ok(()) => info!(what, "sent to the agent"),
            Err(e) => warn!(what, error = %e, "cannot send to the agent"),
        }
    }

    /// D65: the runner's part of a split run. What runs comes from the task
    /// this runner sent (the SDK refuses anything else); the answer goes back
    /// to the agent, which re-checks the attribute itself.
    async fn runner_runbook(
        &self,
        task: &regent_sdk::task::RegentTask,
        asked: regent_sdk::proto::RunnerRunbook,
        cancel: CancellationToken,
    ) -> Option<regent_sdk::proto::GatewayMessage> {
        let key = asked.key().to_string();
        let report = match serde_json::from_str::<regent_sdk::runbook::RunnerRunbookRequest>(
            &asked.request_json().to_string(),
        ) {
            Ok(request) => {
                info!(runbook = %request.runbook, "runbook asked by the agent, run on this runner");
                let (sink, collector) = match &self.live {
                    Some(link) => {
                        let (sink, collector) = regencylib::live::start(Some(link.clone()), 0);
                        (Some(sink), Some(collector))
                    }
                    None => (None, None),
                };
                let report = task
                    .run_runner_runbook(&request, Some(self.secrets.get()), sink, cancel)
                    .await;
                if let Some(collector) = collector {
                    let _ = collector.await;
                }
                report
            }
            Err(e) => {
                warn!(error = %e, "unreadable runbook request from the agent");
                regent_sdk::runbook::RunbookReport::refused(
                    "",
                    regent_sdk::runbook::RunFrom::Runner,
                    regent_sdk::runbook::RunbookTrigger::Direct,
                    format!("unreadable request: {e}"),
                )
            }
        };
        info!(runbook = %report.runbook, succeeded = report.succeeded(), "runbook run for the agent");
        match regencylib::agent::runner_runbook_done(&key, asked.request_id(), &report) {
            Ok(message) => Some(message),
            Err(e) => {
                error!(error = %e, "runbook report not encodable for the agent");
                None
            }
        }
    }

    async fn finish(
        &self,
        envelope: &TaskHeader,
        result: &RegentTaskReport,
        run_log: Option<&RunLog>,
        job: &'static str,
        label: &str,
    ) -> Handled {
        // ack only after the report's publish is confirmed (D4)
        match self.report(envelope, result, run_log).await {
            Ok(()) => {
                self.metrics.tasks.with_label_values(&[job, label]).inc();
                Handled::Ack
            }
            Err(e) => {
                warn!(error = %e, "cannot publish the report, handing the task back");
                Handled::Requeue
            }
        }
    }

    /// D34: a delivery of the REPL queue: a raw command, or an ad hoc task
    /// (run like any task, with the REPL's capped waits and time limit).
    pub async fn handle_repl(&self, delivery: Delivery) -> Handled {
        let raw = TaskHeader::from_bytes(&delivery.data)
            .map(|header| repl::is_raw(&header))
            .unwrap_or(false);
        if !raw {
            return self.handle(delivery).await;
        }
        let envelope = match RawTaskEnvelope::from_bytes(&delivery.data) {
            Ok(envelope) => envelope,
            Err(MessageError::Sdk(_)) => {
                let header = TaskHeader::from_bytes(&delivery.data).expect("checked");
                return self.refuse_other_sdk(header).await;
            }
            Err(e) => {
                error!(error = %e, "undecodable REPL command, dead-lettered");
                self.metrics
                    .tasks
                    .with_label_values(&["repl", "undecodable"])
                    .inc();
                return Handled::Reject;
            }
        };
        // a typed command never runs twice: a redelivered one may have run
        // already (its runner died or lost the broker meanwhile)
        if delivery.redelivered {
            warn!(job_id = %envelope.header.job_id, "redelivered REPL command not run again");
            let now = chrono::Utc::now();
            let result = RawResult {
                host_id: envelope.header.host_id.clone(),
                started_at: now,
                finished_at: now,
                outcome: Err(RegentError::FailureToRunCommand(
                    "not run: the command was handed back by a runner and may have run already"
                        .to_string(),
                )),
                stopped: None,
                output_bytes: 0,
                terminal_refused: false,
            };
            return self
                .finish_raw(
                    &envelope.header,
                    &result,
                    &repl::Output::new(0),
                    "redelivered",
                )
                .await;
        }
        let info = envelope
            .header
            .repl
            .clone()
            .expect("raw commands carry their REPL block");
        let span = info_span!(
            "repl",
            job_id = %envelope.header.job_id,
            host_id = %envelope.header.host_id,
            session_id = %info.session_id,
            principal = %info.principal,
            pool = %self.pool,
            redelivered = delivery.redelivered,
        );
        self.run_raw(envelope).instrument(span).await
    }

    /// A raw command: run as typed (regent-sdk `run_raw`: PTY, no engine,
    /// no host lock), output to `regency.live` and with the report. Never
    /// handed back to the queue once started: a command typed once must not
    /// run twice.
    async fn run_raw(&self, envelope: RawTaskEnvelope) -> Handled {
        let header = &envelope.header;
        let key = header.job_id.clone();
        if self.cancels.is_cancelled(&key) {
            return self.skip_cancelled(header, "repl").await;
        }
        let started_at = chrono::Utc::now();
        let refused = |reason: String| RawResult {
            host_id: header.host_id.clone(),
            started_at,
            finished_at: chrono::Utc::now(),
            outcome: Err(RegentError::WrongInitialization(reason)),
            stopped: None,
            output_bytes: 0,
            terminal_refused: false,
        };
        // D9 and D19, as for every task
        let refusal = reject_inline_secrets(&envelope.host)
            .and_then(|()| regencylib::security::check_host(self.host_level, &envelope.host));
        if let Err(reason) = refusal {
            warn!(reason, "REPL command refused");
            return self
                .finish_raw(header, &refused(reason), &repl::Output::new(0), "refused")
                .await;
        }
        let token = self.stop_tasks.child_token();
        let Some(_running) = self.cancels.start(&key, token.clone()) else {
            return self.skip_cancelled(header, "repl").await;
        };
        if header.route == Route::Agent {
            return self.run_raw_on_agent(&envelope, token).await;
        }
        if let Err(e) = self
            .lifecycle(
                header,
                JobState::Running,
                Some(format!("runner/{}", self.instance)),
            )
            .await
        {
            warn!(error = %e, "cannot publish RUNNING, handing the command back");
            return Handled::Requeue;
        }
        info!(line = %envelope.line, "REPL command started");
        self.metrics.running.inc();
        let mut output = repl::Output::new(self.run_log_limit.repl_output() as usize);
        let forwarder = self
            .live
            .clone()
            .map(|link| RawForwarder::spawn(link, key.clone(), header.host_id.clone()));
        let result = match envelope.host.clone().build(Some(self.secrets.get())).await {
            Err(error) => RawResult {
                host_id: header.host_id.clone(),
                started_at,
                finished_at: chrono::Utc::now(),
                outcome: Err(error),
                stopped: None,
                output_bytes: 0,
                terminal_refused: false,
            },
            Ok(mut host) => {
                let result = host
                    .run_raw(
                        &envelope.line,
                        &envelope.options,
                        &mut |bytes| {
                            output.push(bytes);
                            if let Some((forwarder, _)) = &forwarder {
                                forwarder.push(bytes);
                            }
                        },
                        token.clone(),
                    )
                    .await;
                let _ = host.disconnect().await;
                result
            }
        };
        if let Some((forwarder, task)) = forwarder {
            drop(forwarder);
            let _ = task.await;
        }
        self.metrics.running.dec();
        let summary = regencylib::model::HostState::of_raw(&result);
        info!(
            duration_ms = (result.finished_at - result.started_at).num_milliseconds(),
            result = %summary.compliance,
            error = summary.error.as_deref().unwrap_or(""),
            output_bytes = result.output_bytes,
            "REPL command finished"
        );
        self.finish_raw(header, &result, &output, &summary.compliance)
            .await
    }

    /// D51 + D34: a raw command of an agent-based host, run by its agent.
    /// Its output and end (`RawOutput`, `RawDone`) come back on the replies
    /// queue and make the same report as over SSH. Never handed back to the
    /// queue: when the end cannot be known, the report says so.
    async fn run_raw_on_agent(
        &self,
        envelope: &RawTaskEnvelope,
        token: CancellationToken,
    ) -> Handled {
        let header = &envelope.header;
        let key = header.job_id.clone();
        let started_at = chrono::Utc::now();
        let ended = |outcome: Result<RawExit, RegentError>, received: u64| RawResult {
            host_id: header.host_id.clone(),
            started_at,
            finished_at: chrono::Utc::now(),
            outcome,
            stopped: None,
            output_bytes: received,
            terminal_refused: false,
        };
        let limit = self.run_log_limit.repl_output();
        let message = regencylib::agent::run_raw(&key, &envelope.line, &envelope.options, limit);
        let mut answers = self.agents.register(&key);
        let _registered = Unregister(&self.agents, &key);
        let sent = async {
            let bytes = regencylib::agent::encode(&message)?;
            let properties =
                regencylib::agent::properties(&header.host_id, Some(&self.instance), None)?;
            self.publisher
                .publish(EX_AGENTS, &header.host_id, &bytes, properties)
                .await
                .map_err(|e| match e {
                    AmqpError::Unroutable {
                        exchange: _,
                        routing_key: _,
                    } => UNROUTABLE.to_string(),
                    other => other.to_string(),
                })
        };
        let mut output = repl::Output::new(limit as usize);
        let mut received = 0u64;
        match sent.await {
            Ok(()) => {}
            Err(e) if e == UNROUTABLE => {
                info!("agent-based host not connected");
                let result = ended(
                    Err(RegentError::HostUnreachable(
                        regencylib::agent::NOT_CONNECTED.to_string(),
                    )),
                    received,
                );
                return self
                    .finish_raw(header, &result, &output, "unreachable")
                    .await;
            }
            Err(e) => {
                // not sent: it cannot have run
                warn!(error = %e, "cannot send the REPL command to its agent, handing it back");
                return Handled::Requeue;
            }
        }
        info!(line = %envelope.line, "REPL command sent to its agent");
        self.metrics.running.inc();
        let _running = Running(&self.metrics.running);
        let forwarder = self
            .live
            .clone()
            .map(|link| RawForwarder::spawn(link, key.clone(), header.host_id.clone()));
        let wait = envelope.options.timeout + envelope.options.interrupt_grace + AGENT_RAW_MARGIN;
        let deadline = tokio::time::sleep(wait);
        tokio::pin!(deadline);
        let mut cancel_sent = false;
        let mut last_seq = 0u64;
        let (result, label) = loop {
            let answer = tokio::select! {
                answer = answers.recv() => answer,
                _ = token.cancelled(), if !cancel_sent => {
                    cancel_sent = true;
                    self.send_cancel(&header.host_id, &key).await;
                    if self.cancels.is_cancelled(&key) {
                        continue;
                    }
                    warn!("runner stopping: REPL command interrupted on its agent");
                    let result = ended(
                        Err(RegentError::FailureToRunCommand(
                            "interrupted: the runner stopped before the command ended".to_string(),
                        )),
                        received,
                    );
                    break (result, "interrupted".to_string());
                }
                _ = &mut deadline => {
                    warn!(wait_sec = wait.as_secs(), "no end from the agent");
                    let result = ended(
                        Err(RegentError::HostUnreachable(
                            "the host's agent did not say how the command ended (connection lost?): outcome unknown"
                                .to_string(),
                        )),
                        received,
                    );
                    break (result, "unknown".to_string());
                }
            };
            let Some(answer) = answer else {
                let result = ended(
                    Err(RegentError::HostUnreachable(
                        "stopped waiting for the host's agent: outcome unknown".to_string(),
                    )),
                    received,
                );
                break (result, "unknown".to_string());
            };
            if answer.has_raw_output() {
                let chunk = answer.raw_output();
                if chunk.seq() <= last_seq {
                    continue;
                }
                last_seq = chunk.seq();
                received += chunk.data().len() as u64;
                output.push(chunk.data());
                if let Some((forwarder, _)) = &forwarder {
                    forwarder.push(chunk.data());
                }
            } else if answer.has_raw_done() {
                let mut result = match RawResult::from_proto(&answer.raw_done().result().to_owned())
                {
                    Ok(result) => result,
                    Err(e) => ended(
                        Err(RegentError::AnyOtherError(format!(
                            "the agent's result is unreadable: {e}"
                        ))),
                        received,
                    ),
                };
                result.host_id = header.host_id.clone();
                let summary = regencylib::model::HostState::of_raw(&result);
                break (result, summary.compliance);
            } else if answer.has_accepted() {
                if let Err(e) = self
                    .lifecycle(header, JobState::Running, Some("agent".to_string()))
                    .await
                {
                    warn!(error = %e, "cannot publish RUNNING");
                }
            } else if answer.has_refused() {
                let refused = answer.refused();
                let message = refused.message().to_string();
                warn!(reason = %message, "REPL command refused by the agent");
                let outcome = if message == regencylib::agent::NOT_CONNECTED {
                    RegentError::HostUnreachable(message)
                } else {
                    RegentError::WrongInitialization(format!(
                        "refused by the host's agent ({:?}): {message}",
                        refused.reason()
                    ))
                };
                break (ended(Err(outcome), received), "refused".to_string());
            }
        };
        if let Some((forwarder, task)) = forwarder {
            drop(forwarder);
            let _ = task.await;
        }
        info!(
            duration_ms = (result.finished_at - result.started_at).num_milliseconds(),
            result = %label,
            output_bytes = result.output_bytes,
            "REPL command finished on its agent"
        );
        self.finish_raw(header, &result, &output, &label).await
    }

    async fn finish_raw(
        &self,
        header: &TaskHeader,
        result: &RawResult,
        output: &repl::Output,
        label: &str,
    ) -> Handled {
        let published = async {
            let envelope =
                raw_report_envelope(header, result, output, &format!("runner/{}", self.instance))
                    .map_err(|e| e.to_string())?;
            let payload = encode_report(&envelope).map_err(|e| e.to_string())?;
            self.publisher
                .publish(
                    EX_OUTCOMES,
                    repl::ROUTING_KEY,
                    &payload,
                    BasicProperties::default().with_content_type("application/x-protobuf".into()),
                )
                .await
                .map_err(|e| e.to_string())
        };
        // ack only after the report's publish is confirmed (D4)
        match published.await {
            Ok(()) => {
                self.metrics.tasks.with_label_values(&["repl", label]).inc();
                Handled::Ack
            }
            Err(e) => {
                warn!(error = %e, "cannot publish the REPL report, handing the command back");
                Handled::Requeue
            }
        }
    }

    /// D20: a task serialized by another regent-sdk version is never run
    /// (its fields could be misread); its report records why.
    async fn refuse_other_sdk(&self, header: TaskHeader) -> Handled {
        let job = match header.mode {
            Mode::Assess => "assess",
            Mode::Apply => "apply",
        };
        let span = info_span!(
            "task",
            job_id = %header.job_id,
            host_id = %header.host_id,
            job,
            origin = %header.origin,
            pool = %self.pool,
        );
        async {
            let reason = format!(
                "task built with regent-sdk {}, this runner has {}: release the scheduler and runners with the same regent-sdk (D20)",
                header.sdk_version,
                regent_sdk::VERSION
            );
            warn!(reason, "task refused");
            let now = chrono::Utc::now();
            let result = RegentTaskReport::from(
                header.job_id.clone(),
                header.host_id.clone(),
                header.mode,
                now,
                now,
                Err(RegentError::WrongInitialization(reason)),
            );
            self.finish(&header, &result, None, job, "refused").await
        }
        .instrument(span)
        .await
    }

    fn pause_of(&self, envelope: &TaskEnvelope) -> Option<regencylib::model::HostPause> {
        if !envelope.header.pausable() {
            return None;
        }
        self.pauses.paused(envelope.task.host_id())
    }

    /// D45: recorded as skipped (`CANCELLED`, the pause as details).
    async fn skip_paused(
        &self,
        envelope: &TaskHeader,
        job: &'static str,
        pause: &regencylib::model::HostPause,
    ) -> Handled {
        match self
            .lifecycle(
                envelope,
                JobState::Cancelled,
                Some(format!("skipped: {}", pause.describe())),
            )
            .await
        {
            Ok(()) => {
                info!("Apply skipped: host paused");
                self.metrics
                    .tasks
                    .with_label_values(&[job, "skipped_paused"])
                    .inc();
                Handled::Ack
            }
            Err(e) => {
                warn!(error = %e, "cannot publish CANCELLED");
                Handled::Requeue
            }
        }
    }

    async fn skip_cancelled(&self, envelope: &TaskHeader, job: &'static str) -> Handled {
        match self
            .lifecycle(
                envelope,
                JobState::Cancelled,
                Some("cancelled before it started".to_string()),
            )
            .await
        {
            Ok(()) => {
                info!("cancelled task skipped");
                self.metrics
                    .tasks
                    .with_label_values(&[job, "skipped_cancelled"])
                    .inc();
                Handled::Ack
            }
            Err(e) => {
                warn!(error = %e, "cannot publish CANCELLED");
                Handled::Requeue
            }
        }
    }
}

const UNROUTABLE: &str = "unroutable";
/// Beyond a raw command's time limit and interrupt grace, how long the
/// runner waits for its agent's `RawDone`.
const AGENT_RAW_MARGIN: Duration = Duration::from_secs(30);

struct Unregister<'a>(&'a crate::agents::Waiters, &'a str);

impl Drop for Unregister<'_> {
    fn drop(&mut self) {
        self.0.unregister(self.1);
    }
}

struct Running<'a>(&'a prometheus::IntGauge);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.dec();
    }
}
