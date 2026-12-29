//! D49: compliance history kept beyond `retention_months`, and the evidence
//! export built from it.
//!
//! recorder keeps, per (host, assignment, UTC day), the checks of that day
//! (`day:{YYYY-MM-DD}:{host}:{assignment}` in `regency_compliance_YYYYMM`),
//! dropped after `compliance_history_months`. A day's checks are merged by
//! job id, so a redelivered report changes nothing.

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use regent_sdk::task::Mode;
use serde::{Deserialize, Serialize};

pub use crate::model::COMPLIANCE_PREFIX;

/// Settings key: months of compliance history kept (D49).
pub const HISTORY_MONTHS_KEY: &str = "compliance_history_months";
pub const DEFAULT_HISTORY_MONTHS: i64 = 25;
/// Checks kept per day document (the newest).
pub const MAX_CHECKS: usize = 500;

pub fn compliance_db(month: &str) -> String {
    format!("{COMPLIANCE_PREFIX}{month}")
}

pub fn day_of(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d").to_string()
}

pub fn month_of_day(day: &str) -> String {
    day.get(..7).unwrap_or_default().replace('-', "")
}

pub fn day_doc_id(day: &str, host_id: &str, assignment: &str) -> String {
    format!("day:{day}:{host_id}:{assignment}")
}

/// One finished check of a host against an assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub job_id: String,
    pub at: DateTime<Utc>,
    pub mode: Mode,
    /// As `HostState::compliance`.
    pub compliance: String,
    /// Remediations still needed (Assess) or made (Apply).
    #[serde(default)]
    pub items: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceDay {
    #[serde(rename = "type")]
    pub kind: String,
    pub day: String,
    pub host_id: String,
    /// `{source}/{name}`; empty for a check of the whole effective state
    /// (before D30).
    pub assignment: String,
    /// Revision of the newest check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Oldest first.
    pub checks: Vec<Check>,
}

impl ComplianceDay {
    pub fn new(host_id: &str, assignment: &str, revision: Option<String>, check: Check) -> Self {
        Self {
            kind: "compliance_day".to_string(),
            day: day_of(check.at),
            host_id: host_id.to_string(),
            assignment: assignment.to_string(),
            revision,
            checks: vec![check],
        }
    }

    pub fn doc_id(&self) -> String {
        day_doc_id(&self.day, &self.host_id, &self.assignment)
    }

    /// Union of the checks by job id (commutative, idempotent); the newest
    /// check's revision.
    pub fn merge(&self, other: &Self) -> Self {
        let mut by_job: BTreeMap<&str, &Check> = BTreeMap::new();
        for check in self.checks.iter().chain(&other.checks) {
            by_job.entry(check.job_id.as_str()).or_insert(check);
        }
        let mut checks: Vec<Check> = by_job.into_values().cloned().collect();
        checks.sort_by(|a, b| (a.at, &a.job_id).cmp(&(b.at, &b.job_id)));
        if checks.len() > MAX_CHECKS {
            checks.drain(..checks.len() - MAX_CHECKS);
        }
        let newest = |day: &Self| day.checks.iter().map(|c| c.at).max();
        let revision = if newest(other) > newest(self) {
            other.revision.clone().or_else(|| self.revision.clone())
        } else {
            self.revision.clone().or_else(|| other.revision.clone())
        };
        Self {
            kind: self.kind.clone(),
            day: self.day.clone(),
            host_id: self.host_id.clone(),
            assignment: self.assignment.clone(),
            revision,
            checks,
        }
    }
}

/// Whether a check says the host matched its state (`Some(true)`), did not
/// (`Some(false)`), or says nothing about it (cancelled, unknown).
pub fn verdict(compliance: &str) -> Option<bool> {
    match compliance {
        "compliant" | "remediated" => Some(true),
        "non_compliant" | "failed" | "error" | "partially_assessed" => Some(false),
        _ => None,
    }
}

/// The period of an export, UTC days included at both ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

impl Period {
    pub fn days(&self) -> i64 {
        (self.to - self.from).num_days() + 1
    }

