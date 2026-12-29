//! D42: the remote commands (`regencyctl <verb> <kind> …`).

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::Context as _;
use clap::{Args, Subcommand, ValueEnum};
use regency_client::api;
use tokio::time::Instant;

use super::context::{self, Config, Credential, Credentials};
use super::output::{self, Format, Row, when, who};
use super::{
    Client, EXIT_AUTH, EXIT_JOBS_FAILED, EXIT_NON_COMPLIANT, EXIT_NOT_FOUND, EXIT_PRECONDITION,
    EXIT_TIMEOUT, EXIT_USAGE, Globals, command_id, confirm, exit, files, host_selector,
    interactive, prompt, resolve,
};

/// The prefixes of api's confirmations (D38, D45).
const CONCURRENT_PREFIX: &str = "concurrent apply: ";
const PAUSED_PREFIX: &str = "host paused: ";

#[derive(Subcommand, Debug)]
pub enum Remote {
    /// Sign in to a regency instance (password, + second factor; or an
    /// API token), creating its context if new.
    Login(LoginArgs),
    /// Forget the context's credentials (and end its session).
    Logout,
    /// Who the context signs in as.
    Whoami,
    /// List, switch, rename or delete contexts.
    #[command(subcommand)]
    Context(ContextCommand),
    /// List objects of a kind.
    Get(GetArgs),
    /// Show one object in full.
    Describe { kind: DescribeKind, name: String },
    /// Assess or Apply hosts now.
    Run(RunArgs),
    /// Cancel a job, or every job of a run.
    Cancel {
        /// Job id.
        job: Option<String>,
        /// Every unfinished job of this run (its command id).
        #[arg(long)]
        run: Option<String>,
    },
    /// A job's run log (`-f`: follow it live).
    Logs {
        job: String,
        #[arg(short, long)]
        follow: bool,
    },
    /// Pause or resume Apply on a host (D45).
    #[command(subcommand)]
    Host(HostCommand),
    /// Approve an Apply waiting for approval (D38, D47).
    Approve {
        id: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Reject an Apply waiting for approval.
    Reject {
        id: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Withdraw your own approval request.
    Withdraw { id: String },
    /// Control a rollout in waves (D59).
    Rollout { action: RolloutAction, id: String },
    /// Incoming webhooks running a runbook on alerting hosts (D65).
    #[command(subcommand)]
    Hook(HookCommand),
    /// MCP server on stdio for AI agents (D55), signed in as this context.
    Mcp,
}

#[derive(Args, Debug)]
pub struct LoginArgs {
    /// api's address (`https://regency.example.com`); default: the
    /// current context's.
    pub server: Option<String>,
    /// Name of the context (default: the server's host name).
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long)]
    pub username: Option<String>,
    /// Read the password from stdin (CI).
    #[arg(long)]
    pub password_stdin: bool,
    /// Store an API token read from stdin instead of signing in.
    #[arg(long)]
    pub token_stdin: bool,
    #[arg(long)]
    pub ca_file: Option<String>,
    /// TLS name of the server when it differs from the address.
    #[arg(long)]
    pub server_name: Option<String>,
    /// Accept an unencrypted `http://` server (not localhost).
    #[arg(long)]
    pub plaintext: bool,
}

