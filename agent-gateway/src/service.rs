//! The `regent.v1.Reporting` service (D5, D6, D13).

use std::sync::Arc;
use std::time::{Duration, Instant};

use protobuf::Serialize as _;
use regencylib::amqp::PublisherLink;
use regencylib::messages::{
    Command, CommandBody, ORIGIN_REGOPS, encode_report, report_envelope, report_routing_key,
};
use regencylib::tokens::{KeyRing, verify_enrollment};
use regencylib::topology::{EX_COMMANDS, EX_OUTCOMES};
use regent_sdk::proto::grpc::reporting::reporting_server::Reporting;
use regent_sdk::proto::{
    EnrollRequest, EnrollResponse, RenewCertificateRequest, RenewCertificateResponse,
    ReportLiveRequest, ReportLiveResponse, ReportRunRequest, ReportRunResponse,
};
use regent_sdk::task::RegentTaskReport;
use tonic::{Request, Response, Status};
use tracing::{Instrument, debug, info, info_span, warn};

type Stream<T> = std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Result<T, Status>> + Send>>;

use crate::ca::BuiltInCa;
use crate::identity::{Identity, Trust, Verifiers};
use crate::trust::{Pin, TrustState};

pub struct ReportingService {
    pub verifiers: Verifiers,
    pub trust: Arc<TrustState>,
    pub ca: Option<Arc<BuiltInCa>>,
    pub enrollment_keys: Option<KeyRing>,
    pub trust_on_first_use: bool,
    /// D39: the `autosign_hosts` setting is honoured (security level 1 at
    /// most).
    pub autosign_allowed: bool,
    pub publisher: PublisherLink,
    pub publish_wait: Duration,
    pub live: regencylib::live::LiveLink,
    pub instance: String,
    pub reports: prometheus::IntCounterVec,
    /// D51: agents' desired states and their channels.
    pub fleet: Arc<crate::fleet::Fleet>,
    pub agents: Arc<crate::channel::Agents>,
}

impl ReportingService {
    /// Pin `identity` at first sight: trust on first use, or (D39) its
    /// host id matches the `autosign_hosts` setting.
    fn auto_approve(&self, identity: &Identity) -> bool {
        self.trust_on_first_use
            || (self.autosign_allowed && self.trust.autosigned(&identity.host_id))
    }

    async fn authenticate<T>(&self, request: &Request<T>) -> Result<Identity, Status> {
        let chain = request
            .peer_certs()
            .ok_or_else(|| Status::unauthenticated("a client certificate is required"))?;
        let identity = self
            .verifiers
            .identify(&chain)
            .map_err(Status::unauthenticated)?;
        if let Some(reason) = self.trust.revoked(&identity) {
            return Err(Status::permission_denied(reason));
        }
        if identity.trust == Trust::SelfSigned {
            match self.trust.pin(&identity) {
                Pin::Pinned => {}
                Pin::Mismatch => {
                    warn!(host_id = %identity.host_id, fingerprint = %identity.fingerprint, "certificate differs from the pinned one");
                    return Err(Status::permission_denied(
                        "this certificate differs from the one pinned for this host",
                    ));
                }
                Pin::Unpinned { announce } => {
                    if announce {
                        self.announce_pending(&identity).await?;
                    }
                    if self.auto_approve(&identity) {
                        self.trust.pin_locally(&identity);
                    } else {
                        return Err(Status::permission_denied(
                            "self-signed certificate awaiting approval in regency",
                        ));
                    }
                }
            }
        }
        Ok(identity)
    }

    /// `host.cert_pending` command (D13), deduplicated by its id.
    async fn announce_pending(&self, identity: &Identity) -> Result<(), Status> {
        let command = Command::new(
            format!("cert:{}:{}", identity.host_id, identity.fingerprint),
            "service:agent-gateway",
            CommandBody::HostCertPending {
                host_id: identity.host_id.clone(),
                fingerprint: identity.fingerprint.clone(),
                auto_approve: self.auto_approve(identity),
            },
        );
        let result = async {
            let publisher = self
                .publisher
                .wait(self.publish_wait)
                .await
                .ok_or("RabbitMQ unavailable")?;
            let bytes = command.to_bytes().map_err(|e| e.to_string())?;
            publisher
                .publish_json(EX_COMMANDS, command.routing_key(), &bytes)
                .await
                .map_err(|e| e.to_string())
        }
        .await;
        match result {
            Ok(()) => {
                info!(host_id = %identity.host_id, fingerprint = %identity.fingerprint, auto_approve = self.auto_approve(identity), "new self-signed certificate announced");
                Ok(())
            }
            Err(e) => {
                self.trust.unannounce(identity);
                Err(Status::unavailable(format!(
                    "cannot record the certificate: {e}"
                )))
            }
        }
    }

