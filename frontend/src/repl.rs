//! D34 REPL mode, on the map: the map is frozen (every host grey, nothing
//! moves), the right panel holds the targets (a label selector and hosts
//! clicked on the map), the mode (Regent, Ansible, Raw) and the details (the
//! attribute editors, a module call, or a terminal). Commands run in the
//! background of regular jobs; their results are shown per host or, on
//! demand, gathered like `clush -b`, and mark each host on the map with a
//! dot.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::Value;

use crate::Session;
use crate::builder::{AttributeBuilder, Schema, strip_nulls};
use crate::client::api::{self, live_event, watch_jobs_request, watch_live_request};
use crate::client::{authed, client, command_id, format_ms};
use crate::labels::{HostLabels, LabelSelector};
use crate::pages::{labels_of, next_batch, spawn_scoped, watch_jobs_of};
use crate::panes::{self, Dir, Layout, Node, Pane, Zone};
use crate::term::Screen;
use js_sys::wasm_bindgen::JsCast;

/// Output kept per job in the browser (the stored output is fetched on
/// demand beyond).
const MAX_LIVE_BYTES: usize = 512 * 1024;
/// Commands typed in the terminal, kept per browser.
const HISTORY_KEY: &str = "regency.repl.history";
const MAX_HISTORY: usize = 200;
/// Whether the results are gathered by identical output, per browser.
const GATHERED_KEY: &str = "regency.repl.gathered";
const BUILTINS: [&str; 6] = ["cd", "timeout", "clear", "hosts", "history", "help"];

/// The REPL's modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Regent,
    Ansible,
    Raw,
}

impl Kind {
    fn api(self) -> api::ReplKind {
        match self {
            Kind::Regent => api::ReplKind::Regent,
            Kind::Ansible => api::ReplKind::Ansible,
            Kind::Raw => api::ReplKind::Raw,
        }
    }

    fn of(kind: i32) -> Kind {
        match api::ReplKind::try_from(kind) {
            Ok(api::ReplKind::Regent) => Kind::Regent,
            Ok(api::ReplKind::Ansible) => Kind::Ansible,
            _ => Kind::Raw,
        }
    }
}

/// One command sent (or a built-in's answer).
#[derive(Clone, Debug, PartialEq)]
pub struct Cmd {
    pub command_id: String,
    pub kind: Kind,
    pub input: String,
    /// Raw: the directory it ran in.
    pub cwd: Option<String>,
    pub mode: api::Mode,
    /// The hosts it was sent to (the frontend's preview; the api resolves
    /// the selection again).
    pub hosts: Vec<String>,
    pub at: f64,
    pub cols: u16,
    /// A built-in's text answer, or why the command was refused.
    pub note: Option<String>,
    /// api refused the command (it never ran), and why.
    pub refused: Option<String>,
    /// `cd <dir>`: the prompt moves once every host agrees.
    pub cd_to: Option<String>,
}

/// REPL mode's state, shared by the map and the panel.
#[derive(Clone, Copy)]
pub struct Repl {
    pub active: RwSignal<bool>,
    pub session_id: RwSignal<String>,
    pub selector: RwSignal<String>,
    pub clicked: RwSignal<BTreeSet<String>>,
    pub kind: RwSignal<Kind>,
    pub cwd: RwSignal<Option<String>>,
    /// The hosts answered different directories to the last `cd`.
    pub cwd_note: RwSignal<Option<String>>,
    pub timeout_sec: RwSignal<u32>,
    pub commands: RwSignal<Vec<Cmd>>,
    /// The session's jobs (`WatchJobs` by origin = session id).
    pub jobs: RwSignal<BTreeMap<String, api::JobSummary>>,
    /// Raw output received live, per job.
    pub outputs: RwSignal<HashMap<String, Vec<u8>>>,
    /// The hosts as they were when the map froze.
    pub frozen: RwSignal<Option<BTreeMap<String, api::HostSummary>>>,
    pub error: RwSignal<Option<String>>,
    /// The host whose results are shown (highlighted on the map).
    pub shown: RwSignal<Vec<String>>,
    /// The host looked at in the results (marked on the map).
    pub focus: RwSignal<Option<String>>,
}

impl Repl {
    pub fn new() -> Self {
        Self {
            active: RwSignal::new(false),
            session_id: RwSignal::new(String::new()),
            selector: RwSignal::new(String::new()),
            clicked: RwSignal::new(BTreeSet::new()),
            kind: RwSignal::new(Kind::Raw),
            cwd: RwSignal::new(None),
            cwd_note: RwSignal::new(None),
            timeout_sec: RwSignal::new(60),
            commands: RwSignal::new(Vec::new()),
            jobs: RwSignal::new(BTreeMap::new()),
            outputs: RwSignal::new(HashMap::new()),
            frozen: RwSignal::new(None),
            error: RwSignal::new(None),
            shown: RwSignal::new(Vec::new()),
            focus: RwSignal::new(None),
        }
    }

    /// Enter REPL mode: a new session, the map frozen with `hosts`.
    pub fn enter(&self, hosts: BTreeMap<String, api::HostSummary>) {
        self.session_id.set(new_session_id());
        self.commands.set(Vec::new());
        self.jobs.set(BTreeMap::new());
        self.outputs.set(HashMap::new());
        self.cwd.set(None);
        self.cwd_note.set(None);
        self.error.set(None);
        self.shown.set(Vec::new());
        self.focus.set(None);
        self.frozen.set(Some(hosts));
        self.active.set(true);
    }

    fn leave(self) {
        self.active.set(false);
        self.frozen.set(None);
        set_url_flag(false);
    }

    /// Leave REPL mode, after a confirmation while commands are running.
    pub fn ask_leave(self) {
        let running = self.jobs.with_untracked(|jobs| {
            jobs.values()
                .filter(|j| crate::live::is_running(&j.state))
                .count()
        });
        if running == 0 {
            self.leave();
            return;
        }
        crate::ux::confirm_then(
            crate::ux::Ask::plain(
                "Leave REPL mode?",
                format!(
                    "{} still running: they go on without you.",
                    crate::ux::count(running, "command")
                ),
                "Leave",
            ),
            move || self.leave(),
        );
    }

    /// A click on a host of the frozen map: in or out of the explicit list.
    pub fn toggle(&self, host_id: &str) {
        self.clicked.update(|clicked| {
            if !clicked.remove(host_id) {
                clicked.insert(host_id.to_string());
            }
        });
    }
}

fn new_session_id() -> String {
    format!(
        "{:x}{:08x}",
        js_sys::Date::now() as u64,
        (js_sys::Math::random() * u32::MAX as f64) as u32
    )
}

/// The job id of a command on a host (regencylib `repl::key`).
pub fn job_id(session_id: &str, command_id: &str, host_id: &str) -> String {
    format!("repl:{session_id}:{command_id}:{host_id}")
}

// ------------------------------------------------------------------ targets

/// Which hosts a command goes to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Targets {
    pub selected: Vec<String>,
    /// Matched, but no runner can reach them, with the reason.
    pub excluded: Vec<(String, &'static str)>,
    /// The selector does not parse.
    pub problem: Option<String>,
}

/// The hosts the selector matches, plus the clicked ones, among `hosts`
/// (`sources`: each host's definitions' sources). Excluded: hosts defined
/// differently by several sources (D11), and agent-based hosts without a
/// definition unless their agent takes tasks (D51) and, for raw commands,
/// raw commands too (`accept_raw`).
pub fn targets(
    hosts: &BTreeMap<String, api::HostSummary>,
    sources: &BTreeMap<String, Vec<String>>,
    selector: &str,
    clicked: &BTreeSet<String>,
    kind: Kind,
) -> Targets {
    let mut out = Targets::default();
    let parsed = if selector.trim().is_empty() {
        None
    } else {
        match LabelSelector::parse(selector) {
            Ok(parsed) => Some(parsed),
            Err(e) => {
                out.problem = Some(e.to_string());
                None
            }
        }
    };
    for host in hosts.values() {
        let by_selector = parsed
            .as_ref()
            .is_some_and(|s| s.matches(&labels_of(host, sources.get(&host.host_id))));
        if !by_selector && !clicked.contains(&host.host_id) {
            continue;
        }
        if !sources.contains_key(&host.host_id) {
            let accepts = |what: &str| host.agent_channel.split(", ").any(|a| a == what);
            if !accepts("tasks") {
                out.excluded.push((
                    host.host_id.clone(),
                    "agent-based: its agent takes no task from regency",
                ));
            } else if kind == Kind::Raw && !accepts("raw") {
                out.excluded.push((
                    host.host_id.clone(),
                    "agent-based: its agent takes no raw command (accept_raw)",
                ));
            } else {
                out.selected.push(host.host_id.clone());
            }
        } else if host.conflicting {
            out.excluded.push((
                host.host_id.clone(),
                "defined differently by several sources",
            ));
        } else {
            out.selected.push(host.host_id.clone());
        }
    }
    out
}

/// The selector sent to api: the label selector, or the clicked hosts, or
/// both (api adds them up).
fn host_selector(selector: &str, clicked: &BTreeSet<String>) -> api::HostSelector {
    api::HostSelector {
        hosts: clicked.iter().cloned().collect(),
        selector: selector.trim().to_string(),
        ..Default::default()
    }
}

/// The targets of the current selection, for the map and the panel.
pub fn targets_memo(repl: Repl, sources: Memo<BTreeMap<String, Vec<String>>>) -> Memo<Targets> {
    Memo::new(move |_| {
        if !repl.active.get() {
            return Targets::default();
        }
        repl.frozen.with(|hosts| {
            let empty = BTreeMap::new();
            let hosts = hosts.as_ref().unwrap_or(&empty);
            sources.with(|sources| {
                repl.selector.with(|selector| {
                    repl.clicked
                        .with(|clicked| targets(hosts, sources, selector, clicked, repl.kind.get()))
                })
            })
        })
    })
}

/// What the map draws in REPL mode (`None` out of it).
pub fn frame_memo(repl: Repl, targets: Memo<Targets>) -> Memo<Option<ReplFrame>> {
    Memo::new(move |_| {
        if !repl.active.get() {
            return None;
        }
        let latest = repl
            .commands
            .with(|c| c.iter().rev().find(|c| !c.hosts.is_empty()).cloned());
        let session_id = repl.session_id.get();
        let mut frame = targets.with(|t| {
            repl.jobs
                .with(|jobs| frame(t, latest.as_ref(), &session_id, jobs))
        });
        frame.shown = repl.shown.with(|s| s.iter().cloned().collect());
        frame.focus = repl.focus.get();
        Some(frame)
    })
}

/// Keep REPL mode in the address (`?repl=1`), so a reload stays in it.
pub fn set_url_flag(on: bool) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let location = window.location();
    let (Ok(path), Ok(search)) = (location.pathname(), location.search()) else {
        return;
    };
    let mut params: Vec<String> = search
        .trim_start_matches('?')
        .split('&')
        .filter(|p| !p.is_empty() && *p != "repl=1" && *p != "repl")
        .map(str::to_string)
        .collect();
    if on {
        params.push("repl=1".to_string());
    }
    let url = if params.is_empty() {
        path
    } else {
        format!("{path}?{}", params.join("&"))
    };
    if let Ok(history) = window.history() {
        let _ =
            history.replace_state_with_url(&js_sys::wasm_bindgen::JsValue::NULL, "", Some(&url));
    }
}

// ------------------------------------------------------------------ built-ins

#[derive(Debug, PartialEq)]
pub enum Builtin {
    Cd(String),
    Timeout(Option<u32>),
    Clear,
    Hosts,
    History,
    Help,
}

/// A line handled by the REPL itself, if it is one.
pub fn builtin(line: &str) -> Option<Builtin> {
    let line = line.trim();
    let (word, rest) = match line.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim()),
        None => (line, ""),
    };
    match word {
        // `cd` alone: the login directory, as in a shell
        "cd" => Some(Builtin::Cd(if rest.is_empty() {
            "~".into()
        } else {
            rest.into()
        })),
        "timeout" => Some(Builtin::Timeout(parse_duration(rest))),
        "clear" => Some(Builtin::Clear),
        "hosts" => Some(Builtin::Hosts),
        "history" => Some(Builtin::History),
        "help" => Some(Builtin::Help),
        _ => None,
    }
}

/// `90`, `30s`, `10m`, `1h` → seconds (1 s to 24 h).
pub fn parse_duration(text: &str) -> Option<u32> {
    let text = text.trim();
    let (number, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => text.split_at(i),
        None => (text, "s"),
    };
    let value: u32 = number.parse().ok()?;
    let seconds = match unit {
        "s" => value,
        "m" => value.checked_mul(60)?,
        "h" => value.checked_mul(3600)?,
        _ => return None,
    };
    (1..=86_400).contains(&seconds).then_some(seconds)
}

