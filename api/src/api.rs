//! The `regency.v1.Regency` service (D10, D12, D17).

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{Stream, StreamExt as _};
use regencylib::amqp::PublisherLink;
use regencylib::api::regency_server::Regency;
use regencylib::assignment::{Effective, EffectiveState, FinalState};
use regencylib::config::RabbitMqConfig;
use regencylib::control::CancelPublisher;
use regencylib::messages::{
    CancelRequest, Command, CommandBody, JobState, LifecycleEvent, RunCommand,
};
use regencylib::model::{
    AUDIT_PREFIX, AccountKind, AuditEvent, AuditOutcome, CatalogBody, CatalogItem, CatalogState,
    DB_ORDERS, DB_SETTINGS, HostPause, JOBS_PREFIX, JobDoc, MfaChange, MfaDoc, OUTCOME_ATTACHMENT,
    OUTCOMES_PREFIX, PendingStep, PolicyDoc, Preferences, ProfileDoc, RUN_LOG_ATTACHMENT,
    ReportDoc, RunbookDef, SETTINGS_DOC_ID, Schedule, SecurityKeyDoc, SettingsDoc, SourceDef,
    SourceKind, TokenHash, UserDoc, assignment_doc_id, audit_db, job_doc_id, jobs_db, month_offset,
    outcomes_db, report_doc_id,
};
use regencylib::policy::{
    APPLY_REQUEST, Authorizer, DecisionCache, HOST_PAUSE, Principal, PrincipalKind, RUNBOOK_EDIT,
    RUNBOOK_RUN, Resource, TEMPLATES, job_action,
};
use regencylib::proto as api;
use regencylib::selector::{DefaultPools, HostSelector, resolve_with_agents};
use regencylib::tokens::{KeyRing, issue_enrollment};
use regencylib::topology::{EX_COMMANDS, EX_LIFECYCLE};
use regencylib::validate::reject_inline_secrets;
use regent_sdk::engine::EngineKind;
use regent_sdk::secrets::SecretProvidersPool;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tonic::{Request, Response, Status};
use tracing::{Instrument, Span, info, info_span, warn};

use crate::audit::Entry;
use crate::auth::{Authenticator, Caller, LoginOutcome, Via, hash_secret};
use crate::convert::*;
use crate::teamwork::{ApplyPath, Gate};
use crate::view::{HostChange, View};
use regencylib::identity::ActorKind;
use regencylib::policy::APPLY_UNATTENDED;
use regencylib::rollout::RolloutDoc;
use regencylib::runbooks::ScriptVersion;

/// Newest runs of a runbook looked through, per month, for one on a host the
/// caller may read.
const LAST_RUNS_READ: usize = 50;

pub(crate) type EventStream<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send + 'static>>;

pub struct Api {
    pub view: Arc<View>,
    /// D38: what people do to the fleet.
    pub activity: Arc<crate::activity::ActivityHub>,
    /// D24: recent live updates of running jobs.
    pub live: Arc<crate::live::LiveHub>,
    pub auth: Arc<Authenticator>,
    pub audit: crate::audit::Auditor,
    pub publisher: PublisherLink,
    pub publish_wait: Duration,
    pub rabbitmq: RabbitMqConfig,
    pub secrets: SecretProvidersPool,
    pub cancels: tokio::sync::Mutex<Option<CancelPublisher>>,
    /// D60: session cookies get `Secure` (api is reached over HTTPS).
    pub secure_cookies: bool,
    pub enrollment_keys: Option<KeyRing>,
    pub rpcs: prometheus::IntCounterVec,
    /// Cancelled when api stops: live views end then, or the graceful
    /// shutdown would wait for every open browser forever.
    pub shutdown: tokio_util::sync::CancellationToken,
}

/// Run a live view's feeding task until it ends or api stops; ending it
/// drops the sender, which ends the client's stream.
pub(crate) async fn until_shutdown(
    shutdown: tokio_util::sync::CancellationToken,
    task: impl std::future::Future<Output = ()>,
) {
    tokio::select! {
        _ = task => {}
        _ = shutdown.cancelled() => {}
    }
}

pub(crate) fn rpc_span(rpc: &'static str) -> Span {
    info_span!("rpc", rpc, principal = tracing::field::Empty)
}

pub(crate) fn require(value: &str, field: &str) -> Result<(), Status> {
    if value.trim().is_empty() {
        Err(Status::invalid_argument(format!("{field} is required")))
    } else {
        Ok(())
    }
}

pub(crate) fn internal(e: impl std::fmt::Display) -> Status {
    warn!(error = %e, "internal error");
    Status::internal(e.to_string())
}