    async fn report(
        &self,
        request: Request<ReportRunRequest>,
    ) -> Result<Response<ReportRunResponse>, Status> {
        let identity = self.authenticate(&request).await?;
        tracing::Span::current().record("host_id", identity.host_id.as_str());
        let message = request.into_inner();
        if !message.has_report() {
            return Err(Status::invalid_argument("missing report"));
        }
        // re-serializing keeps the fields this version does not know (D6)
        let result_bytes = message
            .report()
            .to_owned()
            .serialize()
            .map_err(|e| Status::invalid_argument(format!("cannot serialize report: {e:?}")))?;
        let result = RegentTaskReport::from_proto_bytes(&result_bytes)
            .map_err(|e| Status::invalid_argument(format!("invalid result: {e}")))?;
        tracing::Span::current().record("job_id", result.idempotency_key());
        if result.host_id() != identity.host_id {
            // D5: check, never rewrite
            self.reports.with_label_values(&["host_mismatch"]).inc();
            warn!(
                reported_host_id = result.host_id(),
                "report for another host refused"
            );
            return Err(Status::invalid_argument(format!(
                "report is for host {} but the certificate identifies {}",
                result.host_id(),
                identity.host_id
            )));
        }
        let reporter_bytes = if message.has_reporter() {
            message
                .reporter()
                .to_owned()
                .serialize()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // D51: a task sent through the agent channel is recorded as a
        // runner records it; an agent's own pass carries its assignment
        let task = self
            .agents
            .task_header(&identity.host_id, result.idempotency_key());
        let reporter = message.has_reporter().then(|| message.reporter());
        let (created_at, origin) = match &task {
            Some(header) => (header.created_at, header.origin.clone()),
            None => (
                result.started_at(),
                regencylib::agent::origin_of_key(result.idempotency_key())
                    .unwrap_or(ORIGIN_REGOPS)
                    .to_string(),
            ),
        };
        let mut envelope = report_envelope(
            result_bytes,
            reporter_bytes,
            created_at,
            &origin,
            &format!("agent-gateway/{}", self.instance),
        );
        match (&task, reporter) {
            (Some(header), _) => regencylib::messages::set_checked(&mut envelope, header),
            (None, Some(reporter)) if !reporter.assignment().is_empty() => {
                envelope.set_assignment(reporter.assignment().to_string().as_str());
                envelope.set_state_revision(reporter.assignment_revision().to_string().as_str());
            }
            (None, _) if origin != ORIGIN_REGOPS => envelope.set_ad_hoc(true),
            (None, _) => {}
        }
        // D24: the pass's log, cropped to regency's setting
        if message.has_run_log() {
            match regencylib::live::crop_run_log(
                &message.run_log().to_owned(),
                self.trust.run_log_max_bytes(),
            ) {
                Ok(Some(bytes)) => envelope.set_run_log(bytes),
                Ok(None) => {}
                Err(e) => warn!(error = %e, "unreadable run log dropped"),
            }
        }
        let bytes = encode_report(&envelope).map_err(|e| Status::internal(e.to_string()))?;
        let publisher = self
            .publisher
            .wait(self.publish_wait)
            .await
            .ok_or_else(|| Status::unavailable("RabbitMQ unavailable, retry later"))?;
        publisher
            .publish(
                EX_OUTCOMES,
                report_routing_key(result.mode()),
                &bytes,
                lapin_properties(),
            )
            .await
            .map_err(|e| {
                self.reports.with_label_values(&["unavailable"]).inc();
                warn!(error = %e, "report publish failed");
                Status::unavailable(format!("cannot store the report now: {e}"))
            })?;
        self.reports.with_label_values(&["accepted"]).inc();
        info!(job = report_routing_key(result.mode()), "report accepted");
        Ok(Response::new(ReportRunResponse::new()))
    }

    /// D24: forward a pass's live updates to `regency.live` as they come.
    async fn live(
        &self,
        request: Request<tonic::Streaming<ReportLiveRequest>>,
    ) -> Result<Response<ReportLiveResponse>, Status> {
        let identity = self.authenticate(&request).await?;
        tracing::Span::current().record("host_id", identity.host_id.as_str());
        let mut stream = request.into_inner();
        let mut accepted = 0u64;
        while let Some(batch) = stream.message().await? {
            // D5: check, never rewrite
            if let Some(other) = batch
                .updates()
                .iter()
                .find(|update| update.host_id() != identity.host_id.as_str())
            {
                return Err(Status::invalid_argument(format!(
                    "live update for host {} but the certificate identifies {}",
                    other.host_id(),
                    identity.host_id
                )));
            }
            let count = batch.updates().len() as u64;
            if count == 0 {
                continue;
            }
            // re-serializing keeps the fields this version does not know (D6)
            let bytes = batch
                .serialize()
                .map_err(|e| Status::invalid_argument(format!("cannot serialize batch: {e:?}")))?;
            self.live.send(bytes);
            accepted += count;
        }
        tracing::debug!(accepted, "live view forwarded");
        let mut response = ReportLiveResponse::new();
        response.set_accepted(accepted);
        Ok(Response::new(response))
    }

    /// D51: the host's desired state, at once (unless it already has it),
    /// then at every change, until the host hangs up.
    async fn watch(
        &self,
        request: Request<regent_sdk::proto::WatchDesiredStateRequest>,
    ) -> Result<Response<Stream<regent_sdk::proto::DesiredStateUpdate>>, Status> {
        let identity = self.authenticate(&request).await?;
        tracing::Span::current().record("host_id", identity.host_id.as_str());
        let message = request.into_inner();
        let live = message
            .has_reporter()
            .then(|| {
                regencylib::model::AgentReport::from_reporter(
                    &message.reporter().to_owned(),
                    regent_sdk::engine::EngineKind::Embedded,
                    chrono::Utc::now(),
                )
            })
            .flatten()
            .map(|(mut report, _)| {
                // the engine is the stored one (D33), not a default
                report.engine = self
                    .fleet
                    .agent_engine(&identity.host_id)
                    .unwrap_or(report.engine);
                report
            });
        let mut last = message.effective_revision().to_string();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (fleet, trust, host_id) = (
            self.fleet.clone(),
            self.trust.clone(),
            identity.host_id.clone(),
        );
        info!(host_id = %host_id, "desired state watched");
        tokio::spawn(async move {
            let mut version = fleet.subscribe();
            let mut refused = String::new();
            loop {
                if fleet.loaded() {
                    match fleet.state_of(&host_id, live.as_ref(), trust.run_log_max_bytes()) {
                        Ok(update) if update.effective_revision != last => {
                            match update.to_proto() {
                                Ok(proto) => {
                                    if tx.send(Ok(proto)).await.is_err() {
                                        break;
                                    }
                                    debug!(host_id = %host_id, revision = %update.effective_revision, assignments = update.assignments.len(), "desired state sent");
                                    last = update.effective_revision;
                                }
                                Err(e) => {
                                    warn!(host_id = %host_id, error = %e, "cannot encode a desired state")
                                }
                            }
                            refused.clear();
                        }
                        Ok(_) => refused.clear(),
                        Err(reason) => {
                            // D29: the host keeps its last state until fixed
                            if reason != refused {
                                warn!(host_id = %host_id, reason, "no desired state sent: invalid assignments");
                                refused = reason;
                            }
                        }
                    }
                }
                tokio::select! {
                    _ = tx.closed() => break,
                    changed = version.changed() => if changed.is_err() { break },
                    // a pause may expire with nothing changing
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                }
                // many changes in a row (a sync): one update
                tokio::time::sleep(Duration::from_millis(500)).await;
                version.borrow_and_update();
            }
            debug!(host_id = %host_id, "desired state watch ended");
        });
        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }

    /// D51: the host's agent channel; the first message is its `Hello`.
    async fn open_channel(
        &self,
        request: Request<tonic::Streaming<regent_sdk::proto::AgentMessage>>,
    ) -> Result<Response<Stream<regent_sdk::proto::GatewayMessage>>, Status> {
        let identity = self.authenticate(&request).await?;
        tracing::Span::current().record("host_id", identity.host_id.as_str());
        let host_id = identity.host_id.clone();
        let mut incoming = request.into_inner();
        let first = tokio::time::timeout(Duration::from_secs(30), incoming.message())
            .await
            .map_err(|_| Status::deadline_exceeded("no Hello"))??;
        let hello = match first {
            Some(message) if message.has_hello() => message.hello().to_owned(),
            _ => {
                return Err(Status::invalid_argument(
                    "the first message must be a Hello",
                ));
            }
        };
        let channel = regencylib::model::AgentChannel {
            host_id: host_id.clone(),
            accepts_tasks: hello.accepts_tasks(),
            accepts_raw: hello.accepts_raw(),
            at: chrono::Utc::now(),
        };
        if self
            .fleet
            .channel(&host_id)
            .is_none_or(|known| !known.same_as(&channel))
        {
            self.announce_channel(&channel).await;
        }
        let (id, rx) = self.agents.connect(&host_id, &hello).await?;
        info!(host_id = %host_id, accepts_tasks = channel.accepts_tasks, accepts_raw = channel.accepts_raw, "agent channel open");
        let agents = self.agents.clone();
        tokio::spawn(
            async move {
                loop {
                    match incoming.message().await {
                        Ok(Some(message)) => agents.answer(&host_id, &message).await,
                        Ok(None) => break,
                        Err(e) => {
                            debug!(error = %e, "agent channel error");
                            break;
                        }
                    }
                }
                agents.disconnect(&host_id, id).await;
                info!(host_id = %host_id, "agent channel closed");
            }
            .in_current_span(),
        );
        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }

    /// `host.agent_channel` (D51), best effort: the next opening retries.
    async fn announce_channel(&self, channel: &regencylib::model::AgentChannel) {
        let command = Command::new(
            format!(
                "channel:{}:{}:{}",
                channel.host_id,
                u8::from(channel.accepts_tasks),
                u8::from(channel.accepts_raw)
            ),
            "service:agent-gateway",
            CommandBody::HostAgentChannel(channel.clone()),
        );
        let result = async {
            let publisher = self
                .publisher
                .wait(self.publish_wait)
                .await
                .ok_or("RabbitMQ unavailable")?;
            let bytes = command.to_bytes().map_err(|e| e.to_string())?;
            publisher
                .publish_json(EX_COMMANDS, command.routing_key(), &bytes)
                .await
                .map_err(|e| e.to_string())
        }
        .await;
        if let Err(e) = result {
            warn!(host_id = %channel.host_id, error = %e, "cannot record the agent channel");
        }
    }

    fn ca(&self) -> Result<(&BuiltInCa, &KeyRing), Status> {
        match (&self.ca, &self.enrollment_keys) {
            (Some(ca), Some(keys)) => Ok((ca, keys)),
            _ => Err(Status::failed_precondition(
                "the built-in CA is not enabled on this agent gateway",
            )),
        }
    }
}

fn lapin_properties() -> lapin::BasicProperties {
    lapin::BasicProperties::default().with_content_type("application/x-protobuf".into())
}

fn log_result<T>(rpc: &str, started: Instant, result: &Result<T, Status>) {
    let duration_ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(_) => tracing::debug!(rpc, duration_ms, "rpc ok"),
        Err(status) => {
            warn!(rpc, duration_ms, code = ?status.code(), error = status.message(), "rpc refused")
        }
    }
}

