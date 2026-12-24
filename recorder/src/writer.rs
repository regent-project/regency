//! Recording reports and lifecycle events (D7, D8).

use std::collections::HashSet;
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use regencylib::couch::{Couch, CouchError};
use regencylib::messages::{DecodedRaw, DecodedReport, JobState, LifecycleEvent, TaskHeader};
use regencylib::model::{
    AgentReport, AuditEvent, DB_STATE, HostDoc, JobDoc, OUTCOME_ATTACHMENT, OUTPUT_ATTACHMENT,
    RAW_RESULT_ATTACHMENT, RUN_LOG_ATTACHMENT, ReportDoc, ReportRef, RunLogSummary, Stored,
    audit_db, audit_doc_id, host_doc_id, job_doc_id, jobs_db, month_of, outcomes_db, report_doc_id,
};
use regent_sdk::engine::EngineKind;
use regent_sdk::proto::runtime::Parse;
use tracing::{debug, info, warn};

/// Transient = worth retrying (CouchDB unreachable, 5xx, lost race).
pub fn is_transient(error: &CouchError) -> bool {
    match error {
        CouchError::Http(_) | CouchError::Conflict(_) => true,
        CouchError::Status { status, .. } => *status >= 500 || *status == 429 || *status == 408,
        CouchError::Json(_) | CouchError::Config(_) => false,
    }
}

/// D59: read-modify-write of `rollout:{id}` in the month's jobs database;
/// `change` answers the doc to write (`None`: nothing to write). Returns
/// whether something was written.
pub async fn update_rollout(
    couch: &Couch,
    month: &str,
    rollout_id: &str,
    change: impl Fn(
        Option<regencylib::rollout::RolloutDoc>,
    ) -> Result<Option<regencylib::rollout::RolloutDoc>, CouchError>,
) -> Result<bool, CouchError> {
    use regencylib::rollout::{RolloutDoc, rollout_doc_id};
    let db = jobs_db(month);
    let id = rollout_doc_id(rollout_id);
    loop {
        let stored = couch.get::<RolloutDoc>(&db, &id).await?;
        let rev = stored.as_ref().and_then(|s| s.rev.clone());
        let before = stored
            .as_ref()
            .map(|s| serde_json::to_value(&s.doc))
            .transpose()?;
        let Some(mut doc) = change(stored.map(|s| s.doc))? else {
            return Ok(false);
        };
        if before.as_ref() == Some(&serde_json::to_value(&doc)?) {
            return Ok(false);
        }
        doc.updated_at = Some(Utc::now());
        match couch
            .put(
                &db,
                &Stored {
                    rev,
                    ..Stored::new(id.clone(), doc)
                },
            )
            .await
        {
            Ok(_) => return Ok(true),
            Err(CouchError::Conflict(_)) => continue,
            Err(e) => return Err(e),
        }
    }
}

pub struct Writer {
    pub couch: Couch,
    known: Mutex<HashSet<String>>,
    pub written: prometheus::IntCounterVec,
}

impl Writer {
    pub fn new(couch: Couch, written: prometheus::IntCounterVec) -> Self {
        Self {
            couch,
            known: Mutex::new(HashSet::new()),
            written,
        }
    }

    /// Make sure the month's jobs, reports and audit databases exist
    /// (normally pre-created by the cleanup; created on demand otherwise).
    pub async fn ensure_month(&self, month: &str) -> Result<(), CouchError> {
        for db in [jobs_db(month), outcomes_db(month), audit_db(month)] {
            if self.known.lock().expect("known lock").contains(&db) {
                continue;
            }
            if regencylib::databases::ensure(&self.couch, &db).await? {
                info!(db, "database created");
            }
            self.known.lock().expect("known lock").insert(db);
        }
        Ok(())
    }

    /// Forget a dropped database (retention).
    pub fn forget(&self, db: &str) {
        self.known.lock().expect("known lock").remove(db);
    }