/// The directory a `cd` leads to, once every host answered: `Ok(path)` when
/// they all succeeded and agree; `Err(note)` otherwise. `None` while some
/// have not answered.
pub fn cd_outcome(answers: &[(bool, Option<String>)]) -> Option<Result<String, String>> {
    if answers.iter().any(|(done, _)| !done) || answers.is_empty() {
        return None;
    }
    let paths: BTreeSet<&str> = answers.iter().filter_map(|(_, p)| p.as_deref()).collect();
    let failed = answers.iter().filter(|(_, p)| p.is_none()).count();
    Some(match (paths.len(), failed) {
        (1, 0) => Ok(paths.into_iter().next().unwrap_or_default().to_string()),
        (_, 0) => Err(format!(
            "the hosts are in {} different directories",
            paths.len()
        )),
        (_, n) => Err(format!(
            "cd failed on {n} host{}",
            if n == 1 { "" } else { "s" }
        )),
    })
}

/// `pwd`'s answer in a terminal's bytes.
fn printed_path(bytes: &[u8]) -> Option<String> {
    // as the terminal shows it: escape sequences (a shell's colours) gone
    crate::term::render(bytes, 1000)
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.text.as_str())
                .collect::<String>()
        })
        .map(|line| line.trim().to_string())
        .rfind(|line| line.starts_with('/'))
}

// ------------------------------------------------------------------ results

/// How a host's command ended (for its map dot and its group).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Dot {
    Pending,
    Running,
    Ok,
    Changed,
    Failed,
}

fn dot_of(job: Option<&api::JobSummary>) -> Dot {
    let Some(job) = job else {
        return Dot::Pending;
    };
    match job.state.as_str() {
        "PENDING" => Dot::Pending,
        "RUNNING" | "CANCELLING" => Dot::Running,
        _ => match job.compliance.as_str() {
            "succeeded" | "compliant" => Dot::Ok,
            "remediated" | "non_compliant" | "partially_assessed" => Dot::Changed,
            _ => Dot::Failed,
        },
    }
}

/// What the map draws in REPL mode.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplFrame {
    pub selected: BTreeSet<String>,
    pub excluded: BTreeSet<String>,
    /// The latest command's state per host.
    pub dots: BTreeMap<String, Dot>,
    /// The host whose results are shown, highlighted and ringed.
    pub shown: BTreeSet<String>,
    pub focus: Option<String>,
}

pub fn frame(
    targets: &Targets,
    latest: Option<&Cmd>,
    session_id: &str,
    jobs: &BTreeMap<String, api::JobSummary>,
) -> ReplFrame {
    let mut dots = BTreeMap::new();
    if let Some(cmd) = latest.filter(|c| !c.hosts.is_empty() && c.refused.is_none()) {
        for host in &cmd.hosts {
            dots.insert(
                host.clone(),
                dot_of(jobs.get(&job_id(session_id, &cmd.command_id, host))),
            );
        }
    }
    ReplFrame {
        selected: targets.selected.iter().cloned().collect(),
        excluded: targets.excluded.iter().map(|(h, _)| h.clone()).collect(),
        dots,
        shown: BTreeSet::new(),
        focus: None,
    }
}

/// One command's outcome on one host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub dot: Dot,
    /// `exit 0`, `exit 2`, `remediated`, `running`…
    pub status: String,
    pub error: String,
    pub output: Vec<u8>,
}

/// Each host's latest outcome: the dot of the last command sent to it.
pub fn latest_dots(commands: &[Cmd], dot: impl Fn(&Cmd, &str) -> Dot) -> BTreeMap<String, Dot> {
    let mut latest = BTreeMap::new();
    for cmd in commands {
        for host in &cmd.hosts {
            latest.insert(host.clone(), dot(cmd, host));
        }
    }
    latest
}

/// Those of `hosts` the selector keeps (all of them when it is empty or not
/// a selector).
pub fn by_selector(
    hosts: BTreeSet<String>,
    labels: &[(String, HostLabels)],
    selector: &str,
) -> BTreeSet<String> {
    match LabelSelector::parse(selector) {
        Ok(selector) if !selector.matchers.is_empty() => labels
            .iter()
            .filter(|(id, l)| hosts.contains(id) && selector.matches(l))
            .map(|(id, _)| id.clone())
            .collect(),
        _ => hosts,
    }
}

/// The results' list: the hosts the next command goes to, then the other
/// hosts of the session. Among `kept` only, and in the state `wanted` (no
/// host without a result then).
#[derive(Clone, Debug, Default, PartialEq)]
struct Listed {
    next: Vec<String>,
    others: Vec<String>,
    next_total: usize,
    others_total: usize,
}

impl Listed {
    fn of(
        targets: &BTreeSet<String>,
        latest: &BTreeMap<String, Dot>,
        kept: &BTreeSet<String>,
        wanted: Option<Dot>,
    ) -> Self {
        let visible = |h: &&String| {
            kept.contains(*h) && wanted.is_none_or(|dot| latest.get(*h) == Some(&dot))
        };
        let others = || latest.keys().filter(|h| !targets.contains(*h));
        Self {
            next: targets.iter().filter(visible).cloned().collect(),
            others: others().filter(visible).cloned().collect(),
            next_total: targets.len(),
            others_total: others().count(),
        }
    }

    fn hosts(&self) -> impl Iterator<Item = &String> {
        self.next.iter().chain(&self.others)
    }
}

/// Hosts listed at once, in each group of the results' list.
const HOSTS_PAGE: usize = 100;

/// The items of page `page` (from 0) among `len`: the last page when the list
/// got shorter.
fn page_range(len: usize, page: usize) -> std::ops::Range<usize> {
    let last = len.saturating_sub(1) / HOSTS_PAGE;
    let start = page.min(last) * HOSTS_PAGE;
    start..(start + HOSTS_PAGE).min(len)
}

/// The page buttons of a group, when it takes several pages.
#[component]
fn Pager(#[prop(into)] len: Signal<usize>, page: RwSignal<usize>) -> impl IntoView {
    let range = move || page_range(len.get(), page.get());
    let several = move || len.get() > HOSTS_PAGE;
    let go = move |start: usize| page.set(start / HOSTS_PAGE);
    view! {
        <Show when=several>
            <div class="repl-pager">
                <button type="button" class="small" aria-label="Previous hosts" title="Previous"
                    disabled=move || range().start == 0
                    on:click=move |_| go(range().start.saturating_sub(HOSTS_PAGE))>"‹"</button>
                <span class="muted small">{move || {
                    let r = range();
                    format!("{}–{} of {}", r.start + 1, r.end, len.get())
                }}</span>
                <button type="button" class="small" aria-label="Next hosts" title="Next"
                    disabled=move || range().end == len.get()
                    on:click=move |_| go(range().end)>"›"</button>
            </div>
        </Show>
    }
}

/// `5`, or `2 of 5 shown` when a filter hides some.
fn shown_of(shown: usize, total: usize) -> String {
    if shown == total {
        total.to_string()
    } else {
        format!("{shown} of {total} shown")
    }
}

/// How many of `hosts` are in each state.
pub fn bar_counts(
    hosts: &BTreeSet<String>,
    latest: &BTreeMap<String, Dot>,
) -> BTreeMap<Dot, usize> {
    let mut counts = BTreeMap::new();
    for host in hosts {
        if let Some(dot) = latest.get(host) {
            *counts.entry(*dot).or_default() += 1;
        }
    }
    counts
}

/// A command's outcome on a host, from the session's jobs and live output.
fn outcome_of(
    cmd: &Cmd,
    host: &str,
    session_id: &str,
    jobs: &BTreeMap<String, api::JobSummary>,
    outputs: &HashMap<String, Vec<u8>>,
) -> Outcome {
    if let Some(why) = &cmd.refused {
        return Outcome {
            dot: Dot::Failed,
            status: "not sent".into(),
            error: why.clone(),
            output: Vec::new(),
        };
    }
    let id = job_id(session_id, &cmd.command_id, host);
    let (dot, status, error) = status_of(jobs.get(&id));
    Outcome {
        dot,
        status,
        error,
        output: outputs.get(&id).cloned().unwrap_or_default(),
    }
}

fn status_of(job: Option<&api::JobSummary>) -> (Dot, String, String) {
    let dot = dot_of(job);
    let Some(job) = job else {
        return (dot, "pending".into(), String::new());
    };
    let status = match dot {
        Dot::Pending => "pending".to_string(),
        Dot::Running => "running".to_string(),
        _ if job.compliance == "succeeded" => "exit 0".to_string(),
        _ if job.compliance.is_empty() => job.state.to_lowercase(),
        _ => job.compliance.replace('_', " "),
    };
    // the host refused the terminal: it ran without one (as `ssh -t`)
    let status = if job.terminal_refused {
        format!("{status} · no terminal")
    } else {
        status
    };
    (dot, status, job.error.clone())
}

/// One command's results gathered like `clush -b`.
#[derive(Clone, Debug, Default, PartialEq)]
struct Gathered {
    done: usize,
    total: usize,
    /// Hosts with the same output and the same result, once all are done.
    answers: Vec<(Vec<String>, Vec<u8>)>,
    /// Results worth a line of their own (`exit status 2`), with their hosts.
    notes: Vec<(String, Vec<String>)>,
}

/// `exit status 2`: 2 (`clush` orders the outputs by return code).
fn exit_status(result: &str) -> u32 {
    result
        .strip_prefix("exit status ")
        .and_then(|n| n.parse().ok())
        .unwrap_or(u32::MAX)
}

/// The results of `cmd` on those of its hosts in `kept`, ordered as `clush -b`
/// does: by exit status, then the most hosts first, then by host name.
fn gather(
    cmd: &Cmd,
    kept: &BTreeSet<String>,
    session_id: &str,
    jobs: &BTreeMap<String, api::JobSummary>,
    outputs: &HashMap<String, Vec<u8>>,
) -> Gathered {
    let hosts: BTreeSet<&String> = cmd.hosts.iter().filter(|h| kept.contains(*h)).collect();
    let total = hosts.len();
    if let Some(why) = &cmd.refused {
        return Gathered {
            done: total,
            total,
            answers: Vec::new(),
            notes: vec![(
                format!("not sent: {why}"),
                hosts.into_iter().cloned().collect(),
            )],
        };
    }
    let results: Vec<(&String, String, Dot, String)> = hosts
        .into_iter()
        .map(|host| {
            let id = job_id(session_id, &cmd.command_id, host);
            let (dot, status, error) = status_of(jobs.get(&id));
            let result = if error.is_empty() { status } else { error };
            (host, id, dot, result)
        })
        .collect();
    let done = results
        .iter()
        .filter(|(_, _, dot, _)| !matches!(dot, Dot::Pending | Dot::Running))
        .count();
    if done < total {
        return Gathered {
            done,
            total,
            ..Default::default()
        };
    }
    type Key<'k> = (bool, u32, &'k str, &'k [u8]);
    let mut answers: BTreeMap<Key, Vec<String>> = BTreeMap::new();
    let mut notes: BTreeMap<(bool, u32, &str), Vec<String>> = BTreeMap::new();
    for (host, id, dot, result) in &results {
        let failed = *dot != Dot::Ok;
        let status = exit_status(result);
        if let Some(output) = outputs.get(id).filter(|o| !o.is_empty()) {
            answers
                .entry((failed, status, result, output))
                .or_default()
                .push(host.to_string());
        }
        // a shell command that worked speaks through its output only
        if failed || cmd.kind != Kind::Raw {
            notes
                .entry((failed, status, result))
                .or_default()
                .push(host.to_string());
        }
    }
    let mut answers: Vec<(Key, Vec<String>)> = answers.into_iter().collect();
    answers.sort_by(|((af, a_status, ar, _), a), ((bf, b_status, br, _), b)| {
        (af, a_status, ar, b.len(), a).cmp(&(bf, b_status, br, a.len(), b))
    });
    Gathered {
        done,
        total,
        answers: answers
            .into_iter()
            .map(|((_, _, _, output), hosts)| (hosts, output.to_vec()))
            .collect(),
        notes: notes
            .into_iter()
            .map(|((_, _, result), hosts)| (result.to_string(), hosts))
            .collect(),
    }
}

/// `web-[01-26] (26)`, as `clush` names the hosts of an output.
fn node_set(hosts: &[String]) -> String {
    let folded = crate::nodeset::fold(hosts);
    if hosts.len() > 1 {
        format!("{folded} ({})", hosts.len())
    } else {
        folded
    }
}

fn load_gathered() -> bool {
    crate::client::storage()
        .and_then(|s| s.get_item(GATHERED_KEY).ok().flatten())
        .is_some_and(|v| v == "true")
}

fn save_gathered(gathered: bool) {
    if let Some(storage) = crate::client::storage() {
        let _ = storage.set_item(GATHERED_KEY, &gathered.to_string());
    }
}

// ------------------------------------------------------------------ feeds