#[tonic::async_trait]
impl Reporting for ReportingService {
    type WatchDesiredStateStream = Stream<regent_sdk::proto::DesiredStateUpdate>;
    type ChannelStream = Stream<regent_sdk::proto::GatewayMessage>;

    async fn watch_desired_state(
        &self,
        request: Request<regent_sdk::proto::WatchDesiredStateRequest>,
    ) -> Result<Response<Self::WatchDesiredStateStream>, Status> {
        let started = Instant::now();
        let span = info_span!("watch_desired_state", rpc = "WatchDesiredState", peer = ?request.remote_addr(), host_id = tracing::field::Empty);
        let result = self.watch(request).instrument(span).await;
        log_result("WatchDesiredState", started, &result);
        result
    }

    async fn channel(
        &self,
        request: Request<tonic::Streaming<regent_sdk::proto::AgentMessage>>,
    ) -> Result<Response<Self::ChannelStream>, Status> {
        let started = Instant::now();
        let span = info_span!("channel", rpc = "Channel", peer = ?request.remote_addr(), host_id = tracing::field::Empty);
        let result = self.open_channel(request).instrument(span).await;
        log_result("Channel", started, &result);
        result
    }

    async fn report_run(
        &self,
        request: Request<ReportRunRequest>,
    ) -> Result<Response<ReportRunResponse>, Status> {
        let started = Instant::now();
        let span = info_span!("report_run", rpc = "ReportRun", peer = ?request.remote_addr(), host_id = tracing::field::Empty, job_id = tracing::field::Empty);
        async {
            let result = self.report(request).await;
            log_result("ReportRun", started, &result);
            result
        }
        .instrument(span)
        .await
    }

