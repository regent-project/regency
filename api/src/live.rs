//! Live view of running jobs (D24): every replica follows `regency.live` and
//! keeps, in memory, the recent updates of each job; `WatchLive` serves them
//! (buffered past, then as they come). Also converts regent-sdk `LiveUpdate`s
//! into the API's `LiveEntry` (for `GetRunLog` too).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regencylib::proto as api;
use regent_sdk::hosts::live::{AttributeVerdict, LiveEvent, LiveUpdate};
use regent_sdk::runbook::RunFrom;
use tokio::sync::broadcast;
use tracing::debug;

use crate::convert::mode_to;

/// A job unseen for this long leaves the memory.
const IDLE: Duration = Duration::from_secs(15 * 60);
/// At most this many jobs are kept (the least recently updated go first).
const MAX_JOBS: usize = 20_000;

/// Turns one run's `LiveUpdate`s into `LiveEntry`s, naming the attribute each
/// step belongs to (the SDK gives its name only when it starts).
#[derive(Default)]
pub struct Converter {
    names: HashMap<usize, String>,
    current: Option<usize>,
}

fn set_verdict(entry: &mut api::LiveEntry, verdict: &AttributeVerdict) {
    let (name, text, count) = match verdict {
        AttributeVerdict::Compliant => ("compliant", String::new(), 0),
        AttributeVerdict::NonCompliant { remediations } => {
            ("non_compliant", String::new(), *remediations as u64)
        }
        AttributeVerdict::NonCompliantFatal { details } => {
            ("non_compliant_fatal", details.clone(), 0)
        }
        AttributeVerdict::Failed { error } => ("failed", error.clone(), 0),
        _ => ("unknown", String::new(), 0),
    };
    entry.set_verdict(name);
    entry.set_text(text);
    entry.set_count(count);
}

impl Converter {
    pub fn entry(&mut self, update: &LiveUpdate) -> api::LiveEntry {
        let mut entry = api::LiveEntry::new();
        entry.set_job_id(update.run_id.as_str());
        entry.set_host_id(update.host_id.as_str());
        entry.set_mode(mode_to(update.mode));
        entry.set_seq(update.seq);
        entry.set_at(update.at.timestamp_millis());
        let mut index = self.current;
        let kind = match &update.event {
            LiveEvent::AttributeStarted { index: i, name } => {
                self.names.insert(*i, name.clone());
                self.current = Some(*i);
                index = Some(*i);
                "attribute_started"
            }
            LiveEvent::AttributeAssessed { index: i, verdict } => {
                index = Some(*i);
                set_verdict(&mut entry, verdict);
                "attribute_assessed"
            }
            LiveEvent::AttributeRechecked { index: i, verdict } => {
                index = Some(*i);
                set_verdict(&mut entry, verdict);
                "attribute_rechecked"
            }
            LiveEvent::RemediationLimitReached { index: i, limit } => {
                index = Some(*i);
                entry.set_text(serde_json::to_string(limit).unwrap_or_default());
                "remediation_limit_reached"
            }
            LiveEvent::RemediationStarted {
                index: i,
                remediation,
            } => {
                index = Some(*i);
                self.current = Some(*i);
                entry.set_text(serde_json::to_string(remediation).unwrap_or_default());
                "remediation_started"
            }
            LiveEvent::RemediationFinished {
                index: i,
                outcome: report,
            } => {
                index = Some(*i);
                entry.set_text(match report {
                    Some(report) => serde_json::to_string(report).unwrap_or_default(),
                    None => String::new(),
                });
                "remediation_finished"
            }
            LiveEvent::CommandStarted { exec_id, command } => {
                entry.set_exec_id(*exec_id);
                entry.set_text(command.as_str());
                "command_started"
            }
            LiveEvent::Output {
                exec_id,
                stream,
                line,
            } => {
                entry.set_exec_id(*exec_id);
                entry.set_stream(stream.as_str());
                entry.set_text(line.as_str());
                "output"
            }
            LiveEvent::CommandFinished {
                exec_id,
                return_code,
            } => {
                entry.set_exec_id(*exec_id);
                if let Some(code) = return_code {
                    entry.set_return_code(*code);
                }
                "command_finished"
            }
            // D33: engine-neutral steps (an Ansible task), in the same fields
            LiveEvent::StepStarted { index: i, name } => {
                self.names.insert(*i, name.clone());
                self.current = Some(*i);
                index = Some(*i);
                "step_started"
            }
            LiveEvent::StepFinished {
                index: i,
                status,
                change,
                outcome,
            } => {
                index = Some(*i);
                entry.set_verdict(status.as_str());
                let details = serde_json::json!({ "change": change, "outcome": outcome });
                if change.is_some() || outcome.is_some() {
                    entry.set_text(details.to_string());
                }
                "step_finished"
            }
            // D63: a runbook, remediating an attribute or on its own (D64)
            LiveEvent::RunbookStarted {
                attribute,
                runbook,
                from,
            } => {
                if attribute.is_some() {
                    index = *attribute;
                }
                entry.set_text(runbook.as_str());
                entry.set_verdict(match from {
                    RunFrom::Host => "host",
                    RunFrom::Runner => "runner",
                });
                "runbook_started"
            }
            LiveEvent::RunbookActionStarted { action, name } => {
                entry.set_count(*action as u64);
                entry.set_text(name.as_str());
                "runbook_action_started"
            }
            LiveEvent::RunbookActionFinished {
                action,
                exit_code,
                continued,
            } => {
                entry.set_count(*action as u64);
                if let Some(code) = exit_code {
                    entry.set_return_code(*code);
                }
                if *continued {
                    entry.set_verdict("continued");
                }
                "runbook_action_finished"
            }
            LiveEvent::RunbookFinished { exit_code } => {
                entry.set_return_code(*exit_code);
                "runbook_finished"
            }
            LiveEvent::Cancelled => "cancelled",
            LiveEvent::Dropped { updates } => {
                entry.set_count(*updates);
                "dropped"
            }
            _ => "unknown",
        };
        entry.set_kind(kind);
        match index {
            Some(i) => {
                entry.set_attribute_index(i as i64);
                entry.set_attribute(self.names.get(&i).cloned().unwrap_or_default());
            }
            None => entry.set_attribute_index(-1),
        }
        entry
    }
}