    /// Months (`YYYYMM`) of the period, plus the one before it (states
    /// carried into its first days).
    pub fn months(&self) -> Vec<String> {
        let mut months = Vec::new();
        let mut day = self.from - Duration::days(31);
        while day <= self.to {
            let month = format!("{:04}{:02}", day.year(), day.month());
            if months.last() != Some(&month) {
                months.push(month);
            }
            day = NaiveDate::from_ymd_opt(day.year(), day.month(), 1).unwrap_or(day)
                + Duration::days(32);
            day = NaiveDate::from_ymd_opt(day.year(), day.month(), 1).unwrap_or(day);
        }
        months
    }
}

/// One stretch during which a host did not match an assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    pub since: DateTime<Utc>,
    /// The first check matching again; `None` while still failing.
    pub until: Option<DateTime<Utc>>,
}

/// What the export says about one (host, assignment) over the period.
#[derive(Debug, Clone, PartialEq)]
pub struct PairSummary {
    pub host_id: String,
    pub assignment: String,
    pub checks: usize,
    /// Days whose end state is known (a check that day or before).
    pub days_known: i64,
    pub days_compliant: i64,
    /// Non-compliance stretches that started or were open in the period.
    pub episodes: Vec<Episode>,
    /// State of the last check up to the end of the period.
    pub last: Option<String>,
    pub last_at: Option<DateTime<Utc>>,
}

impl PairSummary {
    /// Share of known days that ended compliant, 0..=1.
    pub fn share(&self) -> Option<f64> {
        (self.days_known > 0).then_some(self.days_compliant as f64 / self.days_known as f64)
    }

    /// Mean time from failing to matching again, of the closed episodes.
    pub fn mean_time_to_remediate(&self) -> Option<Duration> {
        let closed: Vec<Duration> = self
            .episodes
            .iter()
            .filter_map(|e| Some(e.until? - e.since))
            .collect();
        (!closed.is_empty())
            .then(|| closed.iter().fold(Duration::zero(), |sum, d| sum + *d) / closed.len() as i32)
    }
}

/// Summaries per (host, assignment) from their day documents (any order;
/// documents before the period carry their state into it).
pub fn summarize(days: &[ComplianceDay], period: Period) -> Vec<PairSummary> {
    let mut sorted: Vec<&ComplianceDay> = days.iter().collect();
    sorted.sort_by(|a, b| a.day.cmp(&b.day));
    let mut summarizer = Summarizer::new(period);
    for day in sorted {
        summarizer.add(day);
    }
    summarizer.finish()
}

/// Running state of one (host, assignment).
struct Pair {
    open: Option<DateTime<Utc>>,
    state: Option<bool>,
    /// Days of the period already counted.
    counted: i64,
    summary: PairSummary,
}

/// [`summarize`] fed one day document at a time, in day order (as
/// `_all_docs` returns `day:{day}:…` ids), so an export never holds the
/// whole history.
pub struct Summarizer {
    period: Period,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    pairs: BTreeMap<(String, String), Pair>,
}

impl Summarizer {
    pub fn new(period: Period) -> Self {
        let midnight = |day: NaiveDate| {
            day.and_hms_opt(0, 0, 0)
                .map(|t| t.and_utc())
                .unwrap_or_default()
        };
        Self {
            period,
            start: midnight(period.from),
            end: midnight(period.to + Duration::days(1)),
            pairs: BTreeMap::new(),
        }
    }

    pub fn pairs(&self) -> usize {
        self.pairs.len()
    }

    /// Count the period's days before `until` (an index from its first day)
    /// with the pair's current state.
    fn count(pair: &mut Pair, until: i64) {
        while pair.counted < until {
            if let Some(good) = pair.state {
                pair.summary.days_known += 1;
                pair.summary.days_compliant += i64::from(good);
            }
            pair.counted += 1;
        }
    }