impl Api {
    /// The `regency.control` publisher (D7, D45), connected on first use.
    async fn control(
        &self,
    ) -> Result<tokio::sync::MutexGuard<'_, Option<CancelPublisher>>, Status> {
        let mut guard = self.cancels.lock().await;
        if guard.is_none() {
            let environment = regencylib::control::environment(&self.rabbitmq, &self.secrets)
                .await
                .map_err(|e| Status::unavailable(e.to_string()))?;
            *guard = Some(
                CancelPublisher::new(&environment)
                    .await
                    .map_err(|e| Status::unavailable(e.to_string()))?,
            );
        }
        Ok(guard)
    }

    /// D45: tell runners, so the Applies already queued for the host are
    /// skipped (or run again after a resume).
    async fn notify_pause(&self, notice: &regencylib::messages::PauseNotice) -> Result<(), Status> {
        self.append_control(notice.to_bytes().map_err(internal)?)
            .await
            .map_err(|e| {
                Status::unavailable(format!(
                    "recorded, but runners were not told (queued Applies may still run): retry: {e}"
                ))
            })
    }

    /// Appends to `regency.control`. A publisher that lost its connection
    /// (broker restarted) only says so when used: tried again on a new one.
    /// Reading a message twice is harmless.
    async fn append_control(&self, body: Vec<u8>) -> Result<(), String> {
        let mut last = String::new();
        for _ in 0..2 {
            let mut guard = self
                .control()
                .await
                .map_err(|status| status.message().to_string())?;
            match guard.as_ref().expect("connected").send(body.clone()).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    warn!(error = %e, "control stream publisher lost");
                    *guard = None;
                    last = e.to_string();
                }
            }
        }
        Err(last)
    }

    /// The authenticated caller of an RPC; refused while its sign-in must
    /// first change its password or set up a second factor (D39).
    pub(crate) async fn caller<T>(&self, request: &Request<T>) -> Result<Caller, Status> {
        let caller = self.caller_setting_up(request).await?;
        if let Some(step) = caller.pending {
            return Err(Status::permission_denied(match step {
                PendingStep::ChangePassword => {
                    "pending step change_password: choose a new password on your Profile first"
                }
                PendingStep::SetUpSecondFactor => {
                    "pending step set_up_second_factor: set up a second factor on your Profile first"
                }
            }));
        }
        Ok(caller)
    }

    /// D39: the caller of the RPCs a sign-in with a pending step may use
    /// (who am I, profile, password change, second factor set-up).
    pub(crate) async fn caller_setting_up<T>(
        &self,
        request: &Request<T>,
    ) -> Result<Caller, Status> {
        let mut caller = self.auth.authenticate(request.metadata()).await?;
        caller.address = crate::audit::address(request);
        caller.ticket = crate::audit::ticket(request)?;
        Span::current().record("principal", caller.principal.display().as_str());
        if let Some((account, token_id, hour)) = caller.token_use.clone() {
            self.record_token_use(&caller, account, token_id, hour)
                .await;
        }
        if let Some((principal, session_id, hour)) = caller.session_use.clone() {
            self.publish_quietly(
                &principal,
                format!("session-used:{session_id}:{hour}"),
                CommandBody::UserSessionUsed {
                    principal: principal.clone(),
                    session_id,
                    at: hour,
                },
            )
            .await;
        }
        Ok(caller)
    }

    /// D39: an API token's last use, best effort and unaudited.
    async fn record_token_use(
        &self,
        caller: &Caller,
        account: String,
        token_id: String,
        hour: i64,
    ) {
        self.publish_quietly(
            &caller.principal.display(),
            format!("token-used:{account}:{token_id}:{hour}"),
            CommandBody::UserTokenUsed {
                name: account,
                token_id,
                at: hour,
            },
        )
        .await;
    }

    /// Bookkeeping commands (uses, session records): best effort, unaudited.
    pub(crate) async fn publish_quietly(
        &self,
        issuer: &str,
        command_id: String,
        body: CommandBody,
    ) {
        let command = Command::new(command_id, issuer, body);
        let Some(publisher) = self.publisher.wait(Duration::from_millis(200)).await else {
            return;
        };
        let Ok(bytes) = command.to_bytes() else {
            return;
        };
        if let Err(e) = publisher
            .publish_json(EX_COMMANDS, command.routing_key(), &bytes)
            .await
        {
            warn!(error = %e, kind = command.routing_key(), "not recorded");
        }
    }

    /// D60: a new session answered (in a cookie when the web client asks
    /// for one) and recorded for the owner's session list.
    async fn session_response(
        &self,
        metadata: &tonic::metadata::MetadataMap,
        address: &str,
        name: &str,
        session: crate::auth::NewSession,
        pending: Option<PendingStep>,
    ) -> Response<api::LoginResponse> {
        let principal = Principal::user(name, &[]).display();
        let agent = metadata
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect();
        self.publish_quietly(
            &principal,
            format!("session:{}", session.id),
            CommandBody::UserSession(regencylib::model::SessionDoc {
                principal: principal.clone(),
                id: session.id.clone(),
                created_at: session.issued_at,
                expires_at: session.expires_at,
                address: address.to_string(),
                agent,
                last_used: None,
                revoked_at: None,
            }),
        )
        .await;
        let mut response = api::LoginResponse::new();
        response.set_expires_at(session.expires_at);
        response.set_pending_step(pending.map(PendingStep::as_str).unwrap_or_default());
        let cookie = metadata
            .get("regency-session-cookie")
            .is_some_and(|v| v.as_bytes() == b"1");
        if !cookie {
            response.set_token(session.token);
            return Response::new(response);
        }
        response.set_csrf(session.csrf);
        let max_age = session.expires_at - session.issued_at;
        let header =
            crate::auth::session_cookie_header(&session.token, max_age, self.secure_cookies);
        let mut response = Response::new(response);
        if let Ok(value) = header.parse() {
            response.metadata_mut().insert("set-cookie", value);
        }
        response
    }

    pub(crate) fn allow(
        &self,
        caller: &Caller,
        action: &str,
        resource: &Resource,
    ) -> Result<(), Status> {
        // D39: a read-only API token reads, whatever its account may do
        if !caller.scope.allows(action) {
            return Err(self.refused(caller, action, "(read-only API token)".to_string()));
        }
        if caller.bootstrap
            || self
                .view
                .authorizer()
                .is_authorized(&caller.principal, action, resource)
        {
            Ok(())
        } else {
            warn!(action, resource = ?resource, "denied");
            Err(self.refused(caller, action, format!("{resource:?}")))
        }
    }

    /// D37: a Cedar refusal, audited.
    pub(crate) fn refused(&self, caller: &Caller, action: &str, target: String) -> Status {
        let status = Status::permission_denied(format!("not allowed to {action} {target}"));
        self.audit.record(Entry {
            principal: caller.principal.display(),
            via: caller.via.as_str(),
            action,
            target,
            outcome: AuditOutcome::Denied,
            detail: "refused by the policies".to_string(),
            address: &caller.address,
            command_id: "",
        });
        status
    }

    pub(crate) fn host_resource(&self, host_id: &str) -> Resource {
        self.view.host_resource(host_id)
    }

    /// D47: see `WhoAmIResponse.apply`.
    fn apply_hint(&self, caller: &Caller) -> &'static str {
        if caller.bootstrap {
            return "unattended";
        }
        let (hostdefs, assignment_defs) = self.view.hostdefs();
        let authorizer = self.view.authorizer();
        let resources = Resource::hosts(&hostdefs, &assignment_defs);
        let mut hint = "";
        for resource in resources.values() {
            if authorizer.is_authorized(
                &caller.principal,
                regencylib::policy::APPLY_UNATTENDED,
                resource,
            ) {
                return "unattended";
            }
            if hint.is_empty()
                && authorizer.is_authorized(&caller.principal, APPLY_REQUEST, resource)
            {
                hint = "request";
            }
        }
        hint
    }

    pub(crate) async fn publish_command(
        &self,
        caller: &Caller,
        command_id: &str,
        body: CommandBody,
    ) -> Result<Response<api::Accepted>, Status> {
        self.publish_command_noted(caller, command_id, body, "")
            .await
    }

    /// [`Api::publish_command`] with `note` added to its audit entry.
    pub(crate) async fn publish_command_noted(
        &self,
        caller: &Caller,
        command_id: &str,
        body: CommandBody,
        note: &str,
    ) -> Result<Response<api::Accepted>, Status> {
        require(command_id, "command_id")?;
        if caller.scope != regencylib::identity::TokenScope::Full {
            return Err(Status::permission_denied(
                "a read-only API token cannot change anything",
            ));
        }
        // D44: a ticket, when the settings ask for one
        if caller.ticket.is_none() && body.needs_ticket() && self.view.require_ticket() {
            return Err(Status::failed_precondition(format!(
                "{TICKET_REQUIRED}: give the ticket or change number ({} needs one)",
                body.kind()
            )));
        }
        let command = Command::new(command_id, caller.principal.display(), body)
            .with_ticket(caller.ticket.clone());
        let publisher = self
            .publisher
            .wait(self.publish_wait)
            .await
            .ok_or_else(|| {
                Status::unavailable("RabbitMQ unavailable, retry with the same command_id")
            })?;
        let bytes = command.to_bytes().map_err(internal)?;
        let detail = [audit_detail(&command.body), note.to_string()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        let entry = |outcome, detail: String| Entry {
            principal: caller.principal.display(),
            via: caller.via.as_str(),
            action: command.routing_key(),
            target: command.body.target(),
            outcome,
            detail,
            address: &caller.address,
            command_id,
        };
        // D44: the audit entry is stored first; without it nothing is done
        let (before, after) = self.change_of(&command.body).await;
        self.audit
            .record_command(
                entry(AuditOutcome::Ok, detail),
                before,
                after,
                caller.ticket.as_deref(),
            )
            .await
            .map_err(|e| {
                Status::unavailable(format!(
                    "audit log unavailable, nothing done; retry with the same command_id: {e}"
                ))
            })?;
        if let Err(e) = publisher
            .publish_json(EX_COMMANDS, command.routing_key(), &bytes)
            .await
        {
            self.audit.record(entry(
                AuditOutcome::Failed,
                format!("not published after its audit entry: {e}"),
            ));
            return Err(Status::unavailable(format!(
                "command not accepted, retry: {e}"
            )));
        }
        info!(command_id, kind = command.routing_key(), "command accepted");
        let mut accepted = api::Accepted::new();
        accepted.set_command_id(command_id);
        Ok(Response::new(accepted))
    }

    /// D39: what a command changes, for the audit log (items without
    /// secrets only: catalog, schedules, policies, settings, service
    /// configuration, notification rules).
    async fn change_of(&self, body: &CommandBody) -> (Option<String>, Option<String>) {
        use crate::audit::snapshot;
        let stored = |db: &'static str, id: String| async move {
            self.view
                .couch
                .get::<Value>(db, &id)
                .await
                .ok()
                .flatten()
                .map(|s| s.doc)
                .and_then(|d| snapshot(&d))
        };
        match body {
            CommandBody::CatalogUpsert(item) => (
                self.view
                    .catalog_item(&item.doc_id())
                    .and_then(|i| snapshot(&i)),
                snapshot(item),
            ),
            CommandBody::CatalogDelete {
                doc_id,
                source_id: _,
            } => (
                self.view.catalog_item(doc_id).and_then(|i| snapshot(&i)),
                None,
            ),
            CommandBody::PolicyUpsert(policy) => (
                self.view
                    .policies()
                    .into_iter()
                    .find(|p| p.policy_id == policy.policy_id)
                    .and_then(|p| snapshot(&p)),
                snapshot(policy),
            ),
            CommandBody::PolicyDelete { policy_id } => (
                self.view
                    .policies()
                    .into_iter()
                    .find(|p| p.policy_id == *policy_id)
                    .and_then(|p| snapshot(&p)),
                None,
            ),
            CommandBody::SettingsSet { key, value } => (
                self.view.setting(key).and_then(|v| snapshot(&v)),
                snapshot(value),
            ),
            CommandBody::ScheduleUpsert(schedule) => (
                stored(
                    DB_ORDERS,
                    regencylib::model::schedule_doc_id(&schedule.schedule_id),
                )
                .await,
                snapshot(schedule),
            ),
            CommandBody::ScheduleDelete { schedule_id } => (
                stored(DB_ORDERS, regencylib::model::schedule_doc_id(schedule_id)).await,
                None,
            ),
            CommandBody::ConfigSet {
                service,
                pool,
                settings,
            } => (
                stored(
                    regencylib::model::DB_CONFIG,
                    regencylib::central::config_doc_id(service, pool.as_deref()),
                )
                .await,
                (!settings.is_empty()).then(|| snapshot(settings)).flatten(),
            ),
            CommandBody::SubscriptionUpsert(subscription) => (
                self.view
                    .collab
                    .subscription(&subscription.subscription_id)
                    .and_then(|s| snapshot(&s)),
                snapshot(subscription),
            ),
            CommandBody::SubscriptionDelete { subscription_id } => (
                self.view
                    .collab
                    .subscription(subscription_id)
                    .and_then(|s| snapshot(&s)),
                None,
            ),
            _ => (None, None),
        }
    }

    pub(crate) fn done<T>(
        &self,
        rpc: &str,
        started: Instant,
        result: Result<T, Status>,
    ) -> Result<T, Status> {
        let duration_ms = started.elapsed().as_millis() as u64;
        match &result {
            Ok(_) => {
                self.rpcs.with_label_values(&[rpc, "ok"]).inc();
                tracing::debug!(duration_ms, "rpc ok");
            }
            Err(status) => {
                self.rpcs
                    .with_label_values(&[rpc, &format!("{:?}", status.code())])
                    .inc();
                info!(duration_ms, code = ?status.code(), error = status.message(), "rpc failed");
            }
        }
        result
    }

    /// Retained months (`YYYYMM`) whose database with `prefix` exists, newest
    /// first. Derived from `retention_months` (D8), or
    /// `audit_retention_months` for the audit log (D44): `_all_dbs` is
    /// reserved to CouchDB server admins, which api is not.
    async fn retained_months(&self, prefix: &str) -> Result<Vec<String>, Status> {
        let settings = self
            .view
            .couch
            .get::<SettingsDoc>(DB_SETTINGS, SETTINGS_DOC_ID)
            .await
            .map_err(internal)?
            .map(|s| s.doc)
            .unwrap_or_default();
        let retention = if prefix == AUDIT_PREFIX {
            settings
                .audit_retention_months()
                .unwrap_or(regencylib::model::DEFAULT_AUDIT_RETENTION_MONTHS)
        } else {
            settings
                .retention_months()
                .unwrap_or(regencylib::model::DEFAULT_RETENTION_MONTHS)
        }
        .clamp(1, 120);
        let now = chrono::Utc::now();
        let mut months = Vec::new();
        // + 1: a month is dropped only once older than the retention (D8)
        for offset in 0..=(retention + 1) {
            let month = month_offset(now, -(offset as i32));
            if self
                .view
                .couch
                .db_exists(&format!("{prefix}{month}"))
                .await
                .map_err(internal)?
            {
                months.push(month);
            }
        }
        Ok(months)
    }

    async fn report_months(&self) -> Result<Vec<String>, Status> {
        self.retained_months(OUTCOMES_PREFIX).await
    }

    /// D7: append a cancel to regency.control, then publish CANCELLING.
    pub(crate) async fn request_cancel(
        &self,
        caller: &Caller,
        job_id: &str,
        job: &JobDoc,
    ) -> Result<(), Status> {
        // D7: append to regency.control, then CANCELLING
        let request = CancelRequest::new(job_id, &caller.principal.display());
        self.append_control(request.to_bytes().map_err(internal)?)
            .await
            .map_err(|e| Status::unavailable(format!("cancel not recorded, retry: {e}")))?;
        let event = LifecycleEvent::new(
            job_id,
            JobState::Cancelling,
            job.created_at,
            &job.origin,
            &job.host_id,
            job.mode,
        )
        .with_details(format!("by {}", caller.principal.display()));
        let publisher = self
            .publisher
            .wait(self.publish_wait)
            .await
            .ok_or_else(|| Status::unavailable("RabbitMQ unavailable"))?;
        publisher
            .publish_json(
                EX_LIFECYCLE,
                &event.routing_key(),
                &event.to_bytes().map_err(internal)?,
            )
            .await
            .map_err(|e| Status::unavailable(e.to_string()))?;
        Ok(())
    }

    /// D59: rollouts of the current and previous months.
    async fn rollout_docs(&self) -> Result<Vec<RolloutDoc>, Status> {
        let mut docs = Vec::new();
        for month in self.retained_months(JOBS_PREFIX).await?.into_iter().take(2) {
            let stored = self
                .view
                .couch
                .all_docs_prefix::<RolloutDoc>(&jobs_db(&month), "rollout:")
                .await
                .map_err(internal)?;
            docs.extend(stored.into_iter().map(|s| s.doc));
        }
        docs.sort_by_key(|doc| std::cmp::Reverse(doc.created_at));
        Ok(docs)
    }

    async fn rollout_doc(&self, rollout_id: &str) -> Result<RolloutDoc, Status> {
        for month in self.retained_months(JOBS_PREFIX).await? {
            if let Some(stored) = self
                .view
                .couch
                .get::<RolloutDoc>(
                    &jobs_db(&month),
                    &regencylib::rollout::rollout_doc_id(rollout_id),
                )
                .await
                .map_err(internal)?
            {
                return Ok(stored.doc);
            }
        }
        Err(Status::not_found(format!("no rollout {rollout_id}")))
    }

    /// The jobs of a rollout, by host.
    async fn rollout_jobs(
        &self,
        doc: &RolloutDoc,
    ) -> Result<std::collections::BTreeMap<String, Vec<JobDoc>>, Status> {
        let stored = self
            .view
            .couch
            .all_docs_prefix::<JobDoc>(
                &jobs_db(&regencylib::model::month_of(doc.created_at)),
                &doc.job_prefix,
            )
            .await
            .map_err(internal)?;
        let mut jobs: std::collections::BTreeMap<String, Vec<JobDoc>> = Default::default();
        for stored in stored {
            jobs.entry(stored.doc.host_id.clone())
                .or_default()
                .push(stored.doc);
        }
        Ok(jobs)
    }

    /// The counts of the wave in progress.
    async fn rollout_live(
        &self,
        doc: &RolloutDoc,
    ) -> Result<Option<regencylib::rollout::WaveCounts>, Status> {
        let Some(wave) = doc.waves.last().filter(|w| w.counts.is_none()) else {
            return Ok(None);
        };
        let jobs = self.rollout_jobs(doc).await?;
        Ok(Some(regencylib::rollout::wave_counts(
            doc,
            wave,
            &jobs,
            chrono::Utc::now(),
        )))
    }

    /// Whoever may read one of its hosts sees a rollout.
    fn rollout_readable(
        &self,
        caller: &Caller,
        cache: &mut DecisionCache,
        authorizer: &Authorizer,
        doc: &RolloutDoc,
    ) -> bool {
        caller.bootstrap
            || doc.author == caller.principal.display()
            || doc.hosts.iter().any(|host| {
                ApiRef {
                    view: self.view.clone(),
                }
                .readable(caller, cache, authorizer, host)
            })
    }

    pub(crate) async fn find_job(&self, job_id: &str) -> Result<Option<JobDoc>, Status> {
        for month in self.retained_months(JOBS_PREFIX).await? {
            if let Some(stored) = self
                .view
                .couch
                .get::<JobDoc>(&jobs_db(&month), &job_doc_id(job_id))
                .await
                .map_err(internal)?
            {
                return Ok(Some(stored.doc));
            }
        }
        Ok(None)
    }

    /// What a deleted Git source left behind is nobody's.
    fn source_exists(&self, source_id: &str) -> bool {
        self.view
            .catalog_item(&format!("source:{source_id}"))
            .is_some()
    }

    /// Deleting a Git source deletes its schedules and policies: the caller
    /// needs the rights to delete them.
    async fn allow_deleting_owned(&self, caller: &Caller, source_id: &str) -> Result<(), Status> {
        let schedules = self
            .view
            .couch
            .all_docs_prefix::<Schedule>(DB_ORDERS, "schedule:")
            .await
            .map_err(internal)?;
        for schedule in schedules.into_iter().map(|stored| stored.doc) {
            if schedule.source.as_deref() == Some(source_id) {
                self.allow(
                    caller,
                    "schedule.delete",
                    &Resource::Schedule(schedule.schedule_id),
                )?;
            }
        }
        for policy in self.view.policies() {
            if policy.source.as_deref() == Some(source_id) {
                self.allow(caller, "policy.delete", &Resource::Policy(policy.policy_id))?;
            }
        }
        Ok(())
    }

    /// D50: schedules from Git are edited in Git only (D11).
    async fn not_from_git_schedule(&self, schedule_id: &str) -> Result<(), Status> {
        let stored = self
            .view
            .couch
            .get::<Schedule>(DB_ORDERS, &format!("schedule:{schedule_id}"))
            .await
            .map_err(internal)?;
        match stored
            .and_then(|s| s.doc.source)
            .filter(|source| self.source_exists(source))
        {
            Some(source) => Err(Status::failed_precondition(format!(
                "schedule {schedule_id} comes from Git source {source}: edit it there"
            ))),
            None => Ok(()),
        }
    }

    /// RunNow's checks and command for `caller` (also a webhook's run_as,
    /// D65).
    pub(crate) async fn run_now_as(
        &self,
        caller: &Caller,
        message: &api::RunNowRequest,
    ) -> Result<Response<api::Accepted>, Status> {
        let job = mode_from(message.mode())?;
        let selector: HostSelector = selector_checked(message.selector())?;
        let pool = message.pool().to_string();
        if selector.is_empty() {
            return Err(Status::invalid_argument("the host selector is empty"));
        }
        // D64: a runbook on its own, its inputs checked now
        let runbook = if message.has_runbook() {
            if job != regent_sdk::task::Mode::Apply {
                return Err(Status::invalid_argument("a runbook run is an Apply"));
            }
            if message.has_waves() || !message.ad_hoc_yaml().to_string().trim().is_empty() {
                return Err(Status::invalid_argument(
                    "a runbook run takes no ad hoc state and no waves",
                ));
            }
            Some(runbook_call_from(
                message.runbook(),
                self.view.assignments().runbooks(),
            )?)
        } else {
            None
        };
        // D59: only an Apply of assignments goes in waves
        let waves = if message.has_waves() {
            if job != regent_sdk::task::Mode::Apply {
                return Err(Status::invalid_argument("only an Apply goes in waves"));
            }
            if !message.ad_hoc_yaml().to_string().trim().is_empty() {
                return Err(Status::invalid_argument(
                    "an ad hoc run does not go in waves",
                ));
            }
            Some(wave_plan_from(message.waves())?)
        } else {
            None
        };
        // D23: an ad hoc raw state, or each host's effective state
        let yaml = message.ad_hoc_yaml().to_string();
        let ad_hoc = if yaml.trim().is_empty() {
            None
        } else {
            let state = ad_hoc_state_from_yaml(&yaml).map_err(|e| {
                Status::invalid_argument(format!("not an attribute or an Ansible role (YAML): {e}"))
            })?;
            match &state {
                CatalogState::Embedded(state) if state.attributes.is_empty() => {
                    return Err(Status::invalid_argument("no attribute to run"));
                }
                CatalogState::Embedded(_) => {}
                // D33: its Git source must be synced
                CatalogState::Ansible(_) => {
                    self.view
                        .assignments()
                        .ad_hoc_state(&state)
                        .map_err(Status::failed_precondition)?;
                }
            }
            Some(state)
        };
        // D66: the definitions this run uses, whatever changes before it runs
        let runbooks = {
            let assignments = self.view.assignments();
            match (&runbook, &ad_hoc) {
                (Some(call), _) => assignments
                    .runbooks()
                    .get(&call.name)
                    .map(|definition| vec![definition.clone()]),
                (None, Some(state)) => assignments
                    .ad_hoc_state(state)
                    .and_then(|state| assignments.runbooks().for_state(&state)),
                (None, None) => Ok(Vec::new()),
            }
            .map_err(Status::failed_precondition)?
        };
        let runbook_versions = self.view.assignments().runbooks().versions(&runbooks);
        // D16: Cedar checks the resolved hosts
        let (hostdefs, assignment_defs) = self.view.hostdefs();
        let resolution = resolve_with_agents(
            &selector,
            &hostdefs,
            &self.view.agents(),
            &assignment_defs,
            &DefaultPools::default(),
            None,
        );
        if resolution.targets.is_empty() {
            return Err(Status::failed_precondition(
                "the selector matches no runnable host",
            ));
        }
        if ad_hoc.is_none() && runbook.is_none() {
            let assignments = self.view.assignments();
            let ready = resolution.targets.iter().any(|t| {
                matches!(
                    assignments.effective(&t.labels),
                    Effective::Ready {
                        layers: _,
                        state: _,
                        revision: _
                    }
                )
            });
            if !ready {
                return Err(Status::failed_precondition(
                    "no selected host has a valid assignment (D29): nothing to run",
                ));
            }
        }
        let authorizer = self.view.authorizer();
        let resources = if caller.bootstrap {
            Default::default()
        } else {
            Resource::hosts(&hostdefs, &assignment_defs)
        };
        let denied = |actions: &[&str]| -> Vec<&str> {
            resolution
                .targets
                .iter()
                .filter(|t| {
                    let resource = resources
                        .get(&t.host_id)
                        .cloned()
                        .unwrap_or_else(|| self.view.host_resource(&t.host_id));
                    !caller.bootstrap
                        && !actions
                            .iter()
                            .any(|a| authorizer.is_authorized(&caller.principal, a, &resource))
                })
                .map(|t| t.host_id.as_str())
                .collect()
        };
        // D47: at once with `apply.unattended` on every host, else an
        // approval request when `apply.request` covers the rest
        let action = job_action(job);
        let unattended = denied(&[action]);
        let path = if unattended.is_empty() {
            ApplyPath::Unattended
        } else if job != regent_sdk::task::Mode::Apply {
            return Err(self.refused(caller, action, format!("{unattended:?}")));
        } else {
            let refused = denied(&[action, APPLY_REQUEST]);
            if !refused.is_empty() {
                return Err(self.refused(caller, APPLY_REQUEST, format!("{refused:?}")));
            }
            ApplyPath::Request
        };
        if runbook.is_some() {
            let refused = denied(&[RUNBOOK_RUN]);
            if !refused.is_empty() {
                return Err(self.refused(caller, RUNBOOK_RUN, format!("{refused:?}")));
            }
        }
        // D45: paused hosts only when the caller confirms (and may
        // pause them)
        let paused: Vec<(String, HostPause)> = if job == regent_sdk::task::Mode::Apply {
            resolution
                .targets
                .iter()
                .filter_map(|t| {
                    self.view
                        .pause_of(&t.host_id)
                        .map(|p| (t.host_id.clone(), p))
                })
                .collect()
        } else {
            Vec::new()
        };
        if !paused.is_empty() {
            if !message.confirm_paused() {
                let list: Vec<String> = paused
                    .iter()
                    .map(|(host, pause)| format!("{host} ({})", pause.reason))
                    .collect();
                return Err(Status::failed_precondition(format!(
                    "{HOST_PAUSED}{}",
                    list.join(", ")
                )));
            }
            let hosts: Vec<&str> = paused.iter().map(|(host, _)| host.as_str()).collect();
            let refused = denied(&[HOST_PAUSE]);
            let refused: Vec<&&str> = hosts.iter().filter(|h| refused.contains(h)).collect();
            if !refused.is_empty() {
                return Err(self.refused(caller, HOST_PAUSE, format!("{refused:?}")));
            }
        }
        let run = RunCommand {
            selector,
            ad_hoc,
            mode: job,
            pool: (!pool.is_empty()).then_some(pool),
            repl: None,
            runbook,
            runbook_versions,
            runbooks,
            ignore_pause: !paused.is_empty(),
            author_groups: if waves.is_some() {
                caller.principal.groups.clone()
            } else {
                Vec::new()
            },
            waves,
        };
        let rollout = run.waves.is_some();
        // D38: concurrent Applies, change freeze
        let hosts: Vec<String> = resolution
            .targets
            .iter()
            .map(|t| t.host_id.clone())
            .collect();
        let command_id = message.command_id().to_string();
        match self
            .gate_apply(
                caller,
                &command_id,
                &run,
                &hosts,
                path,
                message.confirm_concurrent(),
                &message.reason().to_string(),
            )
            .await?
        {
            Gate::Answered(answer) => Ok(answer),
            Gate::Run(note) => {
                let mut answer = self
                    .publish_command_noted(caller, &command_id, CommandBody::Run(run), &note)
                    .await?;
                if rollout {
                    answer.get_mut().set_rollout_id(command_id);
                }
                Ok(answer)
            }
        }
    }

    fn not_from_git_policy(&self, policy_id: &str) -> Result<(), Status> {
        match self
            .view
            .policies()
            .into_iter()
            .find(|p| p.policy_id == policy_id)
            .and_then(|p| p.source)
            .filter(|source| self.source_exists(source))
        {
            Some(source) => Err(Status::failed_precondition(format!(
                "policy {policy_id} comes from Git source {source}: edit it there"
            ))),
            None => Ok(()),
        }
    }

    /// D50: turning a Git source's `schedules/` or `policies/` on takes the
    /// rights they give whoever commits there; its schedules run as the
    /// caller (re-checked at fire time, D12).
    fn stamp_source_sync(&self, caller: &Caller, source: &mut SourceDef) -> Result<(), Status> {
        if source.sync.schedules {
            self.allow(
                caller,
                "schedule.upsert",
                &Resource::Schedule(source.source_id.clone()),
            )?;
        }
        if source.sync.policies {
            self.allow(
                caller,
                "policy.upsert",
                &Resource::Policy(source.source_id.clone()),
            )?;
        }
        if (source.sync.schedules || source.sync.policies) && source.kind != SourceKind::Git {
            return Err(Status::invalid_argument(
                "schedules / policies from a source: Git sources only",
            ));
        }
        (source.sync.run_as, source.sync.run_as_groups) = if source.sync.schedules {
            (
                Some(caller.principal.display()),
                caller.principal.groups.clone(),
            )
        } else {
            (None, Vec::new())
        };
        Ok(())
    }

    fn catalog_resource(&self, item: &CatalogItem) -> Resource {
        match &item.body {
            CatalogBody::Source(d) => Resource::Source(d.source_id.clone()),
            CatalogBody::Inventory(d) => Resource::Source(d.source_id.clone()),
            // D29: the assignments its labels put it in
            CatalogBody::Hostdef(d) => Resource::host_of(&d.host_id, [d], &self.view.hostdefs().1),
            CatalogBody::DesiredState(d) => {
                Resource::DesiredState(format!("{}/{}", d.source_id, d.name))
            }
            // D29: in its source
            CatalogBody::Assignment(d) => Resource::Assignment(d.reference()),
            CatalogBody::SourceRevision(d) => Resource::Source(d.source_id.clone()),
            CatalogBody::Labels(d) => Resource::Source(d.source_id.clone()),
            CatalogBody::CollectorStatus(d) => Resource::Source(d.source_id.clone()),
            // D61: in its source
            CatalogBody::Credential(d) => Resource::Source(d.source_id.clone()),
            // D64: in its source
            CatalogBody::Runbook(d) => Resource::Source(d.source_id.clone()),
            CatalogBody::RunbookFiles(d) => Resource::Source(d.source_id.clone()),
        }
    }

    /// D66: a runbook links to Git sources its author may read; its own
    /// files stay within the size limit.
    fn check_links(&self, caller: &Caller, def: &RunbookDef) -> Result<(), Status> {
        for source in def.linked_sources() {
            let git = self
                .view
                .catalog_item(&format!("source:{source}"))
                .is_some_and(|item| {
                    matches!(item.body, CatalogBody::Source(source) if source.kind == SourceKind::Git)
                });
            if !git {
                return Err(Status::failed_precondition(format!(
                    "{source} is not a Git source of the catalog"
                )));
            }
            self.allow(caller, "read", &Resource::Source(source))?;
        }
        let max = self.view.runbook_files_max_bytes();
        let size: u64 = def
            .runbook
            .scripts()
            .map(|script| regencylib::model::files_bytes(&script.files))
            .sum();
        if size > max {
            return Err(Status::invalid_argument(format!(
                "the runbook's files are {size} bytes, more than runbook_files_max_bytes ({max})"
            )));
        }
        Ok(())
    }

    /// The newest run of the runbook on its own, among the hosts the caller
    /// may read ([`LAST_RUNS_READ`]).
    async fn last_runbook_run(
        &self,
        caller: &Caller,
        name: &str,
    ) -> Result<Option<JobDoc>, Status> {
        let authorizer = self.view.authorizer();
        let mut cache = DecisionCache::default();
        for month in self.report_months().await? {
            let rows = self
                .view
                .couch
                .view::<Value, Value>(
                    &jobs_db(&month),
                    "regency",
                    "by_runbook",
                    &[
                        ("startkey", json!([name, {}])),
                        ("endkey", json!([name])),
                        ("descending", json!(true)),
                        ("include_docs", json!(true)),
                        ("limit", json!(LAST_RUNS_READ)),
                    ],
                )
                .await;
            let rows = match rows {
                Ok(rows) => rows,
                // a month kept from before this view
                Err(e) if e.is_not_found() => continue,
                Err(e) => return Err(internal(e)),
            };
            let last = rows
                .into_iter()
                .filter_map(|row| serde_json::from_value::<JobDoc>(row.doc?).ok())
                .find(|job| {
                    caller.bootstrap
                        || cache.allowed(
                            &authorizer,
                            &caller.principal,
                            &self.host_resource(&job.host_id),
                        )
                });
            if last.is_some() {
                return Ok(last);
            }
        }
        Ok(None)
    }

    /// D66: a source runbooks take scripts from stays until they leave it.
    fn check_unlinked(&self, source_id: &str) -> Result<(), Status> {
        let assignments = self.view.assignments();
        let users: Vec<String> = assignments
            .runbooks()
            .iter()
            .filter(|def| def.source_id != source_id && def.linked_sources().contains(source_id))
            .map(RunbookDef::reference)
            .collect();
        if users.is_empty() {
            return Ok(());
        }
        Err(Status::failed_precondition(format!(
            "source {source_id} holds scripts of {} runbook(s): {}",
            users.len(),
            users.join(", ")
        )))
    }

    /// D61: a definition names an existing credential that fits its
    /// connection; a credential changed still fits every definition naming
    /// it.
    fn check_credentials(&self, item: &CatalogItem) -> Result<(), Status> {
        match &item.body {
            CatalogBody::Hostdef(def) => {
                let Some(reference) = &def.credential else {
                    return Ok(());
                };
                let credential = regencylib::model::credential_doc_id(reference)
                    .and_then(|id| self.view.catalog_item(&id))
                    .and_then(|item| match item.body {
                        CatalogBody::Credential(credential) => Some(credential),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        Status::failed_precondition(format!("no credential {reference}"))
                    })?;
                regencylib::credential::apply(&mut def.builder.clone(), &credential)
                    .map_err(Status::invalid_argument)
            }
            CatalogBody::Credential(credential) => {
                let reference = credential.reference();
                let (defs, _) = self.view.hostdefs();
                for def in defs
                    .iter()
                    .filter(|d| d.credential.as_deref() == Some(reference.as_str()))
                {
                    regencylib::credential::apply(&mut def.builder.clone(), credential).map_err(
                        |e| Status::failed_precondition(format!("host {}: {e}", def.host_id)),
                    )?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// D33 checks of a catalog item before it is saved: a source's revision
    /// is never written by a client; an Ansible state names the Git source
    /// holding its role; no stack mixes engines.
    fn check_engines(&self, item: &CatalogItem) -> Result<(), Status> {
        let assignments = self.view.assignments();
        let mixed = |stack: &[String], replaced: Option<(&str, EngineKind)>| {
            let engines: std::collections::BTreeSet<&str> = stack
                .iter()
                .filter_map(|state| match replaced {
                    Some((reference, engine)) if reference == state => Some(engine),
                    _ => assignments.state_engine(state),
                })
                .map(|engine| engine.as_str())
                .collect();
            engines.len() > 1
        };
        match &item.body {
            CatalogBody::SourceRevision(_) => Err(Status::invalid_argument(
                "a source's revision is set by its synchronization only",
            )),
            CatalogBody::RunbookFiles(_) => Err(Status::invalid_argument(
                "a linked script's files are read by its source's synchronization only (D66)",
            )),
            CatalogBody::Labels(_) | CatalogBody::CollectorStatus(_) => {
                Err(Status::invalid_argument(
                    "collected labels are written by their source's collector only (D58)",
                ))
            }
            CatalogBody::Assignment(def) if mixed(&def.desired_states, None) => {
                Err(Status::failed_precondition(format!(
                    "assignment {}: its desired states are of different engines; a stack has one engine",
                    def.reference()
                )))
            }
            CatalogBody::Assignment(def)
                if !def.exclude.is_empty()
                    && def.desired_states.iter().any(|state| {
                        assignments.state_engine(state) == Some(EngineKind::Ansible)
                    }) =>
            {
                Err(Status::invalid_argument(format!(
                    "assignment {}: excluded rules are for Regent states (Ansible content: not yet)",
                    def.reference()
                )))
            }
            CatalogBody::DesiredState(def) => {
                let reference = format!("{}/{}", def.source_id, def.name);
                if let CatalogState::Ansible(state) = &def.state {
                    let content = state.content.as_deref().ok_or_else(|| {
                        Status::invalid_argument(
                            "an Ansible desired state names the Git source holding its role (Content)",
                        )
                    })?;
                    let git = self
                        .view
                        .catalog_item(&format!("source:{content}"))
                        .is_some_and(|item| match item.body {
                            CatalogBody::Source(source) => source.kind == SourceKind::Git,
                            CatalogBody::Inventory(_)
                            | CatalogBody::Hostdef(_)
                            | CatalogBody::DesiredState(_)
                            | CatalogBody::Assignment(_)
                            | CatalogBody::SourceRevision(_)
                            | CatalogBody::Labels(_)
                            | CatalogBody::CollectorStatus(_)
                            | CatalogBody::Credential(_)
                            | CatalogBody::Runbook(_)
                            | CatalogBody::RunbookFiles(_) => false,
                        });
                    if !git {
                        return Err(Status::failed_precondition(format!(
                            "{content} is not a Git source of the catalog"
                        )));
                    }
                }
                let engine = def.state.engine();
                match assignments
                    .iter()
                    .find(|a| mixed(&a.desired_states, Some((&reference, engine))))
                {
                    Some(assignment) => Err(Status::failed_precondition(format!(
                        "assignment {} would mix engines: change it first",
                        assignment.reference()
                    ))),
                    None => Ok(()),
                }
            }
            CatalogBody::Source(_)
            | CatalogBody::Inventory(_)
            | CatalogBody::Hostdef(_)
            | CatalogBody::Assignment(_)
            | CatalogBody::Credential(_)
            | CatalogBody::Runbook(_) => Ok(()),
        }
    }

    /// D36: the caller's own local user account (not a service account, not
    /// an OIDC user of the same name).
    fn local_user(&self, caller: &Caller) -> Option<UserDoc> {
        if !matches!(caller.via, Via::Session | Via::Anonymous)
            || caller.principal.kind != PrincipalKind::User
        {
            return None;
        }
        self.view
            .user(&caller.principal.name)
            .filter(|u| u.account == AccountKind::User)
    }

    /// D36: every session of the caller issued before now ends; this one
    /// goes on with the new token answered.
    async fn end_other_sessions(
        &self,
        metadata: &tonic::metadata::MetadataMap,
        caller: &Caller,
        command_id: &str,
        password_hash: Option<String>,
    ) -> Result<Response<api::LoginResponse>, Status> {
        let now = chrono::Utc::now().timestamp();
        let name = caller.principal.name.clone();
        let changed = password_hash.is_some();
        self.publish_command(
            caller,
            command_id,
            CommandBody::UserCredentials {
                name: name.clone(),
                password_hash,
                sessions_after: now,
            },
        )
        .await?;
        info!(user = %name, password_changed = changed, "other sessions ended");
        let session = self.auth.session_at(&name, now)?;
        // this session goes on under a new id: the old one is ended
        if let Some(old) = &caller.session {
            self.publish_quietly(
                &caller.principal.display(),
                format!("session-revoke:{old}"),
                CommandBody::UserSessionRevoke {
                    principal: caller.principal.display(),
                    session_id: old.clone(),
                },
            )
            .await;
        }
        Ok(self
            .session_response(metadata, &caller.address, &name, session, None)
            .await)
    }

    /// D37: the caller's own local account, signed in with a password, able
    /// to have a second factor.
    fn mfa_user(&self, caller: &Caller) -> Result<UserDoc, Status> {
        let user = self
            .local_user(caller)
            .filter(|u| u.password_hash.is_some())
            .ok_or_else(|| {
                Status::failed_precondition(
                    "only local users signed in with a password have a second factor here",
                )
            })?;
        if !self.auth.password_login_allowed(&user.name) {
            return Err(Status::failed_precondition(
                "password login is disabled at security level 3",
            ));
        }
        Ok(user)
    }

    /// D37: sensitive changes of one's own account ask for the password.
    async fn confirm_password(
        &self,
        caller: &Caller,
        action: &str,
        password: &str,
    ) -> Result<(), Status> {
        if self
            .auth
            .check_password(&caller.principal.name, password)
            .await
        {
            return Ok(());
        }
        self.audit.record(Entry {
            principal: caller.principal.display(),
            via: caller.via.as_str(),
            action,
            target: caller.principal.name.clone(),
            outcome: AuditOutcome::Denied,
            detail: "wrong current password".to_string(),
            address: &caller.address,
            command_id: "",
        });
        Err(Status::permission_denied("the current password is wrong"))
    }

    async fn new_recovery_codes(
        &self,
        caller: &Caller,
        command_id: &str,
        change: impl FnOnce(Vec<String>) -> MfaChange,
    ) -> Result<Response<api::RecoveryCodes>, Status> {
        let (codes, hashes) = crate::mfa::new_recovery_codes();
        self.publish_command(
            caller,
            command_id,
            CommandBody::UserMfa {
                name: caller.principal.name.clone(),
                change: change(hashes),
            },
        )
        .await?;
        let mut response = api::RecoveryCodes::new();
        for code in codes {
            response.codes_mut().push(code);
        }
        Ok(Response::new(response))
    }

    /// D37: up to `limit` matching entries older than `before`, newest
    /// first, and where the next page starts.
    async fn audit_page(
        &self,
        filter: &AuditFilter,
        before: Option<String>,
        limit: usize,
    ) -> Result<(Vec<AuditEvent>, Option<String>), Status> {
        let first_month = before.as_deref().and_then(audit_month);
        let mut events = Vec::new();
        let mut scanned = 0;
        for month in self.retained_months(AUDIT_PREFIX).await? {
            if first_month.as_ref().is_some_and(|first| month > *first) {
                continue;
            }
            let db = audit_db(&month);
            let mut exclusive = before
                .as_ref()
                .filter(|_| first_month.as_deref() == Some(month.as_str()))
                .cloned();
            loop {
                let start = match &exclusive {
                    Some(id) => regencylib::model::audit_doc_id(id),
                    None => "audit:\u{fff0}".to_string(),
                };
                let docs = self
                    .view
                    .couch
                    .all_docs_range::<AuditEvent>(&db, &start, "audit:", true, AUDIT_BATCH + 1)
                    .await
                    .map_err(internal)?;
                let full = docs.len() > AUDIT_BATCH;
                let mut last = None;
                for stored in docs {
                    if exclusive.as_deref() == Some(stored.doc.id.as_str()) {
                        continue;
                    }
                    scanned += 1;
                    last = Some(stored.doc.id.clone());
                    if filter.matches(&stored.doc) {
                        events.push(stored.doc);
                        if events.len() == limit {
                            return Ok((events, last));
                        }
                    }
                    if scanned >= AUDIT_SCAN {
                        return Ok((events, last));
                    }
                }
                match last {
                    Some(id) if full => exclusive = Some(id),
                    _ => break,
                }
            }
        }
        Ok((events, None))
    }

    async fn upsert_user(
        &self,
        caller: &Caller,
        command_id: &str,
        user: UserDoc,
    ) -> Result<Response<api::Accepted>, Status> {
        self.publish_command(caller, command_id, CommandBody::UserUpsert(user))
            .await
    }
}

/// D12 local passwords.
const MIN_PASSWORD: usize = 12;
/// D53: per account.
const MAX_SECURITY_KEYS: usize = 10;

/// D44: start of the refusal of a command without a ticket (clients ask for
/// one when they see it).
pub(crate) const TICKET_REQUIRED: &str = "ticket required";

/// D45: start of the refusal of an Apply on paused hosts (clients ask the
/// caller to confirm when they see it).
pub(crate) const HOST_PAUSED: &str = "host paused: ";

/// D37: what the audit log adds to a command's kind and target.
fn audit_detail(body: &CommandBody) -> String {
    match body {
        CommandBody::UserCredentials {
            name: _,
            password_hash,
            sessions_after: _,
        } => if password_hash.is_some() {
            "password changed, other sessions ended"
        } else {
            "other sessions ended"
        }
        .to_string(),
        CommandBody::UserMfa { name: _, change } => match change {
            MfaChange::Enable(_) => "second factor enabled",
            MfaChange::Disable => "second factor removed",
            MfaChange::UseRecoveryCode { code_hash: _ } => "recovery code used",
            MfaChange::NewRecoveryCodes { code_hashes: _ } => "new recovery codes",
            MfaChange::Reseal { from: _, to: _ } => "second factor sealed with the current key",
            MfaChange::RemoveTotp => "authenticator app removed",
            MfaChange::RemoveKey { id: _ } => "security key removed",
            MfaChange::KeyUsed {
                id: _,
                credential: _,
                at: _,
            } => "security key used",
            MfaChange::AddKey {
                key,
                recovery_codes: _,
            } => return format!("security key added: {}", key.name),
        }
        .to_string(),
        CommandBody::UserUpsert(user) => {
            let mut parts = vec![format!(
                "groups: {}",
                user.groups.iter().cloned().collect::<Vec<_>>().join(", ")
            )];
            if user.account == AccountKind::ServiceAccount {
                parts.push(format!("kind: {}", user.actor().as_str()));
            }
            if user.disabled {
                parts.push("disabled".to_string());
            }
            parts.join("; ")
        }
        CommandBody::UserTokenAdd { name: _, token } => {
            format!("API token created: {}", token.name)
        }
        CommandBody::UserTokenRevoke {
            name: _,
            token_id: _,
        } => "API token revoked".to_string(),
        CommandBody::HostPause(pause) => match pause.until {
            Some(until) => format!(
                "until {}: {}",
                until.format("%Y-%m-%d %H:%M UTC"),
                pause.reason
            ),
            None => format!("until resumed: {}", pause.reason),
        },
        _ => String::new(),
    }
}

fn preferences_message(preferences: &Preferences) -> api::Preferences {
    let Preferences {
        theme,
        timestamps,
        timezone,
        start_page,
        density,
        date_format,
        sidebar,
        columns,
        tables,
        default_views,
        map,
        masthead_hidden,
    } = preferences;
    let mut message = api::Preferences::new();
    message.set_theme(theme.as_str());
    message.set_timestamps(timestamps.as_str());
    message.set_timezone(timezone.as_str());
    message.set_start_page(start_page.as_str());
    message.set_density(density.as_str());
    message.set_date_format(date_format.as_str());
    let mut side = api::SidebarPrefs::new();
    for route in &sidebar.hidden {
        side.hidden_mut().push(route.as_str());
    }
    for route in &sidebar.order {
        side.order_mut().push(route.as_str());
    }
    for pin in &sidebar.pinned {
        let mut entry = api::PinnedEntry::new();
        entry.set_label(pin.label.as_str());
        entry.set_path(pin.path.as_str());
        side.pinned_mut().push(entry);
    }
    message.set_sidebar(side);
    for (table, ids) in columns {
        let mut entry = api::TableColumns::new();
        entry.set_table(table.as_str());
        for id in ids {
            entry.columns_mut().push(id.as_str());
        }
        message.columns_mut().push(entry);
    }
    for (table, prefs) in tables {
        let mut entry = api::TablePrefs::new();
        entry.set_table(table.as_str());
        entry.set_page_size(prefs.page_size);
        entry.set_sort(prefs.sort.as_str());
        message.tables_mut().push(entry);
    }
    for (page, view) in default_views {
        let mut entry = api::DefaultView::new();
        entry.set_page(page.as_str());
        entry.set_view_id(view.as_str());
        message.default_views_mut().push(entry);
    }
    let mut map_message = api::MapPrefs::new();
    map_message.set_display(map.display.as_str());
    for key in &map.label_keys {
        map_message.label_keys_mut().push(key.as_str());
    }
    map_message.set_names(map.names.as_str());
    for badge in &map.hidden_badges {
        map_message.hidden_badges_mut().push(badge.as_str());
    }
    message.set_map(map_message);
    for counter in masthead_hidden {
        message.masthead_hidden_mut().push(counter.as_str());
    }
    message
}

fn preferences_of(message: api::PreferencesView<'_>) -> Preferences {
    let strings = |list: protobuf::RepeatedView<'_, protobuf::ProtoString>| {
        list.iter().map(|s| s.to_string()).collect::<Vec<_>>()
    };
    let sidebar = message.sidebar();
    let map = message.map();
    Preferences {
        theme: message.theme().to_string(),
        timestamps: message.timestamps().to_string(),
        timezone: message.timezone().to_string(),
        start_page: match message.start_page().to_string().as_str() {
            // removed page: a profile still holding it must stay savable
            "attention" => String::new(),
            page => page.to_string(),
        },
        density: message.density().to_string(),
        date_format: message.date_format().to_string(),
        sidebar: regencylib::model::SidebarPrefs {
            hidden: strings(sidebar.hidden()),
            order: strings(sidebar.order()),
            pinned: sidebar
                .pinned()
                .iter()
                .map(|p| regencylib::model::Pinned {
                    label: p.label().to_string(),
                    path: p.path().to_string(),
                })
                .collect(),
        },
        columns: message
            .columns()
            .iter()
            .map(|c| (c.table().to_string(), strings(c.columns())))
            .collect(),
        tables: message
            .tables()
            .iter()
            .map(|t| {
                (
                    t.table().to_string(),
                    regencylib::model::TablePrefs {
                        page_size: t.page_size(),
                        sort: t.sort().to_string(),
                    },
                )
            })
            .collect(),
        default_views: message
            .default_views()
            .iter()
            .filter(|v| !v.view_id().is_empty())
            .map(|v| (v.page().to_string(), v.view_id().to_string()))
            .collect(),
        map: regencylib::model::MapPrefs {
            display: map.display().to_string(),
            label_keys: strings(map.label_keys()),
            names: map.names().to_string(),
            hidden_badges: strings(map.hidden_badges()),
        },
        masthead_hidden: strings(message.masthead_hidden()),
    }
}

/// D37: ListAuditEvents' filters; empty = any.
struct AuditFilter {
    principal: String,
    action: String,
    outcome: String,
    text: String,
}

impl AuditFilter {
    fn matches(&self, event: &AuditEvent) -> bool {
        (self.principal.is_empty() || event.principal.to_lowercase().contains(&self.principal))
            && event.action.starts_with(&self.action)
            && (self.outcome.is_empty() || event.outcome.as_str() == self.outcome)
            && (self.text.is_empty()
                || [&event.target, &event.detail, &event.address, &event.ticket]
                    .iter()
                    .any(|field| field.to_lowercase().contains(&self.text)))
    }
}

/// Entries read per request at most: a page may come back short, with a
/// `next_before` to go on.
const AUDIT_SCAN: usize = 10_000;
const AUDIT_BATCH: usize = 250;

/// `YYYYMM` of an audit id (`{Unix ms}-…`).
fn audit_month(id: &str) -> Option<String> {
    let ms: i64 = id.split('-').next()?.parse().ok()?;
    chrono::DateTime::from_timestamp_millis(ms).map(regencylib::model::month_of)
}

fn audit_message(event: AuditEvent) -> api::AuditEvent {
    let mut message = api::AuditEvent::new();
    message.set_at(event.at.timestamp_millis());
    message.set_id(event.id);
    message.set_principal(event.principal);
    message.set_via(event.via);
    message.set_action(event.action);
    message.set_target(event.target);
    message.set_outcome(event.outcome.as_str());
    message.set_detail(event.detail);
    message.set_address(event.address);
    message.set_command_id(event.command_id);
    message.set_before(event.before.unwrap_or_default());
    message.set_after(event.after.unwrap_or_default());
    message.set_kind(event.kind);
    message.set_ticket(event.ticket);
    message
}

fn blame_message(blame: &regencylib::assignment::Blame) -> api::AttributeBlame {
    let mut message = api::AttributeBlame::new();
    message.set_origin(blame.origin.as_str());
    for state in &blame.overrides {
        message.overrides_mut().push(state.as_str());
    }
    message.set_assignment(blame.assignment.as_str());
    for assignment in &blame.also_in {
        message.also_in_mut().push(assignment.as_str());
    }
    message
}

/// D33: an Ansible stack's final state; `assignment` empty in ComposeStates.
fn ansible_message(
    assignment: &str,
    composition: &regencylib::assignment::AnsibleComposition,
) -> Result<api::AnsibleComposition, Status> {
    let mut message = api::AnsibleComposition::new();
    message.set_assignment(assignment);
    message.set_content(composition.content.as_str());
    for (role, blame) in &composition.roles {
        let mut entry = api::AnsibleRole::new();
        entry.set_role(role.as_str());
        entry.set_blame(blame_message(blame));
        message.roles_mut().push(entry);
    }
    message.set_vars_json(serde_json::to_string(&composition.vars).map_err(internal)?);
    for (key, blame) in &composition.var_blame {
        message
            .var_blame_mut()
            .insert(key.as_str(), blame_message(blame));
    }
    for warning in &composition.warnings {
        message.warnings_mut().push(warning_message(warning));
    }
    Ok(message)
}

fn warning_message(warning: &regencylib::assignment::Warning) -> api::CompositionWarning {
    let mut message = api::CompositionWarning::new();
    message.set_message(warning.message.as_str());
    for position in &warning.attributes {
        message.attributes_mut().push(*position as u32);
    }
    message
}

/// Does a job match a WatchJobs filter (host ids: `None` = any)?
enum JobFilter {
    Job(String),
    Origin(String),
    Hosts(Option<HashSet<String>>),
}

impl JobFilter {
    /// D34: REPL jobs only match a filter naming them (their job id, or their
    /// session as origin): never the map, the Jobs page or a host's jobs.
    fn matches(&self, job: &JobDoc) -> bool {
        match self {
            JobFilter::Job(id) => job.job_id == *id,
            JobFilter::Origin(origin) => job.origin == *origin,
            JobFilter::Hosts(_) if job.repl.is_some() => false,
            JobFilter::Hosts(None) => true,
            JobFilter::Hosts(Some(ids)) => ids.contains(&job.host_id),
        }
    }
}

/// Rows read per view query of a job snapshot.
const SNAPSHOT_LIMIT: usize = 5000;

/// Up to this many hosts, a host filter reads each host's jobs (`by_host`)
/// instead of the newest jobs of the fleet: none of them is left out.
const SNAPSHOT_PER_HOST_MAX: usize = 200;

/// The jobs a `WatchJobs` stream starts with (and reads again after a lag):
/// those created since `since` in the current and previous month, jobs in
/// progress first, and whether older jobs of the period were left out. Not
/// yet checked against the filter's hosts or Cedar.
async fn job_snapshot(
    view: &View,
    filter: &JobFilter,
    since: chrono::DateTime<chrono::Utc>,
) -> (Vec<JobDoc>, bool) {
    let mut all = Vec::new();
    let mut truncated = false;
    let now = chrono::Utc::now();
    for month in [month_offset(now, 0), month_offset(now, -1)] {
        let db = jobs_db(&month);
        let docs: Vec<JobDoc> = match filter {
            JobFilter::Job(id) => view
                .couch
                .get::<JobDoc>(&db, &job_doc_id(id))
                .await
                .ok()
                .flatten()
                .map(|s| vec![s.doc])
                .unwrap_or_default(),
            JobFilter::Origin(origin) => view
                .couch
                .view::<Value, Value>(
                    &db,
                    "regency",
                    "by_origin",
                    &[
                        ("startkey", json!([origin, {}])),
                        ("endkey", json!([origin, since])),
                        ("descending", json!(true)),
                        ("include_docs", json!(true)),
                        ("limit", json!(SNAPSHOT_LIMIT)),
                    ],
                )
                .await
                .unwrap_or_default()
                .into_iter()
                .filter_map(|row| row.doc.and_then(|d| serde_json::from_value(d).ok()))
                .collect(),
            JobFilter::Hosts(Some(ids)) if ids.len() <= SNAPSHOT_PER_HOST_MAX => {
                let reads = ids.iter().cloned().map(|host| {
                    let (db, couch) = (db.clone(), view.couch.clone());
                    async move {
                        couch
                            .view::<Value, Value>(
                                &db,
                                "regency",
                                "by_host",
                                &[
                                    ("startkey", json!([host, {}])),
                                    ("endkey", json!([host, since])),
                                    ("descending", json!(true)),
                                    ("include_docs", json!(true)),
                                    ("limit", json!(SNAPSHOT_LIMIT)),
                                ],
                            )
                            .await
                            .unwrap_or_default()
                    }
                });
                let rows: Vec<_> = futures::stream::iter(reads)
                    .buffer_unordered(8)
                    .collect::<Vec<_>>()
                    .await
                    .into_iter()
                    .flatten()
                    .collect();
                truncated |= rows.len() >= SNAPSHOT_LIMIT;
                rows.into_iter()
                    .filter_map(|row| row.doc.and_then(|d| serde_json::from_value(d).ok()))
                    .collect()
            }
            JobFilter::Hosts(_) => {
                // jobs in progress first (by_state view): the
                // capped list below may miss them on a busy
                // fleet, and the live view (D24) needs them
                let mut docs: Vec<JobDoc> = Vec::new();
                for state in ["PENDING", "RUNNING", "CANCELLING"] {
                    docs.extend(
                        view.couch
                            .view::<Value, Value>(
                                &db,
                                "regency",
                                "by_state",
                                &[
                                    ("startkey", json!([state, {}])),
                                    ("endkey", json!([state, since])),
                                    ("descending", json!(true)),
                                    ("include_docs", json!(true)),
                                    ("limit", json!(SNAPSHOT_LIMIT)),
                                ],
                            )
                            .await
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|row| row.doc.and_then(|d| serde_json::from_value(d).ok())),
                    );
                }
                let newest = view
                    .couch
                    .view::<Value, Value>(
                        &db,
                        "regency",
                        "by_created",
                        &[
                            ("startkey", json!({})),
                            ("endkey", json!(since)),
                            ("descending", json!(true)),
                            ("include_docs", json!(true)),
                            ("limit", json!(SNAPSHOT_LIMIT)),
                        ],
                    )
                    .await
                    .unwrap_or_default();
                truncated |= newest.len() >= SNAPSHOT_LIMIT;
                docs.extend(
                    newest
                        .into_iter()
                        .filter_map(|row| row.doc.and_then(|d| serde_json::from_value(d).ok())),
                );
                docs
            }
        };
        all.extend(docs.into_iter().filter(|doc| doc.created_at >= since));
    }
    (all, truncated)
}

/// Job updates waiting to be sent to one client: the latest update of each
/// job, in the schedule jobs first changed (an update replaces the waiting one
/// in its place).
#[derive(Default)]
struct JobQueue {
    schedule: std::collections::VecDeque<String>,
    docs: HashMap<String, JobDoc>,
}

impl JobQueue {
    fn push(&mut self, doc: JobDoc) {
        if !self.docs.contains_key(&doc.job_id) {
            self.schedule.push_back(doc.job_id.clone());
        }
        self.docs.insert(doc.job_id.clone(), doc);
    }

    fn pop(&mut self) -> Option<JobDoc> {
        let id = self.schedule.pop_front()?;
        self.docs.remove(&id)
    }

    fn is_empty(&self) -> bool {
        self.schedule.is_empty()
    }
}

#[tonic::async_trait]
impl Regency for Api {
    type WatchHostsStream = EventStream<api::HostEvent>;
    type WatchJobsStream = EventStream<api::JobEvent>;
    type WatchLiveStream = EventStream<api::LiveEvent>;
    type WatchActivityStream = EventStream<api::ActivityEvent>;

    // D38 (teamwork.rs)
    async fn watch_activity(
        &self,
        request: Request<api::WatchActivityRequest>,
    ) -> Result<Response<Self::WatchActivityStream>, Status> {
        self.tw_watch_activity(request).await
    }
    async fn list_comments(
        &self,
        request: Request<api::ListCommentsRequest>,
    ) -> Result<Response<api::ListCommentsResponse>, Status> {
        self.tw_list_comments(request).await
    }
    async fn upsert_comment(
        &self,
        request: Request<api::UpsertCommentRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        self.tw_upsert_comment(request).await
    }
    async fn delete_comment(
        &self,
        request: Request<api::DeleteCommentRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        self.tw_delete_comment(request).await
    }
    async fn list_views(
        &self,
        request: Request<api::ListViewsRequest>,
    ) -> Result<Response<api::ListViewsResponse>, Status> {
        self.tw_list_views(request).await
    }
    async fn upsert_view(
        &self,
        request: Request<api::UpsertViewRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        self.tw_upsert_view(request).await
    }
    async fn delete_view(
        &self,
        request: Request<api::DeleteViewRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        self.tw_delete_view(request).await
    }
    async fn list_hooks(
        &self,
        request: Request<api::ListHooksRequest>,
    ) -> Result<Response<api::ListHooksResponse>, Status> {
        self.h_list_hooks(request).await
    }

    async fn upsert_hook(
        &self,
        request: Request<api::UpsertHookRequest>,
    ) -> Result<Response<api::UpsertHookResponse>, Status> {
        self.h_upsert_hook(request).await
    }

    async fn delete_hook(
        &self,
        request: Request<api::DeleteHookRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        self.h_delete_hook(request).await
    }

    async fn list_subscriptions(
        &self,
        request: Request<api::ListSubscriptionsRequest>,
    ) -> Result<Response<api::ListSubscriptionsResponse>, Status> {
        self.tw_list_subscriptions(request).await
    }
    async fn upsert_subscription(
        &self,
        request: Request<api::UpsertSubscriptionRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        self.tw_upsert_subscription(request).await
    }
    async fn delete_subscription(
        &self,
        request: Request<api::DeleteSubscriptionRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        self.tw_delete_subscription(request).await
    }
    async fn test_subscription(
        &self,
        request: Request<api::TestSubscriptionRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        self.tw_test_subscription(request).await
    }
    async fn list_approvals(
        &self,
        request: Request<api::ListApprovalsRequest>,
    ) -> Result<Response<api::ListApprovalsResponse>, Status> {
        self.tw_list_approvals(request).await
    }
    async fn decide_approval(
        &self,
        request: Request<api::DecideApprovalRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        self.tw_decide_approval(request).await
    }

    async fn login(
        &self,
        request: Request<api::LoginRequest>,
    ) -> Result<Response<api::LoginResponse>, Status> {
        let started = Instant::now();
        async {
            let message = request.get_ref();
            let username = message.username().to_string();
            let address = crate::audit::address(&request);
            let outcome = self
                .auth
                .login(&username, &message.password().to_string())
                .await;
            let (result, detail) = match &outcome {
                Ok(LoginOutcome::Session(_, pending)) => (
                    AuditOutcome::Ok,
                    pending
                        .map(|p| format!("pending step {}", p.as_str()))
                        .unwrap_or_default(),
                ),
                Ok(LoginOutcome::SecondFactor(_)) => (
                    AuditOutcome::Ok,
                    "password accepted, second factor required".to_string(),
                ),
                Err(status) => (AuditOutcome::Denied, status.message().to_string()),
            };
            self.audit.record(Entry {
                principal: Principal::user(&username, &[]).display(),
                via: "password",
                action: "login",
                target: String::new(),
                outcome: result,
                detail,
                address: &address,
                command_id: "",
            });
            match outcome? {
                LoginOutcome::Session(session, pending) => Ok(self
                    .session_response(request.metadata(), &address, &username, session, pending)
                    .await),
                LoginOutcome::SecondFactor(ticket) => {
                    let mut response = api::LoginResponse::new();
                    response.set_mfa_required(true);
                    response.set_mfa_ticket(ticket.ticket);
                    response.set_webauthn_options(ticket.webauthn_options.unwrap_or_default());
                    response.set_totp(ticket.totp);
                    Ok(Response::new(response))
                }
            }
        }
        .instrument(rpc_span("Login"))
        .await
        .pipe(|r| self.done("Login", started, r))
    }

    async fn who_am_i(
        &self,
        request: Request<api::WhoAmIRequest>,
    ) -> Result<Response<api::WhoAmIResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller_setting_up(&request).await?;
            let mut response = api::WhoAmIResponse::new();
            response.set_principal(caller.principal.display());
            response.set_pending_step(caller.pending.map(PendingStep::as_str).unwrap_or_default());
            for group in &caller.principal.groups {
                response.groups_mut().push(group.as_str());
            }
            response.set_bootstrap_admin(caller.bootstrap);
            response.set_apply(self.apply_hint(&caller));
            Ok(Response::new(response))
        }
        .instrument(rpc_span("WhoAmI"))
        .await
        .pipe(|r| self.done("WhoAmI", started, r))
    }

    async fn get_profile(
        &self,
        request: Request<api::GetProfileRequest>,
    ) -> Result<Response<api::Profile>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller_setting_up(&request).await?;
            let principal = caller.principal.display();
            let account = self.local_user(&caller);
            let mut profile = api::Profile::new();
            profile.set_principal(principal.as_str());
            profile.set_name(caller.principal.name.as_str());
            for group in &caller.principal.groups {
                profile.groups_mut().push(group.as_str());
            }
            profile.set_bootstrap_admin(caller.bootstrap);
            profile.set_authenticated_by(caller.via.as_str());
            profile.set_local_account(account.is_some());
            profile.set_password_change(
                account.as_ref().is_some_and(|u| u.password_hash.is_some())
                    && self.auth.password_login_allowed(&caller.principal.name),
            );
            profile
                .set_sessions_after(account.as_ref().and_then(|u| u.sessions_after).unwrap_or(0));
            profile.set_preferences(preferences_message(&self.view.preferences(&principal)));
            let factor = account.as_ref().and_then(|u| u.mfa.as_ref());
            profile.set_mfa_available(self.mfa_user(&caller).is_ok() || factor.is_some());
            profile.set_mfa_enabled(factor.is_some());
            profile.set_recovery_codes_left(factor.map_or(0, |f| f.recovery_codes.len() as u32));
            // D53
            profile.set_totp_enabled(factor.is_some_and(MfaDoc::has_totp));
            for key in factor.map(|f| f.keys.as_slice()).unwrap_or_default() {
                let mut info = api::SecurityKeyInfo::new();
                info.set_id(key.id.as_str());
                info.set_name(key.name.as_str());
                info.set_added_at(key.added_at);
                info.set_last_used(key.last_used.unwrap_or(0));
                profile.security_keys_mut().push(info);
            }
            profile.set_webauthn_available(
                self.mfa_user(&caller).is_ok() && crate::webauthn::available(&self.view.identity()),
            );
            // D39
            let identity = self.view.identity();
            profile.set_pending_step(caller.pending.map(PendingStep::as_str).unwrap_or_default());
            if let Some(user) = &account {
                let changed = user.password_changed_at.unwrap_or(0);
                profile.set_password_changed_at(changed);
                if identity.password_max_age_days > 0 && changed > 0 {
                    profile.set_password_expires_at(
                        changed + identity.password_max_age_days as i64 * 86_400,
                    );
                }
            }
            profile.set_mfa_required(identity.mfa_required);
            Ok(Response::new(profile))
        }
        .instrument(rpc_span("GetProfile"))
        .await
        .pipe(|r| self.done("GetProfile", started, r))
    }

    async fn set_preferences(
        &self,
        request: Request<api::SetPreferencesRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let preferences = preferences_of(message.preferences());
            preferences.validate().map_err(Status::invalid_argument)?;
            let profile = ProfileDoc {
                principal: caller.principal.display(),
                preferences,
            };
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::UserProfile(profile),
            )
            .await
        }
        .instrument(rpc_span("SetPreferences"))
        .await
        .pipe(|r| self.done("SetPreferences", started, r))
    }

    async fn change_password(
        &self,
        request: Request<api::ChangePasswordRequest>,
    ) -> Result<Response<api::LoginResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller_setting_up(&request).await?;
            let name = caller.principal.name.clone();
            let Some(account) = self.local_user(&caller) else {
                return Err(Status::failed_precondition(
                    "only local user accounts have a password here",
                ));
            };
            if !self.auth.password_login_allowed(&name) {
                return Err(Status::failed_precondition(
                    "password login is disabled at security level 3",
                ));
            }
            let message = request.get_ref();
            let current = message.current_password().to_string();
            let new = message.new_password().to_string();
            if new.len() < MIN_PASSWORD {
                return Err(Status::invalid_argument(format!(
                    "passwords need at least {MIN_PASSWORD} characters"
                )));
            }
            if new == current {
                return Err(Status::invalid_argument(
                    "the new password is the current one",
                ));
            }
            self.confirm_password(&caller, "user.credentials", &current)
                .await?;
            // D39: not one of the last `password_history` passwords
            let keep = self.view.identity().password_history;
            let previous: Vec<String> = account
                .password_history
                .iter()
                .take(keep.saturating_sub(1))
                .cloned()
                .collect();
            if keep > 0 {
                let candidate = new.clone();
                let reused = tokio::task::spawn_blocking(move || {
                    previous
                        .iter()
                        .any(|hash| crate::auth::verify_secret(&candidate, hash))
                })
                .await
                .map_err(internal)?;
                if reused {
                    return Err(Status::invalid_argument(format!(
                        "choose a password different from your last {keep}"
                    )));
                }
            }
            let hash = tokio::task::spawn_blocking(move || hash_secret(&new))
                .await
                .map_err(internal)?
                .map_err(internal)?;
            self.end_other_sessions(
                request.metadata(),
                &caller,
                &message.command_id().to_string(),
                Some(hash),
            )
            .await
        }
        .instrument(rpc_span("ChangePassword"))
        .await
        .pipe(|r| self.done("ChangePassword", started, r))
    }

    async fn sign_out_other_sessions(
        &self,
        request: Request<api::SignOutOtherSessionsRequest>,
    ) -> Result<Response<api::LoginResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            if caller.via != Via::Session || self.local_user(&caller).is_none() {
                return Err(Status::failed_precondition(
                    "only local users signed in with a password have sessions here",
                ));
            }
            self.end_other_sessions(
                request.metadata(),
                &caller,
                &request.get_ref().command_id().to_string(),
                None,
            )
            .await
        }
        .instrument(rpc_span("SignOutOtherSessions"))
        .await
        .pipe(|r| self.done("SignOutOtherSessions", started, r))
    }

    async fn list_sessions(
        &self,
        request: Request<api::ListSessionsRequest>,
    ) -> Result<Response<api::ListSessionsResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller_setting_up(&request).await?;
            let mut response = api::ListSessionsResponse::new();
            let now = chrono::Utc::now().timestamp();
            for session in self.view.sessions_of(&caller.principal.display(), now) {
                let mut item = api::Session::new();
                item.set_current(caller.session.as_deref() == Some(session.id.as_str()));
                item.set_id(session.id);
                item.set_created_at(session.created_at);
                item.set_expires_at(session.expires_at);
                item.set_address(session.address);
                item.set_agent(session.agent);
                // recorded to the hour: never before the sign-in
                item.set_last_used(
                    session
                        .last_used
                        .map_or(0, |last| last.max(session.created_at)),
                );
                response.sessions_mut().push(item);
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListSessions"))
        .await
        .pipe(|r| self.done("ListSessions", started, r))
    }

    async fn revoke_session(
        &self,
        request: Request<api::RevokeSessionRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller_setting_up(&request).await?;
            let message = request.get_ref();
            let session_id = message.session_id().to_string();
            require(&session_id, "session_id")?;
            let principal = caller.principal.display();
            let now = chrono::Utc::now().timestamp();
            if !self
                .view
                .sessions_of(&principal, now)
                .iter()
                .any(|s| s.id == session_id)
            {
                return Err(Status::not_found("no such session of yours"));
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::UserSessionRevoke {
                    principal,
                    session_id,
                },
            )
            .await
        }
        .instrument(rpc_span("RevokeSession"))
        .await
        .pipe(|r| self.done("RevokeSession", started, r))
    }

    async fn logout(
        &self,
        request: Request<api::LogoutRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let clear = crate::auth::session_cookie_header("", 0, self.secure_cookies);
            let mut response = match self.caller_setting_up(&request).await {
                Ok(caller) => match caller.session.clone() {
                    Some(session_id) => {
                        let command_id = request.get_ref().command_id().to_string();
                        let command_id = if command_id.is_empty() {
                            format!("logout:{session_id}")
                        } else {
                            command_id
                        };
                        self.publish_command(
                            &caller,
                            &command_id,
                            CommandBody::UserSessionRevoke {
                                principal: caller.principal.display(),
                                session_id,
                            },
                        )
                        .await?
                    }
                    None => Response::new(api::Accepted::new()),
                },
                // an ended session still gets its cookie cleared
                Err(_) => Response::new(api::Accepted::new()),
            };
            if let Ok(value) = clear.parse() {
                response.metadata_mut().insert("set-cookie", value);
            }
            Ok(response)
        }
        .instrument(rpc_span("Logout"))
        .await
        .pipe(|r| self.done("Logout", started, r))
    }

    async fn login_mfa(
        &self,
        request: Request<api::LoginMfaRequest>,
    ) -> Result<Response<api::LoginResponse>, Status> {
        let started = Instant::now();
        async {
            let message = request.get_ref();
            let address = crate::audit::address(&request);
            let (name, challenge) = self.auth.ticket_account(&message.ticket().to_string())?;
            let mut caller = Caller::new(Principal::user(&name, &[]), Via::Session);
            caller.address = address.clone();
            let assertion = message.webauthn().to_string();
            let checked = if assertion.is_empty() {
                self.auth
                    .check_second_factor(&name, &message.code().to_string())
            } else {
                self.auth
                    .check_security_key(&name, challenge.as_deref(), &assertion)
            };
            let factor = match checked {
                Ok(factor) => factor,
                Err(status) => {
                    self.audit.record(Entry {
                        principal: caller.principal.display(),
                        via: "password",
                        action: "login.mfa",
                        target: String::new(),
                        outcome: AuditOutcome::Denied,
                        detail: status.message().to_string(),
                        address: &address,
                        command_id: "",
                    });
                    return Err(status);
                }
            };
            // a recovery code is struck off before it opens a session
            if let Some(hash) = &factor.recovery_code {
                self.publish_command(
                    &caller,
                    &format!("mfa-recovery:{name}:{}", &hash[..16]),
                    CommandBody::UserMfa {
                        name: factor.name.clone(),
                        change: MfaChange::UseRecoveryCode {
                            code_hash: hash.clone(),
                        },
                    },
                )
                .await?;
            }
            // D53: best effort (signature counter, last use)
            if let Some((id, credential)) = &factor.key_used {
                let at = chrono::Utc::now().timestamp();
                let command_id = format!(
                    "mfa-key-used:{name}:{}",
                    &crate::mfa::recovery_hash(&format!("{id}:{at}"))[..16]
                );
                if let Err(status) = self
                    .publish_command(
                        &caller,
                        &command_id,
                        CommandBody::UserMfa {
                            name: factor.name.clone(),
                            change: MfaChange::KeyUsed {
                                id: id.clone(),
                                credential: credential.clone(),
                                at,
                            },
                        },
                    )
                    .await
                {
                    warn!(user = %name, error = %status.message(), "security key use not recorded");
                }
            }
            // D52: best effort, the next code tries again
            if let Some((from, to)) = factor.reseal {
                let command_id = format!(
                    "mfa-reseal:{name}:{}",
                    &crate::mfa::recovery_hash(&to)[..16]
                );
                if let Err(status) = self
                    .publish_command(
                        &caller,
                        &command_id,
                        CommandBody::UserMfa {
                            name: factor.name.clone(),
                            change: MfaChange::Reseal { from, to },
                        },
                    )
                    .await
                {
                    warn!(user = %name, error = %status.message(), "second factor not resealed");
                }
            }
            let session = self.auth.session(&name)?;
            self.audit.record(Entry {
                principal: caller.principal.display(),
                via: "password",
                action: "login.mfa",
                target: String::new(),
                outcome: AuditOutcome::Ok,
                detail: if factor.recovery_code.is_some() {
                    "recovery code".to_string()
                } else if factor.key_used.is_some() {
                    "security key".to_string()
                } else {
                    "authenticator code".to_string()
                },
                address: &address,
                command_id: "",
            });
            info!(user = %name, "login");
            let pending = self.auth.pending_step(&name);
            Ok(self
                .session_response(request.metadata(), &address, &name, session, pending)
                .await)
        }
        .instrument(rpc_span("LoginMfa"))
        .await
        .pipe(|r| self.done("LoginMfa", started, r))
    }

    async fn begin_mfa_enrollment(
        &self,
        request: Request<api::BeginMfaEnrollmentRequest>,
    ) -> Result<Response<api::BeginMfaEnrollmentResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller_setting_up(&request).await?;
            let user = self.mfa_user(&caller)?;
            if user.mfa.as_ref().is_some_and(MfaDoc::has_totp) {
                return Err(Status::failed_precondition(
                    "an authenticator app is already set up: remove it first",
                ));
            }
            let enrollment = self.auth.begin_enrollment(&user.name)?;
            let mut response = api::BeginMfaEnrollmentResponse::new();
            response.set_secret(crate::mfa::base32(&enrollment.secret));
            response.set_otpauth_uri(crate::mfa::otpauth_uri(
                "regency",
                &user.name,
                &enrollment.secret,
            ));
            response.set_enrollment(enrollment.token);
            Ok(Response::new(response))
        }
        .instrument(rpc_span("BeginMfaEnrollment"))
        .await
        .pipe(|r| self.done("BeginMfaEnrollment", started, r))
    }

    async fn confirm_mfa_enrollment(
        &self,
        request: Request<api::ConfirmMfaEnrollmentRequest>,
    ) -> Result<Response<api::RecoveryCodes>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller_setting_up(&request).await?;
            let user = self.mfa_user(&caller)?;
            if user.mfa.as_ref().is_some_and(MfaDoc::has_totp) {
                return Err(Status::failed_precondition(
                    "an authenticator app is already set up: remove it first",
                ));
            }
            let message = request.get_ref();
            self.confirm_password(&caller, "user.mfa", &message.current_password().to_string())
                .await?;
            let sealed = self.auth.confirm_enrollment(
                &user.name,
                &message.enrollment().to_string(),
                &message.code().to_string(),
            )?;
            let enabled_at = chrono::Utc::now().timestamp();
            self.new_recovery_codes(&caller, &message.command_id().to_string(), |hashes| {
                MfaChange::Enable(MfaDoc {
                    totp_secret: sealed,
                    enabled_at,
                    recovery_codes: hashes,
                    keys: Vec::new(),
                })
            })
            .await
        }
        .instrument(rpc_span("ConfirmMfaEnrollment"))
        .await
        .pipe(|r| self.done("ConfirmMfaEnrollment", started, r))
    }

    async fn regenerate_recovery_codes(
        &self,
        request: Request<api::RegenerateRecoveryCodesRequest>,
    ) -> Result<Response<api::RecoveryCodes>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let user = self.mfa_user(&caller)?;
            if user.mfa.is_none() {
                return Err(Status::failed_precondition("no second factor is set up"));
            }
            let message = request.get_ref();
            self.confirm_password(&caller, "user.mfa", &message.current_password().to_string())
                .await?;
            self.new_recovery_codes(&caller, &message.command_id().to_string(), |hashes| {
                MfaChange::NewRecoveryCodes {
                    code_hashes: hashes,
                }
            })
            .await
        }
        .instrument(rpc_span("RegenerateRecoveryCodes"))
        .await
        .pipe(|r| self.done("RegenerateRecoveryCodes", started, r))
    }

    async fn disable_mfa(
        &self,
        request: Request<api::DisableMfaRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let user = self.mfa_user(&caller)?;
            let Some(factor) = user.mfa.as_ref().filter(|f| f.has_totp()) else {
                return Err(Status::failed_precondition(
                    "no authenticator app is set up",
                ));
            };
            let change = if factor.keys.is_empty() {
                MfaChange::Disable
            } else {
                MfaChange::RemoveTotp
            };
            let message = request.get_ref();
            self.confirm_password(&caller, "user.mfa", &message.current_password().to_string())
                .await?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::UserMfa {
                    name: user.name,
                    change,
                },
            )
            .await
        }
        .instrument(rpc_span("DisableMfa"))
        .await
        .pipe(|r| self.done("DisableMfa", started, r))
    }

    async fn begin_key_enrollment(
        &self,
        request: Request<api::BeginKeyEnrollmentRequest>,
    ) -> Result<Response<api::BeginKeyEnrollmentResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller_setting_up(&request).await?;
            let user = self.mfa_user(&caller)?;
            let keys = user.mfa.map(|f| f.keys).unwrap_or_default();
            if keys.len() >= MAX_SECURITY_KEYS {
                return Err(Status::failed_precondition(format!(
                    "at most {MAX_SECURITY_KEYS} security keys: remove one first"
                )));
            }
            let enrollment = self.auth.begin_key_enrollment(&user.name, &keys)?;
            let mut response = api::BeginKeyEnrollmentResponse::new();
            response.set_options(enrollment.options);
            response.set_enrollment(enrollment.token);
            Ok(Response::new(response))
        }
        .instrument(rpc_span("BeginKeyEnrollment"))
        .await
        .pipe(|r| self.done("BeginKeyEnrollment", started, r))
    }

    async fn confirm_key_enrollment(
        &self,
        request: Request<api::ConfirmKeyEnrollmentRequest>,
    ) -> Result<Response<api::RecoveryCodes>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller_setting_up(&request).await?;
            let user = self.mfa_user(&caller)?;
            let message = request.get_ref();
            let name = message.name().to_string().trim().to_string();
            if name.is_empty() || name.chars().count() > 64 {
                return Err(Status::invalid_argument(
                    "name the key (64 characters at most)",
                ));
            }
            self.confirm_password(&caller, "user.mfa", &message.current_password().to_string())
                .await?;
            let (id, credential) = self.auth.confirm_key_enrollment(
                &user.name,
                &message.enrollment().to_string(),
                &message.credential().to_string(),
            )?;
            let key = SecurityKeyDoc {
                id,
                name,
                credential,
                added_at: chrono::Utc::now().timestamp(),
                last_used: None,
            };
            let command_id = message.command_id().to_string();
            if user.mfa.is_some() {
                self.publish_command(
                    &caller,
                    &command_id,
                    CommandBody::UserMfa {
                        name: user.name,
                        change: MfaChange::AddKey {
                            key,
                            recovery_codes: Vec::new(),
                        },
                    },
                )
                .await?;
                return Ok(Response::new(api::RecoveryCodes::new()));
            }
            self.new_recovery_codes(&caller, &command_id, |hashes| MfaChange::AddKey {
                key,
                recovery_codes: hashes,
            })
            .await
        }
        .instrument(rpc_span("ConfirmKeyEnrollment"))
        .await
        .pipe(|r| self.done("ConfirmKeyEnrollment", started, r))
    }

    async fn remove_security_key(
        &self,
        request: Request<api::RemoveSecurityKeyRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let user = self.mfa_user(&caller)?;
            let message = request.get_ref();
            let id = message.id().to_string();
            if !user
                .mfa
                .as_ref()
                .is_some_and(|f| f.keys.iter().any(|k| k.id == id))
            {
                return Err(Status::not_found("no such security key"));
            }
            self.confirm_password(&caller, "user.mfa", &message.current_password().to_string())
                .await?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::UserMfa {
                    name: user.name,
                    change: MfaChange::RemoveKey { id },
                },
            )
            .await
        }
        .instrument(rpc_span("RemoveSecurityKey"))
        .await
        .pipe(|r| self.done("RemoveSecurityKey", started, r))
    }

    async fn reset_user_mfa(
        &self,
        request: Request<api::ResetUserMfaRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "user.upsert", &Resource::Settings)?;
            let message = request.get_ref();
            let name = message.name().to_string();
            let user = self
                .view
                .user(&name)
                .ok_or_else(|| Status::not_found("no such account"))?;
            if user.mfa.is_none() {
                return Err(Status::failed_precondition(
                    "this account has no second factor",
                ));
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::UserMfa {
                    name,
                    change: MfaChange::Disable,
                },
            )
            .await
        }
        .instrument(rpc_span("ResetUserMfa"))
        .await
        .pipe(|r| self.done("ResetUserMfa", started, r))
    }

    async fn list_audit_events(
        &self,
        request: Request<api::ListAuditEventsRequest>,
    ) -> Result<Response<api::ListAuditEventsResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "audit.read", &Resource::Settings)?;
            let message = request.get_ref();
            let filter = AuditFilter {
                principal: message.principal().to_string().to_lowercase(),
                action: message.action().to_string(),
                outcome: message.outcome().to_string(),
                text: message.text().to_string().to_lowercase(),
            };
            let limit = match message.limit() {
                0 => 100,
                n => n.min(500) as usize,
            };
            let before = message.before().to_string();
            let (events, next_before) = self
                .audit_page(&filter, (!before.is_empty()).then_some(before), limit)
                .await?;
            let mut response = api::ListAuditEventsResponse::new();
            for event in events {
                response.events_mut().push(audit_message(event));
            }
            response.set_next_before(next_before.unwrap_or_default());
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListAuditEvents"))
        .await
        .pipe(|r| self.done("ListAuditEvents", started, r))
    }

    async fn watch_hosts(
        &self,
        request: Request<api::WatchHostsRequest>,
    ) -> Result<Response<Self::WatchHostsStream>, Status> {
        let span = rpc_span("WatchHosts");
        let caller = self.caller(&request).instrument(span.clone()).await?;
        let selector = selector_checked(request.get_ref().selector())?;
        let (tx, rx) = mpsc::channel::<Result<api::HostEvent, Status>>(512);
        let view = self.view.clone();
        let api = ApiRef { view: view.clone() };
        tokio::spawn(until_shutdown(
            self.shutdown.clone(),
            async move {
                info!(selector = ?selector, "live view of hosts opened");
                let mut changes = view.host_changes.subscribe();
                let mut authorizer = view.authorizer();
                let mut cache = DecisionCache::default();
                let mut version = view.catalog_version();
                let mut selected = view.selected(&selector);
                let mut refresh = tokio::time::interval(Duration::from_secs(30));
                refresh.tick().await;
                let summary = |doc: &regencylib::model::HostDoc| {
                    host_summary(doc, &view.host_meta(&doc.host_id))
                };
                // labels, inventories and assignments come from the catalog:
                // resend the snapshot when it changes (D23)
                let mut catalog_check = tokio::time::interval(Duration::from_secs(2));
                catalog_check.tick().await;
                let mut snapshot = true;
                loop {
                    if snapshot {
                        for doc in view.hosts() {
                            if selected.as_ref().is_none_or(|s| s.contains(&doc.host_id))
                                && api.readable(&caller, &mut cache, &authorizer, &doc.host_id)
                            {
                                let mut event = api::HostEvent::new();
                                event.set_upsert(summary(&doc));
                                if tx.send(Ok(event)).await.is_err() {
                                    return;
                                }
                            }
                        }
                        let mut done = api::HostEvent::new();
                        done.set_snapshot_done(true);
                        if tx.send(Ok(done)).await.is_err() {
                            return;
                        }
                        snapshot = false;
                    }
                    let change = tokio::select! {
                        _ = tx.closed() => return,
                        _ = refresh.tick() => {
                            // policies or catalog may have changed: start over
                            authorizer = view.authorizer();
                            cache = DecisionCache::default();
                            continue;
                        }
                        _ = catalog_check.tick() => {
                            if view.catalog_version() != version {
                                version = view.catalog_version();
                                selected = view.selected(&selector);
                                snapshot = true;
                            }
                            continue;
                        }
                        change = changes.recv() => change,
                    };
                    // a busy fleet's host changes come before the catalog
                    // check: hosts' labels and assignments changed too
                    if view.catalog_version() != version {
                        version = view.catalog_version();
                        selected = view.selected(&selector);
                        snapshot = true;
                    }
                    let event = match change {
                        Ok(HostChange::Upsert(doc)) => {
                            if !selected.as_ref().is_none_or(|s| s.contains(&doc.host_id))
                                || !api.readable(&caller, &mut cache, &authorizer, &doc.host_id)
                            {
                                continue;
                            }
                            let mut event = api::HostEvent::new();
                            event.set_upsert(summary(&doc));
                            event
                        }
                        Ok(HostChange::Removed(host_id)) => {
                            let mut event = api::HostEvent::new();
                            event.set_removed(host_id);
                            event
                        }
                        Err(broadcast::error::RecvError::Lagged(missed)) => {
                            warn!(missed, "slow live-view client, resending the snapshot");
                            snapshot = true;
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    };
                    if tx.send(Ok(event)).await.is_err() {
                        return;
                    }
                }
            }
            .instrument(span),
        ));
        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }

    async fn watch_jobs(
        &self,
        request: Request<api::WatchJobsRequest>,
    ) -> Result<Response<Self::WatchJobsStream>, Status> {
        use api::watch_jobs_request::FilterOneof;
        let span = rpc_span("WatchJobs");
        let caller = self.caller(&request).instrument(span.clone()).await?;
        let message = request.get_ref();
        let filter = match message.filter() {
            FilterOneof::JobId(id) => JobFilter::Job(id.to_string()),
            FilterOneof::Origin(origin) => JobFilter::Origin(origin.to_string()),
            FilterOneof::Hosts(selector) => {
                JobFilter::Hosts(self.view.selected(&selector_checked(selector)?))
            }
            _ => JobFilter::Hosts(None),
        };
        let hours = if message.since_hours() == 0 {
            24
        } else {
            message.since_hours().min(24 * 62)
        };
        let since = chrono::Utc::now() - chrono::Duration::hours(i64::from(hours));
        let (tx, rx) = mpsc::channel::<Result<api::JobEvent, Status>>(512);
        let view = self.view.clone();
        let api = ApiRef { view: view.clone() };
        tokio::spawn(until_shutdown(
            self.shutdown.clone(),
            async move {
                let mut changes = view.job_changes.subscribe();
                let mut authorizer = view.authorizer();
                let mut cache = DecisionCache::default();
                let upsert = |doc: &JobDoc| {
                    let mut event = api::JobEvent::new();
                    event.set_upsert(job_summary(doc));
                    event
                };
                let (snapshot, truncated) = job_snapshot(&view, &filter, since).await;
                for doc in snapshot {
                    if !filter.matches(&doc)
                        || !api.readable(&caller, &mut cache, &authorizer, &doc.host_id)
                    {
                        continue;
                    }
                    if tx.send(Ok(upsert(&doc))).await.is_err() {
                        return;
                    }
                }
                if truncated {
                    let mut cut = api::JobEvent::new();
                    cut.set_snapshot_truncated(true);
                    if tx.send(Ok(cut)).await.is_err() {
                        return;
                    }
                }
                let mut done = api::JobEvent::new();
                done.set_snapshot_done(true);
                if tx.send(Ok(done)).await.is_err() {
                    return;
                }
                // Changes are drained from the broadcast at once into
                // `queue` (latest update per job), and sent as fast as the
                // client reads: a slow client gets fewer intermediate
                // states, never lost jobs. Should this task still lag (e.g.
                // a burst while it reads a snapshot), the recent jobs are
                // read again, so none is left in an outdated state.
                let mut queue = JobQueue::default();
                let mut refresh = tokio::time::interval(Duration::from_secs(30));
                refresh.tick().await;
                loop {
                    tokio::select! {
                        biased;
                        _ = tx.closed() => return,
                        change = changes.recv() => match change {
                            Ok(doc) => {
                                if filter.matches(&doc)
                                    && api.readable(&caller, &mut cache, &authorizer, &doc.host_id)
                                {
                                    queue.push(doc);
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(missed)) => {
                                warn!(missed, "job updates lagged, reading the recent jobs again");
                                for doc in job_snapshot(&view, &filter, since).await.0 {
                                    if filter.matches(&doc)
                                        && api.readable(&caller, &mut cache, &authorizer, &doc.host_id)
                                    {
                                        queue.push(doc);
                                    }
                                }
                            }
                            Err(broadcast::error::RecvError::Closed) => return,
                        },
                        _ = refresh.tick() => {
                            authorizer = view.authorizer();
                            cache = DecisionCache::default();
                        }
                        permit = tx.reserve(), if !queue.is_empty() => {
                            let Ok(permit) = permit else { return };
                            if let Some(doc) = queue.pop() {
                                permit.send(Ok(upsert(&doc)));
                            }
                        }
                    }
                }
            }
            .instrument(span),
        ));
        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }

    async fn watch_live(
        &self,
        request: Request<api::WatchLiveRequest>,
    ) -> Result<Response<Self::WatchLiveStream>, Status> {
        use crate::live::Target;
        use api::watch_live_request::TargetOneof;
        let span = rpc_span("WatchLive");
        let caller = self.caller(&request).instrument(span.clone()).await?;
        let target = match request.get_ref().target() {
            TargetOneof::JobId(id) if !id.is_empty() => Target::Job(id.to_string()),
            TargetOneof::HostId(id) if !id.is_empty() => Target::Host(id.to_string()),
            TargetOneof::SessionId(id) if !id.is_empty() => Target::Session(id.to_string()),
            _ => {
                return Err(Status::invalid_argument(
                    "job_id, host_id or session_id is required",
                ));
            }
        };
        let host_id = match &target {
            // D34: a session spans hosts: each entry is checked below
            Target::Session(_) => String::new(),
            Target::Host(id) => id.clone(),
            Target::Job(id) => match self.live.host_of(id) {
                Some(host) => host,
                None => self
                    .find_job(id)
                    .instrument(span.clone())
                    .await?
                    .map(|job| job.host_id)
                    .ok_or_else(|| Status::not_found("no such job"))?,
            },
        };
        // D24: whoever may read a host may follow its jobs
        if !host_id.is_empty() {
            span.in_scope(|| self.allow(&caller, "read", &self.host_resource(&host_id)))?;
        }
        let per_entry = matches!(target, Target::Session(_));
        let api_ref = ApiRef {
            view: self.view.clone(),
        };
        let (tx, rx) = mpsc::channel::<Result<api::LiveEvent, Status>>(1024);
        let hub = self.live.clone();
        tokio::spawn(until_shutdown(
            self.shutdown.clone(),
            async move {
                let event = |set: &dyn Fn(&mut api::LiveEvent)| {
                    let mut event = api::LiveEvent::new();
                    set(&mut event);
                    event
                };
                // subscribe first, then the snapshot: what arrives in between
                // is in both, and skipped below
                let mut updates = hub.updates.subscribe();
                let (snapshot, trimmed) = hub.snapshot(&target);
                let authorizer = api_ref.view.authorizer();
                let mut cache = DecisionCache::default();
                let mut readable = |entry: &api::LiveEntry| {
                    let host_id = entry.host_id().to_string();
                    (!per_entry || api_ref.readable(&caller, &mut cache, &authorizer, &host_id))
                        // D41
                        && (entry.kind() != "raw_output"
                            || api_ref.allowed_to(
                                &caller,
                                &mut cache,
                                &authorizer,
                                "repl.read_raw",
                                &host_id,
                            ))
                };
                let mut last: HashMap<String, (u64, i64)> = HashMap::new();
                if trimmed > 0 && tx.send(Ok(event(&|e| e.set_lost(trimmed)))).await.is_err() {
                    return;
                }
                for entry in snapshot {
                    if !readable(&entry) {
                        continue;
                    }
                    last.insert(entry.job_id().to_string(), (entry.seq(), entry.at()));
                    let entry = (*entry).clone();
                    let mut message = api::LiveEvent::new();
                    message.set_entry(entry);
                    if tx.send(Ok(message)).await.is_err() {
                        return;
                    }
                }
                if tx
                    .send(Ok(event(&|e| e.set_snapshot_done(true))))
                    .await
                    .is_err()
                {
                    return;
                }
                loop {
                    let next = tokio::select! {
                        _ = tx.closed() => return,
                        next = updates.recv() => next,
                    };
                    let entry = match next {
                        Ok(entry) => entry,
                        Err(broadcast::error::RecvError::Lagged(missed)) => {
                            if tx.send(Ok(event(&|e| e.set_lost(missed)))).await.is_err() {
                                return;
                            }
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    };
                    if !target.matches(&entry) || !readable(&entry) {
                        continue;
                    }
                    if entry.kind() != "dropped" {
                        let previous = last.get(&entry.job_id().to_string()).copied();
                        if previous.is_some_and(|(seq, at)| entry.seq() <= seq && entry.at() <= at)
                        {
                            continue;
                        }
                        last.insert(entry.job_id().to_string(), (entry.seq(), entry.at()));
                    }
                    let mut message = api::LiveEvent::new();
                    message.set_entry((*entry).clone());
                    if tx.send(Ok(message)).await.is_err() {
                        return;
                    }
                }
            }
            .instrument(span),
        ));
        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }

    async fn get_run_log(
        &self,
        request: Request<api::GetRunLogRequest>,
    ) -> Result<Response<api::GetRunLogResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let job_id = request.get_ref().job_id().to_string();
            require(&job_id, "job_id")?;
            let month = request.get_ref().month().to_string();
            let months = if month.is_empty() {
                self.report_months().await?
            } else {
                vec![month]
            };
            for month in months {
                let db = outcomes_db(&month);
                let id = report_doc_id(&job_id);
                let Some(stored) = self
                    .view
                    .couch
                    .get::<ReportDoc>(&db, &id)
                    .await
                    .map_err(internal)?
                else {
                    continue;
                };
                self.allow(&caller, "read", &self.host_resource(&stored.doc.host_id))?;
                let mut response = api::GetRunLogResponse::new();
                let Some(summary) = &stored.doc.run_log else {
                    return Ok(Response::new(response));
                };
                let Some(bytes) = self
                    .view
                    .couch
                    .get_attachment(&db, &id, RUN_LOG_ATTACHMENT)
                    .await
                    .map_err(internal)?
                else {
                    return Ok(Response::new(response));
                };
                let log = regent_sdk::hosts::live::RunLog::from_proto_bytes(&bytes)
                    .map_err(|e| Status::data_loss(format!("unreadable run log: {e}")))?;
                let mut converter = crate::live::Converter::default();
                for update in log.updates() {
                    response.entries_mut().push(converter.entry(update));
                }
                response.set_found(true);
                response.set_info(crate::live::run_log_info(summary));
                return Ok(Response::new(response));
            }
            Err(Status::not_found("no such report within retention"))
        }
        .instrument(rpc_span("GetRunLog"))
        .await
        .pipe(|r| self.done("GetRunLog", started, r))
    }

    async fn list_reports(
        &self,
        request: Request<api::ListReportsRequest>,
    ) -> Result<Response<api::ListReportsResponse>, Status> {
        use api::list_reports_request::FilterOneof;
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let (design_view, key) = match message.filter() {
                FilterOneof::HostId(host) => {
                    self.allow(&caller, "read", &self.host_resource(&host.to_string()))?;
                    ("by_host", host.to_string())
                }
                FilterOneof::Origin(origin) => ("by_origin", origin.to_string()),
                _ => return Err(Status::invalid_argument("host_id or origin is required")),
            };
            let page_size = message.page_size().clamp(1, 500) as usize;
            // page token: "<month>:<offset>"
            let token = message.page_token().to_string();
            let (start_month, mut offset) = match token.split_once(':') {
                Some((m, o)) => (Some(m.to_string()), o.parse::<usize>().unwrap_or(0)),
                None => (None, 0),
            };
            let authorizer = self.view.authorizer();
            let mut cache = DecisionCache::default();
            let mut response = api::ListReportsResponse::new();
            let mut count = 0;
            let months = self.report_months().await?;
            let months = months
                .iter()
                .skip_while(|m| start_month.as_ref().is_some_and(|s| *m != s));
            'months: for month in months {
                loop {
                    let rows = self
                        .view
                        .couch
                        .view::<Value, Value>(
                            &outcomes_db(month),
                            "regency",
                            design_view,
                            &[
                                ("startkey", json!([key, {}])),
                                ("endkey", json!([key])),
                                ("descending", json!(true)),
                                ("include_docs", json!(true)),
                                ("skip", json!(offset)),
                                ("limit", json!(page_size)),
                            ],
                        )
                        .await
                        .map_err(internal)?;
                    let fetched = rows.len();
                    for row in rows {
                        offset += 1;
                        let Some(doc) = row
                            .doc
                            .and_then(|d| serde_json::from_value::<ReportDoc>(d).ok())
                        else {
                            continue;
                        };
                        // D34: REPL reports have their own history
                        if doc.repl.is_some() {
                            continue;
                        }
                        if !caller.bootstrap
                            && !cache.allowed(
                                &authorizer,
                                &caller.principal,
                                &self.host_resource(&doc.host_id),
                            )
                        {
                            continue;
                        }
                        response.reports_mut().push(report_summary(&doc, month));
                        count += 1;
                        if count >= page_size {
                            response.set_next_page_token(format!("{month}:{offset}"));
                            break 'months;
                        }
                    }
                    if fetched < page_size {
                        break;
                    }
                }
                offset = 0;
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListReports"))
        .await
        .pipe(|r| self.done("ListReports", started, r))
    }

    async fn get_report(
        &self,
        request: Request<api::GetReportRequest>,
    ) -> Result<Response<api::GetReportResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let job_id = request.get_ref().job_id().to_string();
            require(&job_id, "job_id")?;
            let month = request.get_ref().month().to_string();
            let months = if month.is_empty() {
                self.report_months().await?
            } else {
                vec![month]
            };
            for month in months {
                let db = outcomes_db(&month);
                let Some(stored) = self
                    .view
                    .couch
                    .get::<ReportDoc>(&db, &report_doc_id(&job_id))
                    .await
                    .map_err(internal)?
                else {
                    continue;
                };
                self.allow(&caller, "read", &self.host_resource(&stored.doc.host_id))?;
                let bytes = self
                    .view
                    .couch
                    .get_attachment(&db, &report_doc_id(&job_id), OUTCOME_ATTACHMENT)
                    .await
                    .map_err(internal)?
                    .unwrap_or_default();
                let mut response = api::GetReportResponse::new();
                response.set_summary(report_summary(&stored.doc, &month));
                response
                    .set_result_json(serde_json::to_string(&stored.doc.result).unwrap_or_default());
                response.set_result_proto(bytes);
                response.set_publisher(stored.doc.publisher.as_str());
                return Ok(Response::new(response));
            }
            Err(Status::not_found("no such report within retention"))
        }
        .instrument(rpc_span("GetReport"))
        .await
        .pipe(|r| self.done("GetReport", started, r))
    }

    async fn export_evidence(
        &self,
        request: Request<api::ExportEvidenceRequest>,
    ) -> Result<Response<api::ExportEvidenceResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.export_evidence_for(&caller, request.get_ref())
                .await
                .map(Response::new)
        }
        .instrument(rpc_span("ExportEvidence"))
        .await
        .pipe(|r| self.done("ExportEvidence", started, r))
    }

    async fn get_compliance_history(
        &self,
        request: Request<api::GetComplianceHistoryRequest>,
    ) -> Result<Response<api::GetComplianceHistoryResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.compliance_history_for(&caller, request.get_ref())
                .await
                .map(Response::new)
        }
        .instrument(rpc_span("GetComplianceHistory"))
        .await
        .pipe(|r| self.done("GetComplianceHistory", started, r))
    }

    async fn list_pauses(
        &self,
        request: Request<api::ListPausesRequest>,
    ) -> Result<Response<api::ListPausesResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let authorizer = self.view.authorizer();
            let mut response = api::ListPausesResponse::new();
            for pause in self.view.pauses() {
                if caller.bootstrap
                    || authorizer.is_authorized(
                        &caller.principal,
                        "read",
                        &self.host_resource(&pause.host_id),
                    )
                {
                    let mut info = crate::convert::pause_info(&pause);
                    info.set_host_id(pause.host_id.as_str());
                    response.pauses_mut().push(info);
                }
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListPauses"))
        .await
        .pipe(|r| self.done("ListPauses", started, r))
    }

    async fn list_schedules(
        &self,
        request: Request<api::ListSchedulesRequest>,
    ) -> Result<Response<api::ListSchedulesResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let schedules = self
                .view
                .couch
                .all_docs_prefix::<Schedule>(DB_ORDERS, "schedule:")
                .await
                .map_err(internal)?;
            let authorizer = self.view.authorizer();
            let mut response = api::ListSchedulesResponse::new();
            for stored in schedules {
                if caller.bootstrap
                    || authorizer.is_authorized(
                        &caller.principal,
                        "read",
                        &Resource::Schedule(stored.doc.schedule_id.clone()),
                    )
                {
                    response.schedules_mut().push(schedule_to(
                        &stored.doc,
                        stored.rev.as_deref().unwrap_or_default(),
                    ));
                }
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListSchedules"))
        .await
        .pipe(|r| self.done("ListSchedules", started, r))
    }

    async fn list_catalog(
        &self,
        request: Request<api::ListCatalogRequest>,
    ) -> Result<Response<api::ListCatalogResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let source = request.get_ref().source_id().to_string();
            let kind = request.get_ref().r#type().to_string();
            let authorizer = self.view.authorizer();
            let mut items = self.view.catalog_items();
            items.sort_by(|a, b| a.0.cmp(&b.0));
            let computed = if kind.is_empty() || kind == "hostdef" {
                self.view.computed_labels()
            } else {
                Default::default()
            };
            let mut response = api::ListCatalogResponse::new();
            for (doc_id, item) in items {
                if (!source.is_empty() && item.source_id() != source)
                    || (!kind.is_empty() && !doc_id.starts_with(&format!("{kind}:")))
                    // D66: up to 1 MB each
                    || (kind.is_empty() && matches!(item.body, CatalogBody::RunbookFiles(_)))
                {
                    continue;
                }
                if !caller.bootstrap
                    && !authorizer.is_authorized(
                        &caller.principal,
                        "read",
                        &self.catalog_resource(&item),
                    )
                {
                    continue;
                }
                let mut json = serde_json::to_value(&item).map_err(internal)?;
                if let Some(computed) = computed.get(&doc_id) {
                    json["computed"] = computed.clone();
                }
                let mut entry = api::CatalogEntry::new();
                entry.set_doc_id(doc_id);
                entry.set_item_json(json.to_string());
                response.items_mut().push(entry);
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListCatalog"))
        .await
        .pipe(|r| self.done("ListCatalog", started, r))
    }

    async fn describe_runbook(
        &self,
        request: Request<api::DescribeRunbookRequest>,
    ) -> Result<Response<api::DescribeRunbookResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let source = request.get_ref().source_id().to_string();
            let name = request.get_ref().name().to_string();
            self.allow(&caller, "read", &Resource::Source(source.clone()))?;
            let mut response = api::DescribeRunbookResponse::new();
            let current = {
                let assignments = self.view.assignments();
                let runbooks = assignments.runbooks();
                let def = runbooks
                    .iter()
                    .find(|def| def.source_id == source && def.name() == name)
                    .ok_or_else(|| Status::not_found("no such runbook"))?;
                for (source, link, read) in runbooks.linked_scripts(def) {
                    let mut script = api::LinkedScript::new();
                    script.set_version(script_version_to(&ScriptVersion {
                        source: source.to_string(),
                        r#ref: link.r#ref,
                        entrypoint: link.entrypoint,
                        commit: read.map(|read| read.commit.clone()).unwrap_or_default(),
                    }));
                    script.set_error(match read {
                        Some(read) => read.error.clone().unwrap_or_default(),
                        None => "not read yet".to_string(),
                    });
                    for (path, file) in read.iter().flat_map(|read| &read.files) {
                        script
                            .files_mut()
                            .push(linked_file_to(path, file).map_err(internal)?);
                    }
                    response.scripts_mut().push(script);
                }
                runbooks.version(&name).cloned()
            };
            match &current {
                Ok(version) => response.set_current(runbook_version_to(version)),
                Err(why) => response.set_error(why.as_str()),
            }
            if let Some(last) = self.last_runbook_run(&caller, &name).await? {
                // jobs recorded before D66 name no version
                let ran = last.runbooks.iter().find(|version| version.name == name);
                response.set_changed_since(match (&current, ran) {
                    (Ok(current), Some(ran)) => current.revision != ran.revision,
                    (Ok(_) | Err(_), _) => false,
                });
                response.set_last_run(job_summary(&last));
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("DescribeRunbook"))
        .await
        .pipe(|r| self.done("DescribeRunbook", started, r))
    }

    async fn get_effective_state(
        &self,
        request: Request<api::GetEffectiveStateRequest>,
    ) -> Result<Response<api::GetEffectiveStateResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let host_id = request.get_ref().host_id().to_string();
            self.allow(&caller, "read", &self.host_resource(&host_id))?;
            let effective = self.view.host_meta(&host_id).effective;
            let assignments = self.view.assignments();
            let mut response = api::GetEffectiveStateResponse::new();
            for layer in effective.layers() {
                let mut message = api::AssignmentLayer::new();
                message.set_assignment(layer.assignment.as_str());
                if let Some(def) = assignments.get(&layer.assignment) {
                    message.set_priority(def.priority);
                }
                message.set_desired_state(layer.desired_state.as_str());
                response.layers_mut().push(message);
            }
            let meta = self.view.host_meta(&host_id);
            response.set_engine(meta.engine.as_str());
            for assignment in &meta.incompatible {
                response
                    .incompatible_assignments_mut()
                    .push(assignment.as_str());
            }
            match &effective {
                Effective::Ready {
                    layers: _,
                    state: EffectiveState::Embedded(composition),
                    revision,
                } => {
                    response.set_state_json(
                        serde_json::to_string(&composition.state).map_err(internal)?,
                    );
                    response.set_revision(revision.as_str());
                    for b in &composition.blame {
                        response.origins_mut().push(b.origin.as_str());
                        response.blame_mut().push(blame_message(b));
                    }
                    for w in &composition.warnings {
                        response.warnings_mut().push(warning_message(w));
                    }
                    for w in &composition.waived {
                        let mut message = api::WaivedRule::new();
                        message.set_rule(w.rule.as_str());
                        message.set_reason(w.reason.as_str());
                        message.set_assignment(w.assignment.as_str());
                        message.set_origin(w.origin.as_str());
                        response.waived_mut().push(message);
                    }
                }
                Effective::Ready {
                    layers: _,
                    state: EffectiveState::Ansible(runs),
                    revision,
                } => {
                    response.set_revision(revision.as_str());
                    for (assignment, composition) in runs {
                        response
                            .ansible_mut()
                            .push(ansible_message(assignment, composition)?);
                    }
                }
                Effective::Invalid { layers: _, reason } => response.set_error(reason.as_str()),
                Effective::Unassigned => {}
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("GetEffectiveState"))
        .await
        .pipe(|r| self.done("GetEffectiveState", started, r))
    }

    async fn compose_states(
        &self,
        request: Request<api::ComposeStatesRequest>,
    ) -> Result<Response<api::ComposeStatesResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let stack: Vec<String> = request
                .get_ref()
                .desired_states()
                .iter()
                .map(|s| s.to_string())
                .collect();
            for state in &stack {
                self.allow(&caller, "read", &Resource::DesiredState(state.clone()))?;
            }
            let mut response = api::ComposeStatesResponse::new();
            match self.view.assignments().compose_refs(&stack) {
                Ok(FinalState::Embedded(composition)) => {
                    response.set_engine(EngineKind::Embedded.as_str());
                    response.set_state_json(
                        serde_json::to_string(&composition.state).map_err(internal)?,
                    );
                    for b in &composition.blame {
                        response.blame_mut().push(blame_message(b));
                    }
                    for w in &composition.warnings {
                        response.warnings_mut().push(warning_message(w));
                    }
                }
                Ok(FinalState::Ansible(composition)) => {
                    response.set_engine(EngineKind::Ansible.as_str());
                    response.set_ansible(ansible_message("", &composition)?);
                }
                Err(error) => response.set_error(error.as_str()),
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ComposeStates"))
        .await
        .pipe(|r| self.done("ComposeStates", started, r))
    }

    async fn get_attribute_schema(
        &self,
        request: Request<api::GetAttributeSchemaRequest>,
    ) -> Result<Response<api::GetAttributeSchemaResponse>, Status> {
        let started = Instant::now();
        async {
            self.caller(&request).await?;
            // regent-sdk's own schema (feature `schema`): the builder's forms
            // follow the SDK the runners use (D23 ad hoc builder)
            static SCHEMA: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            let schema = SCHEMA.get_or_init(|| {
                serde_json::to_string(&regent_sdk::schema::attribute()).unwrap_or_default()
            });
            let mut response = api::GetAttributeSchemaResponse::new();
            response.set_schema_json(schema.as_str());
            response.set_sdk_version(regent_sdk::VERSION);
            Ok(Response::new(response))
        }
        .instrument(rpc_span("GetAttributeSchema"))
        .await
        .pipe(|r| self.done("GetAttributeSchema", started, r))
    }

    async fn convert_attributes(
        &self,
        request: Request<api::ConvertAttributesRequest>,
    ) -> Result<Response<api::ConvertAttributesResponse>, Status> {
        let started = Instant::now();
        async {
            self.caller(&request).await?;
            let message = request.get_ref();
            let input = match message.input() {
                api::convert_attributes_request::InputOneof::Yaml(yaml) => {
                    AttributesInput::Yaml(yaml.to_str().unwrap_or_default())
                }
                api::convert_attributes_request::InputOneof::Json(json) => {
                    AttributesInput::Json(json.to_str().unwrap_or_default())
                }
                _ => return Err(Status::invalid_argument("yaml or json is required")),
            };
            let mut response = api::ConvertAttributesResponse::new();
            match convert_attributes(input) {
                Ok((yaml, json)) => {
                    // D9: shown at once, refused at run time
                    let value: serde_json::Value = serde_json::from_str(&json).map_err(internal)?;
                    if let Err(reason) = reject_inline_secrets(&value) {
                        response.set_error(reason.as_str());
                    }
                    response.set_yaml(yaml.as_str());
                    response.set_json(json.as_str());
                }
                Err(error) => response.set_error(error.as_str()),
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ConvertAttributes"))
        .await
        .pipe(|r| self.done("ConvertAttributes", started, r))
    }

    async fn get_settings(
        &self,
        request: Request<api::GetSettingsRequest>,
    ) -> Result<Response<api::GetSettingsResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "read", &Resource::Settings)?;
            let settings = self
                .view
                .couch
                .get::<SettingsDoc>(DB_SETTINGS, SETTINGS_DOC_ID)
                .await
                .map_err(internal)?
                .map(|s| s.doc)
                .unwrap_or_default();
            let mut response = api::GetSettingsResponse::new();
            response.set_settings_json(serde_json::to_string(&settings.values).map_err(internal)?);
            Ok(Response::new(response))
        }
        .instrument(rpc_span("GetSettings"))
        .await
        .pipe(|r| self.done("GetSettings", started, r))
    }

    async fn list_policies(
        &self,
        request: Request<api::ListPoliciesRequest>,
    ) -> Result<Response<api::ListPoliciesResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let authorizer = self.view.authorizer();
            let mut response = api::ListPoliciesResponse::new();
            let builtins = TEMPLATES.iter().map(|(id, text)| {
                (
                    PolicyDoc {
                        policy_id: id.to_string(),
                        text: text.to_string(),
                        description: "shipped role template".into(),
                        source: None,
                    },
                    true,
                )
            });
            let stored = self.view.policies().into_iter().map(|p| (p, false));
            for (policy, builtin) in builtins.chain(stored) {
                if caller.bootstrap
                    || authorizer.is_authorized(
                        &caller.principal,
                        "read",
                        &Resource::Policy(policy.policy_id.clone()),
                    )
                {
                    let mut message = api::Policy::new();
                    message.set_policy_id(policy.policy_id);
                    message.set_text(policy.text);
                    message.set_description(policy.description);
                    message.set_builtin(builtin);
                    message.set_source(policy.source.unwrap_or_default());
                    response.policies_mut().push(message);
                }
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListPolicies"))
        .await
        .pipe(|r| self.done("ListPolicies", started, r))
    }

    async fn list_users(
        &self,
        request: Request<api::ListUsersRequest>,
    ) -> Result<Response<api::ListUsersResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "read", &Resource::Settings)?;
            let mut users = self.view.users();
            users.sort_by(|a, b| a.name.cmp(&b.name));
            let identity = self.view.identity();
            let now = chrono::Utc::now().timestamp();
            let mut response = api::ListUsersResponse::new();
            for user in users {
                let pending = user
                    .pending_step(&identity, now)
                    .map(PendingStep::as_str)
                    .unwrap_or_default();
                let mut message = api::User::new();
                message.set_kind(user.actor().as_str());
                message.set_name(user.name);
                message.set_service_account(user.account == AccountKind::ServiceAccount);
                for group in user.groups {
                    message.groups_mut().push(group);
                }
                message.set_disabled(user.disabled);
                message.set_bootstrap(user.bootstrap);
                message.set_mfa_enabled(user.mfa.is_some());
                // D39
                message.set_must_change_password(user.must_change_password);
                message.set_password_changed_at(user.password_changed_at.unwrap_or(0));
                message.set_pending_step(pending);
                for token in user.tokens {
                    message.token_ids_mut().push(token.token_id.as_str());
                    let mut entry = api::ApiToken::new();
                    entry.set_token_id(token.token_id);
                    entry.set_name(token.name);
                    entry.set_created_at(token.created_at.unwrap_or(0));
                    entry.set_expires_at(token.expires_at.unwrap_or(0));
                    entry.set_read_only(token.scope == regencylib::identity::TokenScope::Read);
                    entry.set_last_used(token.last_used.unwrap_or(0));
                    message.tokens_mut().push(entry);
                }
                response.users_mut().push(message);
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListUsers"))
        .await
        .pipe(|r| self.done("ListUsers", started, r))
    }

    async fn run_now(
        &self,
        request: Request<api::RunNowRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.run_now_as(&caller, request.get_ref()).await
        }
        .instrument(rpc_span("RunNow"))
        .await
        .pipe(|r| self.done("RunNow", started, r))
    }

    async fn cancel_job(
        &self,
        request: Request<api::CancelJobRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let command_id = request.get_ref().command_id().to_string();
            let job_id = request.get_ref().job_id().to_string();
            require(&command_id, "command_id")?;
            require(&job_id, "job_id")?;
            let job = self
                .find_job(&job_id)
                .await?
                .ok_or_else(|| Status::not_found("no such job"))?;
            self.allow(&caller, "cancel", &self.host_resource(&job.host_id))?;
            self.request_cancel(&caller, &job_id, &job).await?;
            info!(job_id = %job_id, host_id = %job.host_id, "cancellation requested");
            let mut accepted = api::Accepted::new();
            accepted.set_command_id(command_id);
            Ok(Response::new(accepted))
        }
        .instrument(rpc_span("CancelJob"))
        .await
        .pipe(|r| self.done("CancelJob", started, r))
    }

    async fn list_rollouts(
        &self,
        request: Request<api::ListRolloutsRequest>,
    ) -> Result<Response<api::ListRolloutsResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let origin = message.origin().to_string();
            let authorizer = self.view.authorizer();
            let mut cache = DecisionCache::default();
            let mut response = api::ListRolloutsResponse::new();
            for doc in self.rollout_docs().await? {
                if (message.active_only() && !doc.state.active())
                    || (!origin.is_empty() && doc.origin != origin)
                    || !self.rollout_readable(&caller, &mut cache, &authorizer, &doc)
                {
                    continue;
                }
                let live = if doc.state.active() {
                    self.rollout_live(&doc).await?
                } else {
                    None
                };
                response.rollouts_mut().push(rollout_to(&doc, live));
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListRollouts"))
        .await
        .pipe(|r| self.done("ListRollouts", started, r))
    }

    async fn get_rollout(
        &self,
        request: Request<api::GetRolloutRequest>,
    ) -> Result<Response<api::Rollout>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let rollout_id = request.get_ref().rollout_id().to_string();
            require(&rollout_id, "rollout_id")?;
            let doc = self.rollout_doc(&rollout_id).await?;
            let authorizer = self.view.authorizer();
            if !self.rollout_readable(&caller, &mut DecisionCache::default(), &authorizer, &doc) {
                return Err(self.refused(&caller, "read", format!("rollout {rollout_id}")));
            }
            let live = self.rollout_live(&doc).await?;
            Ok(Response::new(rollout_to(&doc, live)))
        }
        .instrument(rpc_span("GetRollout"))
        .await
        .pipe(|r| self.done("GetRollout", started, r))
    }

    async fn control_rollout(
        &self,
        request: Request<api::ControlRolloutRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            use regencylib::rollout::ControlAction;
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let command_id = message.command_id().to_string();
            let rollout_id = message.rollout_id().to_string();
            require(&rollout_id, "rollout_id")?;
            let action = ControlAction::parse(&message.action().to_string()).ok_or_else(|| {
                Status::invalid_argument("action: stop, stop_and_cancel, continue or resume")
            })?;
            let doc = self.rollout_doc(&rollout_id).await?;
            let authorizer = self.view.authorizer();
            let mut cache = DecisionCache::default();
            let api_ref = ApiRef {
                view: self.view.clone(),
            };
            // the hosts left to run, and those of the wave in progress
            let started_hosts: std::collections::BTreeSet<&String> =
                doc.waves.iter().flat_map(|w| &w.hosts).collect();
            let current: Vec<&String> = doc
                .waves
                .last()
                .filter(|w| w.counts.is_none())
                .map(|w| w.hosts.iter().collect())
                .unwrap_or_default();
            match action {
                // its author, or whoever may cancel on its hosts
                ControlAction::Stop | ControlAction::StopAndCancel => {
                    if doc.author != caller.principal.display() {
                        let denied: Vec<&String> = doc
                            .hosts
                            .iter()
                            .filter(|h| {
                                !api_ref.allowed_to(&caller, &mut cache, &authorizer, "cancel", h)
                            })
                            .collect();
                        if !denied.is_empty() {
                            return Err(self.refused(&caller, "cancel", format!("{denied:?}")));
                        }
                    }
                }
                // whoever may apply unattended on the hosts left
                ControlAction::Continue | ControlAction::Resume => {
                    let denied: Vec<&String> = doc
                        .hosts
                        .iter()
                        .filter(|h| !started_hosts.contains(h) || current.contains(h))
                        .filter(|h| {
                            !api_ref.allowed_to(
                                &caller,
                                &mut cache,
                                &authorizer,
                                APPLY_UNATTENDED,
                                h,
                            )
                        })
                        .collect();
                    if !denied.is_empty() {
                        return Err(self.refused(&caller, APPLY_UNATTENDED, format!("{denied:?}")));
                    }
                }
            }
            let mut probe = doc.clone();
            probe
                .control(regencylib::rollout::ControlRecord {
                    action,
                    by: caller.principal.display(),
                    at: chrono::Utc::now(),
                    waves: doc.waves.len(),
                })
                .map_err(Status::failed_precondition)?;
            let answer = self
                .publish_command(
                    &caller,
                    &command_id,
                    CommandBody::RolloutControl {
                        rollout_id: rollout_id.clone(),
                        created_at: doc.created_at,
                        action,
                    },
                )
                .await?;
            if action == ControlAction::StopAndCancel && !current.is_empty() {
                let jobs = self.rollout_jobs(&doc).await?;
                for host in current {
                    for job in jobs.get(host).into_iter().flatten() {
                        if matches!(job.state, JobState::Pending | JobState::Running) {
                            self.request_cancel(&caller, &job.job_id, job).await?;
                        }
                    }
                }
            }
            info!(rollout_id = %rollout_id, action = action.as_str(), "rollout control accepted");
            Ok(answer)
        }
        .instrument(rpc_span("ControlRollout"))
        .await
        .pipe(|r| self.done("ControlRollout", started, r))
    }

    async fn upsert_schedule(
        &self,
        request: Request<api::UpsertScheduleRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let schedule = schedule_from(
                message.schedule(),
                caller.principal.display(),
                caller.principal.groups.clone(),
            )?;
            schedule.validate().map_err(Status::invalid_argument)?;
            self.not_from_git_schedule(&schedule.schedule_id).await?;
            if !schedule.assignment.is_empty() {
                let assignment = assignment_doc_id(&schedule.assignment).unwrap_or_default();
                if self.view.catalog_item(&assignment).is_none() {
                    return Err(Status::not_found(format!(
                        "unknown assignment {}",
                        schedule.assignment
                    )));
                }
            }
            if let Some(call) = &schedule.runbook {
                resolve_runbook_inputs(call, self.view.assignments().runbooks())?;
            }
            self.allow(
                &caller,
                "schedule.upsert",
                &Resource::Schedule(schedule.schedule_id.clone()),
            )?;
            // D47 / D12: an Apply schedule fires unattended, so its author
            // needs `apply.unattended` (and `runbook.run` for a runbook, D65)
            // on the hosts it runs on now (and again at each fire time, in
            // the scheduler)
            if schedule.mode == regent_sdk::task::Mode::Apply && !caller.bootstrap {
                let (hostdefs, assignment_defs) = self.view.hostdefs();
                let resolution = resolve_with_agents(
                    &schedule.targets(),
                    &hostdefs,
                    &self.view.agents(),
                    &assignment_defs,
                    &DefaultPools::default(),
                    None,
                );
                let authorizer = self.view.authorizer();
                let resources = Resource::hosts(&hostdefs, &assignment_defs);
                let mut actions = vec![regencylib::policy::APPLY_UNATTENDED];
                if schedule.runbook.is_some() {
                    actions.push(RUNBOOK_RUN);
                }
                for action in actions {
                    let denied: Vec<&str> = resolution
                        .targets
                        .iter()
                        .filter(|t| {
                            !authorizer.is_authorized(
                                &caller.principal,
                                action,
                                &resources
                                    .get(&t.host_id)
                                    .cloned()
                                    .unwrap_or_else(|| self.view.host_resource(&t.host_id)),
                            )
                        })
                        .map(|t| t.host_id.as_str())
                        .collect();
                    if !denied.is_empty() {
                        return Err(self.refused(
                            &caller,
                            action,
                            format!("an Apply schedule runs without approval: {denied:?}"),
                        ));
                    }
                }
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::ScheduleUpsert(schedule),
            )
            .await
        }
        .instrument(rpc_span("UpsertSchedule"))
        .await
        .pipe(|r| self.done("UpsertSchedule", started, r))
    }

    async fn delete_schedule(
        &self,
        request: Request<api::DeleteScheduleRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let schedule_id = request.get_ref().schedule_id().to_string();
            require(&schedule_id, "schedule_id")?;
            self.not_from_git_schedule(&schedule_id).await?;
            self.allow(
                &caller,
                "schedule.delete",
                &Resource::Schedule(schedule_id.clone()),
            )?;
            self.publish_command(
                &caller,
                &request.get_ref().command_id().to_string(),
                CommandBody::ScheduleDelete { schedule_id },
            )
            .await
        }
        .instrument(rpc_span("DeleteSchedule"))
        .await
        .pipe(|r| self.done("DeleteSchedule", started, r))
    }

    async fn set_settings(
        &self,
        request: Request<api::SetSettingsRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let key = message.key().to_string();
            require(&key, "key")?;
            let mut value: Value = serde_json::from_str(&message.value_json().to_string())
                .map_err(|e| Status::invalid_argument(format!("value_json: {e}")))?;
            // D13 deny lists: checked and written as the agent gateway compares them
            if let Some(normalized) = regencylib::model::normalize_revocation(&key, &value) {
                value = normalized.map_err(Status::invalid_argument)?;
            }
            // D39
            if let Some(checked) = regencylib::identity::validate(&key, &value) {
                value = checked.map_err(Status::invalid_argument)?;
            }
            // D62
            if key == regencylib::secretproviders::SETTING {
                value = regencylib::secretproviders::validate(&value)
                    .map_err(Status::invalid_argument)?;
            }
            if (key == "retention_months"
                || key == regencylib::model::AUDIT_RETENTION_MONTHS_KEY
                || key == regencylib::evidence::HISTORY_MONTHS_KEY)
                && value.as_i64().is_none_or(|m| m < 1)
            {
                return Err(Status::invalid_argument(format!(
                    "{key} must be an integer >= 1"
                )));
            }
            // D44
            if key == regencylib::model::REQUIRE_TICKET_KEY && !value.is_boolean() {
                return Err(Status::invalid_argument("require_ticket must be true or false"));
            }
            if key == regencylib::model::RUN_LOG_MAX_BYTES_KEY && value.as_u64().is_none() {
                return Err(Status::invalid_argument(
                    "run_log_max_bytes must be an integer >= 0 (0 = no log kept)",
                ));
            }
            // D66
            if key == regencylib::model::RUNBOOK_FILES_MAX_BYTES_KEY
                && !value.as_u64().is_some_and(|bytes| {
                    (1..=regencylib::model::RUNBOOK_FILES_MAX_BYTES_CEILING).contains(&bytes)
                })
            {
                return Err(Status::invalid_argument(format!(
                    "{key} must be an integer between 1 and {}",
                    regencylib::model::RUNBOOK_FILES_MAX_BYTES_CEILING
                )));
            }
            // D34
            if key == regencylib::repl::SETTING_OUTPUT_MAX_BYTES && value.as_u64().is_none()
            {
                return Err(Status::invalid_argument(format!(
                    "{key} must be an integer >= 0"
                )));
            }
            if key == regencylib::model::AGENT_GATEWAY_URL_KEY
                && !value.as_str().is_some_and(|url| {
                    url.is_empty()
                        || url::Url::parse(url).is_ok_and(|u| {
                            u.scheme() == "https" && u.host_str().is_some()
                        })
                })
            {
                return Err(Status::invalid_argument(
                    "agent_gateway_url must be an https:// URL, or empty (derived from the web client's address)",
                ));
            }
            // D38: the change freeze, stamped with who and when
            if key == regencylib::collab::CHANGE_FREEZE_KEY && !value.is_null() {
                let mut freeze: regencylib::collab::ChangeFreeze =
                    serde_json::from_value(value.clone()).map_err(|e| {
                        Status::invalid_argument(format!(
                            "change_freeze is null or {{\"reason\": …, \"until\": <Unix s>}}: {e}"
                        ))
                    })?;
                freeze.validate().map_err(Status::invalid_argument)?;
                freeze.by = caller.principal.display();
                freeze.since = chrono::Utc::now().timestamp();
                value = serde_json::to_value(&freeze).map_err(internal)?;
            }
            self.allow(&caller, "settings.set", &Resource::Settings)?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::SettingsSet { key, value },
            )
            .await
        }
        .instrument(rpc_span("SetSettings"))
        .await
        .pipe(|r| self.done("SetSettings", started, r))
    }

    async fn list_instances(
        &self,
        request: Request<api::ListInstancesRequest>,
    ) -> Result<Response<api::ListInstancesResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "read", &Resource::Settings)?;
            let now = chrono::Utc::now();
            let mut instances = self.view.instances();
            instances.sort_by(|a, b| (&a.service, &a.instance).cmp(&(&b.service, &b.instance)));
            let mut response = api::ListInstancesResponse::new();
            for status in instances {
                let mut item = api::Instance::new();
                item.set_service(status.service.clone());
                item.set_instance(status.instance.clone());
                item.set_version(status.version.clone());
                item.set_sdk_version(status.sdk_version.clone());
                item.set_pool(status.pool.clone().unwrap_or_default());
                item.set_started_at(status.started_at.timestamp_millis());
                item.set_last_seen(status.at.timestamp_millis());
                item.set_ready(status.ready);
                item.set_gone(now - status.at > regencylib::central::INSTANCE_GONE_AFTER);
                item.set_security_internal(status.security_internal.into());
                item.set_security_external(status.security_external.into());
                item.set_config_error(status.config_error.clone().unwrap_or_default());
                item.set_restart_pending(status.restart_pending);
                item.set_status_json(serde_json::to_string(&status).map_err(internal)?);
                response.instances_mut().push(item);
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListInstances"))
        .await
        .pipe(|r| self.done("ListInstances", started, r))
    }

    async fn get_service_config(
        &self,
        request: Request<api::GetServiceConfigRequest>,
    ) -> Result<Response<api::GetServiceConfigResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "read", &Resource::Settings)?;
            let message = request.get_ref();
            let service = message.service().to_string();
            let pool = Some(message.pool().to_string()).filter(|p| !p.is_empty());
            let id = regencylib::central::config_doc_id(&service, pool.as_deref());
            let stored = self
                .view
                .couch
                .get::<regencylib::central::ServiceConfigDoc>(regencylib::model::DB_CONFIG, &id)
                .await
                .or_else(|e| if e.is_not_found() { Ok(None) } else { Err(e) })
                .map_err(internal)?;
            let mut response = api::GetServiceConfigResponse::new();
            match stored {
                Some(stored) => {
                    response.set_settings_json(
                        serde_json::to_string(&stored.doc.settings).map_err(internal)?,
                    );
                    response.set_revision(stored.rev.unwrap_or_default());
                    response.set_updated_by(stored.doc.updated_by);
                    response.set_updated_at(
                        stored
                            .doc
                            .updated_at
                            .map(|t| t.timestamp_millis())
                            .unwrap_or(0),
                    );
                }
                None => response.set_settings_json("{}".to_string()),
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("GetServiceConfig"))
        .await
        .pipe(|r| self.done("GetServiceConfig", started, r))
    }

    async fn set_service_config(
        &self,
        request: Request<api::SetServiceConfigRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let service = message.service().to_string();
            if !regencylib::central::SERVICES.contains(&service.as_str()) {
                return Err(Status::invalid_argument(format!(
                    "unknown service {service}"
                )));
            }
            let pool = Some(message.pool().to_string()).filter(|p| !p.is_empty());
            if pool.is_some() && service != "runner" {
                return Err(Status::invalid_argument(
                    "only runner configurations have a pool",
                ));
            }
            let settings: serde_json::Map<String, Value> =
                serde_json::from_str(&message.settings_json().to_string())
                    .map_err(|e| Status::invalid_argument(format!("settings_json: {e}")))?;
            let table =
                regencylib::central::json_to_table(&settings).map_err(Status::invalid_argument)?;
            self.allow(&caller, "config.set", &Resource::Settings)?;
            // D21: checked against every live instance's local layers
            let now = chrono::Utc::now();
            let live: Vec<_> = self
                .view
                .instances()
                .into_iter()
                .filter(|i| {
                    i.service == service
                        && now - i.at <= regencylib::central::INSTANCE_GONE_AFTER
                        && (pool.is_none() || i.pool == pool)
                })
                .collect();
            regencylib::central::validate(&service, &table, &live)
                .map_err(Status::failed_precondition)?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::ConfigSet {
                    service,
                    pool,
                    settings,
                },
            )
            .await
        }
        .instrument(rpc_span("SetServiceConfig"))
        .await
        .pipe(|r| self.done("SetServiceConfig", started, r))
    }

    async fn delete_host(
        &self,
        request: Request<api::DeleteHostRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let host_id = request.get_ref().host_id().to_string();
            require(&host_id, "host_id")?;
            self.allow(&caller, "host.delete", &self.host_resource(&host_id))?;
            self.publish_command(
                &caller,
                &request.get_ref().command_id().to_string(),
                CommandBody::HostDelete { host_id },
            )
            .await
        }
        .instrument(rpc_span("DeleteHost"))
        .await
        .pipe(|r| self.done("DeleteHost", started, r))
    }

    async fn pause_host(
        &self,
        request: Request<api::PauseHostRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let host_id = message.host_id().to_string();
            require(&host_id, "host_id")?;
            let reason = message.reason().to_string().trim().to_string();
            if reason.is_empty() {
                return Err(Status::invalid_argument("a pause needs a reason"));
            }
            if reason.chars().count() > HostPause::MAX_REASON {
                return Err(Status::invalid_argument(format!(
                    "the reason is at most {} characters",
                    HostPause::MAX_REASON
                )));
            }
            let now = chrono::Utc::now();
            let until = match message.until() {
                0 => None,
                ms => match chrono::DateTime::from_timestamp_millis(ms) {
                    Some(until) if until > now => Some(until),
                    _ => return Err(Status::invalid_argument("`until` must be in the future")),
                },
            };
            self.allow(&caller, HOST_PAUSE, &self.host_resource(&host_id))?;
            let pause = HostPause {
                kind: HostPause::KIND.to_string(),
                host_id: host_id.clone(),
                reason,
                by: caller.principal.display(),
                since: now,
                until,
            };
            let accepted = self
                .publish_command(
                    &caller,
                    &message.command_id().to_string(),
                    CommandBody::HostPause(pause.clone()),
                )
                .await?;
            self.notify_pause(&regencylib::messages::PauseNotice::new(
                &host_id,
                Some(pause),
            ))
            .await?;
            Ok(accepted)
        }
        .instrument(rpc_span("PauseHost"))
        .await
        .pipe(|r| self.done("PauseHost", started, r))
    }

    async fn resume_host(
        &self,
        request: Request<api::ResumeHostRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let host_id = request.get_ref().host_id().to_string();
            require(&host_id, "host_id")?;
            self.allow(&caller, HOST_PAUSE, &self.host_resource(&host_id))?;
            let accepted = self
                .publish_command(
                    &caller,
                    &request.get_ref().command_id().to_string(),
                    CommandBody::HostResume {
                        host_id: host_id.clone(),
                    },
                )
                .await?;
            self.notify_pause(&regencylib::messages::PauseNotice::new(&host_id, None))
                .await?;
            Ok(accepted)
        }
        .instrument(rpc_span("ResumeHost"))
        .await
        .pipe(|r| self.done("ResumeHost", started, r))
    }

    async fn reset_remediations(
        &self,
        request: Request<api::ResetRemediationsRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let host_id = message.host_id().to_string();
            require(&host_id, "host_id")?;
            // D63: a reset lets the next Apply remediate again
            self.allow(&caller, APPLY_UNATTENDED, &self.host_resource(&host_id))?;
            let optional = |value: String| (!value.is_empty()).then_some(value);
            let reset = regencylib::messages::ResetRemediations {
                host_id,
                assignment: optional(message.assignment().to_string()),
                attribute: optional(message.attribute().to_string()),
                at: chrono::Utc::now(),
            };
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::HostResetRemediations(reset),
            )
            .await
        }
        .instrument(rpc_span("ResetRemediations"))
        .await
        .pipe(|r| self.done("ResetRemediations", started, r))
    }

    async fn approve_certificate(
        &self,
        request: Request<api::ApproveCertificateRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let host_id = message.host_id().to_string();
            let fingerprint = message.fingerprint().to_string();
            require(&host_id, "host_id")?;
            require(&fingerprint, "fingerprint")?;
            self.allow(&caller, "host.approve_cert", &self.host_resource(&host_id))?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::HostApproveCert {
                    host_id,
                    fingerprint,
                },
            )
            .await
        }
        .instrument(rpc_span("ApproveCertificate"))
        .await
        .pipe(|r| self.done("ApproveCertificate", started, r))
    }

    async fn upsert_catalog_item(
        &self,
        request: Request<api::UpsertCatalogItemRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let item: CatalogItem = serde_json::from_str(&message.item_json().to_string())
                .map_err(|e| Status::invalid_argument(format!("item_json: {e}")))?;
            reject_inline_secrets(&item).map_err(Status::invalid_argument)?;
            item.validate().map_err(Status::invalid_argument)?;
            if let CatalogBody::Hostdef(def) = &item.body
                && !def.groups.is_empty()
            {
                return Err(Status::invalid_argument(
                    "Ansible groups come from a Git source's Ansible inventory (D48)",
                ));
            }
            self.check_engines(&item)?;
            self.check_credentials(&item)?;
            // D29: two assignments with the same priority and name cannot be
            // ordered: the user changes one first
            if let CatalogBody::Assignment(def) = &item.body {
                let (_, others) = self.view.hostdefs();
                if let Some(other) = regencylib::model::ambiguous_assignment(def, &others) {
                    return Err(Status::failed_precondition(
                        regencylib::model::ambiguity_message(def, other),
                    ));
                }
            }
            self.allow(&caller, "catalog.upsert", &self.catalog_resource(&item))?;
            // D64: names are unique fleet-wide
            if let CatalogBody::Runbook(def) = &item.body {
                self.allow(&caller, RUNBOOK_EDIT, &self.catalog_resource(&item))?;
                self.check_links(&caller, def)?;
                if let Some(other) = self.view.assignments().runbooks().clashing_with(def) {
                    return Err(Status::failed_precondition(format!(
                        "runbook {other} already has this name with another content \
                         (names are unique fleet-wide)"
                    )));
                }
            }
            let mut item = item;
            if let CatalogBody::Source(source) = &mut item.body {
                self.stamp_source_sync(&caller, source)?;
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::CatalogUpsert(item),
            )
            .await
        }
        .instrument(rpc_span("UpsertCatalogItem"))
        .await
        .pipe(|r| self.done("UpsertCatalogItem", started, r))
    }

    async fn delete_catalog_item(
        &self,
        request: Request<api::DeleteCatalogItemRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let doc_id = message.doc_id().to_string();
            let item = self
                .view
                .catalog_item(&doc_id)
                .ok_or_else(|| Status::not_found("no such catalog item"))?;
            let source_id = match message.source_id().to_string() {
                empty if empty.is_empty() => item.source_id().to_string(),
                named if named != item.source_id() => {
                    return Err(Status::invalid_argument(format!(
                        "{doc_id} belongs to source {}, not {named}",
                        item.source_id()
                    )));
                }
                named => named,
            };
            self.allow(&caller, "catalog.delete", &self.catalog_resource(&item))?;
            if let CatalogBody::Source(source) = &item.body {
                self.check_unlinked(&source.source_id)?;
                self.allow_deleting_owned(&caller, &source.source_id)
                    .await?;
            }
            // D66: only its source's synchronization removes them
            if let CatalogBody::RunbookFiles(_) = &item.body {
                return Err(Status::failed_precondition(
                    "a linked script's files go with its runbook",
                ));
            }
            // D64: the last definition of a runbook stays while states name it
            if let CatalogBody::Runbook(def) = &item.body {
                self.allow(&caller, RUNBOOK_EDIT, &self.catalog_resource(&item))?;
                let assignments = self.view.assignments();
                let defined = assignments
                    .runbooks()
                    .iter()
                    .filter(|other| other.name() == def.name())
                    .count();
                let users: Vec<String> = self
                    .view
                    .catalog_items()
                    .into_iter()
                    .filter_map(|(_, item)| match item.body {
                        CatalogBody::DesiredState(state) => Some(state),
                        _ => None,
                    })
                    .filter(|state| match &state.state {
                        CatalogState::Embedded(embedded) => {
                            embedded.runbook_names().iter().any(|n| n == def.name())
                        }
                        CatalogState::Ansible(_) => false,
                    })
                    .map(|state| format!("{}/{}", state.source_id, state.name))
                    .collect();
                if defined <= 1 && !users.is_empty() {
                    return Err(Status::failed_precondition(format!(
                        "runbook {} is named by {} desired state(s): {}",
                        def.name(),
                        users.len(),
                        users.join(", ")
                    )));
                }
            }
            // D61: a credential named by hosts stays until they leave it
            if let CatalogBody::Credential(credential) = &item.body {
                let reference = credential.reference();
                let (defs, _) = self.view.hostdefs();
                let users: Vec<&str> = defs
                    .iter()
                    .filter(|d| d.credential.as_deref() == Some(reference.as_str()))
                    .map(|d| d.host_id.as_str())
                    .collect();
                if !users.is_empty() {
                    return Err(Status::failed_precondition(format!(
                        "credential {reference} is used by {} host(s): {}",
                        users.len(),
                        users.join(", ")
                    )));
                }
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::CatalogDelete { doc_id, source_id },
            )
            .await
        }
        .instrument(rpc_span("DeleteCatalogItem"))
        .await
        .pipe(|r| self.done("DeleteCatalogItem", started, r))
    }

    async fn refresh_source(
        &self,
        request: Request<api::RefreshSourceRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let source_id = request.get_ref().source_id().to_string();
            require(&source_id, "source_id")?;
            self.allow(
                &caller,
                "source.refresh",
                &Resource::Source(source_id.clone()),
            )?;
            self.publish_command(
                &caller,
                &request.get_ref().command_id().to_string(),
                CommandBody::SourceRefresh { source_id },
            )
            .await
        }
        .instrument(rpc_span("RefreshSource"))
        .await
        .pipe(|r| self.done("RefreshSource", started, r))
    }

    async fn upsert_user(
        &self,
        request: Request<api::UpsertUserRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "user.upsert", &Resource::Settings)?;
            let message = request.get_ref();
            let name = message.name().to_string();
            require(&name, "name")?;
            if name.contains([':', '.']) {
                return Err(Status::invalid_argument("names cannot contain ':' or '.'"));
            }
            let existing = self.view.user(&name);
            let password = message.password().to_string();
            let password_set = !password.is_empty();
            // D36: a password set by an admin ends the account's sessions
            let sessions_after = if password.is_empty() {
                existing.as_ref().and_then(|u| u.sessions_after)
            } else {
                Some(chrono::Utc::now().timestamp())
            };
            // D12: hashed here, never sent in clear over RabbitMQ
            let password_hash = if password.is_empty() {
                existing.as_ref().and_then(|u| u.password_hash.clone())
            } else {
                if password.len() < MIN_PASSWORD {
                    return Err(Status::invalid_argument(format!(
                        "passwords need at least {MIN_PASSWORD} characters"
                    )));
                }
                Some(
                    tokio::task::spawn_blocking(move || hash_secret(&password))
                        .await
                        .map_err(internal)?
                        .map_err(internal)?,
                )
            };
            // D54: set by admins on service accounts only
            let kind = match message.kind().to_string().as_str() {
                "" => None,
                text => match ActorKind::parse(text) {
                    Some(ActorKind::Human) | None => {
                        return Err(Status::invalid_argument(
                            "kind: ci, agent or integration (users are human)",
                        ));
                    }
                    Some(kind) if message.service_account() => Some(kind),
                    Some(_) => {
                        return Err(Status::invalid_argument(
                            "only service accounts have a kind (users are human)",
                        ));
                    }
                },
            };
            let user = UserDoc {
                name: name.clone(),
                account: if message.service_account() {
                    AccountKind::ServiceAccount
                } else {
                    AccountKind::User
                },
                password_hash,
                tokens: existing
                    .as_ref()
                    .map(|u| u.tokens.clone())
                    .unwrap_or_default(),
                groups: message.groups().iter().map(|g| g.to_string()).collect(),
                disabled: message.disabled(),
                bootstrap: existing.as_ref().is_some_and(|u| u.bootstrap),
                sessions_after,
                // D39: kept by recorder from the stored account
                password_changed_at: None,
                password_history: Vec::new(),
                must_change_password: if !password_set {
                    existing.as_ref().is_some_and(|u| u.must_change_password)
                } else {
                    message.must_change_password()
                },
                mfa: existing.as_ref().and_then(|u| u.mfa.clone()),
                kind,
                // D53: kept; only SCIM changes it
                scim: existing.and_then(|u| u.scim),
            };
            self.upsert_user(&caller, &message.command_id().to_string(), user)
                .await
        }
        .instrument(rpc_span("UpsertUser"))
        .await
        .pipe(|r| self.done("UpsertUser", started, r))
    }

    async fn delete_user(
        &self,
        request: Request<api::DeleteUserRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "user.delete", &Resource::Settings)?;
            let name = request.get_ref().name().to_string();
            if self.view.user(&name).is_some_and(|u| u.bootstrap) {
                return Err(Status::failed_precondition(
                    "the bootstrap admin can be disabled, not deleted",
                ));
            }
            self.publish_command(
                &caller,
                &request.get_ref().command_id().to_string(),
                CommandBody::UserDelete { name },
            )
            .await
        }
        .instrument(rpc_span("DeleteUser"))
        .await
        .pipe(|r| self.done("DeleteUser", started, r))
    }

    async fn create_api_token(
        &self,
        request: Request<api::CreateApiTokenRequest>,
    ) -> Result<Response<api::CreateApiTokenResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "user.upsert", &Resource::Settings)?;
            let message = request.get_ref();
            let account = message.account().to_string();
            let name = message.name().to_string().trim().to_string();
            if name.chars().count() > 100 {
                return Err(Status::invalid_argument(
                    "token names have at most 100 characters",
                ));
            }
            self.view
                .user(&account)
                .ok_or_else(|| Status::not_found("no such account"))?;
            let now = chrono::Utc::now().timestamp();
            let expires_at = match message.expires_in_days() {
                0 => None,
                days => Some(now + i64::from(days) * 86_400),
            };
            let scope = if message.read_only() {
                regencylib::identity::TokenScope::Read
            } else {
                regencylib::identity::TokenScope::Full
            };
            let token_id = hex::encode(rand::random::<[u8; 4]>());
            let secret = base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                rand::random::<[u8; 32]>(),
            );
            let hashed = {
                let secret = secret.clone();
                tokio::task::spawn_blocking(move || hash_secret(&secret))
                    .await
                    .map_err(internal)?
                    .map_err(internal)?
            };
            let token = TokenHash {
                token_id: token_id.clone(),
                hash: hashed,
                name,
                created_at: Some(now),
                expires_at,
                scope,
                last_used: None,
            };
            self.publish_command(
                &caller,
                &request.get_ref().command_id().to_string(),
                CommandBody::UserTokenAdd {
                    name: account.clone(),
                    token,
                },
            )
            .await?;
            let mut response = api::CreateApiTokenResponse::new();
            response.set_token(format!("rgt_{account}.{token_id}.{secret}"));
            response.set_token_id(token_id);
            Ok(Response::new(response))
        }
        .instrument(rpc_span("CreateApiToken"))
        .await
        .pipe(|r| self.done("CreateApiToken", started, r))
    }

    async fn revoke_api_token(
        &self,
        request: Request<api::RevokeApiTokenRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "user.upsert", &Resource::Settings)?;
            let message = request.get_ref();
            let account = message.account().to_string();
            let token_id = message.token_id().to_string();
            require(&token_id, "token_id")?;
            let user = self
                .view
                .user(&account)
                .ok_or_else(|| Status::not_found("no such account"))?;
            if user.tokens.iter().all(|t| t.token_id != token_id) {
                return Err(Status::not_found("no such token"));
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::UserTokenRevoke {
                    name: account,
                    token_id,
                },
            )
            .await
        }
        .instrument(rpc_span("RevokeApiToken"))
        .await
        .pipe(|r| self.done("RevokeApiToken", started, r))
    }

    async fn upsert_policy(
        &self,
        request: Request<api::UpsertPolicyRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let policy = PolicyDoc {
                policy_id: message.policy_id().to_string(),
                text: message.text().to_string(),
                description: message.description().to_string(),
                source: None,
            };
            require(&policy.policy_id, "policy_id")?;
            if policy.policy_id.starts_with("builtin-") {
                return Err(Status::invalid_argument("builtin-* ids are reserved"));
            }
            self.not_from_git_policy(&policy.policy_id)?;
            // D12: validated against the schema before acceptance
            Authorizer::validate_policy(&policy.policy_id, &policy.text)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            self.allow(
                &caller,
                "policy.upsert",
                &Resource::Policy(policy.policy_id.clone()),
            )?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::PolicyUpsert(policy),
            )
            .await
        }
        .instrument(rpc_span("UpsertPolicy"))
        .await
        .pipe(|r| self.done("UpsertPolicy", started, r))
    }

    async fn delete_policy(
        &self,
        request: Request<api::DeletePolicyRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let policy_id = request.get_ref().policy_id().to_string();
            self.not_from_git_policy(&policy_id)?;
            self.allow(
                &caller,
                "policy.delete",
                &Resource::Policy(policy_id.clone()),
            )?;
            self.publish_command(
                &caller,
                &request.get_ref().command_id().to_string(),
                CommandBody::PolicyDelete { policy_id },
            )
            .await
        }
        .instrument(rpc_span("DeletePolicy"))
        .await
        .pipe(|r| self.done("DeletePolicy", started, r))
    }

    async fn repl_run(
        &self,
        request: Request<api::ReplRunRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let selector: HostSelector = selector_checked(message.selector())?;
            if selector.is_empty() {
                return Err(Status::invalid_argument("the host selector is empty"));
            }
            let (repl_request, mode) = crate::repl::request(message, &caller.principal.display())?;
            // D9: only references to secrets, never their values
            if let regencylib::repl::ReplAction::Regent(state) = &repl_request.action {
                reject_inline_secrets(state).map_err(Status::invalid_argument)?;
            }
            let (hostdefs, assignment_defs) = self.view.hostdefs();
            let resolution = resolve_with_agents(
                &selector,
                &hostdefs,
                &self.view.agents(),
                &assignment_defs,
                &DefaultPools::default(),
                None,
            );
            if resolution.targets.is_empty() {
                return Err(Status::failed_precondition(
                    "the selector matches no host a runner can reach",
                ));
            }
            // D38: no REPL Apply during a change freeze (interactive: refused
            // with the reason rather than queued for approval)
            if mode == regent_sdk::task::Mode::Apply
                && repl_request.info.kind != regencylib::repl::ReplKind::Raw
                && let Some(freeze) = self.change_freeze().await?
                && freeze.active_at(chrono::Utc::now())
                // D47
                && (caller.bootstrap
                    || !self.view.authorizer().is_authorized(
                        &caller.principal,
                        regencylib::policy::FREEZE_BYPASS,
                        &Resource::Settings,
                    ))
            {
                return Err(Status::failed_precondition(format!(
                    "change freeze: {} (Applies need an approval: use Apply from the map or the hosts)",
                    freeze.reason
                )));
            }
            // D34: raw = `repl.raw`; Regent / Ansible = `repl.run` + the mode's
            // own action
            let actions: &[&str] = match repl_request.info.kind {
                regencylib::repl::ReplKind::Raw => &["repl.raw"],
                _ => &["repl.run", job_action(mode)],
            };
            let authorizer = self.view.authorizer();
            let resources = if caller.bootstrap {
                Default::default()
            } else {
                Resource::hosts(&hostdefs, &assignment_defs)
            };
            let denied: Vec<&str> = resolution
                .targets
                .iter()
                .filter(|t| {
                    !caller.bootstrap
                        && actions.iter().any(|action| {
                            !authorizer.is_authorized(
                                &caller.principal,
                                action,
                                &resources
                                    .get(&t.host_id)
                                    .cloned()
                                    .unwrap_or_else(|| self.view.host_resource(&t.host_id)),
                            )
                        })
                })
                .map(|t| t.host_id.as_str())
                .collect();
            if !denied.is_empty() {
                return Err(self.refused(&caller, &actions.join(" + "), format!("{denied:?}")));
            }
            info!(
                session_id = %repl_request.info.session_id,
                kind = repl_request.info.kind.as_str(),
                hosts = resolution.targets.len(),
                input = %repl_request.info.input,
                "REPL command"
            );
            let pool = message.pool().to_string();
            let body = CommandBody::Run(RunCommand {
                selector,
                ad_hoc: None,
                mode,
                pool: (!pool.is_empty()).then_some(pool),
                repl: Some(repl_request),
                runbook: None,
                runbooks: Vec::new(),
                runbook_versions: Vec::new(),
                ignore_pause: false,
                waves: None,
                author_groups: Vec::new(),
            });
            self.publish_command(&caller, &message.command_id().to_string(), body)
                .await
        }
        .instrument(rpc_span("ReplRun"))
        .await
        .pipe(|r| self.done("ReplRun", started, r))
    }

    async fn list_repl_sessions(
        &self,
        request: Request<api::ListReplSessionsRequest>,
    ) -> Result<Response<api::ListReplSessionsResponse>, Status> {
        let started = Instant::now();
        async {
            self.caller(&request).await?;
            let limit = match request.get_ref().limit() {
                0 => 100,
                n => n.min(1000) as usize,
            };
            // (session, principal) → (first, last, jobs), across retained months
            let mut sessions: HashMap<(String, String), (f64, f64, u64)> = HashMap::new();
            for month in self.retained_months(JOBS_PREFIX).await? {
                let rows = self
                    .view
                    .couch
                    .view::<(String, String), Value>(
                        &jobs_db(&month),
                        "regency",
                        "repl_sessions",
                        &[("group", json!(true))],
                    )
                    .await
                    .map_err(internal)?;
                for row in rows {
                    let stat =
                        |name: &str| row.value.get(name).and_then(Value::as_f64).unwrap_or(0.0);
                    let entry = sessions.entry(row.key).or_insert((f64::MAX, 0.0, 0));
                    entry.0 = entry.0.min(stat("min"));
                    entry.1 = entry.1.max(stat("max"));
                    entry.2 += stat("count") as u64;
                }
            }
            let mut sessions: Vec<_> = sessions.into_iter().collect();
            sessions.sort_by(|a, b| b.1.1.total_cmp(&a.1.1));
            let mut response = api::ListReplSessionsResponse::new();
            for ((session_id, principal), (first, last, jobs)) in sessions.into_iter().take(limit) {
                let mut session = api::ReplSession::new();
                session.set_session_id(session_id);
                session.set_principal(principal);
                session.set_started_at(first as i64);
                session.set_last_at(last as i64);
                session.set_jobs(jobs);
                response.sessions_mut().push(session);
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListReplSessions"))
        .await
        .pipe(|r| self.done("ListReplSessions", started, r))
    }

    async fn list_repl_history(
        &self,
        request: Request<api::ListReplHistoryRequest>,
    ) -> Result<Response<api::ListReplHistoryResponse>, Status> {
        use api::list_repl_history_request::TargetOneof;
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let (view_name, key) = match message.target() {
                TargetOneof::HostId(host) => {
                    self.allow(&caller, "read", &self.host_resource(&host.to_string()))?;
                    ("repl_by_host", host.to_string())
                }
                TargetOneof::SessionId(session) => ("repl_by_session", session.to_string()),
                _ => {
                    return Err(Status::invalid_argument(
                        "host_id or session_id is required",
                    ));
                }
            };
            let limit = match message.limit() {
                0 => 200,
                n => n.min(2000) as usize,
            };
            let range = [
                ("startkey", json!([key, {}])),
                ("endkey", json!([key])),
                ("descending", json!(true)),
                ("include_docs", json!(true)),
                ("limit", json!(limit)),
            ];
            let authorizer = self.view.authorizer();
            let mut cache = DecisionCache::default();
            let mut response = api::ListReplHistoryResponse::new();
            'months: for month in self.retained_months(JOBS_PREFIX).await? {
                let jobs = self
                    .view
                    .couch
                    .view::<Value, Value>(&jobs_db(&month), "regency", view_name, &range)
                    .await
                    .map_err(internal)?;
                if jobs.is_empty() {
                    continue;
                }
                let reports: HashMap<String, ReportDoc> = self
                    .view
                    .couch
                    .view::<Value, Value>(&outcomes_db(&month), "regency", view_name, &range)
                    .await
                    .map_err(internal)?
                    .into_iter()
                    .filter_map(|row| {
                        row.doc
                            .and_then(|d| serde_json::from_value::<ReportDoc>(d).ok())
                    })
                    .map(|doc| (doc.job_id.clone(), doc))
                    .collect();
                for row in jobs {
                    let Some(job) = row
                        .doc
                        .and_then(|d| serde_json::from_value::<JobDoc>(d).ok())
                    else {
                        continue;
                    };
                    if !caller.bootstrap
                        && !cache.allowed(
                            &authorizer,
                            &caller.principal,
                            &self.host_resource(&job.host_id),
                        )
                    {
                        continue;
                    }
                    let mut entry = crate::repl::entry(&job, reports.get(&job.job_id));
                    // D41
                    if job
                        .repl
                        .as_ref()
                        .is_some_and(|r| r.kind == regencylib::repl::ReplKind::Raw)
                        && !caller.bootstrap
                        && !cache.allowed_to(
                            &authorizer,
                            &caller.principal,
                            "repl.read_raw",
                            &self.host_resource(&job.host_id),
                        )
                    {
                        entry.set_preview(Vec::new());
                        entry.set_output_hidden(true);
                    }
                    response.entries_mut().push(entry);
                    if response.entries().len() >= limit {
                        break 'months;
                    }
                }
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListReplHistory"))
        .await
        .pipe(|r| self.done("ListReplHistory", started, r))
    }

    async fn get_repl_output(
        &self,
        request: Request<api::GetReplOutputRequest>,
    ) -> Result<Response<api::GetReplOutputResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let job_id = request.get_ref().job_id().to_string();
            require(&job_id, "job_id")?;
            if !regencylib::repl::is_repl_job(&job_id) {
                return Err(Status::invalid_argument("not a REPL job"));
            }
            for month in self.report_months().await? {
                let db = outcomes_db(&month);
                let id = report_doc_id(&job_id);
                let Some(stored) = self
                    .view
                    .couch
                    .get::<ReportDoc>(&db, &id)
                    .await
                    .map_err(internal)?
                else {
                    continue;
                };
                let host = self.host_resource(&stored.doc.host_id);
                self.allow(&caller, "read", &host)?;
                // D41
                if stored.doc.raw.is_some() {
                    self.allow(&caller, "repl.read_raw", &host)?;
                }
                let mut response = api::GetReplOutputResponse::new();
                if let Some(raw) = &stored.doc.raw {
                    response.set_truncated(raw.truncated);
                    response.set_output_bytes(raw.output_bytes);
                    if raw.kept_bytes > 0
                        && let Some(bytes) = self
                            .view
                            .couch
                            .get_attachment(&db, &id, regencylib::model::OUTPUT_ATTACHMENT)
                            .await
                            .map_err(internal)?
                    {
                        response.set_output(bytes);
                    }
                }
                return Ok(Response::new(response));
            }
            Err(Status::not_found("no such report within retention"))
        }
        .instrument(rpc_span("GetReplOutput"))
        .await
        .pipe(|r| self.done("GetReplOutput", started, r))
    }

    async fn search_repl_output(
        &self,
        request: Request<api::SearchReplOutputRequest>,
    ) -> Result<Response<api::SearchReplOutputResponse>, Status> {
        // D41: bounded work per search; the answer says when it stopped early
        const PAGE: usize = 200;
        const MAX_COMMANDS: u32 = 5_000;
        const MAX_BYTES: u64 = 256 * 1024 * 1024;
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let query = message.query().to_string();
            if query.trim().is_empty() || query.chars().count() > 200 {
                return Err(Status::invalid_argument("query: 1 to 200 characters"));
            }
            let host_filter = message.host_id().to_string();
            let limit = match message.limit() {
                0 => 50,
                n => n.min(500) as usize,
            };
            let authorizer = self.view.authorizer();
            let mut cache = DecisionCache::default();
            let mut response = api::SearchReplOutputResponse::new();
            let (mut searched, mut bytes_read) = (0u32, 0u64);
            'months: for month in self.report_months().await? {
                let db = outcomes_db(&month);
                let mut after: Option<(Value, String)> = None;
                loop {
                    let mut params = vec![
                        ("descending", json!(true)),
                        ("include_docs", json!(true)),
                        ("limit", json!(PAGE + usize::from(after.is_some()))),
                    ];
                    if let Some((key, id)) = &after {
                        params.push(("startkey", key.clone()));
                        params.push(("startkey_docid", json!(id)));
                    }
                    let mut rows = self
                        .view
                        .couch
                        .view::<Value, Value>(&db, "regency", "repl_raw", &params)
                        .await
                        .map_err(internal)?;
                    if after.is_some() && !rows.is_empty() {
                        rows.remove(0);
                    }
                    if rows.is_empty() {
                        break;
                    }
                    let last = rows
                        .last()
                        .map(|r| (r.key.clone(), r.id.clone().unwrap_or_default()));
                    for row in rows {
                        let Some(report) = row
                            .doc
                            .and_then(|d| serde_json::from_value::<ReportDoc>(d).ok())
                        else {
                            continue;
                        };
                        if !host_filter.is_empty() && report.host_id != host_filter {
                            continue;
                        }
                        let host = self.host_resource(&report.host_id);
                        if !caller.bootstrap
                            && !(cache.allowed(&authorizer, &caller.principal, &host)
                                && cache.allowed_to(
                                    &authorizer,
                                    &caller.principal,
                                    "repl.read_raw",
                                    &host,
                                ))
                        {
                            continue;
                        }
                        if searched >= MAX_COMMANDS || bytes_read >= MAX_BYTES {
                            response.set_partial(true);
                            break 'months;
                        }
                        let Some(output) = self
                            .view
                            .couch
                            .get_attachment(
                                &db,
                                &report_doc_id(&report.job_id),
                                regencylib::model::OUTPUT_ATTACHMENT,
                            )
                            .await
                            .map_err(internal)?
                        else {
                            continue;
                        };
                        searched += 1;
                        bytes_read += output.len() as u64;
                        let (lines, more) =
                            crate::repl::matching_lines(&output, &query, message.match_case());
                        if lines.is_empty() {
                            continue;
                        }
                        if response.matches().len() >= limit {
                            response.set_partial(true);
                            break 'months;
                        }
                        let mut found = api::ReplOutputMatch::new();
                        found.set_entry(crate::repl::report_entry(&report));
                        found.lines_mut().extend(lines);
                        found.set_more_lines(more);
                        response.matches_mut().push(found);
                    }
                    after = last;
                }
            }
            response.set_searched(searched);
            Ok(Response::new(response))
        }
        .instrument(rpc_span("SearchReplOutput"))
        .await
        .pipe(|r| self.done("SearchReplOutput", started, r))
    }

    async fn issue_enrollment_token(
        &self,
        request: Request<api::IssueEnrollmentTokenRequest>,
    ) -> Result<Response<api::IssueEnrollmentTokenResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let keys = self.enrollment_keys.as_ref().ok_or_else(|| {
                Status::failed_precondition("api.enrollment_key is not configured")
            })?;
            let host_id = request.get_ref().host_id().to_string();
            require(&host_id, "host_id")?;
            self.allow(&caller, "host.enroll", &self.host_resource(&host_id))?;
            let ttl = match request.get_ref().ttl_sec() {
                0 => 3600,
                ttl => i64::from(ttl.min(7 * 86_400)),
            };
            let token = issue_enrollment(keys, &host_id, ttl, &caller.principal.display())
                .map_err(internal)?;
            info!(host_id = %host_id, ttl_sec = ttl, "enrollment token issued");
            let mut response = api::IssueEnrollmentTokenResponse::new();
            response.set_token(token);
            response.set_expires_at(chrono::Utc::now().timestamp() + ttl);
            Ok(Response::new(response))
        }
        .instrument(rpc_span("IssueEnrollmentToken"))
        .await
        .pipe(|r| self.done("IssueEnrollmentToken", started, r))
    }
}