struct JobBuffer {
    host_id: String,
    entries: VecDeque<Arc<api::LiveEntry>>,
    /// Entries dropped from the front (per-job limit).
    trimmed: u64,
    last_seq: u64,
    /// `at` of the run's first update: a later first update is a new run of
    /// the same job (redelivered task), the same one is a replay.
    run_started_ms: i64,
    seen: Instant,
    converter: Converter,
}

/// What `WatchLive` follows.
#[derive(Clone, Debug)]
pub enum Target {
    Job(String),
    Host(String),
    /// D34: the jobs of a REPL session (`repl:{session}:` keys).
    Session(String),
}

impl Target {
    pub fn matches(&self, entry: &api::LiveEntry) -> bool {
        match self {
            Target::Job(id) => entry.job_id() == id.as_str(),
            // D34: a host's live view leaves REPL commands out
            Target::Host(id) => {
                entry.host_id() == id.as_str()
                    && !regencylib::repl::is_repl_job(&entry.job_id().to_string())
            }
            Target::Session(id) => entry
                .job_id()
                .to_string()
                .starts_with(&format!("repl:{id}:")),
        }
    }
}

/// The recent live updates of every job, from `regency.live`.
pub struct LiveHub {
    jobs: Mutex<HashMap<String, JobBuffer>>,
    per_job: usize,
    pub updates: broadcast::Sender<Arc<api::LiveEntry>>,
}

impl LiveHub {
    pub fn new(per_job: usize) -> Arc<Self> {
        let (updates, _) = broadcast::channel(8192);
        Arc::new(Self {
            jobs: Mutex::new(HashMap::new()),
            per_job: per_job.max(1),
            updates,
        })
    }

