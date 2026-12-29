//! D49: the compliance evidence export and the trends, read from the
//! compliance history recorder keeps (`regency_compliance_YYYYMM`).

use std::collections::HashMap;

use chrono::{Duration, NaiveDate, Utc};
use regencylib::evidence::{
    AuditLine, ComplianceDay, Evidence, Exception, Period, Summarizer, compliance_db, daily,
    failing_on,
};
use regencylib::model::{
    AuditEvent, AuditOutcome, DB_SETTINGS, SETTINGS_DOC_ID, SettingsDoc, audit_db,
};
use regencylib::policy::{DecisionCache, Resource};
use regencylib::proto as api;
use serde_json::{Value, json};
use tonic::Status;

use crate::api::{Api, ApiRef, internal};
use crate::auth::Caller;
use crate::convert::{mode_to, selector_checked};

/// Longest period of one export or trend.
const MAX_DAYS: i64 = 400;
/// Day documents read by one export at most.
const MAX_DAY_DOCS: usize = 2_000_000;
/// Audit entries listed by one export at most.
const MAX_AUDIT: usize = 50_000;
const BATCH: usize = 2_000;
/// Failing pairs listed for one day at most.
const MAX_FAILING: usize = 500;

fn date(text: &str, what: &str) -> Result<NaiveDate, Status> {
    NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
        .map_err(|_| Status::invalid_argument(format!("{what}: a date YYYY-MM-DD")))
}