/// What streaming tasks need of the API (owned, `'static`).
pub(crate) struct ApiRef {
    pub(crate) view: Arc<View>,
}

impl ApiRef {
    pub(crate) fn readable(
        &self,
        caller: &Caller,
        cache: &mut DecisionCache,
        authorizer: &Authorizer,
        host_id: &str,
    ) -> bool {
        caller.bootstrap
            || cache.allowed(
                authorizer,
                &caller.principal,
                &self.view.host_resource(host_id),
            )
    }

    pub(crate) fn allowed_to(
        &self,
        caller: &Caller,
        cache: &mut DecisionCache,
        authorizer: &Authorizer,
        action: &'static str,
        host_id: &str,
    ) -> bool {
        caller.bootstrap
            || cache.allowed_to(
                authorizer,
                &caller.principal,
                action,
                &self.view.host_resource(host_id),
            )
    }
}

pub(crate) trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}

impl<T> Pipe for T {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_through_the_api_message() {
        let mut preferences = Preferences {
            theme: "dark".to_string(),
            start_page: "view:v1".to_string(),
            density: "compact".to_string(),
            date_format: "iso".to_string(),
            masthead_hidden: vec!["approvals".to_string()],
            ..Preferences::default()
        };
        preferences.sidebar.hidden.push("/schedules".to_string());
        preferences.sidebar.order = vec!["/hosts".to_string(), "/".to_string()];
        preferences.sidebar.pinned.push(regencylib::model::Pinned {
            label: "Prod web".to_string(),
            path: "/hosts?q=web".to_string(),
        });
        preferences.columns.insert(
            "hosts".to_string(),
            vec!["id".to_string(), "label:env".to_string()],
        );
        preferences.tables.insert(
            "jobs".to_string(),
            regencylib::model::TablePrefs {
                page_size: 100,
                sort: "-finished".to_string(),
            },
        );
        preferences
            .default_views
            .insert("hosts".to_string(), "v2".to_string());
        preferences.map.display = "labels".to_string();
        preferences.map.label_keys = vec!["env".to_string()];
        preferences.map.hidden_badges = vec!["engine".to_string()];
        let mut message = preferences_message(&preferences);
        assert_eq!(preferences_of(message.as_view()), preferences);
        message.set_start_page("attention");
        let former = preferences_of(message.as_view());
        assert!(former.start_page.is_empty());
        assert!(former.validate().is_ok());
    }

    fn job(id: &str, state: &str) -> JobDoc {
        serde_json::from_value(json!({
            "type": "job", "job_id": id, "host_id": "h", "mode": "Apply",
            "origin": "o", "created_at": "2026-11-22T00:00:00Z",
            "state": state, "states": {},
        }))
        .unwrap()
    }

    #[test]
    fn job_queue_keeps_the_latest_update_in_first_place() {
        let mut queue = JobQueue::default();
        queue.push(job("a", "PENDING"));
        queue.push(job("b", "PENDING"));
        queue.push(job("a", "COMPLETED"));
        let a = queue.pop().unwrap();
        assert_eq!((a.job_id.as_str(), a.state), ("a", JobState::Completed));
        assert_eq!(queue.pop().unwrap().job_id, "b");
        assert!(queue.is_empty() && queue.pop().is_none());
    }
}
