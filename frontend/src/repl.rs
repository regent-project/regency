//! D34 REPL mode, on the map: the map is frozen (every host grey, nothing
//! moves), the right panel holds the targets (a label selector and hosts
//! clicked on the map), the mode (Regent, Ansible, Raw) and the details (the
//! attribute editors, a module call, or a terminal). Commands run in the
//! background of regular jobs; their results fold the hosts that answered
//! the same, like `clush -b`, and mark each host on the map with a dot.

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
    /// The hosts of the results tab shown (highlighted on the map).
    pub shown: RwSignal<Vec<String>>,
    /// The host looked at in the results (its summary line; marked on the map).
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

    pub fn leave(&self) {
        self.active.set(false);
        self.frozen.set(None);
    }

    /// Commands still pending or running.
    pub fn running(&self) -> usize {
        self.jobs.with(|jobs| {
            jobs.values()
                .filter(|j| crate::live::is_running(&j.state))
                .count()
        })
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
    /// The hosts of the results tab shown, and the one looked at.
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

/// A tab of the results: hosts with the same outcome for every command of
/// the session (grouped, like `clush -b`), or one host.
#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
    pub hosts: Vec<String>,
    /// (index in the session's commands, outcome), for the commands sent to
    /// these hosts, oldest first.
    pub outcomes: Vec<(usize, Outcome)>,
}

impl Tab {
    /// The latest command's dot (the tab's colour).
    pub fn dot(&self) -> Dot {
        self.outcomes.last().map_or(Dot::Pending, |(_, o)| o.dot)
    }

    pub fn label(&self) -> String {
        match self.hosts.as_slice() {
            [one] => one.clone(),
            [first, ..] => format!("{first} +{}", self.hosts.len() - 1),
            [] => String::new(),
        }
    }
}

/// The results' tabs: every host a command of the session went to, grouped
/// by identical outcomes over the whole session (`grouped`), or one tab per
/// host. Largest groups first, then by first host.
pub fn tabs(commands: &[Cmd], outcome: impl Fn(&Cmd, &str) -> Outcome, grouped: bool) -> Vec<Tab> {
    let mut hosts: Vec<String> = Vec::new();
    for cmd in commands {
        for host in &cmd.hosts {
            if !hosts.contains(host) {
                hosts.push(host.clone());
            }
        }
    }
    let mut tabs: Vec<Tab> = Vec::new();
    for host in hosts {
        let outcomes: Vec<(usize, Outcome)> = commands
            .iter()
            .enumerate()
            .filter(|(_, cmd)| cmd.hosts.contains(&host))
            .map(|(i, cmd)| (i, outcome(cmd, &host)))
            .collect();
        match tabs.iter_mut().find(|t| grouped && t.outcomes == outcomes) {
            Some(tab) => tab.hosts.push(host),
            None => tabs.push(Tab {
                hosts: vec![host],
                outcomes,
            }),
        }
    }
    tabs.sort_by(|a, b| {
        b.hosts
            .len()
            .cmp(&a.hosts.len())
            .then(a.hosts[0].cmp(&b.hosts[0]))
    });
    tabs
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

/// The hosts of `latest` the selector keeps (all of them when it is empty
/// or not a selector).
pub fn by_selector(
    latest: &BTreeMap<String, Dot>,
    labels: &[(String, HostLabels)],
    selector: &str,
) -> BTreeSet<String> {
    let selector = LabelSelector::parse(selector)
        .ok()
        .filter(|s| !s.matchers.is_empty());
    latest
        .keys()
        .filter(|host| match &selector {
            None => true,
            Some(selector) => labels
                .iter()
                .find(|(id, _)| id == *host)
                .is_some_and(|(_, l)| selector.matches(l)),
        })
        .cloned()
        .collect()
}

/// A label pair's weight in a set of hosts (the results' label statistics).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelStat {
    pub key: String,
    pub value: String,
    /// hosts of the set with the pair
    pub count: usize,
    /// hosts of the whole action with the pair
    pub in_action: usize,
}