/// Follow the session's raw output (`WatchLive` by session) into `outputs`.
fn follow_output(
    session_id: String,
    outputs: RwSignal<HashMap<String, Vec<u8>>>,
    error: RwSignal<Option<String>>,
) {
    let session = expect_context::<Session>();
    spawn_scoped(async move {
        let request = api::WatchLiveRequest {
            target: Some(watch_live_request::Target::SessionId(session_id)),
        };
        let mut stream = match client().watch_live(authed(request, &session.token())).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                session.check(&status);
                let _ = error.try_set(Some(status.message().to_string()));
                return;
            }
        };
        loop {
            let (batch, end) = next_batch(&mut stream).await;
            let chunks: Vec<api::LiveEntry> = batch
                .into_iter()
                .filter_map(|m| match m.event {
                    Some(live_event::Event::Entry(entry)) if entry.kind == "raw_output" => {
                        Some(entry)
                    }
                    _ => None,
                })
                .collect();
            if !chunks.is_empty() {
                let _ = outputs.try_update(|outputs| {
                    for chunk in chunks {
                        let bytes = outputs.entry(chunk.job_id).or_default();
                        let room = MAX_LIVE_BYTES.saturating_sub(bytes.len());
                        bytes.extend_from_slice(&chunk.data[..chunk.data.len().min(room)]);
                    }
                });
            }
            match end {
                None => {}
                Some(Ok(())) => return,
                Some(Err(status)) => {
                    session.check(&status);
                    let _ = error.try_set(Some(status.message().to_string()));
                    return;
                }
            }
        }
    });
}

fn load_history() -> Vec<String> {
    crate::client::storage()
        .and_then(|s| s.get_item(HISTORY_KEY).ok().flatten())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_history(history: &[String]) {
    if let (Some(storage), Ok(text)) = (crate::client::storage(), serde_json::to_string(history)) {
        let _ = storage.set_item(HISTORY_KEY, &text);
    }
}

const HELP: &str = "Each line runs on every selected host independently, as typed in an SSH \
session (a pseudo-terminal, no automation engine, no lock: it may run during a regular job). \
Built-ins: cd <dir> (checked on the hosts), timeout <30s|10m|1h> (time limit of the next \
commands, now {timeout}), clear, hosts, history, help. Ctrl+C interrupts the running command, \
Ctrl+L clears, ↑/↓ browse the history. Nothing typed reaches a running command (no stdin).";

// ------------------------------------------------------------------ panel

/// The right panel in REPL mode.
#[component]
pub fn ReplPanel(
    repl: Repl,
    /// The hosts a command goes to (also drawn on the map).
    targets: Memo<Targets>,
    /// Each host's definitions' sources (`host_id` → sources).
    #[prop(into)]
    sources: Signal<BTreeMap<String, Vec<String>>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let session_id = repl.session_id.get_untracked();
    // the session's jobs and raw output, for as long as the panel lives
    watch_jobs_of(
        Some(watch_jobs_request::Filter::Origin(session_id.clone())),
        24,
        repl.jobs,
        repl.error,
    );
    follow_output(session_id.clone(), repl.outputs, repl.error);
    let labelled = Signal::derive(move || {
        repl.frozen.with(|hosts| {
            sources.with(|sources| {
                hosts
                    .iter()
                    .flatten()
                    .map(|(id, h)| (id.clone(), labels_of(h, sources.get(id))))
                    .collect::<Vec<(String, HostLabels)>>()
            })
        })
    });

    // sent at once, whatever the number of hosts
    let send = Callback::new(move |out: Outgoing| dispatch(repl, session, out));
    let make = Callback::new(move |(kind, input, mode): (Kind, String, api::Mode)| Cmd {
        command_id: command_id("repl"),
        kind,
        input,
        cwd: if kind == Kind::Raw {
            repl.cwd.get_untracked()
        } else {
            None
        },
        mode,
        hosts: targets.with_untracked(|t| t.selected.clone()),
        at: crate::clock::now(),
        cols: 100,
        note: None,
        refused: None,
        cd_to: None,
    });

    // a raw command over with no live output (it came before the stream,
    // or was lost): its stored output, fetched once, a moment later
    let fetched = StoredValue::new(std::collections::HashSet::<String>::new());
    Effect::new(move |_| {
        let missing: Vec<String> = repl.jobs.with(|jobs| {
            repl.outputs.with(|outputs| {
                jobs.values()
                    .filter(|j| {
                        !crate::live::is_running(&j.state)
                            && j.repl
                                .as_ref()
                                .is_some_and(|r| r.kind == api::ReplKind::Raw as i32)
                            && !outputs.contains_key(&j.job_id)
                    })
                    .map(|j| j.job_id.clone())
                    .filter(|id| fetched.with_value(|f| !f.contains(id)))
                    .collect()
            })
        });
        for id in missing {
            fetched.update_value(|f| {
                f.insert(id.clone());
            });
            spawn_local(async move {
                // the report may not be recorded yet: a few tries
                for _ in 0..6 {
                    gloo_timers_sleep(1500).await;
                    if repl
                        .outputs
                        .try_with_untracked(|o| o.contains_key(&id))
                        .unwrap_or(true)
                    {
                        return;
                    }
                    let request = api::GetReplOutputRequest { job_id: id.clone() };
                    if let Ok(response) = client()
                        .get_repl_output(authed(request, &session.token()))
                        .await
                    {
                        let bytes = response.into_inner().output;
                        let _ = repl.outputs.try_update(|o| {
                            o.entry(id).or_insert(bytes);
                        });
                        return;
                    }
                }
                // never recorded: judged without output
                let _ = repl.outputs.try_update(|o| {
                    o.entry(id).or_default();
                });
            });
        }
    });

    // `cd`: the prompt moves once every host answered the same directory
    Effect::new(move |_| {
        let session_id = repl.session_id.get();
        let pending: Vec<Cmd> = repl.commands.with(|c| {
            c.iter()
                .filter(|c| c.cd_to.is_some() && c.refused.is_none())
                .cloned()
                .collect()
        });
        for cmd in pending {
            let answers: Vec<(bool, Option<String>)> = cmd
                .hosts
                .iter()
                .map(|host| {
                    let id = job_id(&session_id, &cmd.command_id, host);
                    let job = repl.jobs.with(|jobs| jobs.get(&id).cloned());
                    let done = job
                        .as_ref()
                        .is_some_and(|j| !crate::live::is_running(&j.state));
                    let ok = job.as_ref().is_some_and(|j| j.compliance == "succeeded");
                    // a succeeded `cd` is judged on its output: wait for it
                    // (live, or fetched once the job is over)
                    let output = repl.outputs.with(|o| o.get(&id).cloned());
                    let done = done && (!ok || output.is_some());
                    let path = ok
                        .then(|| output.as_deref().and_then(printed_path))
                        .flatten();
                    (done, path)
                })
                .collect();
            if let Some(outcome) = cd_outcome(&answers) {
                repl.commands.update(|commands| {
                    if let Some(c) = commands.iter_mut().find(|c| c.command_id == cmd.command_id) {
                        c.cd_to = None;
                        c.note = Some(match &outcome {
                            Ok(path) => format!("→ {path}"),
                            Err(why) => format!("directory unchanged: {why}"),
                        });
                    }
                });
                match outcome {
                    Ok(path) => {
                        repl.cwd.set(Some(path));
                        repl.cwd_note.set(None);
                    }
                    Err(why) => repl.cwd_note.set(Some(why)),
                }
            }
        }
    });

    view! {
        <div class="repl-panel">
            <div class="host-head">
                <h2>"REPL mode"</h2>
            </div>
            {move || repl.error.get().map(|e| view! { <p class="error small">{e}</p> })}

            <section class="repl-section" aria-label="Hosts">
                <h3><span class="step-n">"1"</span>"Hosts"</h3>
                <crate::selectorinput::SelectorInput
                    selector=Signal::derive(move || repl.selector.get())
                    set_selector=Callback::new(move |text: String| repl.selector.set(text))
                    hosts=labelled
                    all_hosts=true />
                <Show when=move || repl.clicked.with(|c| !c.is_empty())>
                    <div class="chips">
                        <For each=move || repl.clicked.get().into_iter() key=|h| h.clone() let:host>
                            {
                                let id = host.clone();
                                view! { <button class="chip" title="Remove" on:click=move |_| repl.toggle(&id)>{host}" ×"</button> }
                            }
                        </For>
                    </div>
                </Show>
                <p class="small" title="Click hosts on the map to add or remove them">
                    {move || targets.with(|t| {
                        let mut text = format!("{} host{} selected", t.selected.len(), if t.selected.len() == 1 { "" } else { "s" });
                        if !t.excluded.is_empty() {
                            text.push_str(&format!(" · {} excluded", t.excluded.len()));
                        }
                        text
                    })}
                </p>
                <Show when=move || targets.with(|t| !t.excluded.is_empty())>
                    <details class="small">
                        <summary>"Excluded hosts"</summary>
                        <ul>
                            {move || targets.with(|t| t.excluded.iter().map(|(h, why)| view! { <li>{h.clone()}" — "{*why}</li> }).collect_view())}
                        </ul>
                    </details>
                </Show>
            </section>

            <section class="repl-section" aria-label="Run with">
                <h3><span class="step-n">"2"</span>"Run with"</h3>
                <select aria-label="Run with" on:change=move |ev| repl.kind.set(match event_target_value(&ev).as_str() {
                    "ansible" => Kind::Ansible,
                    "raw" => Kind::Raw,
                    _ => Kind::Regent,
                })>
                    {[(Kind::Regent, "regent", "Regent (one attribute)"),
                      (Kind::Ansible, "ansible", "Ansible (one module)"),
                      (Kind::Raw, "raw", "Raw (shell)")]
                        .into_iter()
                        .map(|(kind, value, label)| view! {
                            <option value=value selected=move || repl.kind.get() == kind>{label}</option>
                        })
                        .collect_view()}
                </select>
            </section>

            <section class="repl-section repl-details" aria-label="Command">
                <h3><span class="step-n">"3"</span>"Command"</h3>
                {move || match repl.kind.get() {
                    Kind::Raw => view! { <Terminal repl targets make send /> }.into_any(),
                    Kind::Regent => view! { <RegentForm repl make send /> }.into_any(),
                    Kind::Ansible => view! { <AnsibleForm repl make send /> }.into_any(),
                }}
                {move || repl.commands.with(|c| c.last().and_then(|c| c.refused.clone().map(|why| (command_line(c), why))))
                    .map(|(line, why)| view! { <p class="error small">{format!("{line}: not sent: {why}")}</p> })}
            </section>

        </div>
    }
}

/// A command ready to go: what the transcript shows, what api gets.
#[derive(Clone, Debug, PartialEq)]
pub struct Outgoing {
    pub cmd: Cmd,
    /// The input sent (raw: the line; Regent: YAML; Ansible: the call).
    pub wire: String,
    /// Ansible's `become` (one-line form).
    pub r#become: bool,
}

/// Send a command (`ReplRun`) and add it to the transcript.
fn dispatch(repl: Repl, session: Session, out: Outgoing) {
    let Outgoing {
        cmd,
        wire,
        r#become,
    } = out;
    let request = api::ReplRunRequest {
        command_id: cmd.command_id.clone(),
        session_id: repl.session_id.get_untracked(),
        selector: Some(host_selector(
            &repl.selector.get_untracked(),
            &repl.clicked.get_untracked(),
        )),
        kind: cmd.kind.api() as i32,
        mode: cmd.mode as i32,
        input: wire,
        cwd: cmd.cwd.clone().unwrap_or_default(),
        cols: u32::from(cmd.cols),
        rows: 24,
        r#become,
        timeout_sec: repl.timeout_sec.get_untracked(),
        pool: String::new(),
    };
    let id = cmd.command_id.clone();
    repl.commands.update(|c| c.push(cmd));
    spawn_local(async move {
        if let Err(status) = client().repl_run(authed(request, &session.token())).await {
            session.check(&status);
            let _ = repl.commands.try_update(|commands| {
                if let Some(sent) = commands.iter_mut().find(|c| c.command_id == id) {
                    sent.cd_to = None;
                    sent.refused = Some(status.message().to_string());
                }
            });
        }
    });
}

// ------------------------------------------------------------------ raw

/// `cd <dir>` as sent: `pwd` prints where it led (`~` stays expandable).
pub fn cd_line(dir: &str) -> String {
    let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    if dir == "~" {
        "cd && pwd".to_string()
    } else if let Some(rest) = dir.strip_prefix("~/") {
        format!("cd -- ~/{} && pwd", quote(rest))
    } else {
        format!("cd -- {} && pwd", quote(dir))
    }
}

/// The raw mode: a terminal.
#[component]
fn Terminal(
    repl: Repl,
    targets: Memo<Targets>,
    make: Callback<(Kind, String, api::Mode), Cmd>,
    send: Callback<Outgoing>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let line = RwSignal::new(String::new());
    let history = RwSignal::new(load_history());
    // position while browsing the history with ↑ / ↓
    let browsing = RwSignal::new(None::<usize>);
    let input_ref = NodeRef::<leptos::html::Input>::new();
    let answer = move |input: &str, text: String| {
        let mut cmd = make.run((Kind::Raw, input.to_string(), api::Mode::Apply));
        cmd.hosts = Vec::new();
        cmd.note = Some(text);
        repl.commands.update(|c| c.push(cmd));
    };
    let submit = move || {
        let text = line.get_untracked();
        if text.trim().is_empty() {
            return;
        }
        line.set(String::new());
        browsing.set(None);
        history.update(|h| {
            if h.last() != Some(&text) {
                h.push(text.clone());
            }
            if h.len() > MAX_HISTORY {
                let excess = h.len() - MAX_HISTORY;
                h.drain(..excess);
            }
            save_history(h);
        });
        let selected = targets.with_untracked(|t| t.selected.len());
        match builtin(&text) {
            Some(Builtin::Clear) => repl.commands.update(|c| c.retain(|c| !c.hosts.is_empty())),
            Some(Builtin::Help) => answer(
                &text,
                HELP.replace(
                    "{timeout}",
                    &format!("{}s", repl.timeout_sec.get_untracked()),
                ),
            ),
            Some(Builtin::Hosts) => answer(
                &text,
                targets.with_untracked(|t| {
                    if t.selected.is_empty() {
                        "no host selected".to_string()
                    } else {
                        t.selected.join("  ")
                    }
                }),
            ),
            Some(Builtin::History) => answer(
                &text,
                history.with_untracked(|h| {
                    h.iter()
                        .enumerate()
                        .map(|(i, l)| format!("{:>4}  {l}", i + 1))
                        .collect::<Vec<_>>()
                        .join("\n")
                }),
            ),
            Some(Builtin::Timeout(Some(seconds))) => {
                repl.timeout_sec.set(seconds);
                answer(
                    &text,
                    format!("time limit of the next commands: {seconds}s"),
                );
            }
            Some(Builtin::Timeout(None)) => answer(
                &text,
                format!(
                    "timeout <30s|10m|1h> (1 s to 24 h); now {}s",
                    repl.timeout_sec.get_untracked()
                ),
            ),
            _ if selected == 0 => answer(
                &text,
                "no host selected: choose targets above, or click hosts on the map".to_string(),
            ),
            Some(Builtin::Cd(dir)) => {
                let mut cmd = make.run((Kind::Raw, text.clone(), api::Mode::Apply));
                cmd.cd_to = Some(dir.clone());
                send.run(Outgoing {
                    cmd,
                    wire: cd_line(&dir),
                    r#become: false,
                });
            }
            None => {
                let cmd = make.run((Kind::Raw, text.clone(), api::Mode::Apply));
                send.run(Outgoing {
                    cmd,
                    wire: text,
                    r#become: false,
                });
            }
        }
    };
    // Ctrl+C: the latest raw command's unfinished jobs are cancelled
    let interrupt = move || {
        let session_id = repl.session_id.get_untracked();
        let Some(cmd) = repl.commands.with_untracked(|c| {
            c.iter()
                .rev()
                .find(|c| c.kind == Kind::Raw && !c.hosts.is_empty())
                .cloned()
        }) else {
            return;
        };
        let running: Vec<String> = repl.jobs.with_untracked(|jobs| {
            cmd.hosts
                .iter()
                .map(|h| job_id(&session_id, &cmd.command_id, h))
                .filter(|id| {
                    jobs.get(id)
                        .is_none_or(|j| crate::live::is_running(&j.state))
                })
                .collect()
        });
        for job in running {
            let request = api::CancelJobRequest {
                command_id: command_id("cancel"),
                job_id: job,
            };
            spawn_local(async move {
                if let Err(status) = client().cancel_job(authed(request, &session.token())).await {
                    session.check(&status);
                }
            });
        }
    };
    let keydown = move |ev: web_sys::KeyboardEvent| {
        let key = ev.key();
        if ev.ctrl_key() && key == "c" {
            ev.prevent_default();
            interrupt();
        } else if ev.ctrl_key() && key == "l" {
            ev.prevent_default();
            repl.commands.update(|c| c.retain(|c| !c.hosts.is_empty()));
        } else if key == "Enter" {
            ev.prevent_default();
            submit();
        } else if key == "ArrowUp" || key == "ArrowDown" {
            ev.prevent_default();
            let len = history.with_untracked(Vec::len);
            if len == 0 {
                return;
            }
            let next = match (browsing.get_untracked(), key.as_str()) {
                (None, "ArrowUp") => Some(len - 1),
                (None, _) => None,
                (Some(i), "ArrowUp") => Some(i.saturating_sub(1)),
                (Some(i), _) if i + 1 < len => Some(i + 1),
                (Some(_), _) => None,
            };
            browsing.set(next);
            line.set(
                next.and_then(|i| history.with_untracked(|h| h.get(i).cloned()))
                    .unwrap_or_default(),
            );
        } else if key == "Tab" {
            ev.prevent_default();
            let typed = line.get_untracked();
            let matches: Vec<&str> = BUILTINS
                .iter()
                .copied()
                .filter(|b| b.starts_with(typed.trim()))
                .collect();
            if let [only] = matches.as_slice() {
                line.set(format!("{only} "));
            }
        }
    };
    let prompt = move || {
        let cwd = repl.cwd.get().unwrap_or_else(|| "~".to_string());
        let note = if repl.cwd_note.with(Option::is_some) {
            " (?)"
        } else {
            ""
        };
        format!("{cwd}{note} $")
    };
    view! {
        <div class="term" title="Type help for the built-ins"
            on:click=move |_| { if let Some(input) = input_ref.get() { let _ = input.focus(); } }>
            <div class="term-prompt">
                <span class="prompt" title=move || repl.cwd_note.get().unwrap_or_default()>{prompt}</span>
                <input node_ref=input_ref class="term-input" spellcheck="false" autocomplete="off"
                    prop:value=move || line.get()
                    on:input=move |ev| line.set(event_target_value(&ev))
                    on:keydown=keydown />
            </div>
            // the latest built-in's answer (`help`, `hosts`, `cd` …), until the next line
            {move || repl.commands.with(|c| c.last().and_then(|c| {
                let answer = c.note.clone()?;
                Some(if c.hosts.is_empty() { answer } else { format!("{}: {answer}", c.input) })
            })).map(|note| view! { <pre class="term-note">{note}</pre> })}
        </div>
    }
}

// ------------------------------------------------------------------ Regent

const PLACEHOLDER: &str = r#"Name: motd present
Become: !None
Detail: !LineInFile
  FilePath: /etc/motd
  State: !Present
    Create: true
  Line: !Raw "Managed by regency"
"#;

/// The Regent mode: one attribute (or a few), built or written as YAML.
#[component]
fn RegentForm(
    repl: Repl,
    make: Callback<(Kind, String, api::Mode), Cmd>,
    send: Callback<Outgoing>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let builder = RwSignal::new(false);
    let yaml = RwSignal::new(String::new());
    let data = RwSignal::new(Value::Array(Vec::new()));
    let schema = RwSignal::new(None::<Arc<Schema>>);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    spawn_scoped(async move {
        let Ok(response) = client()
            .get_attribute_schema(authed(api::GetAttributeSchemaRequest {}, &session.token()))
            .await
        else {
            return;
        };
        let response = response.into_inner();
        if let Ok(root) = serde_json::from_str::<Value>(&response.schema_json) {
            let loaded = Schema::new(root);
            let _ = data.try_set(Value::Array(vec![loaded.blank_for(loaded.root())]));
            let _ = schema.try_set(Some(Arc::new(loaded)));
        }
    });
    let switch = move |to_builder: bool| {
        error.set(None);
        spawn_local(async move {
            let converted = if to_builder {
                let text = yaml.get_untracked();
                if text.trim().is_empty() {
                    let _ = builder.try_set(true);
                    return;
                }
                crate::builder::convert(session, crate::builder::Input::Yaml(text))
                    .await
                    .and_then(|(_, json, _)| {
                        serde_json::from_str::<Value>(&json).map_err(|e| e.to_string())
                    })
                    .map(|value| {
                        let _ = data.try_set(strip_nulls(value));
                    })
            } else {
                let json = data.with_untracked(|d| d.to_string());
                crate::builder::convert(session, crate::builder::Input::Json(json))
                    .await
                    .map(|(text, _, _)| {
                        let _ = yaml.try_set(text);
                    })
            };
            match converted {
                Ok(()) => {
                    let _ = builder.try_set(to_builder);
                }
                Err(e) => {
                    let _ = error.try_set(Some(e));
                }
            }
        });
    };
    let run = move |mode: api::Mode| {
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let text = if builder.get_untracked() {
                let json = data.with_untracked(|d| d.to_string());
                match crate::builder::convert(session, crate::builder::Input::Json(json)).await {
                    Ok((text, _, None)) => Ok(text),
                    Ok((_, _, Some(problem))) | Err(problem) => Err(problem),
                }
            } else {
                Ok(yaml.get_untracked())
            };
            match text {
                Ok(text) if !text.trim().is_empty() => {
                    let cmd = make.run((Kind::Regent, text.clone(), mode));
                    if cmd.hosts.is_empty() {
                        let _ = error.try_set(Some("no host selected".into()));
                    } else {
                        send.run(Outgoing {
                            cmd,
                            wire: text,
                            r#become: false,
                        });
                    }
                }
                Ok(_) => {
                    let _ = error.try_set(Some("no attribute written".into()));
                }
                Err(problem) => {
                    let _ = error.try_set(Some(problem));
                }
            }
            let _ = busy.try_set(false);
        });
    };
    let _ = repl;
    view! {
        <div class="modes" role="tablist">
            <button type="button" role="tab" class:active=move || builder.get()
                disabled=move || schema.with(Option::is_none)
                on:click=move |_| if !builder.get_untracked() { switch(true) }>"Builder"</button>
            <button type="button" role="tab" class:active=move || !builder.get()
                on:click=move |_| if builder.get_untracked() { switch(false) }>"Code"</button>
        </div>
        {move || match (builder.get(), schema.get()) {
            (true, Some(schema)) => view! { <AttributeBuilder schema data /> }.into_any(),
            _ => view! {
                <crate::code::CodeEditor rows=8 language="yaml" placeholder=PLACEHOLDER
                            value=yaml on_change=Callback::new(move |v: String| yaml.set(v)) />
            }.into_any(),
        }}
        {move || error.get().map(|e| view! { <p class="error small">{e}</p> })}
        <div class="actions">
            <button disabled=move || busy.get() on:click=move |_| run(api::Mode::Assess)>"Assess"</button>
            <button class="primary apply" disabled=move || busy.get() on:click=move |_| run(api::Mode::Apply)>"Apply"</button>
        </div>
    }
}

