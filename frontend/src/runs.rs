//! A run started from the Live view (Assess / Apply of an assignment):
//! the right panel following its jobs in real time, from the moment the
//! button is clicked (jobs of the run = jobs whose origin is its command
//! id, D10).

use std::collections::BTreeMap;

use leptos::prelude::*;

use crate::client::api;
use crate::desired::job_label;
use crate::pages::{badge, watch_jobs_of};

/// Where the run's command stands.
#[derive(Clone, PartialEq, Debug)]
pub enum RunStatus {
    /// Sent to api, no answer yet.
    Sending,
    /// Accepted (published to the scheduler).
    Accepted,
    /// Refused by api (the reason).
    Refused(String),
}

/// A run asked from the Live view.
#[derive(Clone)]
pub struct ActiveRun {
    pub command_id: String,
    pub mode: api::Mode,
    /// What it runs on, e.g. "assignment dataset/web".
    pub target: String,
    /// Hosts the map showed for it (the scheduler resolves them again).
    pub expected: usize,
    /// When it was asked (Unix ms).
    pub started_at: i64,
    pub status: RwSignal<RunStatus>,
}

/// A run the browser keeps (localStorage) until every job of it ended, so
/// its panel comes back after a reload or a visit to another page.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct KeptRun {
    pub command_id: String,
    /// `api::Mode` as a number.
    pub mode: i32,
    pub target: String,
    pub expected: usize,
    pub started_at: i64,
}

/// Runs older than this are forgotten (the jobs view covers 24 h).
const KEPT_FOR_MS: i64 = 24 * 3600 * 1000;
const KEPT_KEY: &str = "regency.map.runs";

impl KeptRun {
    pub fn of(run: &ActiveRun) -> Self {
        KeptRun {
            command_id: run.command_id.clone(),
            mode: run.mode as i32,
            target: run.target.clone(),
            expected: run.expected,
            started_at: run.started_at,
        }
    }

    /// Back to a run followed in the panel; its command was accepted (a
    /// refused one is never kept).
    pub fn active(&self, status: RwSignal<RunStatus>) -> ActiveRun {
        status.set(RunStatus::Accepted);
        ActiveRun {
            command_id: self.command_id.clone(),
            mode: api::Mode::try_from(self.mode).unwrap_or(api::Mode::Assess),
            target: self.target.clone(),
            expected: self.expected,
            started_at: self.started_at,
            status,
        }
    }

    /// The kept runs, oldest first, without those older than a day.
    pub fn load(now: i64) -> Vec<KeptRun> {
        let runs: Vec<KeptRun> = crate::client::storage()
            .and_then(|s| s.get_item(KEPT_KEY).ok().flatten())
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default();
        fresh(runs, now)
    }

    pub fn save(runs: &[KeptRun]) {
        let Some(storage) = crate::client::storage() else {
            return;
        };
        if runs.is_empty() {
            let _ = storage.remove_item(KEPT_KEY);
        } else if let Ok(json) = serde_json::to_string(runs) {
            let _ = storage.set_item(KEPT_KEY, &json);
        }
    }
}

fn fresh(runs: Vec<KeptRun>, now: i64) -> Vec<KeptRun> {
    runs.into_iter()
        .filter(|r| now - r.started_at < KEPT_FOR_MS)
        .collect()
}

/// The run's jobs counted by where they stand.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Progress {
    pub jobs: usize,
    pub pending: usize,
    /// Started, or cancellation requested.
    pub running: usize,
    /// Finished: compliant / remediated.
    pub ok: usize,
    /// Finished: non compliant, failed, error.
    pub bad: usize,
    /// Finished otherwise (cancelled run, unknown), or never ran (cancelled,
    /// expired, failed).
    pub other: usize,
}

impl Progress {
    pub fn of(jobs: &BTreeMap<String, api::JobSummary>) -> Self {
        let mut p = Progress::default();
        for job in jobs.values() {
            p.add(job);
        }
        p
    }

    pub fn add(&mut self, job: &api::JobSummary) {
        self.jobs += 1;
        match Stage::of(job) {
            Stage::Running => self.running += 1,
            Stage::Pending => self.pending += 1,
            Stage::Bad => self.bad += 1,
            Stage::Other => self.other += 1,
            Stage::Ok => self.ok += 1,
        }
    }

    /// "336 of 2291 jobs done"
    pub fn summary(&self) -> String {
        format!(
            "{} of {} job{} done",
            self.done(),
            self.jobs,
            if self.jobs == 1 { "" } else { "s" }
        )
    }

    pub fn done(&self) -> usize {
        self.ok + self.bad + self.other
    }