    /// One message of `regency.live`: a regent-sdk `ReportLiveRequest`, or
    /// D34 raw REPL output.
    pub fn ingest(&self, bytes: &[u8]) {
        let batch = match regencylib::live::decode_live(bytes) {
            Ok(regencylib::live::LiveBatch::Sdk(batch)) => batch,
            Ok(regencylib::live::LiveBatch::ReplOutput(batch)) => {
                return self.ingest_raw(&batch);
            }
            Err(e) => {
                debug!(error = %e, "unreadable live batch skipped");
                return;
            }
        };
        let mut jobs = self.jobs.lock().expect("live jobs");
        let now = Instant::now();
        for message in batch.updates() {
            let update = match LiveUpdate::from_proto(&message.to_owned()) {
                Ok(update) => update,
                Err(e) => {
                    // e.g. an event added by a newer regent-sdk
                    debug!(error = %e, "live update skipped");
                    continue;
                }
            };
            let job = jobs
                .entry(update.run_id.clone())
                .or_insert_with(|| JobBuffer {
                    host_id: update.host_id.clone(),
                    entries: VecDeque::new(),
                    trimmed: 0,
                    last_seq: 0,
                    run_started_ms: i64::MIN,
                    seen: now,
                    converter: Converter::default(),
                });
            // the stream is read again from the look-back on resubscription,
            // and a redelivered task runs again: keep each step once
            let dropped = matches!(update.event, LiveEvent::Dropped { .. });
            let at_ms = update.at.timestamp_millis();
            if !dropped && update.seq <= job.last_seq {
                if update.seq == 1 && at_ms > job.run_started_ms {
                    // a new run of the same job (redelivery): start over
                    job.entries.clear();
                    job.converter = Converter::default();
                } else {
                    continue;
                }
            }
            if !dropped {
                if update.seq == 1 {
                    job.run_started_ms = at_ms;
                }
                job.last_seq = update.seq;
            }
            job.seen = now;
            let entry = Arc::new(job.converter.entry(&update));
            job.entries.push_back(entry.clone());
            if job.entries.len() > self.per_job {
                job.entries.pop_front();
                job.trimmed += 1;
            }
            let _ = self.updates.send(entry);
        }
        if jobs.len() > MAX_JOBS {
            let mut by_age: Vec<(Instant, String)> = jobs
                .iter()
                .map(|(id, job)| (job.seen, id.clone()))
                .collect();
            by_age.sort();
            for (_, id) in by_age.into_iter().take(jobs.len() - MAX_JOBS) {
                jobs.remove(&id);
            }
        }
    }

    /// D34: raw output chunks, as `raw_output` entries (bytes untouched).
    fn ingest_raw(&self, batch: &regencylib::proto::ReplOutputBatch) {
        let mut jobs = self.jobs.lock().expect("live jobs");
        let now = Instant::now();
        for chunk in batch.chunks() {
            let job_id = chunk.job_id().to_string();
            let job = jobs.entry(job_id.clone()).or_insert_with(|| JobBuffer {
                host_id: chunk.host_id().to_string(),
                entries: VecDeque::new(),
                trimmed: 0,
                last_seq: 0,
                run_started_ms: i64::MIN,
                seen: now,
                converter: Converter::default(),
            });
            // read again after a resubscription: keep each chunk once
            if chunk.seq() <= job.last_seq {
                continue;
            }
            job.last_seq = chunk.seq();
            job.seen = now;
            let mut entry = api::LiveEntry::new();
            entry.set_job_id(job_id.as_str());
            entry.set_host_id(chunk.host_id());
            entry.set_mode(api::Mode::Apply);
            entry.set_seq(chunk.seq());
            entry.set_at(chunk.at_ms());
            entry.set_kind("raw_output");
            entry.set_attribute_index(-1);
            entry.set_data(chunk.data().to_vec());
            let entry = Arc::new(entry);
            job.entries.push_back(entry.clone());
            if job.entries.len() > self.per_job {
                job.entries.pop_front();
                job.trimmed += 1;
            }
            let _ = self.updates.send(entry);
        }
    }

    /// Forget jobs unseen for a while (called periodically).
    pub fn evict_idle(&self) {
        let now = Instant::now();
        self.jobs
            .lock()
            .expect("live jobs")
            .retain(|_, job| now.duration_since(job.seen) < IDLE);
    }