// ------------------------------------------------------------------ Ansible

/// The Ansible mode: one module call.
#[component]
fn AnsibleForm(
    repl: Repl,
    make: Callback<(Kind, String, api::Mode), Cmd>,
    send: Callback<Outgoing>,
) -> impl IntoView {
    let yaml_form = RwSignal::new(false);
    let text = RwSignal::new(String::new());
    let become_ = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let run = move |mode: api::Mode| {
        error.set(None);
        let input = text.get_untracked();
        if input.trim().is_empty() {
            error.set(Some("no module call written".into()));
            return;
        }
        let cmd = make.run((Kind::Ansible, input.clone(), mode));
        if cmd.hosts.is_empty() {
            error.set(Some("no host selected".into()));
            return;
        }
        send.run(Outgoing {
            cmd,
            wire: input,
            r#become: become_.get_untracked(),
        });
    };
    let _ = repl;
    view! {
        <div class="modes" role="tablist">
            <button type="button" role="tab" class:active=move || !yaml_form.get()
                on:click=move |_| yaml_form.set(false)>"Line"</button>
            <button type="button" role="tab" class:active=move || yaml_form.get()
                on:click=move |_| yaml_form.set(true)>"YAML"</button>
        </div>
        {move || if yaml_form.get() {
            view! {
                <crate::code::CodeEditor rows=7 language="yaml" placeholder="Module: ansible.builtin.copy\nArgs:\n  dest: /etc/motd\n  content: |\n    Managed by regency\nBecome: true"
                            value=text on_change=Callback::new(move |v: String| text.set(v)) />
            }.into_any()
        } else {
            view! {
                <input class="mono" spellcheck="false" placeholder="apt name=htop state=present"

                    prop:value=move || text.get()
                    on:input=move |ev| text.set(event_target_value(&ev))
                    on:keydown=move |ev: web_sys::KeyboardEvent| if ev.key() == "Enter" { ev.prevent_default(); run(api::Mode::Assess) } />
                <label class="inline"><input type="checkbox" prop:checked=move || become_.get()
                    on:change=move |ev| become_.set(event_target_checked(&ev)) />"become"</label>
            }.into_any()
        }}
        {move || error.get().map(|e| view! { <p class="error small">{e}</p> })}
        <div class="actions">
            <button on:click=move |_| run(api::Mode::Assess)>"Check"</button>
            <button class="primary apply" on:click=move |_| run(api::Mode::Apply)>"Run"</button>
        </div>
    }
}

// ------------------------------------------------------------------ results