    /// Every job of the run has ended (none yet = not finished).
    pub fn finished(&self) -> bool {
        self.jobs > 0 && self.pending == 0 && self.running == 0
    }
}

/// Where one job stands, in the order the panel lists them (what needs
/// attention first).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Stage {
    Running,
    Pending,
    Bad,
    Other,
    Ok,
}

impl Stage {
    fn of(job: &api::JobSummary) -> Self {
        match job.state.as_str() {
            "PENDING" => Stage::Pending,
            "RUNNING" | "CANCELLING" => Stage::Running,
            "COMPLETED" => match job.compliance.as_str() {
                "compliant" | "remediated" => Stage::Ok,
                "non_compliant" | "failed" | "error" => Stage::Bad,
                _ => Stage::Other,
            },
            _ => Stage::Other,
        }
    }
}

/// Follow the jobs of a kept run, whether its panel is open or not, and
/// call `on_over` once every one of them has ended. Lives as long as the
/// current owner (the run's "Job in progress" button).
pub fn watch_run_over(command_id: String, on_over: Callback<()>) {
    let jobs = RwSignal::new(BTreeMap::<String, api::JobSummary>::new());
    let error = RwSignal::new(None::<String>);
    watch_jobs_of(
        Some(api::watch_jobs_request::Filter::Origin(command_id)),
        24,
        jobs,
        error,
    );
    let told = StoredValue::new(false);
    Effect::new(move |_| {
        if jobs.with(|j| Progress::of(j).finished()) && !told.get_value() {
            told.set_value(true);
            // later: `on_over` removes the button, whose owner runs this effect
            set_timeout(move || on_over.run(()), std::time::Duration::ZERO);
        }
    });
}

/// Jobs listed in the panel at most (the counts cover them all).
const LISTED: usize = 200;

/// The run's jobs in panel order: running, pending, failing, other, fine;
/// then by host.
fn ordered(jobs: &BTreeMap<String, api::JobSummary>) -> Vec<api::JobSummary> {
    let mut list: Vec<&api::JobSummary> = jobs.values().collect();
    list.sort_by(|a, b| {
        Stage::of(a)
            .cmp(&Stage::of(b))
            .then_with(|| a.host_id.cmp(&b.host_id))
    });
    list.into_iter().cloned().collect()
}

/// A share of the progress bar, in percent.
fn pct(n: usize, total: usize) -> String {
    format!("width: {:.3}%", n as f64 * 100.0 / total.max(1) as f64)
}