    /// Buffered entries of the target, in order per job, and how many were
    /// already trimmed.
    pub fn snapshot(&self, target: &Target) -> (Vec<Arc<api::LiveEntry>>, u64) {
        let jobs = self.jobs.lock().expect("live jobs");
        let mut selected: Vec<&JobBuffer> = match target {
            Target::Job(id) => jobs.get(id).into_iter().collect(),
            Target::Host(id) => jobs
                .iter()
                .filter(|(job_id, job)| {
                    &job.host_id == id && !regencylib::repl::is_repl_job(job_id)
                })
                .map(|(_, job)| job)
                .collect(),
            Target::Session(id) => {
                let prefix = format!("repl:{id}:");
                jobs.iter()
                    .filter(|(job_id, _)| job_id.starts_with(&prefix))
                    .map(|(_, job)| job)
                    .collect()
            }
        };
        selected.sort_by_key(|job| job.entries.front().map(|e| e.at()).unwrap_or_default());
        let trimmed = selected.iter().map(|job| job.trimmed).sum();
        let entries = selected
            .into_iter()
            .flat_map(|job| job.entries.iter().cloned())
            .collect();
        (entries, trimmed)
    }

    /// Host of a buffered job.
    pub fn host_of(&self, job_id: &str) -> Option<String> {
        self.jobs
            .lock()
            .expect("live jobs")
            .get(job_id)
            .map(|job| job.host_id.clone())
    }
}

pub fn run_log_info(summary: &regencylib::model::RunLogSummary) -> api::RunLogInfo {
    let mut info = api::RunLogInfo::new();
    info.set_updates(summary.updates);
    info.set_size_bytes(summary.size_bytes);
    info.set_limit_bytes(summary.limit_bytes);
    info.set_omitted_updates(summary.omitted_updates);
    info.set_dropped_updates(summary.dropped_updates);
    info
}

#[cfg(test)]
mod tests {
    use super::*;
    use regent_sdk::hosts::live::OutputStream;
    use regent_sdk::proto::ReportLiveRequest;
    use regent_sdk::task::Mode;

    fn update(job: &str, seq: u64, event: LiveEvent) -> LiveUpdate {
        LiveUpdate {
            run_id: job.into(),
            host_id: "web-01".into(),
            mode: Mode::Apply,
            seq,
            at: chrono::Utc::now(),
            event,
        }
    }

    fn batch(updates: &[LiveUpdate]) -> Vec<u8> {
        use protobuf::Serialize;
        let mut request = ReportLiveRequest::new();
        for u in updates {
            request.updates_mut().push(u.to_proto());
        }
        request.serialize().unwrap()
    }

    fn started(job: &str, seq: u64) -> LiveUpdate {
        update(
            job,
            seq,
            LiveEvent::AttributeStarted {
                index: 0,
                name: "nginx".into(),
            },
        )
    }

    fn output(job: &str, seq: u64) -> LiveUpdate {
        update(
            job,
            seq,
            LiveEvent::Output {
                exec_id: 1,
                stream: OutputStream::Stdout,
                line: format!("line {seq}"),
            },
        )
    }

    #[test]
    fn entries_name_their_attribute() {
        let mut converter = Converter::default();
        let first = converter.entry(&started("j", 1));
        assert_eq!(
            (first.kind().to_string(), first.attribute().to_string()),
            ("attribute_started".to_string(), "nginx".to_string())
        );
        let line = converter.entry(&output("j", 2));
        assert_eq!(
            (
                line.kind().to_string(),
                line.text().to_string(),
                line.stream().to_string()
            ),
            (
                "output".to_string(),
                "line 2".to_string(),
                "stdout".to_string()
            )
        );
        assert_eq!(
            (line.attribute_index(), line.attribute().to_string()),
            (0, "nginx".to_string())
        );
        let done = converter.entry(&update(
            "j",
            3,
            LiveEvent::CommandFinished {
                exec_id: 1,
                return_code: Some(2),
            },
        ));
        assert_eq!(done.return_code(), 2);
        assert!(done.has_return_code());
        let lost = converter.entry(&update(
            "j",
            4,
            LiveEvent::CommandFinished {
                exec_id: 2,
                return_code: None,
            },
        ));
        assert!(!lost.has_return_code());
    }