    async fn report_live(
        &self,
        request: Request<tonic::Streaming<ReportLiveRequest>>,
    ) -> Result<Response<ReportLiveResponse>, Status> {
        let started = Instant::now();
        let span = info_span!("report_live", rpc = "ReportLive", peer = ?request.remote_addr(), host_id = tracing::field::Empty);
        async {
            let result = self.live(request).await;
            log_result("ReportLive", started, &result);
            result
        }
        .instrument(span)
        .await
    }

    async fn enroll(
        &self,
        request: Request<EnrollRequest>,
    ) -> Result<Response<EnrollResponse>, Status> {
        let started = Instant::now();
        let span = info_span!("enroll", rpc = "Enroll", peer = ?request.remote_addr(), host_id = tracing::field::Empty);
        async {
            let result = async {
                let (ca, keys) = self.ca()?;
                let message = request.into_inner();
                let host_id = verify_enrollment(keys, &message.enrollment_token().to_string())
                    .map_err(|e| {
                        Status::unauthenticated(format!("enrollment token refused: {e}"))
                    })?;
                tracing::Span::current().record("host_id", host_id.as_str());
                let revoked = self.trust.revoked(&Identity {
                    host_id: host_id.clone(),
                    trust: Trust::BuiltInCa,
                    fingerprint: String::new(),
                    serial: String::new(),
                });
                if let Some(reason) = revoked {
                    return Err(Status::permission_denied(reason));
                }
                let chain = ca
                    .sign(message.csr_der(), &host_id)
                    .map_err(Status::invalid_argument)?;
                info!("host enrolled");
                let mut response = EnrollResponse::new();
                response.set_certificate_chain_pem(chain);
                Ok(Response::new(response))
            }
            .await;
            log_result("Enroll", started, &result);
            result
        }
        .instrument(span)
        .await
    }

    async fn renew_certificate(
        &self,
        request: Request<RenewCertificateRequest>,
    ) -> Result<Response<RenewCertificateResponse>, Status> {
        let started = Instant::now();
        let span = info_span!("renew_certificate", rpc = "RenewCertificate", peer = ?request.remote_addr(), host_id = tracing::field::Empty);
        async {
            let result = async {
                let (ca, _) = self.ca()?;
                let identity = self.authenticate(&request).await?;
                tracing::Span::current().record("host_id", identity.host_id.as_str());
                if identity.trust != Trust::BuiltInCa {
                    return Err(Status::permission_denied(
                        "only certificates of the built-in CA are renewed here",
                    ));
                }
                let chain = ca
                    .sign(request.get_ref().csr_der(), &identity.host_id)
                    .map_err(Status::invalid_argument)?;
                info!("certificate renewed");
                let mut response = RenewCertificateResponse::new();
                response.set_certificate_chain_pem(chain);
                Ok(Response::new(response))
            }
            .await;
            log_result("RenewCertificate", started, &result);
            result
        }
        .instrument(span)
        .await
    }
}