/// What a command was, for its line in the results.
fn command_line(cmd: &Cmd) -> String {
    match cmd.kind {
        Kind::Raw => format!(
            "{} $ {}",
            cmd.cwd.clone().unwrap_or_else(|| "~".into()),
            cmd.input
        ),
        Kind::Regent | Kind::Ansible => format!(
            "{} {} · {}",
            if cmd.kind == Kind::Regent {
                "Regent"
            } else {
                "Ansible"
            },
            match (cmd.kind, cmd.mode == api::Mode::Apply) {
                (Kind::Regent, true) => "Apply",
                (Kind::Regent, false) => "Assess",
                (_, true) => "Run",
                (_, false) => "Check",
            },
            cmd.input.lines().next().unwrap_or_default()
        ),
    }
}

/// `None`: no command sent to the host yet.
fn host_class(dot: Option<Dot>) -> &'static str {
    dot.map_or("not-run", dot_class)
}

fn dot_class(dot: Dot) -> &'static str {
    match dot {
        Dot::Ok => "ok",
        Dot::Changed => "changed",
        Dot::Failed => "failed",
        Dot::Running | Dot::Pending => "running",
    }
}

/// The session's commands sent to hosts (built-in answers left out).
fn sent(commands: &[Cmd]) -> Vec<Cmd> {
    commands
        .iter()
        .filter(|c| !c.hosts.is_empty())
        .cloned()
        .collect()
}

/// A host's tooltip: what a sysadmin checks first (its engine, its state,
/// its labels, how it is managed), one per line.
fn host_details(host: &api::HostSummary) -> String {
    let mut parts = vec![host.host_id.clone()];
    parts.push(if crate::pages::engine_of(host) == "ansible" {
        "Ansible".into()
    } else {
        "Regent".into()
    });
    parts.push(if host.compliance.is_empty() {
        "unknown".into()
    } else {
        host.compliance.replace('_', " ")
    });
    if !host.agent.is_empty() {
        parts.push(format!("agent {}", host.agent));
    }
    match host.assignments.len() {
        0 => parts.push("unassigned".into()),
        1 => parts.push("1 assignment".into()),
        n => parts.push(format!("{n} assignments")),
    }
    let mut labels: Vec<String> = host
        .labels
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    labels.sort();
    if !labels.is_empty() {
        parts.extend(labels);
    }
    if host.state_at > 0 {
        parts.push(format!("last report {}", format_ms(host.state_at)));
    }
    parts.join("\n")
}

/// The REPL results, below the map and the right panel: the session's hosts
/// on the left, filtered by labels and latest outcome; on the right, the
/// commands' outcomes on the host picked, newest first. That host is
/// highlighted on the map.
#[component]
pub fn ReplResults(
    repl: Repl,
    /// Each host's definitions' sources (for its labels).
    #[prop(into)]
    sources: Signal<BTreeMap<String, Vec<String>>>,
    targets: Memo<Targets>,
) -> impl IntoView {
    // the host picked in the list
    let anchor = RwSignal::new(None::<String>);
    // the results' own filters: a label selector and a state (a part of the
    // bar clicked)
    let filter = RwSignal::new(String::new());
    let state = RwSignal::new(None::<Dot>);
    let labelled = Memo::new(move |_| {
        repl.frozen.with(|hosts| {
            sources.with(|sources| {
                hosts
                    .iter()
                    .flatten()
                    .map(|(id, h)| (id.clone(), labels_of(h, sources.get(id))))
                    .collect::<Vec<(String, HostLabels)>>()
            })
        })
    });
    let commands = Memo::new(move |_| repl.commands.with(|c| sent(c)));
    // each host's latest outcome, for the bar and the state filter
    let latest = Memo::new(move |_| {
        let session_id = repl.session_id.get();
        commands.with(|commands| {
            repl.jobs.with(|jobs| {
                latest_dots(commands, |cmd, host| {
                    dot_of(jobs.get(&job_id(&session_id, &cmd.command_id, host)))
                })
            })
        })
    });
    let next = Memo::new(move |_| {
        targets.with(|t| t.selected.iter().cloned().collect::<BTreeSet<String>>())
    });
    // the hosts of the panel: the next command's and the session's
    let present =
        Memo::new(move |_| latest.with(|l| next.with(|n| n | &l.keys().cloned().collect())));
    // the filters suggest their labels and values, nothing else
    let present_labels = Signal::derive(move || {
        present.with(|present| {
            labelled.with(|labels| {
                labels
                    .iter()
                    .filter(|(id, _)| present.contains(id))
                    .cloned()
                    .collect::<Vec<_>>()
            })
        })
    });
    // those the selector keeps (the bar counts the ones with a result)
    let kept = Memo::new(move |_| labelled.with(|l| by_selector(present.get(), l, &filter.get())));
    let counts =
        Memo::new(move |_| kept.with(|kept| latest.with(|latest| bar_counts(kept, latest))));
    let listed = Memo::new(move |_| {
        let wanted = state.get();
        next.with(|next| {
            latest.with(|latest| kept.with(|kept| Listed::of(next, latest, kept, wanted)))
        })
    });
    let (next_page, others_page) = (RwSignal::new(0usize), RwSignal::new(0usize));
    // another filter or other targets: from the first page again
    Effect::new(move |_| {
        filter.track();
        state.track();
        next.track();
        next_page.set(0);
        others_page.set(0);
    });
    // the host picked, else the first one with a result
    let shown = Memo::new(move |_| {
        listed.with(|listed| {
            anchor
                .get()
                .filter(|host| listed.hosts().any(|h| h == host))
                .or_else(|| {
                    latest.with(|latest| listed.hosts().find(|h| latest.contains_key(*h)).cloned())
                })
        })
    });
    let gathered = RwSignal::new(load_gathered());
    // the hosts of the output picked in the gathered results
    let picked = RwSignal::new(Vec::<String>::new());
    // the map follows the host shown, or the output picked
    Effect::new(move |_| {
        let host = shown.get();
        let with_same_output = picked.with(|hosts| {
            (gathered.get() && host.as_ref().is_some_and(|h| hosts.contains(h)))
                .then(|| hosts.clone())
        });
        repl.shown
            .set(with_same_output.unwrap_or_else(|| host.iter().cloned().collect()));
        repl.focus.set(host);
    });
    let details = Callback::new(move |host: String| {
        repl.frozen.with(|hosts| {
            hosts
                .as_ref()
                .and_then(|hosts| hosts.get(&host))
                .map_or_else(|| host.clone(), host_details)
        })
    });
    // the output boxes (raw: split and tabbed like an editor's)
    let layout = RwSignal::new(load_panes(&repl.session_id.get_untracked()));
    Effect::new(move |previous: Option<String>| {
        let session_id = repl.session_id.get();
        if previous.is_some_and(|p| p != session_id) {
            layout.set(load_panes(&session_id));
        }
        session_id
    });
    Effect::new(move |_| {
        let session_id = repl.session_id.get_untracked();
        layout.with(|l| save_panes(&session_id, l));
    });
    let dragging = RwSignal::new(None::<Dragged>);
    let shape = Memo::new(move |_| layout.with(|l| l.shape()));
    let host_view = Callback::new(move |host: String| {
        let id = host.clone();
        let not_run = move || {
            (!latest.with(|latest| latest.contains_key(&id)))
                .then(|| view! { <p class="muted small">"Not run"</p> })
        };
        let outputs = move || {
            let session_id = repl.session_id.get();
            commands.with(|commands| {
                repl.jobs.with(|jobs| {
                    repl.outputs.with(|outputs| {
                        commands
                            .iter()
                            .filter(|c| c.hosts.contains(&host))
                            .rev()
                            .map(|cmd| {
                                let outcome = outcome_of(cmd, &host, &session_id, jobs, outputs);
                                view! { <OutcomeView line=command_line(cmd) at=format_ms(cmd.at as i64) outcome cols=cmd.cols /> }
                            })
                            .collect_view()
                    })
                })
            })
        };
        view! {
            <div class="repl-tab-body">
                {not_run}
                <div class="term repl-outcomes">{outputs}</div>
            </div>
        }
        .into_any()
    });
    let kept_hosts =
        Memo::new(move |_| listed.with(|l| l.hosts().cloned().collect::<BTreeSet<String>>()));
    // picked again: no longer highlighted
    let pick_output = Callback::new(move |hosts: Vec<String>| {
        if picked.with_untracked(|p| *p == hosts) {
            picked.set(Vec::new());
        } else {
            anchor.set(hosts.first().cloned());
            picked.set(hosts);
        }
    });
    let gathered_view = move || {
        let outcomes = NodeRef::<leptos::html::Div>::new();
        // the newest command is on top
        Effect::new(move |_| {
            commands.with(|c| c.len());
            if let Some(div) = outcomes.get() {
                div.set_scroll_top(0);
            }
        });
        view! {
            <div class="repl-tab-body">
                <Show when=move || commands.with(|c| c.is_empty())>
                    <p class="muted small">"No output yet."</p>
                </Show>
                <div class="term repl-outcomes" node_ref=outcomes
                    class:hidden=move || commands.with(|c| c.is_empty())>
                    <For each=move || commands.with(|c| c.iter().rev().cloned().collect::<Vec<_>>())
                        key=|cmd| (cmd.command_id.clone(), cmd.refused.clone()) let:cmd>
                        <GatheredView repl cmd kept=kept_hosts shown pick=pick_output />
                    </For>
                </div>
            </div>
        }
        .into_any()
    };
    let preview = Callback::new(move |()| {
        if gathered.get() {
            return gathered_view();
        }
        match shown.get() {
            Some(host) => host_view.run(host),
            None => view! { <p class="muted small">"No output yet."</p> }.into_any(),
        }
    });
    let preview_host = Memo::new(move |_| if gathered.get() { None } else { shown.get() });
    let host_dot =
        Callback::new(move |host: String| latest.with(|latest| latest.get(&host).copied()));
    let boxes = Boxes {
        layout,
        dragging,
        hover: RwSignal::new(None),
        preview,
        shown: preview_host,
        gathered,
        host: host_view,
        host_dot,
        details,
    };
    let drag_host = move |ev: &web_sys::DragEvent, host: &str| {
        start_drag(ev, host);
        dragging.set(Some(Dragged::Host(host.to_string())));
    };
    let drag_end = move || {
        dragging.set(None);
        boxes.hover.set(None);
    };
    let segment = move |dot: Dot, class: &'static str, label: &'static str| {
        view! {
            <button type="button" class=class
                class:chosen=move || state.get() == Some(dot)
                class:dimmed=move || state.get().is_some_and(|s| s != dot)
                style=move || counts.with(|c| {
                    let total: usize = c.values().sum();
                    let n = c.get(&dot).copied().unwrap_or(0);
                    if total == 0 || n == 0 { "display:none".to_string() } else { format!("flex-grow:{n}") }
                })
                title=move || {
                    let n = counts.with(|c| c.get(&dot).copied().unwrap_or(0));
                    if state.get() == Some(dot) {
                        format!("{label}: {n} (click: show all again)")
                    } else {
                        format!("{label}: {n} (click: show only these)")
                    }
                }
                on:click=move |_| state.update(|s| *s = if *s == Some(dot) { None } else { Some(dot) })>
            </button>
        }
    };
    let row = move |host: String| {
        let (id, dot, tip) = (host.clone(), host.clone(), host.clone());
        let not_run = host.clone();
        let dragged = host.clone();
        let href = crate::links::host_url(&host);
        let pick = {
            let host = host.clone();
            move || {
                anchor.set(Some(host.clone()));
                layout.update(|l| l.reveal_preview());
            }
        };
        let pick_by_key = pick.clone();
        view! {
            <div role="tab" tabindex="0"
                class=move || format!("repl-tab {}", host_class(host_dot.run(dot.clone())))
                class:active=move || shown.with(|s| s.as_deref() == Some(id.as_str()))
                title=move || details.run(tip.clone())
                draggable="true"
                on:dragstart=move |ev: web_sys::DragEvent| drag_host(&ev, &dragged)
                on:dragend=move |_| drag_end()
                on:click=move |ev: web_sys::MouseEvent| if !on_link(&ev) { pick() }
                on:keydown=move |ev: web_sys::KeyboardEvent| {
                    if matches!(ev.key().as_str(), "Enter" | " ") && !on_link(&ev) {
                        ev.prevent_default();
                        pick_by_key();
                    }
                }>
                <span class="repl-tab-dot"></span>
                // not dragged as a link: the row is
                <a href=href draggable="false">{host}</a>
                {move || host_dot.run(not_run.clone()).is_none().then(|| view! { <span class="repl-tab-note">"not run"</span> })}
            </div>
        }
    };
    view! {
        <div class="repl-results">
            // left: where the action stands, filters, hosts
            <div class="repl-results-left">
                <div class="repl-results-head">
                    <h3 title="Hosts done / hosts of the session">{move || latest.with(|latest| {
                        let done = latest.values().filter(|d| !matches!(d, Dot::Pending | Dot::Running)).count();
                        format!("Results ({done} / {})", latest.len())
                    })}</h3>
                    <div class="repl-results-bar">
                        <div class="run-bar repl-bar">
                            {segment(Dot::Ok, "ok", "Succeeded / compliant")}
                            {segment(Dot::Changed, "changed", "Changed / non compliant")}
                            {segment(Dot::Failed, "bad", "Failed")}
                            {segment(Dot::Running, "running", "Running")}
                            {segment(Dot::Pending, "pending", "Pending")}
                        </div>
                    </div>
                </div>
                <div class="repl-results-filter">
                    <crate::selectorinput::SelectorInput
                        selector=Signal::derive(move || filter.get())
                        set_selector=Callback::new(move |text: String| filter.set(text))
                        hosts=present_labels />
                </div>
                <label class="repl-gathered small"
                    title="Hosts with the same output shown once, when all are done (like clush -b)">
                    <input type="checkbox" prop:checked=move || gathered.get()
                        on:change=move |ev| {
                            let on = event_target_checked(&ev);
                            save_gathered(on);
                            gathered.set(on);
                            layout.update(|l| l.reveal_preview());
                        } />
                    " Gather identical output"
                </label>
                <div class="repl-matching">
                    <h4 title="The hosts your next command goes to">
                        {move || listed.with(|l| format!("Next command · {}", shown_of(l.next.len(), l.next_total)))}
                    </h4>
                    <Show when=move || listed.with(|l| l.next_total == 0)>
                        <p class="muted small">"No host selected"</p>
                    </Show>
                    <div class="repl-tabs" role="tablist">
                        <For each=move || listed.with(|l| l.next[page_range(l.next.len(), next_page.get())].to_vec()) key=|host| host.clone() let:host>
                            {row(host)}
                        </For>
                    </div>
                    <Pager len=Signal::derive(move || listed.with(|l| l.next.len())) page=next_page />
                    <Show when=move || listed.with(|l| l.others_total != 0)>
                        <h4 title="Hosts of this session the next command does not go to">
                            {move || listed.with(|l| format!("Not targeted · {}", shown_of(l.others.len(), l.others_total)))}
                        </h4>
                        <div class="repl-tabs repl-others" role="tablist">
                            <For each=move || listed.with(|l| l.others[page_range(l.others.len(), others_page.get())].to_vec()) key=|host| host.clone() let:host>
                                {row(host)}
                            </For>
                        </div>
                        <Pager len=Signal::derive(move || listed.with(|l| l.others.len())) page=others_page />
                    </Show>
                </div>
            </div>
            // right: the outputs, in boxes split and tabbed like an editor's
            <div class="repl-results-right pane-root">
                {move || if repl.kind.get() == Kind::Raw {
                    render_node(shape.get(), boxes)
                } else {
                    preview.run(())
                }}
            </div>
        </div>
    }
}