/// The right panel of a run: its status, progress and jobs, live.
#[component]
pub fn RunPanel(
    run: ActiveRun,
    on_close: Callback<()>,
    on_host: Callback<String>,
) -> impl IntoView {
    let jobs = RwSignal::new(BTreeMap::<String, api::JobSummary>::new());
    let error = RwSignal::new(None::<String>);
    watch_jobs_of(
        Some(api::watch_jobs_request::Filter::Origin(
            run.command_id.clone(),
        )),
        1,
        jobs,
        error,
    );
    let progress = Memo::new(move |_| jobs.with(Progress::of));
    let status = run.status;
    let expected = run.expected;
    let title = format!("{} {}", job_label(run.mode as i32), run.target);
    let summary = move || {
        let p = progress.get();
        if p.jobs == 0 {
            return match status.get() {
                RunStatus::Sending => "Sending the command…".to_string(),
                RunStatus::Accepted => format!(
                    "Accepted, waiting for the scheduler to create the jobs ({expected} host{} on the map)…",
                    if expected == 1 { "" } else { "s" }
                ),
                RunStatus::Refused(_) => String::new(),
            };
        }
        p.summary()
    };
    view! {
        <div class="host-head">
            <h2>{title}</h2>
            <button title="Close" aria-label="Close" on:click=move |_| on_close.run(())>"×"</button>
        </div>
        <div class="run-head">
            {move || match status.get() {
                RunStatus::Refused(_) => view! { <span class="badge error">"Refused"</span> }.into_any(),
                _ if progress.with(Progress::finished) => view! { <span class="finished-mark">"COMPLETED"</span> }.into_any(),
                _ => view! { <span class="live-mark"><i></i>"LIVE"</span> }.into_any(),
            }}
            <span class="muted">"started " {crate::ux::when(run.started_at)}</span>
        </div>
        {move || match status.get() {
            RunStatus::Refused(reason) => Some(view! { <p class="error">{reason}</p> }),
            _ => None,
        }}
        <p class="run-summary">{summary}</p>
        // progress: fine, failing, other, running, pending (left to right)
        <div class="run-bar" role="img" aria-label=summary>
            {move || {
                let p = progress.get();
                let total = p.jobs;
                view! {
                    <span class="ok" style=pct(p.ok, total)></span>
                    <span class="bad" style=pct(p.bad, total)></span>
                    <span class="other" style=pct(p.other, total)></span>
                    <span class="running" style=pct(p.running, total)></span>
                    <span class="pending" style=pct(p.pending, total)></span>
                }
            }}
        </div>
        <ul class="run-counts">
            {move || {
                let p = progress.get();
                [
                    ("running", "Running", p.running),
                    ("pending", "Pending", p.pending),
                    ("ok", if run.mode == api::Mode::Apply { "Success" } else { "Compliant" }, p.ok),
                    ("bad", if run.mode == api::Mode::Apply { "Failed" } else { "Not compliant" }, p.bad),
                    ("other", "Other", p.other),
                ]
                .into_iter()
                .filter(|(class, _, n)| *n > 0 || matches!(*class, "ok" | "bad"))
                .map(|(class, label, n)| view! {
                    <li><i class=class></i>{label}<b>{n}</b></li>
                })
                .collect::<Vec<_>>()
            }}
        </ul>
        <Show when=move || error.get().is_some()>
            <p class="error">{move || error.get()}</p>
        </Show>
        <Show when=move || progress.with(|p| p.jobs > 0)>
            <h3>"Hosts"</h3>
            <table class="run-jobs">
                <tbody>
                    {move || jobs.with(ordered).into_iter().take(LISTED).map(|job| {
                        let host = job.host_id.clone();
                        let state = job.state.clone();
                        let result = (state == "COMPLETED" && !job.compliance.is_empty()).then(|| job.compliance.clone());
                        view! {
                            <tr>
                                <td><a href="#" title="Show this host" on:click=move |ev| {
                                    ev.prevent_default();
                                    on_host.run(host.clone());
                                }>{job.host_id.clone()}</a></td>
                                <td>{match result {
                                    Some(result) => badge(result).into_any(),
                                    None => badge(state).into_any(),
                                }} {crate::pages::failed_actions_mark(&job.failed_actions)}</td>
                            </tr>
                        }
                    }).collect::<Vec<_>>()}
                </tbody>
            </table>
            {move || {
                let n = progress.with(|p| p.jobs);
                (n > LISTED).then(|| view! { <p class="muted">{format!("and {} more (counted above)", n - LISTED)}</p> })
            }}
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(host: &str, state: &str, compliance: &str) -> (String, api::JobSummary) {
        let job = api::JobSummary {
            job_id: format!("run:c:{host}"),
            host_id: host.into(),
            state: state.into(),
            compliance: compliance.into(),
            ..Default::default()
        };
        (job.job_id.clone(), job)
    }

    #[test]
    fn progress_counts_and_order() {
        let jobs: BTreeMap<_, _> = [
            job("a", "COMPLETED", "compliant"),
            job("b", "COMPLETED", "non_compliant"),
            job("c", "RUNNING", ""),
            job("d", "PENDING", ""),
            job("e", "EXPIRED", ""),
            job("f", "COMPLETED", "remediated"),
        ]
        .into_iter()
        .collect();
        let p = Progress::of(&jobs);
        assert_eq!(
            p,
            Progress {
                jobs: 6,
                pending: 1,
                running: 1,
                ok: 2,
                bad: 1,
                other: 1
            }
        );
        assert_eq!(p.done(), 4);
        assert!(!p.finished());
        let hosts: Vec<String> = ordered(&jobs).into_iter().map(|j| j.host_id).collect();
        assert_eq!(hosts, ["c", "d", "b", "e", "a", "f"]);
    }

    #[test]
    fn kept_runs_last_a_day() {
        let run = |id: &str, started_at| KeptRun {
            command_id: id.into(),
            mode: api::Mode::Apply as i32,
            target: "assignment dataset/web".into(),
            expected: 3,
            started_at,
        };
        let now = 2 * KEPT_FOR_MS;
        let kept = fresh(
            vec![run("old", now - KEPT_FOR_MS - 1), run("new", now - 1000)],
            now,
        );
        assert_eq!(kept, [run("new", now - 1000)]);
        let json = serde_json::to_string(&kept).unwrap();
        assert_eq!(serde_json::from_str::<Vec<KeptRun>>(&json).unwrap(), kept);
    }

    #[test]
    fn finished_once_every_job_ended() {
        assert!(!Progress::of(&BTreeMap::new()).finished());
        let jobs: BTreeMap<_, _> = [
            job("a", "COMPLETED", "compliant"),
            job("b", "CANCELLED", ""),
        ]
        .into_iter()
        .collect();
        assert!(Progress::of(&jobs).finished());
    }
}