    /// D37: an audit entry, created once (a redelivery finds it there).
    pub async fn audit(&self, event: &AuditEvent) -> Result<(), CouchError> {
        let month = event.month();
        self.ensure_month(&month).await?;
        let doc = Stored::new(audit_doc_id(&event.id), event);
        match self.couch.put(&audit_db(&month), &doc).await {
            Ok(_) => Ok(()),
            Err(e) if e.is_conflict() => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Report → `report:` (created once), `job:` and `host:` (merged).
    pub async fn report(&self, decoded: &DecodedReport) -> Result<(), CouchError> {
        let month = month_of(decoded.created_at);
        self.ensure_month(&month).await?;
        let key = decoded.result.idempotency_key();
        let id = report_doc_id(key);
        let db = outcomes_db(&month);
        let mut fresh = ReportDoc::from_result(
            &decoded.result,
            decoded.created_at,
            &decoded.origin,
            &decoded.publisher,
        );
        fresh.state_revision = decoded.state_revision.clone();
        fresh.ad_hoc = decoded.ad_hoc;
        fresh.assignment = decoded.assignment.clone();
        fresh.repl = decoded.repl.clone();
        // D64: from the task header, else (a header another gateway replica
        // held) from the runbook task's status
        fresh.runbook = decoded.runbook.clone().or_else(|| {
            decoded
                .result
                .host_status()
                .and_then(|status| status.runbook())
                .map(|report| report.runbook.clone())
        });
        fresh.runbooks = decoded.runbooks.clone();
        let mut attachments: Vec<(&str, &str, &[u8])> = vec![(
            OUTCOME_ATTACHMENT,
            "application/x-protobuf",
            &decoded.result_bytes,
        )];
        // D24: the run's log, as its producer cropped it
        if let Some(bytes) = &decoded.run_log_bytes {
            match regent_sdk::hosts::live::RunLog::from_proto_bytes(bytes) {
                Ok(log) => {
                    fresh.run_log = Some(RunLogSummary::of(&log));
                    attachments.push((RUN_LOG_ATTACHMENT, "application/x-protobuf", bytes));
                }
                Err(e) => warn!(error = %e, "unreadable run log, report kept without it"),
            }
        }
        let doc = match self
            .couch
            .create_with_attachments(&db, &Stored::new(&id, fresh.clone()), &attachments)
            .await
        {
            Ok(_) => {
                self.written.with_label_values(&["report"]).inc();
                fresh
            }
            // 409: already recorded, the first report wins (D4)
            Err(CouchError::Conflict(_)) => {
                self.written.with_label_values(&["report_duplicate"]).inc();
                debug!("duplicate report, keeping the first one");
                match self.couch.get::<ReportDoc>(&db, &id).await? {
                    Some(stored) => stored.doc,
                    None => return Err(CouchError::Conflict(id)),
                }
            }
            Err(e) => return Err(e),
        };
        let reference = ReportRef {
            id: id.clone(),
            month: month.clone(),
            finished_at: doc.finished_at,
            cleared: false,
        };
        let job = JobDoc::from_report_doc(&doc, reference.clone());
        self.couch
            .merge_upsert(&jobs_db(&month), &job_doc_id(key), &job, JobDoc::merge)
            .await?;
        // D34: a REPL command never touches the host's document
        if doc.repl.is_some() {
            return Ok(());
        }
        // an ad hoc attribute is history only (D23): it proves the host
        // exists, never sets its state
        let mut host = if doc.ad_hoc {
            HostDoc::empty(&doc.host_id, doc.finished_at)
        } else {
            HostDoc::from_report_doc(&doc, reference)
        };
        // D28: what an agent-based host's agent says about itself
        if !doc.ad_hoc && !decoded.reporter_bytes.is_empty() {
            let engine = doc
                .engine
                .as_ref()
                .map_or(EngineKind::Embedded, |info| info.kind);
            match regent_sdk::proto::ReporterInfo::parse(&decoded.reporter_bytes) {
                Ok(reporter) => {
                    if let Some((report, dropped)) =
                        AgentReport::from_reporter(&reporter, engine, doc.finished_at)
                    {
                        if !dropped.is_empty() {
                            warn!(host_id = %doc.host_id, ?dropped, "agent labels with invalid keys dropped (D26)");
                        }
                        host.agent = Some(report);
                    }
                }
                Err(e) => warn!(error = ?e, "unreadable reporter info, ignored"),
            }
        }
        self.couch
            .merge_upsert(DB_STATE, &host_doc_id(&doc.host_id), &host, HostDoc::merge)
            .await?;
        if !doc.ad_hoc {
            self.compliance_day(&doc).await?;
        }
        Ok(())
    }

    /// D49: the check, in the history kept beyond `retention_months`.
    async fn compliance_day(&self, doc: &ReportDoc) -> Result<(), CouchError> {
        use regencylib::evidence::{Check, ComplianceDay, compliance_db, month_of_day};
        let day = ComplianceDay::new(
            &doc.host_id,
            doc.assignment.as_deref().unwrap_or_default(),
            doc.state_revision.clone(),
            Check {
                job_id: doc.job_id.clone(),
                at: doc.finished_at,
                mode: doc.mode,
                compliance: doc.state.compliance.clone(),
                items: u32::try_from(doc.state.items.len()).unwrap_or(u32::MAX),
            },
        );
        let db = compliance_db(&month_of_day(&day.day));
        self.ensure_db(&db).await?;
        self.couch
            .merge_upsert(&db, &day.doc_id(), &day, ComplianceDay::merge)
            .await?;
        Ok(())
    }

    async fn ensure_db(&self, db: &str) -> Result<(), CouchError> {
        if self.known.lock().expect("known lock").contains(db) {
            return Ok(());
        }
        if regencylib::databases::ensure(&self.couch, db).await? {
            info!(db, "database created");
        }
        self.known
            .lock()
            .expect("known lock")
            .insert(db.to_string());
        Ok(())
    }

    /// D34: a raw REPL command → `report:` (output bytes as attachment
    /// `output.bin`, created once) and `job:`; never the host's document.
    pub async fn raw_report(&self, raw: &DecodedRaw) -> Result<(), CouchError> {
        let month = month_of(raw.created_at);
        self.ensure_month(&month).await?;
        let id = report_doc_id(&raw.job_id);
        let db = outcomes_db(&month);
        let fresh = ReportDoc::from_raw(raw);
        let mut attachments: Vec<(&str, &str, &[u8])> = vec![(
            RAW_RESULT_ATTACHMENT,
            "application/x-protobuf",
            &raw.result_bytes,
        )];
        if !raw.output.is_empty() {
            attachments.push((OUTPUT_ATTACHMENT, "application/octet-stream", &raw.output));
        }
        let doc = match self
            .couch
            .create_with_attachments(&db, &Stored::new(&id, fresh.clone()), &attachments)
            .await
        {
            Ok(_) => {
                self.written.with_label_values(&["report"]).inc();
                fresh
            }
            Err(CouchError::Conflict(_)) => {
                self.written.with_label_values(&["report_duplicate"]).inc();
                debug!("duplicate report, keeping the first one");
                match self.couch.get::<ReportDoc>(&db, &id).await? {
                    Some(stored) => stored.doc,
                    None => return Err(CouchError::Conflict(id)),
                }
            }
            Err(e) => return Err(e),
        };
        let reference = ReportRef {
            id,
            month: month.clone(),
            finished_at: doc.finished_at,
            cleared: false,
        };
        let job = JobDoc::from_report_doc(&doc, reference);
        self.couch
            .merge_upsert(
                &jobs_db(&month),
                &job_doc_id(&raw.job_id),
                &job,
                JobDoc::merge,
            )
            .await?;
        Ok(())
    }

    /// Instance status (D21) → `instance:` doc in `regency_state`, newest wins.
    pub async fn instance_status(
        &self,
        status: &regencylib::central::InstanceStatus,
    ) -> Result<(), CouchError> {
        use regencylib::central::{INSTANCE_DOC_TYPE, InstanceDoc, instance_doc_id};
        let doc = InstanceDoc {
            kind: INSTANCE_DOC_TYPE.to_string(),
            status: status.clone(),
        };
        self.couch
            .merge_upsert(
                DB_STATE,
                &instance_doc_id(&status.service, &status.instance),
                &doc,
                |a: &InstanceDoc, b: &InstanceDoc| {
                    if b.status.at > a.status.at {
                        b.clone()
                    } else {
                        a.clone()
                    }
                },
            )
            .await?;
        self.written.with_label_values(&["instance"]).inc();
        Ok(())
    }

    /// D59: a rollout event → merged `rollout:` doc (an event before its
    /// rollout's start is retried).
    pub async fn rollout(
        &self,
        event: &regencylib::rollout::RolloutEvent,
    ) -> Result<(), CouchError> {
        use regencylib::rollout::RolloutEvent;
        let month = month_of(event.created_at());
        self.ensure_month(&month).await?;
        let written = update_rollout(&self.couch, &month, event.rollout_id(), |stored| {
            match (stored, event) {
                (None, RolloutEvent::Started(doc)) => Ok(Some((**doc).clone())),
                (None, _) => Err(CouchError::Conflict(format!(
                    "rollout {} not started yet",
                    event.rollout_id()
                ))),
                (Some(mut doc), _) => {
                    doc.apply(event);
                    Ok(Some(doc))
                }
            }
        })
        .await?;
        if written {
            self.written.with_label_values(&["rollout"]).inc();
        }
        Ok(())
    }

    /// Lifecycle event → merged `job:` doc.
    pub async fn lifecycle(&self, event: &LifecycleEvent) -> Result<(), CouchError> {
        let month = month_of(event.created_at);
        self.ensure_month(&month).await?;
        let job = JobDoc::from_event(event);
        self.couch
            .merge_upsert(
                &jobs_db(&month),
                &job_doc_id(&event.job_id),
                &job,
                JobDoc::merge,
            )
            .await?;
        self.written.with_label_values(&["lifecycle"]).inc();
        Ok(())
    }

    /// Dead-lettered task (D7): `EXPIRED` (TTL) or `FAILED` (delivery limit or
    /// other).
    pub async fn dead_task(
        &self,
        envelope: &TaskHeader,
        reason: &str,
        at: DateTime<Utc>,
    ) -> Result<(), CouchError> {
        let state = if reason == "expired" {
            JobState::Expired
        } else {
            JobState::Failed
        };
        let mut event = LifecycleEvent::for_task(envelope, state)
            .with_details(format!("dead-lettered: {reason}"));
        event.at = at;
        self.lifecycle(&event).await
    }
}