#[derive(Subcommand, Debug)]
pub enum ContextCommand {
    List,
    Use { name: String },
    Delete { name: String },
    Rename { from: String, to: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GetKind {
    Hosts,
    Jobs,
    Assignments,
    States,
    Sources,
    Schedules,
    Rollouts,
    Pauses,
    Approvals,
    Instances,
    Users,
    Hooks,
    Runbooks,
}

#[derive(Args, Debug)]
pub struct GetArgs {
    pub kind: GetKind,
    /// Label selector: `{env="prod"}` or `env=prod,role!=db`.
    #[arg(short = 'l', long)]
    pub selector: Option<String>,
    /// Hosts of these assignments (`source/name`).
    #[arg(long)]
    pub assignment: Vec<String>,
    /// Hosts: compliance; jobs: state.
    #[arg(long)]
    pub state: Option<String>,
    /// Jobs of this run or schedule.
    #[arg(long)]
    pub origin: Option<String>,
    /// Jobs: of the last N hours.
    #[arg(long, default_value_t = 24)]
    pub since_hours: u32,
    /// Approvals and rollouts: closed ones too.
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DescribeKind {
    Host,
    Job,
    Assignment,
    Schedule,
    Rollout,
    /// By name: its scripts from Git, last run.
    Runbook,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Mode {
    Assess,
    Apply,
}

#[derive(Args, Debug)]
pub struct RunArgs {
    pub mode: Mode,
    /// Run these assignments on their hosts (D30).
    #[arg(long)]
    pub assignment: Vec<String>,
    /// These hosts (each runs its assignments).
    #[arg(long)]
    pub host: Vec<String>,
    /// Hosts matching this label selector.
    #[arg(short = 'l', long)]
    pub selector: Option<String>,
    #[arg(long)]
    pub pool: Option<String>,
    /// Hand-written attributes (YAML file) run once instead (history only).
    #[arg(long)]
    pub ad_hoc: Option<String>,
    /// D64: run this runbook on its own instead (apply only).
    #[arg(long, conflicts_with_all = ["ad_hoc", "waves"])]
    pub runbook: Option<String>,
    /// A runbook input, `NAME=VALUE` (VALUE read as JSON when it is, e.g.
    /// `3`, `true`, `["a","b"]`, else as text); repeatable.
    #[arg(long = "input", requires = "runbook")]
    pub inputs: Vec<String>,
    /// D59: Apply in waves, e.g. `1,5,25%`.
    #[arg(long)]
    pub waves: Option<String>,
    /// Failures allowed per wave (`0`, `2`, `10%`).
    #[arg(long, requires = "waves")]
    pub max_failures: Option<String>,
    /// Between waves: a duration (`10m`) or `manual`.
    #[arg(long, requires = "waves")]
    pub pause: Option<String>,
    /// Hosts going first (label selector).
    #[arg(long, requires = "waves")]
    pub first: Option<String>,
    /// Why (shown to approvers during a change freeze).
    #[arg(long, default_value = "")]
    pub reason: String,
    /// Apply even where someone else's Apply is in progress.
    #[arg(long)]
    pub confirm_concurrent: bool,
    /// Apply on paused hosts too.
    #[arg(long)]
    pub confirm_paused: bool,
    /// Follow the jobs until they end; the exit code tells how they went.
    #[arg(long)]
    pub wait: bool,
    /// With --wait: give up after this many seconds (exit code 124).
    #[arg(long, default_value_t = 3600)]
    pub timeout: u64,
}

#[derive(Subcommand, Debug)]
pub enum HostCommand {
    Pause {
        host: String,
        #[arg(long)]
        reason: String,
        /// For how long (`4h`, `1d`); default: until resumed.
        #[arg(long = "for")]
        duration: Option<String>,
    },
    Resume {
        host: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum HookCommand {
    /// Create or replace a webhook; a new one prints its token (once).
    Create {
        id: String,
        #[arg(long)]
        runbook: String,
        /// The hosts it may touch: `{role="web"}` (`{}`: any host).
        #[arg(short = 'l', long)]
        selector: String,
        /// A runbook input: `Name=value`.
        #[arg(long)]
        input: Vec<String>,
        /// A runbook input read from the alert: `Name=labels.mountpoint`
        /// (generic payloads: `Name=/json/pointer`).
        #[arg(long)]
        input_from: Vec<String>,
        /// `alertmanager` (also Grafana) or `generic`.
        #[arg(long, default_value = "alertmanager")]
        format: String,
        /// Where the host id is (default `labels.instance`, or `/host`).
        #[arg(long, default_value = "")]
        host_from: String,
        /// One run per host within this time (`10m`, `1h`).
        #[arg(long, default_value = "10m")]
        cooldown: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        disabled: bool,
    },
    /// A new token (the current one stops working at once).
    Rotate {
        id: String,
    },
    Delete {
        id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RolloutAction {
    Continue,
    Stop,
    StopAndCancel,
    Resume,
}

pub async fn run(command: Remote, globals: &Globals) -> anyhow::Result<i32> {
    match command {
        Remote::Login(args) => login(args, globals).await.map(|()| 0),
        Remote::Context(command) => context_command(command).map(|()| 0),
        Remote::Logout => logout(globals).await.map(|()| 0),
        Remote::Mcp => {
            let client = connect(globals).await?;
            super::mcp::serve(client).await.map(|()| 0)
        }
        command => {
            let mut client = connect(globals).await?;
            if !client.signed_in() {
                return Err(exit(
                    EXIT_AUTH,
                    "not signed in: run `regencyctl login` (or set REGENCY_TOKEN)",
                ));
            }
            signed_in(&mut client, command, globals).await
        }
    }
}

pub async fn connect(globals: &Globals) -> anyhow::Result<Client> {
    Client::connect(resolve(globals)?, globals.ticket.clone()).await
}

async fn signed_in(client: &mut Client, command: Remote, globals: &Globals) -> anyhow::Result<i32> {
    let format = globals.output;
    match command {
        Remote::Whoami => {
            let me = client
                .api
                .who_am_i(client.req(api::WhoAmIRequest {}))
                .await?
                .into_inner();
            if matches!(format, Format::Json | Format::Yaml) {
                output::print_one(format, &me)?;
            } else {
                println!("{} ({})", who(&me.principal), me.principal);
                println!(
                    "context: {} ({})",
                    client.context.name, client.context.server
                );
                if !me.groups.is_empty() {
                    println!("groups:  {}", me.groups.join(", "));
                }
                println!(
                    "apply:   {}",
                    match me.apply.as_str() {
                        "unattended" => "runs at once",
                        "request" => "as an approval request",
                        _ => "not allowed",
                    }
                );
                if !me.pending_step.is_empty() {
                    println!(
                        "pending step: {} (finish it in the web client's Profile page)",
                        me.pending_step
                    );
                }
            }
        }
        Remote::Get(args) => get(client, args, format).await?,
        Remote::Describe { kind, name } => describe(client, kind, &name, format).await?,
        Remote::Run(args) => return run_now(client, args, globals).await,
        Remote::Cancel { job, run } => cancel(client, job, run).await?,
        Remote::Logs { job, follow } => logs(client, &job, follow).await?,
        Remote::Host(HostCommand::Pause {
            host,
            reason,
            duration,
        }) => {
            let until = match duration {
                Some(text) => {
                    let seconds = regencylib::recurrence::parse_duration(&text)
                        .ok_or_else(|| exit(EXIT_USAGE, format!("--for {text}: e.g. 4h, 1d")))?;
                    chrono::Utc::now().timestamp_millis() + seconds as i64 * 1000
                }
                None => 0,
            };
            let request = api::PauseHostRequest {
                command_id: command_id("pause"),
                host_id: host.clone(),
                reason,
                until,
            };
            client.api.pause_host(client.req(request)).await?;
            println!("Apply paused on {host}");
        }
        Remote::Host(HostCommand::Resume { host }) => {
            let request = api::ResumeHostRequest {
                command_id: command_id("resume"),
                host_id: host.clone(),
            };
            client.api.resume_host(client.req(request)).await?;
            println!("Apply resumed on {host}");
        }
        Remote::Approve { id, note } => decide(client, &id, "approve", note).await?,
        Remote::Reject { id, note } => decide(client, &id, "reject", note).await?,
        Remote::Withdraw { id } => decide(client, &id, "withdraw", String::new()).await?,
        Remote::Rollout { action, id } => {
            let action = match action {
                RolloutAction::Continue => "continue",
                RolloutAction::Stop => "stop",
                RolloutAction::StopAndCancel => "stop_and_cancel",
                RolloutAction::Resume => "resume",
            };
            let request = api::ControlRolloutRequest {
                command_id: command_id("rollout"),
                rollout_id: id.clone(),
                action: action.to_string(),
            };
            client.api.control_rollout(client.req(request)).await?;
            println!("rollout {id}: {action} accepted");
        }
        Remote::Hook(command) => hook(client, command).await?,
        Remote::Login(_) | Remote::Logout | Remote::Context(_) | Remote::Mcp => {}
    }
    Ok(0)
}

// ------------------------------------------------------------------ login

async fn login(args: LoginArgs, globals: &Globals) -> anyhow::Result<()> {
    let (config_path, credentials_path) = files();
    let mut config = Config::load(&config_path)?;
    let mut credentials = Credentials::load(&credentials_path)?;
    let name = match (&args.server, &args.name) {
        (_, Some(name)) => name.clone(),
        (Some(server), None) => server
            .split("://")
            .nth(1)
            .unwrap_or(server)
            .split(['/', ':'])
            .next()
            .unwrap_or("default")
            .to_string(),
        (None, None) => globals
            .context
            .clone()
            .unwrap_or_else(|| config.current.clone()),
    };
    if name.is_empty() {
        return Err(exit(
            EXIT_USAGE,
            "give the server: regencyctl login https://…",
        ));
    }
    let mut context = config
        .get(&name)
        .cloned()
        .unwrap_or_else(|| context::Context {
            name: name.clone(),
            ..context::Context::default()
        });
    if let Some(server) = &args.server {
        context.server = server.trim_end_matches('/').to_string();
    }
    if context.server.is_empty() {
        return Err(exit(EXIT_USAGE, format!("no server for context {name}")));
    }
    if let Some(ca) = &args.ca_file {
        // the context is used from any directory
        context.ca_file = Some(std::path::absolute(ca)?.to_string_lossy().into_owned());
    }
    if args.server_name.is_some() {
        context.server_name = args.server_name.clone();
    }
    context.plaintext |= args.plaintext;
    let resolved = context::Resolved {
        context: context.clone(),
        token: None,
    };
    let mut client = Client::connect(resolved.clone(), None).await?;
    let credential = if args.token_stdin {
        let token = super::prompt("")?;
        Credential {
            token,
            kind: "api_token".to_string(),
            expires_at: 0,
        }
    } else {
        let username = match args.username {
            Some(username) => username,
            None if interactive() => prompt("Username: ")?,
            None => return Err(exit(EXIT_USAGE, "give --username (no terminal to ask)")),
        };
        let password = if args.password_stdin {
            prompt("")?
        } else if interactive() {
            rpassword::prompt_password("Password: ")?
        } else {
            return Err(exit(
                EXIT_USAGE,
                "give --password-stdin (no terminal to ask)",
            ));
        };
        let mut answer = client
            .api
            .login(client.req(api::LoginRequest { username, password }))
            .await?
            .into_inner();
        if answer.mfa_required {
            if !interactive() {
                return Err(exit(
                    EXIT_AUTH,
                    "this account needs a second factor: sign in from a terminal, or use an API token",
                ));
            }
            let code = if answer.totp {
                prompt("Code from your authenticator app (or a recovery code): ")?
            } else {
                // D53: security keys need a browser; recovery codes still work here
                prompt("Recovery code (security keys work in the web client only): ")?
            };
            answer = client
                .api
                .login_mfa(client.req(api::LoginMfaRequest {
                    ticket: answer.mfa_ticket.clone(),
                    code,
                    webauthn: String::new(),
                }))
                .await?
                .into_inner();
        }
        if !answer.pending_step.is_empty() {
            eprintln!(
                "pending step: {} — finish it in the web client (Profile page) before anything else",
                answer.pending_step.replace('_', " ")
            );
        }
        Credential {
            token: answer.token,
            kind: "session".to_string(),
            expires_at: answer.expires_at,
        }
    };
    let check = Client::connect(
        context::Resolved {
            context: context.clone(),
            token: Some(credential.token.clone()),
        },
        None,
    )
    .await?;
    client = check;
    let me = client
        .api
        .who_am_i(client.req(api::WhoAmIRequest {}))
        .await?
        .into_inner();
    config.upsert(context);
    config.current = name.clone();
    config.save(&config_path)?;
    credentials.contexts.insert(name.clone(), credential);
    credentials.save(&credentials_path)?;
    println!("signed in to {name} as {}", who(&me.principal));
    Ok(())
}

async fn logout(globals: &Globals) -> anyhow::Result<()> {
    let (_, credentials_path) = files();
    let resolved = resolve(globals)?;
    let mut credentials = Credentials::load(&credentials_path)?;
    let stored = credentials.contexts.remove(&resolved.context.name);
    if let Some(credential) = &stored
        && credential.kind == "session"
        && let Ok(mut client) = Client::connect(resolved.clone(), None).await
    {
        let _ = client
            .api
            .logout(client.req(api::LogoutRequest {
                command_id: command_id("logout"),
            }))
            .await;
    }
    credentials.save(&credentials_path)?;
    match stored {
        Some(_) => println!("signed out of {}", resolved.context.name),
        None => println!("no credentials stored for {}", resolved.context.name),
    }
    Ok(())
}

fn context_command(command: ContextCommand) -> anyhow::Result<()> {
    let (config_path, credentials_path) = files();
    let mut config = Config::load(&config_path)?;
    let mut credentials = Credentials::load(&credentials_path)?;
    match command {
        ContextCommand::List => {
            let rows: Vec<Vec<String>> = config
                .contexts
                .iter()
                .map(|c| {
                    vec![
                        if c.name == config.current { "*" } else { "" }.to_string(),
                        c.name.clone(),
                        c.server.clone(),
                        match credentials.contexts.get(&c.name) {
                            Some(credential) if credential.kind == "api_token" => {
                                "API token".to_string()
                            }
                            Some(credential) if credential.expires_at > 0 => {
                                format!("session until {}", when(credential.expires_at * 1000))
                            }
                            Some(_) => "session".to_string(),
                            None => "-".to_string(),
                        },
                    ]
                })
                .collect();
            print!(
                "{}",
                output::table(
                    &[
                        "current".into(),
                        "name".into(),
                        "server".into(),
                        "credentials".into()
                    ],
                    &rows
                )
            );
        }
        ContextCommand::Use { name } => {
            if config.get(&name).is_none() {
                return Err(exit(EXIT_NOT_FOUND, format!("no context named {name}")));
            }
            config.current = name;
            config.save(&config_path)?;
        }
        ContextCommand::Delete { name } => {
            let before = config.contexts.len();
            config.contexts.retain(|c| c.name != name);
            if config.contexts.len() == before {
                return Err(exit(EXIT_NOT_FOUND, format!("no context named {name}")));
            }
            if config.current == name {
                config.current.clear();
            }
            credentials.contexts.remove(&name);
            config.save(&config_path)?;
            credentials.save(&credentials_path)?;
        }
        ContextCommand::Rename { from, to } => {
            if config.get(&to).is_some() {
                return Err(exit(EXIT_USAGE, format!("context {to} exists")));
            }
            let Some(context) = config.contexts.iter_mut().find(|c| c.name == from) else {
                return Err(exit(EXIT_NOT_FOUND, format!("no context named {from}")));
            };
            context.name = to.clone();
            if config.current == from {
                config.current = to.clone();
            }
            if let Some(credential) = credentials.contexts.remove(&from) {
                credentials.contexts.insert(to, credential);
            }
            config.save(&config_path)?;
            credentials.save(&credentials_path)?;
        }
    }
    Ok(())
}

// -------------------------------------------------------------------- get

/// Every host the selector picks (the snapshot of `WatchHosts`).
pub async fn hosts(
    client: &mut Client,
    selector: api::HostSelector,
) -> anyhow::Result<Vec<api::HostSummary>> {
    let mut stream = client
        .api
        .watch_hosts(client.req(api::WatchHostsRequest {
            selector: Some(selector),
        }))
        .await?
        .into_inner();
    let mut hosts = BTreeMap::new();
    while let Some(event) = stream.message().await? {
        match event.event {
            Some(api::host_event::Event::Upsert(host)) => {
                hosts.insert(host.host_id.clone(), host);
            }
            Some(api::host_event::Event::Removed(id)) => {
                hosts.remove(&id);
            }
            Some(api::host_event::Event::SnapshotDone(_)) => break,
            None => {}
        }
    }
    Ok(hosts.into_values().collect())
}

/// Jobs of the snapshot of `WatchJobs`.
pub async fn jobs(
    client: &mut Client,
    filter: Option<api::watch_jobs_request::Filter>,
    since_hours: u32,
) -> anyhow::Result<Vec<api::JobSummary>> {
    let mut stream = client
        .api
        .watch_jobs(client.req(api::WatchJobsRequest {
            filter,
            since_hours,
        }))
        .await?
        .into_inner();
    let mut jobs = BTreeMap::new();
    while let Some(event) = stream.message().await? {
        match event.event {
            Some(api::job_event::Event::Upsert(job)) => {
                jobs.insert(job.job_id.clone(), job);
            }
            Some(api::job_event::Event::SnapshotTruncated(_)) => eprintln!(
                "regencyctl: only the newest jobs of the period; select hosts (-l '{{host=\"…\"}}') to list all of theirs"
            ),
            Some(api::job_event::Event::SnapshotDone(_)) => break,
            None => {}
        }
    }
    let mut jobs: Vec<api::JobSummary> = jobs.into_values().collect();
    jobs.sort_by_key(|j| std::cmp::Reverse(j.created_at));
    Ok(jobs)
}

pub fn mode_name(mode: i32) -> &'static str {
    if mode == api::Mode::Apply as i32 {
        "apply"
    } else {
        "assess"
    }
}

/// Catalog items of a type, as `(source/name, item)`.
pub async fn catalog(
    client: &mut Client,
    kind: &str,
) -> anyhow::Result<Vec<(String, serde_json::Value)>> {
    let items = client
        .api
        .list_catalog(client.req(api::ListCatalogRequest {
            source_id: String::new(),
            r#type: kind.to_string(),
        }))
        .await?
        .into_inner()
        .items;
    Ok(items
        .into_iter()
        .map(|entry| {
            let name = entry
                .doc_id
                .split_once(':')
                .map(|(_, rest)| rest.replacen(':', "/", 1))
                .unwrap_or(entry.doc_id.clone());
            let item = serde_json::from_str(&entry.item_json).unwrap_or(serde_json::Value::Null);
            (name, item)
        })
        .collect())
}

fn text(value: &serde_json::Value, pointer: &str) -> String {
    match value.pointer(pointer) {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

async fn get(client: &mut Client, args: GetArgs, format: Format) -> anyhow::Result<()> {
    match args.kind {
        GetKind::Hosts => {
            let selector = host_selector(&[], &args.assignment, args.selector.as_deref());
            let rows = hosts(client, selector)
                .await?
                .into_iter()
                .filter(|h| args.state.as_ref().is_none_or(|s| &h.compliance == s))
                .map(|h| Row {
                    name: h.host_id.clone(),
                    cells: vec![
                        h.host_id.clone(),
                        h.compliance.clone(),
                        h.assignments.join(","),
                        when(h.state_at),
                    ],
                    wide: vec![
                        h.engine.clone(),
                        h.agent.clone(),
                        h.pause
                            .as_ref()
                            .map(|p| p.reason.clone())
                            .unwrap_or_default(),
                        {
                            let labels: BTreeMap<&String, &String> = h.labels.iter().collect();
                            labels
                                .iter()
                                .map(|(k, v)| format!("{k}={v}"))
                                .collect::<Vec<_>>()
                                .join(",")
                        },
                    ],
                    item: h,
                })
                .collect();
            output::print(
                format,
                &["host", "state", "assignments", "checked"],
                &["engine", "agent", "paused", "labels"],
                rows,
            )
        }
        GetKind::Jobs => {
            let filter = match (
                &args.origin,
                args.selector.is_some() || !args.assignment.is_empty(),
            ) {
                (Some(origin), _) => Some(api::watch_jobs_request::Filter::Origin(origin.clone())),
                (None, true) => Some(api::watch_jobs_request::Filter::Hosts(host_selector(
                    &[],
                    &args.assignment,
                    args.selector.as_deref(),
                ))),
                (None, false) => None,
            };
            let rows = jobs(client, filter, args.since_hours)
                .await?
                .into_iter()
                .filter(|j| {
                    args.state
                        .as_ref()
                        .is_none_or(|s| j.state.eq_ignore_ascii_case(s))
                })
                .map(|j| Row {
                    name: j.job_id.clone(),
                    cells: vec![
                        j.job_id.clone(),
                        j.host_id.clone(),
                        mode_name(j.mode).to_string(),
                        j.state.clone(),
                        j.compliance.clone(),
                        when(j.updated_at),
                    ],
                    wide: vec![j.origin.clone(), j.error.clone()],
                    item: j,
                })
                .collect();
            output::print(
                format,
                &["job", "host", "mode", "state", "result", "updated"],
                &["origin", "error"],
                rows,
            )
        }
        GetKind::Assignments => {
            let rows = catalog(client, "assignment")
                .await?
                .into_iter()
                .map(|(name, item)| Row {
                    cells: vec![
                        name.clone(),
                        text(&item, "/priority"),
                        text(&item, "/selector"),
                        item.pointer("/desired_states")
                            .and_then(|s| s.as_array())
                            .map(|states| {
                                states
                                    .iter()
                                    .filter_map(|s| s.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" → ")
                            })
                            .unwrap_or_default(),
                    ],
                    wide: vec![text(&item, "/revision")],
                    name,
                    item,
                })
                .collect();
            output::print(
                format,
                &["assignment", "priority", "selector", "states"],
                &["revision"],
                rows,
            )
        }
        GetKind::States | GetKind::Sources => {
            let kind = if args.kind == GetKind::States {
                "desired_state"
            } else {
                "source"
            };
            let rows = catalog(client, kind)
                .await?
                .into_iter()
                .map(|(name, item)| Row {
                    cells: vec![name.clone(), text(&item, "/revision")],
                    wide: vec![text(&item, "/kind"), text(&item, "/repo")],
                    name,
                    item,
                })
                .collect();
            output::print(format, &["name", "revision"], &["kind", "repo"], rows)
        }
        GetKind::Schedules => {
            let schedules = client
                .api
                .list_schedules(client.req(api::ListSchedulesRequest {}))
                .await?
                .into_inner()
                .schedules;
            let rows = schedules
                .into_iter()
                .map(|s| Row {
                    name: s.schedule_id.clone(),
                    cells: vec![
                        s.schedule_id.clone(),
                        if s.label_selector.is_empty() {
                            s.assignment.clone()
                        } else {
                            s.label_selector.clone()
                        },
                        match &s.runbook {
                            Some(run) => format!("runbook {}", run.name),
                            None => mode_name(s.mode).to_string(),
                        },
                        match &s.recurrence {
                            Some(api::schedule::Recurrence::EverySeconds(seconds)) => {
                                format!("every {}", regencylib::rollout::duration_text(*seconds))
                            }
                            Some(api::schedule::Recurrence::Cron(cron)) => {
                                format!("{} ({})", cron.expression, cron.timezone)
                            }
                            Some(api::schedule::Recurrence::OnChange(_)) => "on change".to_string(),
                            None => "-".to_string(),
                        },
                        if s.enabled { "yes" } else { "no" }.to_string(),
                    ],
                    wide: vec![
                        who(&s.author),
                        s.waves
                            .as_ref()
                            .map(|w| w.sizes.join(","))
                            .unwrap_or_default(),
                        s.source.clone(),
                    ],
                    item: s,
                })
                .collect();
            output::print(
                format,
                &["schedule", "hosts", "runs", "recurrence", "enabled"],
                &["author", "waves", "source"],
                rows,
            )
        }
        GetKind::Rollouts => {
            let rollouts = client
                .api
                .list_rollouts(client.req(api::ListRolloutsRequest {
                    active_only: !args.all,
                    origin: args.origin.clone().unwrap_or_default(),
                }))
                .await?
                .into_inner()
                .rollouts;
            let rows = rollouts
                .into_iter()
                .map(|r| Row {
                    name: r.rollout_id.clone(),
                    cells: vec![
                        r.rollout_id.clone(),
                        r.state.clone(),
                        format!("{}/{}", r.waves.len(), r.planned_waves),
                        r.hosts.to_string(),
                        who(&r.author),
                        r.reason.clone(),
                    ],
                    wide: vec![when(r.created_at), r.schedule_id.clone()],
                    item: r,
                })
                .collect();
            output::print(
                format,
                &["rollout", "state", "waves", "hosts", "by", "reason"],
                &["started", "schedule"],
                rows,
            )
        }
        GetKind::Pauses => {
            let pauses = client
                .api
                .list_pauses(client.req(api::ListPausesRequest {}))
                .await?
                .into_inner()
                .pauses;
            let rows = pauses
                .into_iter()
                .map(|p| Row {
                    name: p.host_id.clone(),
                    cells: vec![
                        p.host_id.clone(),
                        who(&p.by),
                        when(p.since),
                        if p.until > 0 {
                            when(p.until)
                        } else {
                            "resumed by hand".to_string()
                        },
                        p.reason.clone(),
                    ],
                    wide: Vec::new(),
                    item: p,
                })
                .collect();
            output::print(
                format,
                &["host", "by", "since", "until", "reason"],
                &[],
                rows,
            )
        }
        GetKind::Approvals => {
            let approvals = client
                .api
                .list_approvals(client.req(api::ListApprovalsRequest {
                    include_closed: args.all,
                }))
                .await?
                .into_inner()
                .approvals;
            let rows = approvals
                .into_iter()
                .map(|a| Row {
                    name: a.approval_id.clone(),
                    cells: vec![
                        a.approval_id.clone(),
                        a.status.clone(),
                        who(&a.requested_by),
                        a.summary.clone(),
                        a.hosts.len().to_string(),
                    ],
                    wide: vec![when(a.requested_at), a.reason.clone()],
                    item: a,
                })
                .collect();
            output::print(
                format,
                &["approval", "status", "by", "what", "hosts"],
                &["asked", "reason"],
                rows,
            )
        }
        GetKind::Instances => {
            let instances = client
                .api
                .list_instances(client.req(api::ListInstancesRequest {}))
                .await?
                .into_inner()
                .instances;
            let rows = instances
                .into_iter()
                .map(|i| Row {
                    name: format!("{}/{}", i.service, i.instance),
                    cells: vec![
                        i.service.clone(),
                        i.instance.clone(),
                        i.version.clone(),
                        if i.gone {
                            "gone"
                        } else if i.ready {
                            "ready"
                        } else {
                            "not ready"
                        }
                        .to_string(),
                        when(i.last_seen),
                    ],
                    wide: vec![i.pool.clone(), i.config_error.clone()],
                    item: i,
                })
                .collect();
            output::print(
                format,
                &["service", "instance", "version", "status", "last seen"],
                &["pool", "config error"],
                rows,
            )
        }
        GetKind::Users => {
            let users = client
                .api
                .list_users(client.req(api::ListUsersRequest {}))
                .await?
                .into_inner()
                .users;
            let rows = users
                .into_iter()
                .map(|u| Row {
                    name: u.name.clone(),
                    cells: vec![
                        u.name.clone(),
                        if u.kind.is_empty() {
                            "human".to_string()
                        } else {
                            u.kind.clone()
                        },
                        u.groups.join(","),
                        if u.mfa_enabled { "yes" } else { "no" }.to_string(),
                        if u.disabled { "disabled" } else { "enabled" }.to_string(),
                    ],
                    wide: vec![u.tokens.len().to_string(), u.pending_step.clone()],
                    item: u,
                })
                .collect();
            output::print(
                format,
                &["user", "kind", "groups", "2fa", "status"],
                &["tokens", "pending step"],
                rows,
            )
        }
        GetKind::Runbooks => {
            let rows = catalog(client, "runbook")
                .await?
                .into_iter()
                .map(|(name, item)| Row {
                    cells: vec![
                        name.clone(),
                        text(&item, "/runbook/From"),
                        text(&item, "/runbook/Description"),
                    ],
                    wide: vec![text(&item, "/runbook/RunbookUrl")],
                    name,
                    item,
                })
                .collect();
            output::print(
                format,
                &["runbook", "from", "description"],
                &["documentation"],
                rows,
            )
        }
        GetKind::Hooks => {
            let hooks = client
                .api
                .list_hooks(client.req(api::ListHooksRequest {}))
                .await?
                .into_inner()
                .hooks;
            let rows = hooks
                .into_iter()
                .map(|h| Row {
                    name: h.hook_id.clone(),
                    cells: vec![
                        h.hook_id.clone(),
                        h.runbook.clone(),
                        h.label_selector.clone(),
                        if h.enabled { "yes" } else { "no" }.to_string(),
                        if h.last_call == 0 {
                            "never".to_string()
                        } else {
                            when(h.last_call)
                        },
                    ],
                    wide: vec![
                        regencylib::rollout::duration_text(h.cooldown_sec),
                        format!("{} / {}", h.accepted, h.ignored),
                        who(&h.run_as),
                    ],
                    item: h,
                })
                .collect();
            output::print(
                format,
                &["hook", "runbook", "hosts", "enabled", "last call"],
                &["cooldown", "run / ignored", "run as"],
                rows,
            )
        }
    }
}

/// `Name=value` pairs.
fn pairs(texts: &[String], what: &str) -> anyhow::Result<Vec<(String, String)>> {
    texts
        .iter()
        .map(|text| {
            text.split_once('=')
                .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
                .filter(|(name, _)| !name.is_empty())
                .ok_or_else(|| exit(EXIT_USAGE, format!("{what} {text}: Name=value")))
        })
        .collect()
}

async fn hook(client: &mut Client, command: HookCommand) -> anyhow::Result<()> {
    let (hook, rotate) = match command {
        HookCommand::Create {
            id,
            runbook,
            selector,
            input,
            input_from,
            format,
            host_from,
            cooldown,
            description,
            disabled,
        } => {
            let mut inputs = serde_json::Map::new();
            for (name, value) in pairs(&input, "--input")? {
                let value: serde_json::Value =
                    yaml_serde::from_str(&value).unwrap_or(serde_json::Value::String(value));
                inputs.insert(name, serde_json::json!({ "value": value }));
            }
            for (name, field) in pairs(&input_from, "--input-from")? {
                inputs.insert(name, serde_json::json!({ "field": field }));
            }
            let cooldown_sec = regencylib::recurrence::parse_duration(&cooldown)
                .ok_or_else(|| exit(EXIT_USAGE, format!("--cooldown {cooldown}: e.g. 10m, 1h")))?;
            let hook = api::Hook {
                hook_id: id,
                runbook,
                inputs_json: if inputs.is_empty() {
                    String::new()
                } else {
                    serde_json::Value::Object(inputs).to_string()
                },
                format,
                host_from,
                label_selector: selector,
                cooldown_sec,
                enabled: !disabled,
                description,
                ..Default::default()
            };
            (hook, false)
        }
        HookCommand::Rotate { id } => {
            let hook = client
                .api
                .list_hooks(client.req(api::ListHooksRequest {}))
                .await?
                .into_inner()
                .hooks
                .into_iter()
                .find(|h| h.hook_id == id)
                .ok_or_else(|| exit(EXIT_NOT_FOUND, format!("no webhook {id}")))?;
            (hook, true)
        }
        HookCommand::Delete { id } => {
            let request = api::DeleteHookRequest {
                command_id: command_id("hook-delete"),
                hook_id: id.clone(),
            };
            client.api.delete_hook(client.req(request)).await?;
            println!("webhook {id}: deletion accepted");
            return Ok(());
        }
    };
    let id = hook.hook_id.clone();
    let request = api::UpsertHookRequest {
        command_id: command_id("hook"),
        hook: Some(hook),
        rotate_token: rotate,
    };
    let token = client
        .api
        .upsert_hook(client.req(request))
        .await?
        .into_inner()
        .token;
    println!("webhook {id}: accepted");
    if !token.is_empty() {
        println!(
            "URL:   {}/hooks/v1/{id}",
            client.context.server.trim_end_matches('/')
        );
        println!("Token: {token}   (shown once; send it as `Authorization: Bearer <token>`)");
    }
    Ok(())
}

async fn describe(
    client: &mut Client,
    kind: DescribeKind,
    name: &str,
    format: Format,
) -> anyhow::Result<()> {
    let not_found = || exit(EXIT_NOT_FOUND, format!("no {kind:?} {name}").to_lowercase());
    match kind {
        DescribeKind::Host => {
            let host = hosts(client, host_selector(&[name.to_string()], &[], None))
                .await?
                .into_iter()
                .next()
                .ok_or_else(not_found)?;
            output::print_one(format, &host)
        }
        DescribeKind::Job => {
            let job = jobs(
                client,
                Some(api::watch_jobs_request::Filter::JobId(name.to_string())),
                24 * 400,
            )
            .await?
            .into_iter()
            .next()
            .ok_or_else(not_found)?;
            output::print_one(format, &job)
        }
        DescribeKind::Assignment => {
            let item = catalog(client, "assignment")
                .await?
                .into_iter()
                .find(|(n, _)| n == name)
                .ok_or_else(not_found)?
                .1;
            output::print_one(format, &item)
        }
        DescribeKind::Schedule => {
            let schedule = client
                .api
                .list_schedules(client.req(api::ListSchedulesRequest {}))
                .await?
                .into_inner()
                .schedules
                .into_iter()
                .find(|s| s.schedule_id == name)
                .ok_or_else(not_found)?;
            output::print_one(format, &schedule)
        }
        DescribeKind::Rollout => {
            let rollout = client
                .api
                .get_rollout(client.req(api::GetRolloutRequest {
                    rollout_id: name.to_string(),
                }))
                .await?
                .into_inner();
            output::print_one(format, &rollout)
        }
        DescribeKind::Runbook => {
            // `source/name`, or the name alone: it is unique fleet-wide (D64)
            let (reference, item) = catalog(client, "runbook")
                .await?
                .into_iter()
                .find(|(reference, item)| reference == name || text(item, "/runbook/Name") == name)
                .ok_or_else(not_found)?;
            let (source_id, name) = reference.split_once('/').ok_or_else(not_found)?;
            let known = client
                .api
                .describe_runbook(client.req(api::DescribeRunbookRequest {
                    source_id: source_id.to_string(),
                    name: name.to_string(),
                }))
                .await?
                .into_inner();
            output::print_one(
                format,
                &serde_json::json!({
                    "source_id": source_id,
                    "definition": item.pointer("/runbook"),
                    "error": known.error,
                    "current": known.current,
                    "scripts": known.scripts,
                    "last_run": known.last_run,
                    "changed_since": known.changed_since,
                }),
            )
        }
    }
}

// -------------------------------------------------------------------- run

fn wave_plan(args: &RunArgs) -> anyhow::Result<Option<api::WavePlan>> {
    let Some(sizes) = &args.waves else {
        return Ok(None);
    };
    let (pause_sec, pause_manual) = match args.pause.as_deref().map(str::trim) {
        None | Some("") | Some("none") => (0, false),
        Some("manual") => (0, true),
        Some(text) => (
            regencylib::recurrence::parse_duration(text)
                .ok_or_else(|| exit(EXIT_USAGE, format!("--pause {text}: e.g. 10m or manual")))?,
            false,
        ),
    };
    Ok(Some(api::WavePlan {
        sizes: sizes
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        max_failures: args.max_failures.clone().unwrap_or_default(),
        pause_sec,
        pause_manual,
        non_compliant_is_ok: false,
        wave_timeout_sec: 0,
        first: args
            .first
            .as_deref()
            .map(super::selector_text)
            .unwrap_or_default(),
    }))
}

/// Start a run, answering api's confirmations (a prompt in a terminal,
/// else the flags).
pub async fn start_run(
    client: &mut Client,
    mut request: api::RunNowRequest,
    can_ask: bool,
) -> anyhow::Result<api::Accepted> {
    loop {
        match client.api.run_now(client.req(request.clone())).await {
            Ok(answer) => return Ok(answer.into_inner()),
            Err(status) if status.code() == tonic::Code::FailedPrecondition => {
                let message = status.message().to_string();
                let (flag, what) = if let Some(rest) = message.strip_prefix(CONCURRENT_PREFIX)
                    && !request.confirm_concurrent
                {
                    request.confirm_concurrent = true;
                    (
                        "--confirm-concurrent",
                        format!("another Apply is in progress on {rest}"),
                    )
                } else if let Some(rest) = message.strip_prefix(PAUSED_PREFIX)
                    && !request.confirm_paused
                {
                    request.confirm_paused = true;
                    ("--confirm-paused", format!("Apply is paused on {rest}"))
                } else {
                    return Err(status.into());
                };
                if !can_ask {
                    return Err(exit(
                        EXIT_PRECONDITION,
                        format!("{what}: give {flag} to go on"),
                    ));
                }
                let answer = prompt(&format!("{what}. Apply anyway? [y/N] "))?;
                if !matches!(answer.as_str(), "y" | "Y" | "yes") {
                    return Err(exit(EXIT_PRECONDITION, "not confirmed"));
                }
            }
            Err(status) => return Err(status.into()),
        }
    }
}

async fn run_now(client: &mut Client, args: RunArgs, globals: &Globals) -> anyhow::Result<i32> {
    let selector = host_selector(&args.host, &args.assignment, args.selector.as_deref());
    if selector.hosts.is_empty() && selector.assignments.is_empty() && selector.selector.is_empty()
    {
        return Err(exit(
            EXIT_USAGE,
            "say which hosts: --assignment, --host or -l",
        ));
    }
    let apply = args.mode == Mode::Apply;
    let waves = wave_plan(&args)?;
    if waves.is_some() && !apply {
        return Err(exit(EXIT_USAGE, "only an Apply goes in waves"));
    }
    if args.runbook.is_some() && !apply {
        return Err(exit(EXIT_USAGE, "a runbook runs with apply"));
    }
    let runbook = match &args.runbook {
        Some(name) => Some(api::RunbookRun {
            name: name.clone(),
            inputs_json: runbook_inputs(&args.inputs)?,
        }),
        None => None,
    };
    let ad_hoc_yaml = match &args.ad_hoc {
        Some(path) => std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?,
        None => String::new(),
    };
    if apply {
        confirm(globals, "Apply changes the selected hosts. Go on?")?;
    }
    let command = command_id("run");
    let request = api::RunNowRequest {
        command_id: command.clone(),
        selector: Some(selector),
        mode: if apply {
            api::Mode::Apply
        } else {
            api::Mode::Assess
        } as i32,
        pool: args.pool.clone().unwrap_or_default(),
        ad_hoc_yaml,
        confirm_concurrent: args.confirm_concurrent,
        reason: args.reason.clone(),
        confirm_paused: args.confirm_paused,
        waves,
        runbook,
    };
    let accepted = start_run(client, request, interactive() && !globals.yes).await?;
    if accepted.pending_approval {
        eprintln!("waiting for someone's approval (regencyctl get approvals)");
    }
    if !accepted.rollout_id.is_empty() {
        eprintln!(
            "rollout {} started (regencyctl get rollouts)",
            accepted.rollout_id
        );
    }
    println!("{}", accepted.command_id);
    if !args.wait {
        return Ok(0);
    }
    let rollout = (!accepted.rollout_id.is_empty()).then_some(accepted.rollout_id.clone());
    wait(
        client,
        &command,
        rollout.as_deref(),
        Duration::from_secs(args.timeout),
        globals.output,
    )
    .await
}

/// `NAME=VALUE` pairs as a JSON object (empty without any).
fn runbook_inputs(pairs: &[String]) -> anyhow::Result<String> {
    if pairs.is_empty() {
        return Ok(String::new());
    }
    let mut inputs = serde_json::Map::new();
    for pair in pairs {
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| exit(EXIT_USAGE, format!("--input {pair}: expected NAME=VALUE")))?;
        let value = serde_json::from_str(value)
            .unwrap_or_else(|_| serde_json::Value::String(value.to_string()));
        inputs.insert(name.to_string(), value);
    }
    Ok(serde_json::Value::Object(inputs).to_string())
}

/// `logs -f`: silence after the job's end before leaving.
const LAST_LINES: std::time::Duration = std::time::Duration::from_secs(2);

const TERMINAL: [&str; 4] = ["COMPLETED", "CANCELLED", "EXPIRED", "FAILED"];

/// What the jobs of a run say: 0 ok, 10 still non-compliant, 11 failed.
pub fn verdict(jobs: &[api::JobSummary]) -> i32 {
    if jobs.iter().any(|j| {
        matches!(j.state.as_str(), "EXPIRED" | "FAILED")
            || matches!(j.compliance.as_str(), "failed" | "error")
    }) {
        EXIT_JOBS_FAILED
    } else if jobs.iter().any(|j| {
        matches!(
            j.compliance.as_str(),
            "non_compliant" | "partially_assessed"
        )
    }) {
        EXIT_NON_COMPLIANT
    } else {
        0
    }
}

/// Follow a run's jobs until every one ended (and its rollout, if any).
pub async fn wait(
    client: &mut Client,
    command: &str,
    rollout: Option<&str>,
    timeout: Duration,
    format: Format,
) -> anyhow::Result<i32> {
    let deadline = Instant::now() + timeout;
    let quiet = Duration::from_secs(5);
    let mut seen: BTreeMap<String, api::JobSummary> = BTreeMap::new();
    let mut stream = client
        .api
        .watch_jobs(client.req(api::WatchJobsRequest {
            filter: Some(api::watch_jobs_request::Filter::Origin(command.to_string())),
            since_hours: 24,
        }))
        .await?
        .into_inner();
    let mut last_change = Instant::now();
    loop {
        if Instant::now() >= deadline {
            return Err(exit(EXIT_TIMEOUT, "--timeout reached; the jobs go on"));
        }
        match tokio::time::timeout(Duration::from_secs(1), stream.message()).await {
            Ok(Ok(Some(event))) => {
                if let Some(api::job_event::Event::Upsert(job)) = event.event {
                    if seen.get(&job.job_id).map(|j| &j.state) != Some(&job.state) {
                        eprintln!("{:<24} {:<10} {}", job.host_id, job.state, job.compliance);
                    }
                    seen.insert(job.job_id.clone(), job);
                    last_change = Instant::now();
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(status)) => return Err(status.into()),
            Err(_) => {}
        }
        let all_ended =
            !seen.is_empty() && seen.values().all(|j| TERMINAL.contains(&j.state.as_str()));
        if !all_ended || last_change.elapsed() < quiet {
            continue;
        }
        if let Some(rollout) = rollout {
            let state = client
                .api
                .get_rollout(client.req(api::GetRolloutRequest {
                    rollout_id: rollout.to_string(),
                }))
                .await?
                .into_inner();
            if matches!(state.state.as_str(), "RUNNING" | "PAUSED" | "WAITING") {
                last_change = Instant::now();
                continue;
            }
            if state.state == "STOPPED" {
                eprintln!("rollout stopped: {}", state.reason);
            }
        }
        break;
    }
    let jobs: Vec<api::JobSummary> = seen.into_values().collect();
    let code = verdict(&jobs);
    if matches!(format, Format::Json | Format::Yaml) {
        output::print(
            format,
            &[],
            &[],
            jobs.into_iter()
                .map(|j| Row {
                    name: j.job_id.clone(),
                    cells: Vec::new(),
                    wide: Vec::new(),
                    item: j,
                })
                .collect(),
        )?;
    }
    Ok(code)
}

async fn cancel(
    client: &mut Client,
    job: Option<String>,
    run: Option<String>,
) -> anyhow::Result<()> {
    let ids: Vec<String> = match (job, run) {
        (Some(job), None) => vec![job],
        (None, Some(run)) => jobs(
            client,
            Some(api::watch_jobs_request::Filter::Origin(run.clone())),
            24,
        )
        .await?
        .into_iter()
        .filter(|j| matches!(j.state.as_str(), "PENDING" | "RUNNING"))
        .map(|j| j.job_id)
        .collect(),
        _ => return Err(exit(EXIT_USAGE, "give a job id or --run <command id>")),
    };
    for job_id in ids {
        client
            .api
            .cancel_job(client.req(api::CancelJobRequest {
                command_id: command_id("cancel"),
                job_id: job_id.clone(),
            }))
            .await?;
        println!("cancellation requested: {job_id}");
    }
    Ok(())
}

/// One run-log line.
pub fn log_line(entry: &api::LiveEntry) -> String {
    let at = chrono::DateTime::from_timestamp_millis(entry.at)
        .map(|at| at.format("%H:%M:%S").to_string())
        .unwrap_or_default();
    let subject = if entry.attribute.is_empty() {
        String::new()
    } else {
        format!(" [{}]", entry.attribute)
    };
    let verdict = if entry.verdict.is_empty() {
        String::new()
    } else {
        format!(" {}", entry.verdict)
    };
    match entry.kind.as_str() {
        "output" | "raw_output" => format!("{at}{subject} | {}", entry.text.trim_end()),
        kind => format!("{at} {kind}{subject}{verdict} {}", entry.text.trim_end())
            .trim_end()
            .to_string(),
    }
}

async fn logs(client: &mut Client, job: &str, follow: bool) -> anyhow::Result<()> {
    if follow {
        let mut stream = client
            .api
            .watch_live(client.req(api::WatchLiveRequest {
                target: Some(api::watch_live_request::Target::JobId(job.to_string())),
            }))
            .await?
            .into_inner();
        let mut states = client
            .api
            .watch_jobs(client.req(api::WatchJobsRequest {
                filter: Some(api::watch_jobs_request::Filter::JobId(job.to_string())),
                since_hours: 24 * 400,
            }))
            .await?
            .into_inner();
        // the last lines may arrive after the job's end
        let mut ended = false;
        loop {
            tokio::select! {
                event = stream.message() => match event? {
                    Some(event) => match event.event {
                        Some(api::live_event::Event::Entry(entry)) => {
                            println!("{}", log_line(&entry));
                        }
                        Some(api::live_event::Event::Lost(lost)) => {
                            eprintln!("({lost} updates missed)");
                        }
                        Some(api::live_event::Event::SnapshotDone(_)) | None => {}
                    },
                    None => return Ok(()),
                },
                event = states.message(), if !ended => match event? {
                    Some(event) => {
                        if let Some(api::job_event::Event::Upsert(job)) = event.event {
                            ended = TERMINAL.contains(&job.state.as_str());
                        }
                    }
                    None => return Ok(()),
                },
                _ = tokio::time::sleep(LAST_LINES), if ended => return Ok(()),
            }
        }
    }
    let log = client
        .api
        .get_run_log(client.req(api::GetRunLogRequest {
            job_id: job.to_string(),
            month: String::new(),
        }))
        .await?
        .into_inner();
    if !log.found {
        return Err(exit(EXIT_NOT_FOUND, format!("no run log kept for {job}")));
    }
    for entry in &log.entries {
        println!("{}", log_line(entry));
    }
    if let Some(info) = log.info
        && (info.omitted_updates > 0 || info.dropped_updates > 0)
    {
        eprintln!(
            "(log incomplete: {} updates omitted, {} dropped)",
            info.omitted_updates, info.dropped_updates
        );
    }
    Ok(())
}

async fn decide(client: &mut Client, id: &str, decision: &str, note: String) -> anyhow::Result<()> {
    client
        .api
        .decide_approval(client.req(api::DecideApprovalRequest {
            command_id: command_id("approval"),
            approval_id: id.to_string(),
            decision: decision.to_string(),
            note,
        }))
        .await?;
    println!("{id}: {decision} accepted");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(state: &str, compliance: &str) -> api::JobSummary {
        api::JobSummary {
            state: state.into(),
            compliance: compliance.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_run_exit_code_says_how_its_jobs_went() {
        assert_eq!(
            verdict(&[
                job("COMPLETED", "remediated"),
                job("COMPLETED", "compliant")
            ]),
            0
        );
        assert_eq!(
            verdict(&[
                job("COMPLETED", "remediated"),
                job("COMPLETED", "non_compliant")
            ]),
            EXIT_NON_COMPLIANT
        );
        assert_eq!(
            verdict(&[job("COMPLETED", "non_compliant"), job("EXPIRED", "")]),
            EXIT_JOBS_FAILED
        );
        assert_eq!(verdict(&[job("COMPLETED", "error")]), EXIT_JOBS_FAILED);
    }

    #[test]
    fn wave_flags_become_a_plan() {
        let args = RunArgs {
            mode: Mode::Apply,
            assignment: vec!["api/web".into()],
            host: Vec::new(),
            selector: None,
            pool: None,
            ad_hoc: None,
            runbook: None,
            inputs: Vec::new(),
            waves: Some("1, 5,25%".into()),
            max_failures: Some("10%".into()),
            pause: Some("10m".into()),
            first: Some("canary=true".into()),
            reason: String::new(),
            confirm_concurrent: false,
            confirm_paused: false,
            wait: false,
            timeout: 60,
        };
        let plan = wave_plan(&args).unwrap().unwrap();
        assert_eq!(plan.sizes, ["1", "5", "25%"]);
        assert_eq!((plan.pause_sec, plan.pause_manual), (600, false));
        assert_eq!(plan.first, r#"{canary="true"}"#);
    }
}