// ------------------------------------------------------------------ output boxes

/// What is dragged onto the output boxes.
#[derive(Clone, Debug, PartialEq)]
enum Dragged {
    Host(String),
    Tab { group: u32, index: usize },
}

/// The output boxes' layout of the last session, kept per browser.
const PANES_KEY: &str = "regency.repl.panes";

fn load_panes(session_id: &str) -> Layout {
    crate::client::storage()
        .and_then(|s| s.get_item(PANES_KEY).ok().flatten())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|v| v["session"].as_str() == Some(session_id))
        .and_then(|v| serde_json::from_value(v["layout"].clone()).ok())
        .unwrap_or_default()
}

fn save_panes(session_id: &str, layout: &Layout) {
    if let Some(storage) = crate::client::storage() {
        let value = serde_json::json!({ "session": session_id, "layout": layout });
        let _ = storage.set_item(PANES_KEY, &value.to_string());
    }
}

fn start_drag(ev: &web_sys::DragEvent, text: &str) {
    if let Some(dt) = ev.data_transfer() {
        dt.set_effect_allowed("copyMove");
        let _ = dt.set_data("text/plain", text);
    }
}

/// Whether an event comes from a link, which the app follows itself.
fn on_link(ev: &web_sys::Event) -> bool {
    ev.target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .is_some_and(|e| matches!(e.closest("a[href]"), Ok(Some(_))))
}

/// What the boxes need, passed down the layout tree.
#[derive(Clone, Copy)]
struct Boxes {
    layout: RwSignal<Layout>,
    dragging: RwSignal<Option<Dragged>>,
    hover: RwSignal<Option<(u32, Zone)>>,
    preview: Callback<(), AnyView>,
    /// The host the preview tab shows (none when the results are gathered).
    shown: Memo<Option<String>>,
    gathered: RwSignal<bool>,
    host: Callback<String, AnyView>,
    host_dot: Callback<String, Option<Dot>>,
    /// A host's tooltip.
    details: Callback<String, String>,
}

impl Boxes {
    fn drop_on(&self, group: u32, zone: Zone) {
        let Some(dragged) = self.dragging.get_untracked() else {
            return;
        };
        self.layout.update(|layout| match dragged {
            Dragged::Host(host) => layout.drop_pane(group, zone, Pane::Host(host)),
            Dragged::Tab { group: from, index } => layout.move_tab(from, index, group, zone),
        });
        self.dragging.set(None);
        self.hover.set(None);
    }
}

fn render_node(node: Node, boxes: Boxes) -> AnyView {
    match node {
        Node::Group(group) => render_group(group, boxes),
        Node::Split {
            id,
            dir,
            ratio: _,
            first,
            second,
        } => {
            let row = dir == Dir::Row;
            let ratio = move || boxes.layout.with(|l| l.ratio(id)).unwrap_or(0.5);
            let resizing = StoredValue::new(None::<web_sys::DomRect>);
            view! {
                <div class=if row { "pane-split row" } else { "pane-split column" }>
                    <div class="pane-part" style=move || format!("flex: {} 1 0", ratio())>
                        {render_node(*first, boxes)}
                    </div>
                    <div class="pane-divider" title="Drag to resize"
                        on:pointerdown=move |ev: web_sys::PointerEvent| {
                            if ev.button() != 0 {
                                return;
                            }
                            ev.prevent_default();
                            let Some(el) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else {
                                return;
                            };
                            let _ = el.set_pointer_capture(ev.pointer_id());
                            resizing.set_value(el.parent_element().map(|p| p.get_bounding_client_rect()));
                        }
                        on:pointermove=move |ev: web_sys::PointerEvent| {
                            if let Some(rect) = resizing.get_value() {
                                let share = if row {
                                    (ev.client_x() as f64 - rect.left()) / rect.width().max(1.0)
                                } else {
                                    (ev.client_y() as f64 - rect.top()) / rect.height().max(1.0)
                                };
                                boxes.layout.update(|l| l.set_ratio(id, share));
                            }
                        }
                        on:pointerup=move |_| resizing.set_value(None)
                        on:pointercancel=move |_| resizing.set_value(None)>
                    </div>
                    <div class="pane-part" style=move || format!("flex: {} 1 0", 1.0 - ratio())>
                        {render_node(*second, boxes)}
                    </div>
                </div>
            }
            .into_any()
        }
    }
}

fn render_group(group: panes::Group, boxes: Boxes) -> AnyView {
    let id = group.id;
    let active = move || boxes.layout.with(|l| l.active_of(id)).unwrap_or(0);
    let tabs = group.tabs.clone();
    let shown = group.tabs;
    let over = move |ev: web_sys::DragEvent, center_only: bool| {
        if boxes.dragging.with_untracked(|d| d.is_none()) {
            return;
        }
        ev.prevent_default();
        ev.stop_propagation();
        let zone = if center_only {
            Zone::Center
        } else {
            let Some(el) = ev
                .current_target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            else {
                return;
            };
            let rect = el.get_bounding_client_rect();
            panes::zone_at(
                ev.client_x() as f64 - rect.left(),
                ev.client_y() as f64 - rect.top(),
                rect.width(),
                rect.height(),
            )
        };
        if boxes.hover.get_untracked() != Some((id, zone)) {
            boxes.hover.set(Some((id, zone)));
        }
    };
    let leave = move |ev: web_sys::DragEvent| {
        let inside = match (
            ev.current_target()
                .and_then(|t| t.dyn_into::<web_sys::Node>().ok()),
            ev.related_target()
                .and_then(|t| t.dyn_into::<web_sys::Node>().ok()),
        ) {
            (Some(el), Some(to)) => el.contains(Some(&to)),
            _ => false,
        };
        if !inside
            && boxes
                .hover
                .with_untracked(|h| h.is_some_and(|(g, _)| g == id))
        {
            boxes.hover.set(None);
        }
    };
    let drop = move |ev: web_sys::DragEvent| {
        ev.prevent_default();
        ev.stop_propagation();
        if let Some((group, zone)) = boxes.hover.get_untracked().filter(|(g, _)| *g == id) {
            boxes.drop_on(group, zone);
        }
    };
    view! {
        <div class="pane-box"
            on:dragover=move |ev| over(ev, false)
            on:dragleave=leave
            on:drop=drop>
            <div class="pane-tabs" role="tablist"
                on:dragover=move |ev| over(ev, true)>
                {tabs.into_iter().enumerate().map(|(index, pane)| {
                    let (label, class) = match &pane {
                        Pane::Preview => (None, "pane-tab preview".to_string()),
                        Pane::Host(host) => (Some(host.clone()), "pane-tab".to_string()),
                    };
                    let tone = {
                        let pane = pane.clone();
                        move || match &pane {
                            Pane::Host(host) => host_class(boxes.host_dot.run(host.clone())),
                            Pane::Preview => "",
                        }
                    };
                    let shown_host = {
                        let pane = pane.clone();
                        move || match &pane {
                            Pane::Host(host) => Some(host.clone()),
                            Pane::Preview => boxes.shown.get(),
                        }
                    };
                    let title = {
                        let shown_host = shown_host.clone();
                        move || shown_host().map(|host| boxes.details.run(host)).unwrap_or_default()
                    };
                    view! {
                        <div role="tab" class=move || format!("{class} {}", tone())
                            class:active=move || active() == index
                            title=title draggable="true"
                            on:click=move |ev: web_sys::MouseEvent| {
                                if !on_link(&ev) {
                                    boxes.layout.update(|l| l.activate(id, index));
                                }
                            }
                            on:auxclick=move |ev: web_sys::MouseEvent| {
                                if ev.button() == 1 && !on_link(&ev) {
                                    ev.prevent_default();
                                    boxes.layout.update(|l| l.close_tab(id, index));
                                }
                            }
                            on:dragstart=move |ev: web_sys::DragEvent| {
                                start_drag(&ev, "tab");
                                boxes.dragging.set(Some(Dragged::Tab { group: id, index }));
                            }
                            on:dragend=move |_| {
                                boxes.dragging.set(None);
                                boxes.hover.set(None);
                            }>
                            <span class="repl-tab-dot"></span>
                            <span class="pane-tab-name">{match label {
                                Some(host) => host.into_any(),
                                None => (move || {
                                    let otherwise = if boxes.gathered.get() { "Gathered" } else { "Preview" };
                                    boxes.shown.get().unwrap_or_else(|| otherwise.to_string())
                                }).into_any(),
                            }}</span>
                            {move || shown_host().map(|host| view! {
                                <a class="pane-tab-x pane-tab-open" href=crate::links::host_url(&host) draggable="false"
                                    title="Open the host" aria-label=format!("Open {host}")><crate::icons::Icon name="info" /></a>
                            })}
                            <button type="button" class="pane-tab-x" title="Close"
                                on:click=move |ev: web_sys::MouseEvent| {
                                    ev.stop_propagation();
                                    boxes.layout.update(|l| l.close_tab(id, index));
                                }>"×"</button>
                        </div>
                    }
                }).collect_view()}
            </div>
            <div class="pane-body">
                {move || match shown.get(active()).cloned() {
                    Some(Pane::Host(host)) => boxes.host.run(host),
                    Some(Pane::Preview) | None => boxes.preview.run(()),
                }}
            </div>
            <div class=move || match boxes.hover.get() {
                Some((g, zone)) if g == id => format!("pane-drop {}", match zone {
                    Zone::Center => "center",
                    Zone::Left => "left",
                    Zone::Right => "right",
                    Zone::Top => "top",
                    Zone::Bottom => "bottom",
                }),
                _ => "pane-drop off".to_string(),
            }></div>
        </div>
    }
    .into_any()
}