    pub fn add(&mut self, day: &ComplianceDay) {
        let Ok(date) = NaiveDate::parse_from_str(&day.day, "%Y-%m-%d") else {
            return;
        };
        if date > self.period.to {
            return;
        }
        let index = (date - self.period.from).num_days().max(0);
        let pair = self
            .pairs
            .entry((day.host_id.clone(), day.assignment.clone()))
            .or_insert_with(|| Pair {
                open: None,
                state: None,
                counted: 0,
                summary: PairSummary {
                    host_id: day.host_id.clone(),
                    assignment: day.assignment.clone(),
                    checks: 0,
                    days_known: 0,
                    days_compliant: 0,
                    episodes: Vec::new(),
                    last: None,
                    last_at: None,
                },
            });
        Self::count(pair, index);
        let mut checks: Vec<&Check> = day.checks.iter().filter(|c| c.at < self.end).collect();
        checks.sort_by_key(|c| c.at);
        for check in checks {
            if check.at >= self.start {
                pair.summary.checks += 1;
            }
            let Some(good) = verdict(&check.compliance) else {
                continue;
            };
            pair.state = Some(good);
            pair.summary.last = Some(check.compliance.clone());
            pair.summary.last_at = Some(check.at);
            match (good, pair.open) {
                (false, None) => pair.open = Some(check.at),
                (true, Some(since)) => {
                    if check.at >= self.start {
                        pair.summary.episodes.push(Episode {
                            since,
                            until: Some(check.at),
                        });
                    }
                    pair.open = None;
                }
                _ => {}
            }
        }
    }

    pub fn finish(self) -> Vec<PairSummary> {
        let days = self.period.days();
        self.pairs
            .into_values()
            .map(|mut pair| {
                Self::count(&mut pair, days);
                if let Some(since) = pair.open {
                    pair.summary.episodes.push(Episode { since, until: None });
                }
                pair.summary
            })
            .collect()
    }
}

/// D49 trends: per day of the period, how many of the pairs ended it
/// matching (`good`), not matching (`bad`), or with no state yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DayCount {
    pub good: u32,
    pub bad: u32,
}

/// Day-by-day counts over the period, from day documents in day order.
pub fn daily(days: &[ComplianceDay], period: Period) -> Vec<DayCount> {
    let mut sorted: Vec<&ComplianceDay> = days.iter().collect();
    sorted.sort_by(|a, b| a.day.cmp(&b.day));
    let total = period.days().max(0) as usize;
    let mut counts = vec![DayCount::default(); total];
    let mut by_pair: BTreeMap<(&str, &str), Vec<&ComplianceDay>> = BTreeMap::new();
    for day in sorted {
        by_pair
            .entry((&day.host_id, &day.assignment))
            .or_default()
            .push(day);
    }
    for docs in by_pair.into_values() {
        let mut state: Option<bool> = None;
        let mut next = docs.iter().peekable();
        for (offset, count) in counts.iter_mut().enumerate() {
            let date = period.from + Duration::days(offset as i64);
            while let Some(doc) = next.peek() {
                let Ok(doc_date) = NaiveDate::parse_from_str(&doc.day, "%Y-%m-%d") else {
                    next.next();
                    continue;
                };
                if doc_date > date {
                    break;
                }
                let mut checks: Vec<&Check> = doc.checks.iter().collect();
                checks.sort_by_key(|c| c.at);
                if let Some(v) = checks.iter().rev().find_map(|c| verdict(&c.compliance)) {
                    state = Some(v);
                }
                next.next();
            }
            match state {
                Some(true) => count.good += 1,
                Some(false) => count.bad += 1,
                None => {}
            }
        }
    }
    counts
}

/// The pairs that [`daily`] counts as failing on `date`, by host then
/// assignment, each with the check that says so (of that day or before).
pub fn failing_on(days: &[ComplianceDay], date: NaiveDate) -> Vec<(&ComplianceDay, &Check)> {
    let date = date.to_string();
    let mut last: BTreeMap<(&str, &str), (&ComplianceDay, &Check)> = BTreeMap::new();
    for day in days.iter().filter(|d| d.day <= date) {
        let known = day
            .checks
            .iter()
            .filter(|c| verdict(&c.compliance).is_some());
        let Some(check) = known.max_by_key(|c| c.at) else {
            continue;
        };
        let newest = last
            .entry((&day.host_id, &day.assignment))
            .or_insert((day, check));
        if check.at > newest.1.at {
            *newest = (day, check);
        }
    }
    last.into_values()
        .filter(|(_, check)| verdict(&check.compliance) == Some(false))
        .collect()
}

