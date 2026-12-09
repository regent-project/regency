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
use tracing::{Instrument, info, info_span, warn};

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
        let mut envelope = report_envelope(
            result_bytes,
            reporter_bytes,
            result.started_at(),
            ORIGIN_REGOPS,
            &format!("agent-gateway/{}", self.instance),
        );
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