/// A command's gathered results, laid out as `clush -b` prints them.
#[component]
fn GatheredView(
    repl: Repl,
    cmd: Cmd,
    kept: Memo<BTreeSet<String>>,
    shown: Memo<Option<String>>,
    pick: Callback<Vec<String>>,
) -> impl IntoView {
    let line = command_line(&cmd);
    let at = format_ms(cmd.at as i64);
    let cols = cmd.cols;
    let results = Memo::new(move |_| {
        let session_id = repl.session_id.get();
        kept.with(|kept| {
            repl.jobs.with(|jobs| {
                repl.outputs
                    .with(|outputs| gather(&cmd, kept, &session_id, jobs, outputs))
            })
        })
    });
    let header = move |hosts: Vec<String>, note: String| {
        let names = node_set(&hosts);
        let hosts = StoredValue::new(hosts);
        view! {
            <button type="button" class="repl-nodes" title="Show these hosts on the map"
                class:active=move || shown.with(|s| {
                    s.as_ref().is_some_and(|s| hosts.with_value(|h| h.contains(s)))
                })
                on:click=move |_| pick.run(hosts.get_value())>{names}{note}</button>
        }
    };
    view! {
        <Show when=move || results.with(|r| r.total != 0)>
            <div class="repl-outcome">
                <div class="repl-cmd-head">
                    <span class="mono">{line.clone()}</span>
                    {move || results.with(|r| (r.done < r.total).then(|| view! {
                        <span class="repl-status running">{format!("{} / {}", r.done, r.total)}</span>
                    }))}
                    <span class="muted small">{at.clone()}</span>
                </div>
                {move || {
                    let results = results.get();
                    let answers = results.answers.into_iter().map(|(hosts, output)| {
                        let cut = output.len() >= MAX_LIVE_BYTES;
                        view! {
                            <div class="repl-answer">
                                {header(hosts, String::new())}
                                <Screen bytes=Signal::stored(output) cols />
                                {cut.then(|| view! { <p class="muted small">"Cut at 512 KiB"</p> })}
                            </div>
                        }
                    }).collect_view();
                    let notes = results.notes.into_iter()
                        .map(|(result, hosts)| header(hosts, format!(": {result}")))
                        .collect_view();
                    view! { {answers}<div class="repl-notes">{notes}</div> }
                }}
            </div>
        </Show>
    }
}

#[component]
fn OutcomeView(line: String, at: String, outcome: Outcome, cols: u16) -> impl IntoView {
    let bytes = outcome.output.clone();
    let cut = bytes.len() >= MAX_LIVE_BYTES;
    view! {
        <div class="repl-outcome">
            <div class="repl-cmd-head">
                <span class="mono">{line}</span>
                <span class=format!("repl-status {}", dot_class(outcome.dot))>{outcome.status.clone()}</span>
                <span class="muted small">{at}</span>
            </div>
            {(!outcome.error.is_empty()).then(|| view! { <div class="error small">{outcome.error.clone()}</div> })}
            {(!bytes.is_empty()).then(|| view! { <Screen bytes=Signal::derive(move || bytes.clone()) cols /> })}
            {cut.then(|| view! { <p class="muted small">"Cut at 512 KiB"</p> })}
        </div>
    }
}

/// Lines of output shown per command in the map's hover tip.
const TIP_LINES: usize = 8;
/// Commands shown in the map's hover tip.
const TIP_COMMANDS: usize = 6;