/// An exception listed by the export: a rule left out (D49) or a pause (D45).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exception {
    pub kind: String,
    pub target: String,
    pub detail: String,
    pub reason: String,
}

/// An audit entry as the export lists it (D44).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditLine {
    pub at: DateTime<Utc>,
    pub principal: String,
    pub action: String,
    pub target: String,
    pub outcome: String,
    pub ticket: String,
}

pub struct Evidence<'a> {
    pub period: Period,
    pub scope: &'a str,
    pub generated_at: DateTime<Utc>,
    pub generated_by: &'a str,
    pub pairs: &'a [PairSummary],
    pub exceptions: &'a [Exception],
    pub audit: &'a [AuditLine],
    /// Notes on what the export cannot show (retention, limits).
    pub notes: &'a [String],
}

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn csv_line(fields: &[String]) -> String {
    let mut line = fields
        .iter()
        .map(|f| csv_field(f))
        .collect::<Vec<_>>()
        .join(",");
    line.push('\n');
    line
}

fn hours(duration: Duration) -> String {
    format!("{:.1}", duration.num_seconds() as f64 / 3600.0)
}

fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

impl Evidence<'_> {
    /// Sections one after the other, each with its header row (`section`
    /// first column), as spreadsheets open it.
    pub fn csv(&self) -> String {
        let mut out = String::new();
        out.push_str(&csv_line(&[
            "section".into(),
            "period_from".into(),
            "period_to".into(),
            "scope".into(),
            "generated_at".into(),
            "generated_by".into(),
        ]));
        out.push_str(&csv_line(&[
            "export".into(),
            self.period.from.to_string(),
            self.period.to.to_string(),
            self.scope.to_string(),
            rfc3339(self.generated_at),
            self.generated_by.to_string(),
        ]));
        out.push('\n');
        out.push_str(&csv_line(
            &[
                "section",
                "host",
                "assignment",
                "checks",
                "days_known",
                "days_compliant",
                "share_compliant",
                "episodes",
                "open_episode_since",
                "mean_hours_to_remediate",
                "last_state",
                "last_check",
            ]
            .map(String::from),
        ));
        for pair in self.pairs {
            let open = pair
                .episodes
                .iter()
                .find(|e| e.until.is_none())
                .map(|e| rfc3339(e.since))
                .unwrap_or_default();
            out.push_str(&csv_line(&[
                "compliance".into(),
                pair.host_id.clone(),
                pair.assignment.clone(),
                pair.checks.to_string(),
                pair.days_known.to_string(),
                pair.days_compliant.to_string(),
                pair.share().map(|s| format!("{s:.4}")).unwrap_or_default(),
                pair.episodes.len().to_string(),
                open,
                pair.mean_time_to_remediate().map(hours).unwrap_or_default(),
                pair.last.clone().unwrap_or_default(),
                pair.last_at.map(rfc3339).unwrap_or_default(),
            ]));
        }
        out.push('\n');
        out.push_str(&csv_line(
            &["section", "kind", "target", "detail", "reason"].map(String::from),
        ));
        for e in self.exceptions {
            out.push_str(&csv_line(&[
                "exception".into(),
                e.kind.clone(),
                e.target.clone(),
                e.detail.clone(),
                e.reason.clone(),
            ]));
        }
        out.push('\n');
        out.push_str(&csv_line(
            &[
                "section",
                "at",
                "principal",
                "action",
                "target",
                "outcome",
                "ticket",
            ]
            .map(String::from),
        ));
        for a in self.audit {
            out.push_str(&csv_line(&[
                "audit".into(),
                rfc3339(a.at),
                a.principal.clone(),
                a.action.clone(),
                a.target.clone(),
                a.outcome.clone(),
                a.ticket.clone(),
            ]));
        }
        for note in self.notes {
            out.push('\n');
            out.push_str(&csv_line(&["note".into(), note.clone()]));
        }
        out
    }

    /// A self-contained page, printable (to PDF from the browser).
    pub fn html(&self) -> String {
        let esc = |text: &str| {
            text.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
        };
        let known: i64 = self.pairs.iter().map(|p| p.days_known).sum();
        let good: i64 = self.pairs.iter().map(|p| p.days_compliant).sum();
        let overall = if known > 0 {
            format!("{:.1} %", good as f64 * 100.0 / known as f64)
        } else {
            "no data".to_string()
        };
        let mut rows = String::new();
        for pair in self.pairs {
            let share = pair
                .share()
                .map(|s| format!("{:.1} %", s * 100.0))
                .unwrap_or_else(|| "—".into());
            let open = pair.episodes.iter().any(|e| e.until.is_none());
            rows.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td class=n>{}</td><td class=n>{share}</td><td class=n>{}</td><td class=n>{}</td><td>{}{}</td></tr>\n",
                esc(&pair.host_id),
                esc(if pair.assignment.is_empty() { "(whole state)" } else { &pair.assignment }),
                pair.checks,
                pair.episodes.len(),
                pair.mean_time_to_remediate().map(hours).unwrap_or_else(|| "—".into()),
                esc(pair.last.as_deref().unwrap_or("—")),
                if open { " <b>(open)</b>" } else { "" },
            ));
        }
        let mut exceptions = String::new();
        for e in self.exceptions {
            exceptions.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                esc(&e.kind),
                esc(&e.target),
                esc(&e.detail),
                esc(&e.reason)
            ));
        }
        let mut audit = String::new();
        for a in self.audit {
            audit.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                rfc3339(a.at),
                esc(&a.principal),
                esc(&a.action),
                esc(&a.target),
                esc(&a.outcome),
                esc(&a.ticket)
            ));
        }
        let notes: String = self
            .notes
            .iter()
            .map(|n| format!("<li>{}</li>", esc(n)))
            .collect();
        format!(
            r#"<!doctype html>
<html><head><meta charset="utf-8"><title>Compliance report {from} – {to}</title>
<style>
body {{ font: 13px/1.4 system-ui, sans-serif; margin: 2em; color: #111; }}
h1 {{ font-size: 20px; }} h2 {{ font-size: 16px; margin-top: 2em; }}
table {{ border-collapse: collapse; width: 100%; }}
th, td {{ border: 1px solid #bbb; padding: 3px 6px; text-align: left; vertical-align: top; }}
th {{ background: #eee; }} td.n {{ text-align: right; }}
dl {{ display: grid; grid-template-columns: max-content auto; gap: 2px 12px; }}
dt {{ font-weight: 600; }}
@media print {{ body {{ margin: 0; }} tr {{ break-inside: avoid; }} }}
</style></head><body>
<h1>Compliance report</h1>
<dl><dt>Period</dt><dd>{from} to {to} (UTC days, both included)</dd>
<dt>Scope</dt><dd>{scope}</dd>
<dt>Generated</dt><dd>{generated} by {by}</dd>
<dt>Host–assignment pairs</dt><dd>{pairs}</dd>
<dt>Days compliant</dt><dd>{overall} of the days with a known state</dd></dl>
<h2>Compliance per host and assignment</h2>
<table><thead><tr><th>Host</th><th>Assignment</th><th>Checks</th><th>Days compliant</th><th>Non-compliance episodes</th><th>Mean hours to remediate</th><th>Last state</th></tr></thead>
<tbody>
{rows}</tbody></table>
<h2>Exceptions (rules left out, paused enforcement)</h2>
<table><thead><tr><th>Kind</th><th>Target</th><th>Detail</th><th>Reason</th></tr></thead>
<tbody>
{exceptions}</tbody></table>
<h2>Who changed what</h2>
<table><thead><tr><th>At (UTC)</th><th>Principal</th><th>Action</th><th>Target</th><th>Outcome</th><th>Ticket</th></tr></thead>
<tbody>
{audit}</tbody></table>
<h2>Notes</h2><ul>{notes}</ul>
</body></html>
"#,
            from = self.period.from,
            to = self.period.to,
            scope = esc(self.scope),
            generated = rfc3339(self.generated_at),
            by = esc(self.generated_by),
            pairs = self.pairs.len(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, day, hour, 0, 0).unwrap()
    }

    fn check(job: &str, at: DateTime<Utc>, compliance: &str) -> Check {
        Check {
            job_id: job.into(),
            at,
            mode: Mode::Assess,
            compliance: compliance.into(),
            items: 0,
        }
    }

    fn day(checks: Vec<Check>) -> ComplianceDay {
        let mut doc = ComplianceDay::new("h1", "s/web", None, checks[0].clone());
        doc.checks = checks;
        doc
    }

    #[test]
    fn checks_merge_once_per_job() {
        let a = day(vec![check("j1", at(3, 1), "compliant")]);
        let b = day(vec![
            check("j2", at(3, 2), "non_compliant"),
            check("j1", at(3, 1), "compliant"),
        ]);
        let merged = a.merge(&b);
        assert_eq!(merged.checks.len(), 2);
        assert_eq!(merged, b.merge(&a));
        assert_eq!(merged.merge(&b), merged);
        assert_eq!(merged.doc_id(), "day:2026-11-03:h1:s/web");
        assert_eq!(month_of_day(&merged.day), "202611");
    }

    #[test]
    fn days_and_episodes_over_a_period() {
        let days = vec![
            // before the period: carried into its first day
            day(vec![check("j0", at(1, 12), "compliant")]),
            day(vec![
                check("j1", at(3, 8), "non_compliant"),
                check("j2", at(3, 10), "remediated"),
            ]),
            day(vec![check("j3", at(4, 23), "failed")]),
            day(vec![check("j4", at(5, 1), "cancelled")]),
        ];
        let period = Period {
            from: NaiveDate::from_ymd_opt(2026, 11, 2).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 11, 5).unwrap(),
        };
        let [pair] = summarize(&days, period).try_into().unwrap();
        assert_eq!((pair.days_known, pair.days_compliant), (4, 2));
        assert_eq!(pair.checks, 4);
        assert_eq!(pair.episodes.len(), 2);
        assert_eq!(pair.mean_time_to_remediate(), Some(Duration::hours(2)));
        assert_eq!(pair.episodes[1].until, None);
        // the same days as `daily` counts, with the check to blame
        let blamed: Vec<Vec<&str>> = (2..=5)
            .map(|d| {
                failing_on(&days, NaiveDate::from_ymd_opt(2026, 11, d).unwrap())
                    .into_iter()
                    .map(|(_, check)| check.job_id.as_str())
                    .collect()
            })
            .collect();
        assert_eq!(blamed, [vec![], vec![], vec!["j3"], vec!["j3"]]);
        let bad: Vec<u32> = daily(&days, period).iter().map(|c| c.bad).collect();
        assert_eq!(bad, [0, 0, 1, 1]);
        assert_eq!(pair.last.as_deref(), Some("failed"));
        assert_eq!(pair.share(), Some(0.5));
        let daily = daily(&days, period);
        assert_eq!(
            daily.iter().map(|d| (d.good, d.bad)).collect::<Vec<_>>(),
            [(1, 0), (1, 0), (0, 1), (0, 1)]
        );
        assert!(period.months().contains(&"202610".to_string()));
        assert!(period.months().contains(&"202611".to_string()));
    }

    #[test]
    fn csv_quotes_and_sections() {
        let period = Period {
            from: NaiveDate::from_ymd_opt(2026, 11, 2).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 11, 5).unwrap(),
        };
        let exceptions = [Exception {
            kind: "rule".into(),
            target: "s/web".into(),
            detail: "rule motd".into(),
            reason: "legal, \"kept\"".into(),
        }];
        let evidence = Evidence {
            period,
            scope: "{}",
            generated_at: at(6, 0),
            generated_by: "alice",
            pairs: &[],
            exceptions: &exceptions,
            audit: &[],
            notes: &["audit entries older than 13 months are gone".to_string()],
        };
        let csv = evidence.csv();
        assert!(
            csv.contains(r#"exception,rule,s/web,rule motd,"legal, ""kept""""#),
            "{csv}"
        );
        assert!(evidence.html().contains("legal, &quot;kept&quot;"));
    }
}