impl Api {
    pub(crate) async fn export_evidence_for(
        &self,
        caller: &Caller,
        request: &api::ExportEvidenceRequest,
    ) -> Result<api::ExportEvidenceResponse, Status> {
        self.allow(caller, "evidence.export", &Resource::Settings)?;
        let period = Period {
            from: date(&request.from().to_string(), "from")?,
            to: date(&request.to().to_string(), "to")?,
        };
        if period.to < period.from {
            return Err(Status::invalid_argument("from is after to"));
        }
        if period.days() > MAX_DAYS {
            return Err(Status::invalid_argument(format!(
                "a period of at most {MAX_DAYS} days"
            )));
        }
        let html = match request.format().to_string().as_str() {
            "" | "csv" => false,
            "html" => true,
            other => {
                return Err(Status::invalid_argument(format!(
                    "format {other:?}: csv or html"
                )));
            }
        };
        let selector = selector_checked(request.selector())?;
        let scope = if selector.is_empty() {
            "every host".to_string()
        } else {
            let text = request.selector();
            let mut parts = Vec::new();
            if !text.hosts().is_empty() {
                parts.push(format!(
                    "hosts {}",
                    text.hosts()
                        .iter()
                        .map(|h| h.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if !text.assignments().is_empty() {
                parts.push(format!(
                    "assignments {}",
                    text.assignments()
                        .iter()
                        .map(|a| a.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if !text.selector().is_empty() {
                parts.push(format!("selector {}", text.selector()));
            }
            parts.join("; ")
        };
        let selected = self.view.selected(&selector);
        let authorizer = self.view.authorizer();
        let mut readable: HashMap<String, bool> = HashMap::new();
        let mut may_read = |host: &str| -> bool {
            if caller.bootstrap {
                return true;
            }
            *readable.entry(host.to_string()).or_insert_with(|| {
                authorizer.is_authorized(&caller.principal, "read", &self.host_resource(host))
            })
        };
        let in_scope = |host: &str| selected.as_ref().is_none_or(|s| s.contains(host));
        let only_assignments: Vec<String> = request
            .selector()
            .assignments()
            .iter()
            .map(|a| a.to_string())
            .collect();

        let mut summarizer = Summarizer::new(period);
        let mut read = 0usize;
        let mut partial = false;
        let first = format!("day:{}", period.from - Duration::days(31));
        let last = format!("day:{}\u{fff0}", period.to);
        'months: for month in period.months() {
            let db = compliance_db(&month);
            let mut start = first.clone();
            loop {
                let docs = self
                    .view
                    .couch
                    .all_docs_range::<ComplianceDay>(&db, &start, &last, false, BATCH + 1)
                    .await
                    .map_err(internal)?;
                let full = docs.len() > BATCH;
                for stored in docs.into_iter().take(BATCH) {
                    read += 1;
                    start = format!("{}\u{0}", stored.id);
                    let day = stored.doc;
                    if !in_scope(&day.host_id)
                        || (!only_assignments.is_empty()
                            && !only_assignments.contains(&day.assignment))
                        || !may_read(&day.host_id)
                    {
                        continue;
                    }
                    summarizer.add(&day);
                    if read >= MAX_DAY_DOCS {
                        partial = true;
                        break 'months;
                    }
                }
                if !full {
                    break;
                }
            }
        }
        let pairs = summarizer.finish();

        let mut exceptions = Vec::new();
        for def in self.view.assignments().iter() {
            for waiver in &def.exclude {
                exceptions.push(Exception {
                    kind: "rule".into(),
                    target: def.reference(),
                    detail: format!("{} (current)", waiver.rule),
                    reason: waiver.reason.clone(),
                });
            }
        }
        for pause in self.view.pauses() {
            if in_scope(&pause.host_id) && may_read(&pause.host_id) {
                exceptions.push(Exception {
                    kind: "pause".into(),
                    target: pause.host_id.clone(),
                    detail: format!(
                        "Apply paused by {} since {}{} (current)",
                        pause.by,
                        pause.since.format("%Y-%m-%d %H:%M"),
                        pause
                            .until
                            .map(|u| format!(" until {}", u.format("%Y-%m-%d %H:%M")))
                            .unwrap_or_default()
                    ),
                    reason: pause.reason.clone(),
                });
            }
        }

        let audit_allowed = caller.bootstrap
            || authorizer.is_authorized(&caller.principal, "audit.read", &Resource::Settings);
        let mut audit = Vec::new();
        if audit_allowed {
            let ms = |day: NaiveDate| {
                day.and_hms_opt(0, 0, 0)
                    .map(|t| t.and_utc().timestamp_millis())
                    .unwrap_or_default()
            };
            let (from_ms, to_ms) = (ms(period.from), ms(period.to + Duration::days(1)));
            let end = format!("audit:{to_ms:013}");
            'audit: for month in period.months().into_iter().skip(1) {
                let db = audit_db(&month);
                let mut start = format!("audit:{from_ms:013}");
                loop {
                    let docs = self
                        .view
                        .couch
                        .all_docs_range::<AuditEvent>(&db, &start, &end, false, BATCH + 1)
                        .await
                        .map_err(internal)?;
                    let full = docs.len() > BATCH;
                    for stored in docs.into_iter().take(BATCH) {
                        start = format!("{}\u{0}", stored.id);
                        let event = stored.doc;
                        if event.outcome != AuditOutcome::Ok || event.command_id.is_empty() {
                            continue;
                        }
                        audit.push(AuditLine {
                            at: event.at,
                            principal: event.principal,
                            action: event.action,
                            target: event.target,
                            outcome: "ok".into(),
                            ticket: event.ticket,
                        });
                        if audit.len() >= MAX_AUDIT {
                            partial = true;
                            break 'audit;
                        }
                    }
                    if !full {
                        break;
                    }
                }
            }
        }

        let settings = self
            .view
            .couch
            .get::<SettingsDoc>(DB_SETTINGS, SETTINGS_DOC_ID)
            .await
            .map_err(internal)?
            .map(|stored| stored.doc)
            .unwrap_or_default();
        let mut notes = vec![
            format!(
                "Compliance history is kept {} months, the audit log {} months: older data is gone.",
                settings.compliance_history_months().unwrap_or_default(),
                settings.audit_retention_months().unwrap_or_default()
            ),
            "Days compliant: a day counts with the state of the last check up to its end (checks carry over to the next days); cancelled checks say nothing.".to_string(),
            "Exceptions are those in force when the export was made.".to_string(),
        ];
        if !audit_allowed {
            notes.push(
                "Who changed what is left out: reading the audit log needs the audit.read action."
                    .to_string(),
            );
        }
        if partial {
            notes.push(format!(
                "Partial: a read limit was reached ({MAX_DAY_DOCS} day records or {MAX_AUDIT} audit entries); narrow the period or the hosts."
            ));
        }
        let evidence = Evidence {
            period,
            scope: &scope,
            generated_at: Utc::now(),
            generated_by: &caller.principal.name,
            pairs: &pairs,
            exceptions: &exceptions,
            audit: &audit,
            notes: &notes,
        };
        let mut response = api::ExportEvidenceResponse::new();
        let stem = format!("regency-compliance-{}-{}", period.from, period.to);
        if html {
            response.set_content(evidence.html());
            response.set_content_type("text/html; charset=utf-8");
            response.set_filename(format!("{stem}.html"));
        } else {
            response.set_content(evidence.csv());
            response.set_content_type("text/csv; charset=utf-8");
            response.set_filename(format!("{stem}.csv"));
        }
        response.set_partial(partial);
        response.set_pairs(u32::try_from(pairs.len()).unwrap_or(u32::MAX));
        Ok(response)
    }

    pub(crate) async fn compliance_history_for(
        &self,
        caller: &Caller,
        request: &api::GetComplianceHistoryRequest,
    ) -> Result<api::GetComplianceHistoryResponse, Status> {
        let (host, assignment) = (
            request.host_id().to_string(),
            request.assignment().to_string(),
        );
        let (view, key) = match (host.is_empty(), assignment.is_empty()) {
            (false, true) => {
                self.allow(caller, "read", &self.host_resource(&host))?;
                ("by_host", host)
            }
            (true, false) => {
                self.allow(caller, "read", &Resource::Assignment(assignment.clone()))?;
                ("by_assignment", assignment)
            }
            _ => return Err(Status::invalid_argument("one of host_id, assignment")),
        };
        let days = match request.days() {
            0 => 30,
            n => i64::from(n).min(MAX_DAYS),
        };
        let today = Utc::now().date_naive();
        let period = Period {
            from: today - Duration::days(days - 1),
            to: today,
        };
        let failing_day = match request.failing_on().to_string().as_str() {
            "" => None,
            text => {
                let day = date(text, "failing_on")?;
                if day < period.from || day > period.to {
                    return Err(Status::invalid_argument("failing_on is out of the period"));
                }
                Some(day)
            }
        };
        let mut docs = Vec::new();
        for month in period.months() {
            let rows = self
                .view
                .couch
                .view::<Value, Value>(
                    &compliance_db(&month),
                    "regency",
                    view,
                    &[
                        ("include_docs", json!(true)),
                        (
                            "startkey",
                            json!([key, (period.from - Duration::days(31)).to_string()]),
                        ),
                        ("endkey", json!([key, period.to.to_string()])),
                    ],
                )
                .await
                .map_err(internal)?;
            docs.extend(
                rows.into_iter()
                    .filter_map(|row| serde_json::from_value::<ComplianceDay>(row.doc?).ok()),
            );
        }
        let mut response = api::GetComplianceHistoryResponse::new();
        for (offset, count) in daily(&docs, period).into_iter().enumerate() {
            let mut day = api::ComplianceDayCount::new();
            day.set_day((period.from + Duration::days(offset as i64)).to_string());
            day.set_good(count.good);
            day.set_bad(count.bad);
            response.days_mut().push(day);
        }
        if let Some(day) = failing_day {
            let reader = ApiRef {
                view: self.view.clone(),
            };
            let authorizer = self.view.authorizer();
            let mut cache = DecisionCache::default();
            let mut total = 0;
            for (doc, check) in failing_on(&docs, day) {
                if !reader.readable(caller, &mut cache, &authorizer, &doc.host_id) {
                    continue;
                }
                total += 1;
                if total as usize > MAX_FAILING {
                    continue;
                }
                let mut failure = api::ComplianceFailure::new();
                failure.set_host_id(doc.host_id.as_str());
                failure.set_assignment(doc.assignment.as_str());
                failure.set_job_id(check.job_id.as_str());
                failure.set_mode(mode_to(check.mode));
                failure.set_checked_at(check.at.timestamp_millis());
                failure.set_compliance(check.compliance.as_str());
                response.failing_mut().push(failure);
            }
            response.set_failing_total(total);
        }
        Ok(response)
    }
}