/// The map's hover tip in REPL mode: this host's outcomes in this session
/// only, newest first (the last lines of each output).
#[component]
pub fn ReplHostTip(repl: Repl, host: String) -> impl IntoView {
    let session_id = repl.session_id.get_untracked();
    let id = host.clone();
    let outcomes = Memo::new(move |_| {
        repl.commands.with(|commands| {
            repl.jobs.with(|jobs| {
                repl.outputs.with(|outputs| {
                    commands
                        .iter()
                        .filter(|c| c.hosts.contains(&id))
                        .rev()
                        .take(TIP_COMMANDS)
                        .map(|c| {
                            (
                                command_line(c),
                                outcome_of(c, &id, &session_id, jobs, outputs),
                            )
                        })
                        .collect::<Vec<_>>()
                })
            })
        })
    });
    view! {
        <div class="repl-tip">
            <b>{host}</b>
            {move || {
                let list = outcomes.get();
                if list.is_empty() {
                    return view! { <p class="muted small">"No command"</p> }.into_any();
                }
                list.into_iter().map(|(line, outcome)| {
                    let rendered = crate::term::render(&outcome.output, 200);
                    let tail: Vec<String> = rendered
                        .iter()
                        .rev()
                        .take(TIP_LINES)
                        .rev()
                        .map(|l| l.iter().map(|s| s.text.as_str()).collect())
                        .collect();
                    view! {
                        <div class="repl-tip-cmd">
                            <div><span class="mono">{line}</span>" "
                                <span class=format!("repl-status {}", dot_class(outcome.dot))>{outcome.status.clone()}</span></div>
                            {(!outcome.error.is_empty()).then(|| view! { <div class="error small">{outcome.error.clone()}</div> })}
                            {(!tail.is_empty()).then(|| view! { <pre class="repl-tip-out">{tail.join("\n")}</pre> })}
                        </div>
                    }
                }).collect_view().into_any()
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_and_durations() {
        assert_eq!(builtin("cd /etc"), Some(Builtin::Cd("/etc".into())));
        assert_eq!(builtin("cd"), Some(Builtin::Cd("~".into())));
        assert_eq!(builtin("timeout 10m"), Some(Builtin::Timeout(Some(600))));
        assert_eq!(builtin("timeout"), Some(Builtin::Timeout(None)));
        assert_eq!(builtin("ls -l"), None);
        assert_eq!(builtin("cdx"), None);
        assert_eq!(parse_duration("90"), Some(90));
        assert_eq!(parse_duration("1h"), Some(3600));
        assert_eq!(parse_duration("0"), None);
        assert_eq!(parse_duration("2d"), None);
    }

    #[test]
    fn cd_lines_keep_the_tilde_expandable() {
        assert_eq!(cd_line("~"), "cd && pwd");
        assert_eq!(cd_line("~/my dir"), "cd -- ~/'my dir' && pwd");
        assert_eq!(cd_line("/it's"), r"cd -- '/it'\''s' && pwd");
    }

    #[test]
    fn cd_moves_the_prompt_only_when_hosts_agree() {
        let ok = |p: &str| (true, Some(p.to_string()));
        assert_eq!(
            cd_outcome(&[ok("/etc"), ok("/etc")]),
            Some(Ok("/etc".into()))
        );
        assert!(cd_outcome(&[ok("/etc"), (false, None)]).is_none());
        assert!(matches!(
            cd_outcome(&[ok("/etc"), ok("/srv")]),
            Some(Err(_))
        ));
        assert!(matches!(
            cd_outcome(&[ok("/etc"), (true, None)]),
            Some(Err(_))
        ));
        assert_eq!(printed_path(b"\x1b[0m/etc\r\n").as_deref(), Some("/etc"));
    }

    #[test]
    fn the_bar_counts_the_hosts_the_selector_keeps() {
        let cmd = |id: &str, hosts: &[&str]| Cmd {
            command_id: id.into(),
            kind: Kind::Raw,
            input: id.into(),
            cwd: None,
            mode: api::Mode::Apply,
            hosts: hosts.iter().map(|h| h.to_string()).collect(),
            at: 0.0,
            cols: 80,
            note: None,
            refused: None,
            cd_to: None,
        };
        // b failed the first command, then succeeded: its latest counts
        let commands = [cmd("one", &["a", "b", "c"]), cmd("two", &["b"])];
        let latest = latest_dots(&commands, |c, h| match (c.command_id.as_str(), h) {
            ("one", "b") | ("one", "c") => Dot::Failed,
            _ => Dot::Ok,
        });
        assert_eq!(latest["b"], Dot::Ok);
        let labels = |id: &str, region: &str| {
            let own: BTreeMap<String, String> = [("region".to_string(), region.to_string())].into();
            (
                id.to_string(),
                HostLabels::new(id, ["git"], "embedded", &own),
            )
        };
        let labels = [labels("a", "eu"), labels("b", "ap"), labels("c", "ap")];
        let hosts = || latest.keys().cloned().collect::<BTreeSet<String>>();
        let all = by_selector(hosts(), &labels, "");
        assert_eq!(all.len(), 3);
        let ap = by_selector(hosts(), &labels, r#"{region="ap"}"#);
        assert_eq!(ap, ["b".to_string(), "c".to_string()].into());
        let counts = bar_counts(&ap, &latest);
        assert_eq!((counts[&Dot::Ok], counts[&Dot::Failed]), (1, 1));
    }

    #[test]
    fn the_list_tells_the_next_commands_hosts_from_the_others() {
        let set = |hosts: &[&str]| hosts.iter().map(|h| h.to_string()).collect::<BTreeSet<_>>();
        let latest: BTreeMap<String, Dot> =
            [("a".into(), Dot::Ok), ("b".into(), Dot::Failed)].into();
        let targets = set(&["b", "new"]);
        let all = Listed::of(&targets, &latest, &set(&["a", "b", "new"]), None);
        assert_eq!(
            (all.next, all.others),
            (vec!["b".into(), "new".into()], vec!["a".to_string()])
        );
        // filters hide hosts, never change who is targeted
        let some = Listed::of(&targets, &latest, &set(&["a", "new"]), None);
        assert_eq!((some.next, some.next_total), (vec!["new".to_string()], 2));
        let failed = Listed::of(
            &targets,
            &latest,
            &set(&["a", "b", "new"]),
            Some(Dot::Failed),
        );
        assert_eq!(failed.next, ["b"]);
        assert_eq!((failed.others.len(), failed.others_total), (0, 1));
        assert_eq!(shown_of(2, 5), "2 of 5 shown");
        assert_eq!(shown_of(5, 5), "5");
    }

    #[test]
    fn identical_answers_are_gathered_like_clush() {
        let hosts = ["n1", "n2", "n3", "n4", "n5", "n6", "n7"].map(String::from);
        let mut cmd = Cmd {
            command_id: "one".into(),
            kind: Kind::Raw,
            input: "uname -r".into(),
            cwd: None,
            mode: api::Mode::Apply,
            hosts: hosts.to_vec(),
            at: 0.0,
            cols: 80,
            note: None,
            refused: None,
            cd_to: None,
        };
        let mut jobs = BTreeMap::new();
        let mut outputs = HashMap::new();
        for (host, compliance, error, output) in [
            ("n1", "succeeded", "", "5.10"),
            ("n2", "succeeded", "", "5.14"),
            ("n3", "succeeded", "", "5.14"),
            // the same output with another exit status stays apart, after
            ("n4", "failed", "exit status 10", "5.14"),
            ("n5", "failed", "exit status 2", "5.14"),
            // no output: no block, only its status
            ("n6", "succeeded", "", ""),
            ("n7", "failed", "exit status 2", ""),
        ] {
            let id = job_id("s", "one", host);
            jobs.insert(
                id.clone(),
                api::JobSummary {
                    state: "COMPLETED".into(),
                    compliance: compliance.into(),
                    error: error.into(),
                    ..Default::default()
                },
            );
            outputs.insert(id, output.as_bytes().to_vec());
        }
        let all: BTreeSet<String> = hosts.iter().cloned().collect();
        let names = |g: &Gathered| {
            let answers: Vec<String> = g
                .answers
                .iter()
                .map(|(hosts, output)| format!("{} {}", node_set(hosts), output.len()))
                .collect();
            let notes: Vec<String> = g
                .notes
                .iter()
                .map(|(result, hosts)| format!("{}: {result}", node_set(hosts)))
                .collect();
            (answers, notes)
        };
        let (answers, notes) = names(&gather(&cmd, &all, "s", &jobs, &outputs));
        assert_eq!(answers, ["n[2-3] (2) 4", "n1 4", "n5 4", "n4 4"]);
        assert_eq!(notes, ["n[5,7] (2): exit status 2", "n4: exit status 10"]);

        let some = gather(&cmd, &["n1".to_string()].into(), "s", &jobs, &outputs);
        assert_eq!((some.done, some.total, some.answers.len()), (1, 1, 1));

        // nothing before every host is done
        jobs.get_mut(&job_id("s", "one", "n1")).unwrap().state = "RUNNING".into();
        let running = gather(&cmd, &all, "s", &jobs, &outputs);
        assert_eq!((running.done, running.total), (6, 7));
        assert!(running.answers.is_empty() && running.notes.is_empty());

        cmd.refused = Some("no rights".into());
        let refused = gather(&cmd, &all, "s", &jobs, &outputs);
        assert_eq!(names(&refused).1, ["n[1-7] (7): not sent: no rights"]);
    }

    #[test]
    fn a_long_list_is_cut_in_pages() {
        assert_eq!(page_range(0, 0), 0..0);
        assert_eq!(page_range(100, 1), 0..100);
        assert_eq!(page_range(250, 1), 100..200);
        assert_eq!(page_range(250, 9), 200..250);
    }

    #[test]
    fn targets_exclude_hosts_no_runner_reaches() {
        let host = |id: &str, conflicting: bool, channel: &str| {
            (
                id.to_string(),
                api::HostSummary {
                    host_id: id.into(),
                    conflicting,
                    agent_channel: channel.into(),
                    labels: [("role".to_string(), "web".to_string())].into(),
                    ..Default::default()
                },
            )
        };
        let hosts: BTreeMap<_, _> = [
            host("web-01", false, ""),
            host("web-02", true, ""),
            host("agent-01", false, ""),
            host("agent-02", false, "tasks"),
            host("agent-03", false, "tasks, raw"),
            host("agent-04", false, "raw"),
        ]
        .into();
        let sources: BTreeMap<String, Vec<String>> = [
            ("web-01".to_string(), vec!["git".to_string()]),
            ("web-02".to_string(), vec!["git".to_string()]),
        ]
        .into();
        let web = r#"{role="web"}"#;
        let t = targets(&hosts, &sources, web, &BTreeSet::new(), Kind::Regent);
        assert_eq!(t.selected, ["agent-02", "agent-03", "web-01"]);
        assert_eq!(t.excluded.len(), 3);
        let t = targets(&hosts, &sources, web, &BTreeSet::new(), Kind::Raw);
        assert_eq!(t.selected, ["agent-03", "web-01"]);
        assert_eq!(t.excluded.len(), 4);
        let t = targets(
            &hosts,
            &sources,
            "",
            &["web-01".to_string()].into(),
            Kind::Raw,
        );
        assert_eq!(t.selected, ["web-01"]);
        assert!(
            targets(&hosts, &sources, "{role=", &BTreeSet::new(), Kind::Regent)
                .problem
                .is_some()
        );
    }
}

// ------------------------------------------------------------------ history

/// REPL commands of a host or of a session (`ListReplHistory`), newest
/// first; each one's output on demand (`GetReplOutput`).
#[component]
pub fn ReplHistory(
    #[prop(optional)] host_id: Option<String>,
    #[prop(optional)] session_id: Option<String>,
) -> impl IntoView {
    use api::list_repl_history_request::Target;
    let session = expect_context::<Session>();
    let entries = RwSignal::new(None::<Vec<api::ReplEntry>>);
    let error = RwSignal::new(None::<String>);
    let target = match (host_id, session_id) {
        (Some(host), _) => Target::HostId(host),
        (None, Some(id)) => Target::SessionId(id),
        (None, None) => return view! { <p class="muted">"Nothing to show."</p> }.into_any(),
    };
    let by_host = matches!(target, Target::HostId(_));
    let opened = RwSignal::new(None::<api::ReplEntry>);
    let load = move || {
        let target = target.clone();
        spawn_local(async move {
            let request = api::ListReplHistoryRequest {
                target: Some(target),
                limit: 200,
            };
            match client()
                .list_repl_history(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let _ = entries.try_set(Some(response.into_inner().entries));
                }
                Err(status) => {
                    session.check(&status);
                    let _ = error.try_set(Some(status.message().to_string()));
                }
            }
        });
    };
    load();
    view! {
        {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
        {move || match entries.get() {
            None if by_host => ().into_any(),
            None => view! { <p class="muted">"Loading…"</p> }.into_any(),
            Some(list) if list.is_empty() && by_host => ().into_any(),
            Some(list) if list.is_empty() => view! { <p class="muted">"No command"</p> }.into_any(),
            Some(list) => view! {
                {by_host.then(|| view! { <h2>"REPL history"</h2> })}
                <table class="table repl-history">
                    <thead><tr>
                        <th>"When"</th>
                        <th>{if by_host { "Who" } else { "Host" }}</th>
                        <th>"Mode"</th>
                        <th>"Input"</th>
                        <th>"Result"</th>
                        <th></th>
                    </tr></thead>
                    <tbody>
                        {list.into_iter().map(|entry| view! { <HistoryRow entry by_host opened /> }).collect_view()}
                    </tbody>
                </table>
            }.into_any(),
        }}
        {move || opened.get().map(|entry| view! {
            <crate::ux::Modal size="large" on_close=move |()| opened.set(None)
                title=format!("{} on {}", typed_line(&entry), entry.host_id)>
                <HistoryDetail entry />
            </crate::ux::Modal>
        })}
    }
    .into_any()
}

/// What was typed, after its working directory for a raw command.
fn typed_line(entry: &api::ReplEntry) -> String {
    let info = entry.repl.clone().unwrap_or_default();
    match (Kind::of(info.kind), info.cwd.is_empty()) {
        (Kind::Raw, false) => format!("{} $ {}", info.cwd, info.input),
        _ => info.input,
    }
}

#[component]
fn HistoryRow(
    entry: api::ReplEntry,
    by_host: bool,
    opened: RwSignal<Option<api::ReplEntry>>,
) -> impl IntoView {
    let info = entry.repl.clone().unwrap_or_default();
    let kind = Kind::of(info.kind);
    let mode = match (kind, api::Mode::try_from(entry.mode)) {
        (Kind::Raw, _) => "Raw".to_string(),
        (Kind::Regent, Ok(api::Mode::Apply)) => "Regent · Apply".into(),
        (Kind::Regent, _) => "Regent · Assess".into(),
        (Kind::Ansible, Ok(api::Mode::Apply)) => "Ansible · Run".into(),
        (Kind::Ansible, _) => "Ansible · Check".into(),
    };
    let input = typed_line(&entry);
    let result = {
        let mut text = if entry.result.is_empty() {
            entry.state.to_lowercase()
        } else {
            entry.result.replace('_', " ")
        };
        if let Some(status) = entry.exit_status {
            text = format!("{text} (exit {status})");
        } else if !entry.signal.is_empty() {
            text = format!("{text} (SIG{})", entry.signal);
        }
        if entry.terminal_refused {
            text.push_str(" · no terminal");
        }
        text
    };
    let who = if by_host {
        crate::links::who(&info.principal)
    } else {
        crate::links::host(&entry.host_id)
    };
    let created_at = entry.created_at;
    view! {
        <tr>
            <td>{crate::ux::when(created_at)}</td>
            <td>{who}</td>
            <td>{mode}</td>
            <td><code class="repl-input-cell">{input}</code></td>
            <td>{result}</td>
            <td><button on:click=move |_| opened.set(Some(entry.clone()))>"Details"</button></td>
        </tr>
    }
}

/// A REPL command's error, changes and stored output.
#[component]
fn HistoryDetail(entry: api::ReplEntry) -> impl IntoView {
    let session = expect_context::<Session>();
    let output = RwSignal::new(None::<Result<(Vec<u8>, bool), String>>);
    let kind = Kind::of(entry.repl.as_ref().map(|r| r.kind).unwrap_or_default());
    let hidden = entry.output_hidden;
    let has_output = kind == Kind::Raw && entry.output_bytes > 0 && !hidden;
    if has_output {
        let request = api::GetReplOutputRequest {
            job_id: entry.job_id.clone(),
        };
        spawn_local(async move {
            let loaded = match client()
                .get_repl_output(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    let response = response.into_inner();
                    Ok((response.output, response.truncated))
                }
                Err(status) => {
                    session.check(&status);
                    Err(status.message().to_string())
                }
            };
            let _ = output.try_set(Some(loaded));
        });
    }
    let error = entry.error.clone();
    let items = entry.items_json.clone();
    view! {
                    {(!error.is_empty()).then(|| view! { <p class="error small">{error.clone()}</p> })}
                    {(!items.is_empty()).then(|| view! { <crate::code::CodeView text=items.clone() language="json" /> })}
                    {move || match output.get() {
                        None if has_output => view! { <p class="muted">"Loading…"</p> }.into_any(),
                        None if hidden => view! {
                            <p class="muted small" title="Needs the repl.read_raw permission">"Output hidden."</p>
                        }.into_any(),
                        None => view! { <p class="muted small">"No output."</p> }.into_any(),
                        Some(Err(e)) => view! { <p class="error small">{e}</p> }.into_any(),
                        Some(Ok((bytes, truncated))) => view! {
                            <div class="term">
                                <Screen bytes=Signal::derive(move || bytes.clone()) cols=100 />
                            </div>
                            {truncated.then(|| view! { <p class="muted small">"Output cut"</p> })}
                        }.into_any(),
                    }}
    }
}

/// Activity → REPL sessions: every session within retention, each opening
/// its commands.
#[component]
pub fn ReplSessions() -> impl IntoView {
    let session = expect_context::<Session>();
    let sessions = RwSignal::new(None::<Vec<api::ReplSession>>);
    let error = RwSignal::new(None::<String>);
    let opened = RwSignal::new(None::<(String, String)>);
    spawn_scoped(async move {
        match client()
            .list_repl_sessions(authed(
                api::ListReplSessionsRequest { limit: 200 },
                &session.token(),
            ))
            .await
        {
            Ok(response) => {
                let _ = sessions.try_set(Some(response.into_inner().sessions));
            }
            Err(status) => {
                session.check(&status);
                let _ = error.try_set(Some(status.message().to_string()));
            }
        }
    });
    view! {
        // B2: one REPL, run on the map; this page is its history
        <crate::ux::PageHead title="REPL">
            <a class="button primary" href="/?repl=1">"New session"</a>
        </crate::ux::PageHead>
        <OutputSearch />
        <h2>"Sessions"</h2>
        {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
        {move || match sessions.get() {
            None => view! { <p class="muted">"Loading…"</p> }.into_any(),
            Some(list) if list.is_empty() => view! { <p class="muted">"No session"</p> }.into_any(),
            Some(list) => view! {
                <table class="table">
                    <thead><tr><th>"Started"</th><th>"Last command"</th><th>"Who"</th><th>"Commands × hosts"</th><th></th></tr></thead>
                    <tbody>
                        {list.into_iter().map(|s| {
                            let (id, who) = (s.session_id.clone(), s.principal.clone());
                            view! {
                                <tr>
                                    <td>{crate::ux::when(s.started_at)}</td>
                                    <td>{crate::ux::when(s.last_at)}</td>
                                    <td>{crate::links::who(&s.principal)}</td>
                                    <td>{s.jobs}</td>
                                    <td><button on:click=move |_| opened.set(Some((id.clone(), who.clone())))>"Open"</button></td>
                                </tr>
                            }
                        }).collect_view()}
                    </tbody>
                </table>
            }.into_any(),
        }}
        {move || opened.get().map(|(session_id, principal)| view! {
            <crate::ux::Modal size="full" title=format!("REPL session of {}", crate::team::who(&principal)) on_close=move |()| opened.set(None)>
                <ReplHistory session_id />
            </crate::ux::Modal>
        })}
    }
}

/// D41: raw output of every session and host (`SearchReplOutput`).
#[component]
fn OutputSearch() -> impl IntoView {
    let session = expect_context::<Session>();
    let query = RwSignal::new(String::new());
    let match_case = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let result = RwSignal::new(None::<Result<api::SearchReplOutputResponse, String>>);
    let search = move || {
        let text = query.get_untracked();
        if text.trim().is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        let request = api::SearchReplOutputRequest {
            query: text,
            match_case: match_case.get_untracked(),
            host_id: String::new(),
            limit: 100,
        };
        spawn_local(async move {
            let answer = match client()
                .search_repl_output(authed(request, &session.token()))
                .await
            {
                Ok(response) => Ok(response.into_inner()),
                Err(status) => {
                    session.check(&status);
                    Err(status.message().to_string())
                }
            };
            let _ = result.try_set(Some(answer));
            let _ = busy.try_set(false);
        });
    };
    view! {
        <form class="repl-search" on:submit=move |ev| {
            ev.prevent_default();
            search();
        }>
            <input type="search" placeholder="Search the output of every raw command"
                prop:value=move || query.get()
                on:input=move |ev| query.set(event_target_value(&ev)) />
            <label class="check">
                <input type="checkbox" prop:checked=move || match_case.get()
                    on:change=move |ev| match_case.set(event_target_checked(&ev)) />
                " Match case"
            </label>
            <button type="submit" prop:disabled=move || busy.get()>
                {move || if busy.get() { "Searching…" } else { "Search" }}
            </button>
        </form>
        {move || result.get().map(|answer| match answer {
            Err(e) => view! { <p class="error">{e}</p> }.into_any(),
            Ok(found) if found.matches.is_empty() => view! {
                <p class="muted">{format!("No match in {}", crate::ux::count(found.searched as usize, "command"))}</p>
            }.into_any(),
            Ok(found) => {
                let summary = format!(
                    "{} matching commands ({} searched{})",
                    found.matches.len(),
                    found.searched,
                    if found.partial { ", older output not searched" } else { "" },
                );
                view! {
                    <p class="muted small">{summary}</p>
                    <table class="table repl-history">
                        <thead><tr><th>"When"</th><th>"Host"</th><th>"Who"</th><th>"Input"</th><th>"Matching lines"</th></tr></thead>
                        <tbody>
                            {found.matches.into_iter().map(|m| {
                                let entry = m.entry.unwrap_or_default();
                                let info = entry.repl.clone().unwrap_or_default();
                                let input = if info.cwd.is_empty() {
                                    info.input.clone()
                                } else {
                                    format!("{} $ {}", info.cwd, info.input)
                                };
                                let mut lines = m.lines.join("\n");
                                if m.more_lines > 0 {
                                    lines.push_str(&format!("\n… {} more", m.more_lines));
                                }
                                view! {
                                    <tr>
                                        <td>{crate::ux::when(entry.finished_at)}</td>
                                        <td>{crate::links::host(&entry.host_id)}</td>
                                        <td>{crate::links::who(&info.principal)}</td>
                                        <td><code class="repl-input-cell">{input}</code></td>
                                        <td><pre class="repl-match">{lines}</pre></td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                }.into_any()
            }
        })}
    }
}

/// Wait `ms` milliseconds (browser timer).
async fn gloo_timers_sleep(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(window) = web_sys::window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}