/// The label pairs of `set` (hosts of the action `action`), most frequent
/// first, at most `top`. Left out: `host` (one host each) and the pairs
/// every host of the action has (they tell nothing apart).
pub fn label_stats(
    set: &BTreeSet<String>,
    action: &[(String, HostLabels)],
    top: usize,
) -> Vec<LabelStat> {
    let mut stats: BTreeMap<(String, String), (usize, usize)> = BTreeMap::new();
    for (id, labels) in action {
        for (key, values) in labels.iter() {
            if key == "host" {
                continue;
            }
            for value in values {
                let entry = stats.entry((key.clone(), value.clone())).or_default();
                entry.1 += 1;
                if set.contains(id) {
                    entry.0 += 1;
                }
            }
        }
    }
    let mut stats: Vec<LabelStat> = stats
        .into_iter()
        .filter(|(_, (count, in_action))| *count > 0 && *in_action < action.len())
        .map(|((key, value), (count, in_action))| LabelStat {
            key,
            value,
            count,
            in_action,
        })
        .collect();
    // most frequent first; on a tie, the pair most specific to the set
    stats.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then(a.in_action.cmp(&b.in_action))
            .then_with(|| (&a.key, &a.value).cmp(&(&b.key, &b.value)))
    });
    stats.truncate(top);
    stats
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
    on_exit: Callback<()>,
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
        at: js_sys::Date::now(),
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
                    if repl.outputs.with_untracked(|o| o.contains_key(&id)) {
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

    let leave = move |_| {
        let running = repl.running();
        if running == 0 {
            on_exit.run(());
        } else {
            crate::ux::confirm_then(
                crate::ux::Ask::plain(
                    "Leave REPL mode?",
                    format!(
                        "{running} REPL command(s) still running: they go on and stay in the REPL history."
                    ),
                    "Leave",
                ),
                move || on_exit.run(()),
            );
        }
    };

    view! {
        <div class="repl-panel">
            <div class="host-head">
                <h2>"REPL mode"</h2>
                <button title="Leave REPL mode (the map is live again)" on:click=leave>"Exit REPL"</button>
            </div>
            {move || repl.error.get().map(|e| view! { <p class="error small">{e}</p> })}

            <section class="repl-section">
                <h3>"1. Targets"</h3>
                <crate::selectorinput::SelectorInput
                    selector=Signal::derive(move || repl.selector.get())
                    set_selector=Callback::new(move |text: String| repl.selector.set(text))
                    hosts=labelled />
                <Show when=move || repl.clicked.with(|c| !c.is_empty())>
                    <div class="chips" title="Hosts clicked on the map (× or a new click on the host removes it)">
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

            <section class="repl-section">
                <h3>"2. Mode"</h3>
                <div class="modes" role="tablist">
                    {[(Kind::Regent, "Regent", "One attribute of regent-sdk's own engine"),
                      (Kind::Ansible, "Ansible", "One Ansible module call, as in ansible-console"),
                      (Kind::Raw, "Raw", "Shell commands, as typed on each host (no engine)")]
                        .into_iter()
                        .map(|(kind, label, title)| view! {
                            <button type="button" role="tab" title=title
                                class:active=move || repl.kind.get() == kind
                                on:click=move |_| repl.kind.set(kind)>{label}</button>
                        })
                        .collect_view()}
                </div>
            </section>

            <section class="repl-section repl-details">
                <h3>"3. Action"</h3>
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

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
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
        <div class="term" title="Each line runs on every selected host as typed (no automation engine, no host lock). Type help for the built-ins; Ctrl+C interrupts."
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
            let action = serde_json::from_str::<Value>(&response.action_schema_json).ok();
            let loaded = Schema::new(root).with_action(action);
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
                crate::adhoc::convert(session, crate::adhoc::Input::Yaml(text))
                    .await
                    .and_then(|(_, json, _)| {
                        serde_json::from_str::<Value>(&json).map_err(|e| e.to_string())
                    })
                    .map(|value| {
                        let _ = data.try_set(strip_nulls(value));
                    })
            } else {
                let json = data.with_untracked(|d| d.to_string());
                crate::adhoc::convert(session, crate::adhoc::Input::Json(json))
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
                match crate::adhoc::convert(session, crate::adhoc::Input::Json(json)).await {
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
                <textarea class="yaml" rows="9" spellcheck="false" placeholder=PLACEHOLDER
                    prop:value=move || yaml.get()
                    on:input=move |ev| yaml.set(event_target_value(&ev))></textarea>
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
                <textarea class="yaml" rows="7" spellcheck="false"
                    placeholder="Module: ansible.builtin.copy\nArgs:\n  dest: /etc/motd\n  content: |\n    Managed by regency\nBecome: true"
                    prop:value=move || text.get()
                    on:input=move |ev| text.set(event_target_value(&ev))></textarea>
            }.into_any()
        } else {
            view! {
                <input class="mono" spellcheck="false" placeholder="apt name=htop state=present"
                    title="As in ansible-console: a module name without a dot gets ansible.builtin. Check = Ansible's check mode (command / shell are not checked)."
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

/// One line about a host: what a sysadmin checks first (its engine, its
/// state, its labels, how it is managed).
pub fn host_line(host: &api::HostSummary) -> String {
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
        parts.push(labels.join(" "));
    }
    if host.state_at > 0 {
        parts.push(format!("last report {}", format_ms(host.state_at)));
    }
    parts.join(" · ")
}

/// The REPL results, below the map and the right panel: one tab per group
/// of hosts that answered the same to every command of the session (or one
/// per host), each listing its commands' outcomes, newest first. The tab's
/// hosts are highlighted on the map; the host looked at has its summary on
/// top of the tab.
#[component]
pub fn ReplResults(
    repl: Repl,
    /// Each host's definitions' sources (for its labels).
    #[prop(into)]
    sources: Signal<BTreeMap<String, Vec<String>>>,
) -> impl IntoView {
    // the tab shown: the one holding this host (stays put as tabs regroup)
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
    // the hosts of this session only: the results' filters suggest their
    // labels and values, nothing else
    let session_labels = Signal::derive(move || {
        let in_session: BTreeSet<String> =
            commands.with(|c| c.iter().flat_map(|c| c.hosts.iter().cloned()).collect());
        labelled.with(|labels| {
            labels
                .iter()
                .filter(|(id, _)| in_session.contains(id))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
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
    // the hosts the selector keeps (the bar counts them)
    let kept = Memo::new(move |_| {
        let selector = filter.get();
        latest.with(|latest| labelled.with(|labels| by_selector(latest, labels, &selector)))
    });
    let counts =
        Memo::new(move |_| kept.with(|kept| latest.with(|latest| bar_counts(kept, latest))));
    // label statistics per outcome (the part of the bar chosen, else every
    // finished outcome): where the action worked or not
    let stats = Memo::new(move |_| {
        let wanted = state.get();
        let groups: Vec<Dot> = match wanted {
            Some(dot) => vec![dot],
            None => vec![Dot::Failed, Dot::Changed, Dot::Ok],
        };
        kept.with(|kept| {
            latest.with(|latest| {
                session_labels.with(|action| {
                    groups
                        .into_iter()
                        .filter_map(|dot| {
                            let set: BTreeSet<String> = kept
                                .iter()
                                .filter(|h| latest.get(*h) == Some(&dot))
                                .cloned()
                                .collect();
                            (!set.is_empty())
                                .then(|| (dot, set.len(), label_stats(&set, action, 8)))
                        })
                        .collect::<Vec<_>>()
                })
            })
        })
    });
    let narrow = move |key: String, value: String| {
        filter.update(|text| {
            let mut pairs = LabelSelector::parse(text)
                .map(|s| crate::labelpicker::drafts_of(&s))
                .unwrap_or_default();
            if !pairs
                .iter()
                .any(|p| p.key == key && p.op == "=" && p.value == value)
            {
                pairs.push(crate::labelpicker::Draft {
                    key,
                    op: "=".into(),
                    value,
                });
            }
            *text = crate::labelpicker::text_of(&pairs);
        })
    };
    let tabs = Memo::new(move |_| {
        let session_id = repl.session_id.get();
        let wanted = state.get();
        let shown: BTreeSet<String> = kept.with(|kept| {
            latest.with(|latest| {
                kept.iter()
                    .filter(|h| wanted.is_none_or(|d| latest.get(*h) == Some(&d)))
                    .cloned()
                    .collect()
            })
        });
        let commands: Vec<Cmd> = commands.with(|commands| {
            commands
                .iter()
                .map(|c| Cmd {
                    hosts: c
                        .hosts
                        .iter()
                        .filter(|h| shown.contains(*h))
                        .cloned()
                        .collect(),
                    ..c.clone()
                })
                .collect()
        });
        repl.jobs.with(|jobs| {
            repl.outputs.with(|outputs| {
                tabs(
                    &commands,
                    |cmd, host| outcome_of(cmd, host, &session_id, jobs, outputs),
                    true,
                )
            })
        })
    });
    let shown = Memo::new(move |_| {
        tabs.with(|tabs| {
            anchor
                .get()
                .and_then(|host| tabs.iter().position(|t| t.hosts.contains(&host)))
                .or((!tabs.is_empty()).then_some(0))
        })
    });
    // the map follows the tab: its hosts highlighted; a one-host tab is
    // that host looked at
    Effect::new(move |_| {
        let hosts = shown
            .get()
            .and_then(|i| tabs.with(|t| t.get(i).map(|t| t.hosts.clone())))
            .unwrap_or_default();
        if hosts.len() == 1 {
            repl.focus.set(hosts.first().cloned());
        } else if repl
            .focus
            .with_untracked(|f| f.as_ref().is_some_and(|f| !hosts.contains(f)))
        {
            repl.focus.set(None);
        }
        repl.shown.set(hosts);
    });
    let summary = Memo::new(move |_| {
        let host = repl.focus.get()?;
        repl.frozen
            .with(|hosts| hosts.as_ref()?.get(&host).map(host_line))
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
    let preview = Callback::new(move |()| {
        let Some(tab) = shown
            .get()
            .and_then(|index| tabs.with(|t| t.get(index).cloned()))
        else {
            return view! { <p class="muted small">"No output yet."</p> }.into_any();
        };
        let commands = commands.get();
        view! {
            <div class="repl-tab-body">
                {move || summary.get().map(|line| view! { <div class="repl-host-line mono">{line}</div> })}
                <div class="term repl-outcomes">
                    {tab.outcomes.into_iter().rev().map(|(i, outcome)| {
                        let cmd = &commands[i];
                        view! { <OutcomeView line=command_line(cmd) at=format_ms(cmd.at as i64) outcome cols=cmd.cols /> }
                    }).collect_view()}
                </div>
            </div>
        }
        .into_any()
    });
    let preview_label = Signal::derive(move || {
        shown
            .get()
            .and_then(|index| tabs.with(|t| t.get(index).map(|t| t.label())))
            .unwrap_or_else(|| "Preview".to_string())
    });
    let host_view = Callback::new(move |host: String| {
        let line = repl
            .frozen
            .with_untracked(|hosts| hosts.as_ref().and_then(|h| h.get(&host)).map(host_line));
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
                {line.map(|line| view! { <div class="repl-host-line mono">{line}</div> })}
                <div class="term repl-outcomes">{outputs}</div>
            </div>
        }
        .into_any()
    });
    let host_dot = Callback::new(move |host: String| {
        latest.with(|latest| latest.get(&host).copied().unwrap_or(Dot::Pending))
    });
    let boxes = Boxes {
        layout,
        dragging,
        hover: RwSignal::new(None),
        preview,
        preview_label,
        host: host_view,
        host_dot,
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
    view! {
        <div class="repl-results">
            // left: where the action stands, filters, labels, hosts
            <div class="repl-results-left">
                <div class="repl-results-head">
                    <h3>"Results"</h3>
                    <div class="repl-results-bar">
                        <span class="small">{move || counts.with(|c| {
                            let total: usize = c.values().sum();
                            let done = total - c.get(&Dot::Pending).copied().unwrap_or(0) - c.get(&Dot::Running).copied().unwrap_or(0);
                            format!("{done} of {total} done")
                        })}</span>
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
                        hosts=session_labels />
                </div>
                <div class="repl-stats">
                    {move || stats.get().into_iter().map(|(dot, total, rows)| {
                        let (class, name) = match dot {
                            Dot::Failed => ("bad", "Failed"),
                            Dot::Changed => ("changed", "Changed / non compliant"),
                            Dot::Ok => ("ok", "Succeeded / compliant"),
                            Dot::Running => ("running", "Running"),
                            Dot::Pending => ("pending", "Pending"),
                        };
                        view! {
                            <div class=format!("repl-stat {class}")>
                                <div class="repl-stat-head small"><i></i>{format!("{name} · {total} host{}", plural(total))}</div>
                                {rows.is_empty().then(|| view! { <div class="muted small">"no label sets these hosts apart"</div> })}
                                {rows.into_iter().map(|row| {
                                    let share = row.count * 100 / total.max(1);
                                    let title = format!(
                                        "{} of these {total} hosts have {}={}; {} of the action's hosts have it (click: filter on it)",
                                        row.count, row.key, row.value, row.in_action
                                    );
                                    let (key, value) = (row.key.clone(), row.value.clone());
                                    view! {
                                        <button type="button" class="repl-stat-row" title=title
                                            on:click=move |_| narrow(key.clone(), value.clone())>
                                            <span class="mono repl-stat-pair">{format!("{}={}", row.key, row.value)}</span>
                                            <span class="repl-stat-track"><span style=format!("width:{share}%")></span></span>
                                            <span class="small repl-stat-n">{format!("{}/{total}", row.count)}</span>
                                        </button>
                                    }
                                }).collect_view()}
                            </div>
                        }
                    }).collect_view()}
                </div>
                <div class="repl-matching">
                    <h4 title="Hosts the filters keep, grouped by identical outcomes to every command; click a group, then a host, for its output">
                        {move || {
                            let n: usize = tabs.with(|t| t.iter().map(|t| t.hosts.len()).sum());
                            format!("Matching hosts · {n}")
                        }}
                    </h4>
                    <div class="repl-tabs" role="tablist">
                        {move || tabs.get().into_iter().enumerate().map(|(i, tab)| {
                            let first = tab.hosts[0].clone();
                            let title = tab.hosts.join("\n");
                            let class = format!("repl-tab {}", dot_class(tab.dot()));
                            let hosts = tab.hosts.clone();
                            let many = hosts.len() > 1;
                            let title = if many { title } else { format!("{title}\n(drag it onto the output to keep it open)") };
                            let only = (!many).then(|| first.clone());
                            view! {
                                <button type="button" role="tab" class=class title=title
                                    class:active=move || shown.get() == Some(i)
                                    draggable=if many { "false" } else { "true" }
                                    on:dragstart=move |ev: web_sys::DragEvent| {
                                        if let Some(host) = &only {
                                            drag_host(&ev, host);
                                        }
                                    }
                                    on:dragend=move |_| drag_end()
                                    on:click=move |_| {
                                        anchor.set(Some(first.clone()));
                                        repl.focus.set(None);
                                        layout.update(|l| l.reveal_preview());
                                    }>
                                    <span class="repl-tab-dot"></span>{tab.label()}
                                </button>
                                // the group shown: its hosts, one to look at
                                <Show when=move || shown.get() == Some(i) && many>
                                    <div class="chips repl-tab-hosts" title="These hosts answered the same to every command; click one for its summary, drag one onto the output to keep it open">
                                        {hosts.iter().map(|h| {
                                            let (id, id2, id3) = (h.clone(), h.clone(), h.clone());
                                            view! {
                                                <button class="chip" class:active=move || repl.focus.with(|f| f.as_deref() == Some(id.as_str()))
                                                    draggable="true"
                                                    on:dragstart=move |ev: web_sys::DragEvent| drag_host(&ev, &id3)
                                                    on:dragend=move |_| drag_end()
                                                    on:click=move |_| {
                                                        let again = repl.focus.with_untracked(|f| f.as_deref() == Some(id2.as_str()));
                                                        repl.focus.set(if again { None } else { Some(id2.clone()) });
                                                        layout.update(|l| l.reveal_preview());
                                                    }>{h.clone()}</button>
                                            }
                                        }).collect_view()}
                                    </div>
                                </Show>
                            }
                        }).collect_view()}
                    </div>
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

/// What the boxes need, passed down the layout tree.
#[derive(Clone, Copy)]
struct Boxes {
    layout: RwSignal<Layout>,
    dragging: RwSignal<Option<Dragged>>,
    hover: RwSignal<Option<(u32, Zone)>>,
    preview: Callback<(), AnyView>,
    preview_label: Signal<String>,
    host: Callback<String, AnyView>,
    host_dot: Callback<String, Dot>,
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
                            Pane::Host(host) => dot_class(boxes.host_dot.run(host.clone())),
                            Pane::Preview => "",
                        }
                    };
                    let title = match &pane {
                        Pane::Preview => "What is picked in the list on the left (replaced by the next pick); drag a host from the list here to keep it open".to_string(),
                        Pane::Host(host) => format!("{host}: every output of the session (middle click: close)"),
                    };
                    view! {
                        <div role="tab" class=move || format!("{class} {}", tone())
                            class:active=move || active() == index
                            title=title draggable="true"
                            on:click=move |_| boxes.layout.update(|l| l.activate(id, index))
                            on:auxclick=move |ev: web_sys::MouseEvent| {
                                if ev.button() == 1 {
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
                                None => (move || boxes.preview_label.get()).into_any(),
                            }}</span>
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
            {cut.then(|| view! { <p class="muted small">"⚠ output shown up to 512 KiB (the host page's REPL history has what was kept)"</p> })}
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
                    return view! { <p class="muted small">"No REPL command on this host in this session."</p> }.into_any();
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
    fn label_stats_rank_pairs_and_skip_host_and_common_ones() {
        let host = |id: &str, region: &str| {
            let own: BTreeMap<String, String> = [
                ("region".to_string(), region.to_string()),
                ("env".to_string(), "prod".to_string()),
            ]
            .into();
            (
                id.to_string(),
                HostLabels::new(id, ["git"], "embedded", &own),
            )
        };
        let action = vec![
            host("a", "eu"),
            host("b", "eu"),
            host("c", "us"),
            host("d", "ap"),
        ];
        let failed: BTreeSet<String> = ["a", "b", "c"].map(String::from).into();
        let stats = label_stats(&failed, &action, 8);
        // host, env (every host) and source / engine (the same on all) are left out
        assert_eq!(
            stats,
            vec![
                LabelStat {
                    key: "region".into(),
                    value: "eu".into(),
                    count: 2,
                    in_action: 2
                },
                LabelStat {
                    key: "region".into(),
                    value: "us".into(),
                    count: 1,
                    in_action: 1
                },
            ]
        );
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
        let all = by_selector(&latest, &labels, "");
        assert_eq!(all.len(), 3);
        let ap = by_selector(&latest, &labels, r#"{region="ap"}"#);
        assert_eq!(ap, ["b".to_string(), "c".to_string()].into());
        let counts = bar_counts(&ap, &latest);
        assert_eq!((counts[&Dot::Ok], counts[&Dot::Failed]), (1, 1));
    }

    #[test]
    fn tabs_group_hosts_with_the_same_outcomes_over_the_session() {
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
        let commands = [
            cmd("uname", &["a", "b", "c", "d"]),
            cmd("status", &["a", "b", "c"]),
        ];
        // a, b, d answer the same to `uname`; c differs on `status`
        let outcome = |c: &Cmd, h: &str| Outcome {
            dot: Dot::Ok,
            status: "exit 0".into(),
            error: String::new(),
            output: match (c.command_id.as_str(), h) {
                ("status", "c") => b"inactive".to_vec(),
                ("status", _) => b"active".to_vec(),
                _ => b"Linux".to_vec(),
            },
        };
        let grouped = tabs(&commands, outcome, true);
        let hosts: Vec<Vec<String>> = grouped.iter().map(|t| t.hosts.clone()).collect();
        assert_eq!(
            hosts,
            [
                vec!["a".to_string(), "b".into()],
                vec!["c".into()],
                vec!["d".into()]
            ]
        );
        assert_eq!(grouped[0].outcomes.len(), 2);
        assert_eq!(grouped[2].outcomes.len(), 1, "d only got the first command");
        assert_eq!(grouped[0].label(), "a +1");
        assert_eq!(tabs(&commands, outcome, false).len(), 4);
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
            None => view! { <p class="muted">"Loading…"</p> }.into_any(),
            Some(list) if list.is_empty() => view! { <p class="muted">"No REPL command within retention."</p> }.into_any(),
            Some(list) => view! {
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
                        {list.into_iter().map(|entry| view! { <HistoryRow entry by_host /> }).collect_view()}
                    </tbody>
                </table>
            }.into_any(),
        }}
    }
    .into_any()
}

#[component]
fn HistoryRow(entry: api::ReplEntry, by_host: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    let open = RwSignal::new(false);
    let output = RwSignal::new(None::<Result<(Vec<u8>, bool), String>>);
    let info = entry.repl.clone().unwrap_or_default();
    let kind = Kind::of(info.kind);
    let mode = match (kind, api::Mode::try_from(entry.mode)) {
        (Kind::Raw, _) => "Raw".to_string(),
        (Kind::Regent, Ok(api::Mode::Apply)) => "Regent · Apply".into(),
        (Kind::Regent, _) => "Regent · Assess".into(),
        (Kind::Ansible, Ok(api::Mode::Apply)) => "Ansible · Run".into(),
        (Kind::Ansible, _) => "Ansible · Check".into(),
    };
    let input = match (kind, info.cwd.is_empty()) {
        (Kind::Raw, false) => format!("{} $ {}", info.cwd, info.input),
        _ => info.input.clone(),
    };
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
        info.principal.clone()
    } else {
        entry.host_id.clone()
    };
    let job_id = entry.job_id.clone();
    let hidden = entry.output_hidden;
    let has_output = kind == Kind::Raw && entry.output_bytes > 0 && !hidden;
    let toggle = move |_| {
        open.update(|o| *o = !*o);
        if output.with_untracked(Option::is_some) || !has_output {
            return;
        }
        let request = api::GetReplOutputRequest {
            job_id: job_id.clone(),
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
    };
    let error = entry.error.clone();
    let items = entry.items_json.clone();
    view! {
        <tr>
            <td>{crate::ux::when(entry.created_at)}</td>
            <td>{who}</td>
            <td>{mode}</td>
            <td><code class="repl-input-cell">{input}</code></td>
            <td>{result}</td>
            <td><button on:click=toggle>{move || if open.get() { "Hide" } else { "Details" }}</button></td>
        </tr>
        <Show when=move || open.get()>
            <tr class="report-detail">
                <td colspan="6">
                    {(!error.is_empty()).then(|| view! { <p class="error small">{error.clone()}</p> })}
                    {(!items.is_empty()).then(|| view! { <pre>{items.clone()}</pre> })}
                    {move || match output.get() {
                        None if has_output => view! { <p class="muted">"Loading…"</p> }.into_any(),
                        None if hidden => view! {
                            <p class="muted small" title="Reading raw REPL output needs the repl.read_raw permission">"Output hidden."</p>
                        }.into_any(),
                        None => view! { <p class="muted small">"No output."</p> }.into_any(),
                        Some(Err(e)) => view! { <p class="error small">{e}</p> }.into_any(),
                        Some(Ok((bytes, truncated))) => view! {
                            <div class="term">
                                <Screen bytes=Signal::derive(move || bytes.clone()) cols=100 />
                            </div>
                            {truncated.then(|| view! { <p class="muted small">"⚠ output cut at the repl_output_max_bytes setting"</p> })}
                        }.into_any(),
                    }}
                </td>
            </tr>
        </Show>
    }
}

/// Activity → REPL sessions: every session within retention, each opening
/// its commands.
#[component]
pub fn ReplSessions() -> impl IntoView {
    let session = expect_context::<Session>();
    let sessions = RwSignal::new(None::<Vec<api::ReplSession>>);
    let error = RwSignal::new(None::<String>);
    let opened = RwSignal::new(None::<String>);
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
        <h1>"REPL"</h1>
        <div class="card repl-intro">
            <p>"The REPL runs commands on hosts picked by labels or clicks (Regent attribute, Ansible module, raw shell). "
                "It opens as a temporary overlay on the Live view, the map paused; exiting brings the live map back. "
                "Every session is kept below, apart from regular jobs (same retention)."</p>
            <a class="button primary" href="/?repl=1">"Start REPL mode on the map"</a>
        </div>
        <OutputSearch />
        <h2>"Past sessions"</h2>
        {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
        {move || match sessions.get() {
            None => view! { <p class="muted">"Loading…"</p> }.into_any(),
            Some(list) if list.is_empty() => view! { <p class="muted">"No REPL session within retention."</p> }.into_any(),
            Some(list) => view! {
                <table class="table">
                    <thead><tr><th>"Started"</th><th>"Last command"</th><th>"Who"</th><th>"Commands × hosts"</th><th></th></tr></thead>
                    <tbody>
                        {list.into_iter().map(|s| {
                            let id = s.session_id.clone();
                            let shown = {
                                let id = id.clone();
                                move || opened.with(|o| o.as_deref() == Some(id.as_str()))
                            };
                            let shown_row = shown.clone();
                            view! {
                                <tr>
                                    <td>{crate::ux::when(s.started_at)}</td>
                                    <td>{crate::ux::when(s.last_at)}</td>
                                    <td>{s.principal.clone()}</td>
                                    <td>{s.jobs}</td>
                                    <td><button on:click=move |_| opened.update(|o| {
                                        *o = if o.as_deref() == Some(id.as_str()) { None } else { Some(id.clone()) };
                                    })>{move || if shown() { "Hide" } else { "Open" }}</button></td>
                                </tr>
                                <Show when=shown_row>
                                    <tr class="report-detail"><td colspan="5">
                                        <ReplHistory session_id=s.session_id.clone() />
                                    </td></tr>
                                </Show>
                            }
                        }).collect_view()}
                    </tbody>
                </table>
            }.into_any(),
        }}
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
        <h2>"Search raw output"</h2>
        <form class="repl-search" on:submit=move |ev| {
            ev.prevent_default();
            search();
        }>
            <input type="search" placeholder="Text printed by raw commands, on every host"
                prop:value=move || query.get()
                on:input=move |ev| query.set(event_target_value(&ev)) />
            <label title="Upper and lower case must match">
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
                <p class="muted">{format!("No match in {} raw commands.", found.searched)}</p>
            }.into_any(),
            Ok(found) => {
                let summary = format!(
                    "{} matching commands ({} searched{})",
                    found.matches.len(),
                    found.searched,
                    if found.partial { ", older output not searched" } else { "" },
                );
                view! {
                    <p class="muted small" title="Only hosts whose raw output you may read (repl.read_raw) are searched">{summary}</p>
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
                                        <td><a href=format!("/hosts/{}", entry.host_id)>{entry.host_id.clone()}</a></td>
                                        <td>{info.principal.clone()}</td>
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