    #[test]
    fn steps_use_the_attribute_fields() {
        let mut converter = Converter::default();
        let started = converter.entry(&update(
            "j",
            1,
            LiveEvent::StepStarted {
                index: 3,
                name: "nginx : install".into(),
            },
        ));
        assert_eq!(started.kind(), "step_started");
        let finished = converter.entry(&update(
            "j",
            2,
            LiveEvent::StepFinished {
                index: 3,
                status: regent_sdk::engine::StepStatus::WouldChange,
                change: None,
                outcome: None,
            },
        ));
        assert_eq!(
            (
                finished.kind().to_string(),
                finished.verdict().to_string(),
                finished.attribute_index(),
                finished.attribute().to_string(),
                finished.text().to_string()
            ),
            (
                "step_finished".to_string(),
                "would_change".to_string(),
                3,
                "nginx : install".to_string(),
                String::new()
            )
        );
    }

    #[test]
    fn hub_keeps_each_step_once_and_bounds_jobs() {
        let hub = LiveHub::new(3);
        let mut rx = hub.updates.subscribe();
        let (first, second) = (started("j1", 1), output("j1", 2));
        hub.ingest(&batch(&[first.clone(), second.clone()]));
        // resubscription from the look-back: the same updates again
        hub.ingest(&batch(&[first, second, output("j1", 3)]));
        let (entries, trimmed) = hub.snapshot(&Target::Job("j1".into()));
        assert_eq!(
            entries.iter().map(|e| e.seq()).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(trimmed, 0);
        hub.ingest(&batch(&[output("j1", 4), output("j1", 5)]));
        let (entries, trimmed) = hub.snapshot(&Target::Host("web-01".into()));
        assert_eq!(
            entries.iter().map(|e| e.seq()).collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        assert_eq!(trimmed, 2);
        assert_eq!(hub.host_of("j1").as_deref(), Some("web-01"));
        let mut seen = 0;
        while rx.try_recv().is_ok() {
            seen += 1;
        }
        assert_eq!(seen, 5, "duplicates are not broadcast");
        assert!(hub.snapshot(&Target::Job("other".into())).0.is_empty());
    }

    #[test]
    fn a_redelivered_job_starts_over() {
        let hub = LiveHub::new(100);
        hub.ingest(&batch(&[
            started("j1", 1),
            output("j1", 2),
            output("j1", 3),
        ]));
        let mut again = started("j1", 1);
        again.at += chrono::Duration::seconds(5);
        hub.ingest(&batch(&[again]));
        let (entries, _) = hub.snapshot(&Target::Job("j1".into()));
        assert_eq!(entries.iter().map(|e| e.seq()).collect::<Vec<_>>(), vec![1]);
    }

    #[test]
    fn raw_output_is_kept_as_bytes_and_off_host_views() {
        use protobuf::Serialize as _;
        let hub = LiveHub::new(100);
        let job = "repl:s1:c1:web-01";
        let raw = |seq: u64, data: &[u8]| {
            let mut chunk = api::ReplOutputChunk::new();
            chunk.set_job_id(job);
            chunk.set_host_id("web-01");
            chunk.set_seq(seq);
            chunk.set_data(data.to_vec());
            let mut batch = api::ReplOutputBatch::new();
            batch.chunks_mut().push(chunk);
            batch.serialize().unwrap()
        };
        hub.ingest(&raw(1, b"\x1b[1mbold\xff"));
        hub.ingest(&raw(1, b"\x1b[1mbold\xff")); // replayed after a resubscription
        hub.ingest(&raw(2, b"\r\n"));
        let (entries, _) = hub.snapshot(&Target::Job(job.to_string()));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].kind(), "raw_output");
        assert_eq!(entries[0].data(), b"\x1b[1mbold\xff");
        // the session's view has them; another session's has not
        assert_eq!(hub.snapshot(&Target::Session("s1".to_string())).0.len(), 2);
        assert!(hub.snapshot(&Target::Session("s".to_string())).0.is_empty());
        // a host's live view leaves REPL commands out
        let (entries, _) = hub.snapshot(&Target::Host("web-01".to_string()));
        assert!(entries.is_empty());
        assert!(
            !Target::Host("web-01".to_string())
                .matches(&hub.snapshot(&Target::Job(job.to_string())).0[0])
        );
    }
}
