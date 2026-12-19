//! D34 end to end against a running regency with agentless hosts (the lab's
//! `dev/run_managed` dataset): REPL commands of every mode through the api,
//! as the web client sends them, with their results, live output, history
//! and the separation from regular jobs checked.
//!
//!   cargo run -p api --example repl -- <api url> <admin password file> [agent host]
//!   e.g. https://10.23.6.40:8080 dev/secrets/homelab-admin regops-as1-0014
//!   (with REGENCY_CA_FILE=dev/secrets/homelab-ca.pem)
//!
//! With an agent host (D51: its agent takes tasks), a Regent command goes
//! through its channel and a raw one is refused (host unreachable).

#[path = "common/client.rs"]
mod client;

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use futures::StreamExt;
use regencylib::api::regency_client::RegencyClient;
use regencylib::model::{CatalogBody, CatalogItem};
use regencylib::proto as api;
use regent_sdk::engine::EngineKind;
use tonic::Request;
use tonic::transport::Channel;

fn authed<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

struct Run {
    client: RegencyClient<Channel>,
    token: String,
    session: String,
    commands: u32,
}

/// One command's ending, per host: (job state, compliance, error).
type Ends = BTreeMap<String, (String, String, String)>;

impl Run {
    /// Send a command, wait until every host's job is over; returns their
    /// endings and the raw output received live, per host.
    async fn command(
        &mut self,
        hosts: &[String],
        kind: api::ReplKind,
        mode: api::Mode,
        input: &str,
        tweak: impl FnOnce(&mut api::ReplRunRequest),
    ) -> anyhow::Result<(Ends, HashMap<String, Vec<u8>>)> {
        self.commands += 1;
        let command_id = format!("check-{}-{}", self.session, self.commands);
        let mut watch = api::WatchJobsRequest::new();
        watch.set_origin(self.session.as_str());
        let mut jobs = self
            .client
            .watch_jobs(authed(watch, &self.token))
            .await?
            .into_inner();
        let mut live_request = api::WatchLiveRequest::new();
        live_request.set_session_id(self.session.as_str());
        let mut live = self
            .client
            .watch_live(authed(live_request, &self.token))
            .await?
            .into_inner();

        let mut request = api::ReplRunRequest::new();
        request.set_command_id(command_id.as_str());
        request.set_session_id(self.session.as_str());
        let mut selector = api::HostSelector::new();
        for host in hosts {
            selector.hosts_mut().push(host.as_str());
        }
        request.set_selector(selector);
        request.set_kind(kind);
        request.set_mode(mode);
        request.set_input(input);
        request.set_cols(100);
        tweak(&mut request);
        self.client.repl_run(authed(request, &self.token)).await?;

        let prefix = format!("repl:{}:{command_id}:", self.session);
        let mut ends = Ends::new();
        let mut output: HashMap<String, Vec<u8>> = HashMap::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
        while ends.len() < hosts.len() {
            tokio::select! {
                event = jobs.next() => {
                    let Some(event) = event else { anyhow::bail!("WatchJobs ended") };
                    let event = event?;
                    if !event.has_upsert() {
                        continue;
                    }
                    let job = event.upsert();
                    let id = job.job_id().to_string();
                    let Some(host) = id.strip_prefix(&prefix) else { continue };
                    if !job.has_repl() {
                        anyhow::bail!("job {id} has no REPL block");
                    }
                    let state = job.state().to_string();
                    if !matches!(state.as_str(), "PENDING" | "RUNNING" | "CANCELLING") {
                        ends.insert(host.to_string(), (state, job.compliance().to_string(), job.error().to_string()));
                    }
                }
                event = live.next() => {
                    if let Some(Ok(event)) = event
                        && event.has_entry()
                        && event.entry().kind() == "raw_output"
                        && let Some(host) = event.entry().job_id().to_string().strip_prefix(&prefix)
                    {
                        output.entry(host.to_string()).or_default().extend_from_slice(event.entry().data());
                    }
                }
                _ = tokio::time::sleep_until(deadline) => anyhow::bail!("command {input:?}: not every host answered in 3 min: {ends:?}"),
            }
        }
        // the live output may trail the job's end a little
        let settle = tokio::time::Instant::now() + Duration::from_millis(1500);
        while let Ok(Some(Ok(event))) = tokio::time::timeout_at(settle, live.next()).await {
            if event.has_entry()
                && event.entry().kind() == "raw_output"
                && let Some(host) = event.entry().job_id().to_string().strip_prefix(&prefix)
            {
                output
                    .entry(host.to_string())
                    .or_default()
                    .extend_from_slice(event.entry().data());
            }
        }
        println!("  {input:?} → {ends:?}");
        for (host, bytes) in &output {
            println!("    {host}: {:?}", String::from_utf8_lossy(bytes));
        }
        Ok((ends, output))
    }
}

fn check(ok: bool, what: &str) -> anyhow::Result<()> {
    if ok {
        println!("ok: {what}");
        Ok(())
    } else {
        anyhow::bail!("FAILED: {what}")
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let url = args
        .next()
        .unwrap_or_else(|| "https://10.23.6.40:8080".into());
    let password_file = args
        .next()
        .unwrap_or_else(|| "dev/secrets/homelab-admin".into());
    let agent_host = args.next();
    let password = std::fs::read_to_string(&password_file)?;
    let mut client = client::connect(&url).await?;
    let mut login = api::LoginRequest::new();
    login.set_username("admin");
    login.set_password(password.trim());
    let token = client.login(login).await?.into_inner().token().to_string();

    // a few agentless hosts of each engine, from the catalog
    let mut list = api::ListCatalogRequest::new();
    list.set_type("hostdef");
    let catalog = client
        .list_catalog(authed(list, &token))
        .await?
        .into_inner();
    let (mut embedded, mut ansible) = (Vec::new(), Vec::new());
    for entry in catalog.items() {
        let Ok(item) = serde_json::from_str::<CatalogItem>(&entry.item_json().to_string()) else {
            continue;
        };
        if let CatalogBody::Hostdef(def) = item.body {
            match def.engine {
                EngineKind::Ansible => ansible.push(def.host_id),
                EngineKind::Embedded => embedded.push(def.host_id),
            }
        }
    }
    embedded.sort();
    ansible.sort();
    embedded.truncate(3);
    ansible.truncate(1);
    check(embedded.len() == 3, "three agentless hosts in the catalog")?;
    println!("hosts: {embedded:?}, ansible: {ansible:?}");

    let session = format!("check{:x}", chrono::Utc::now().timestamp_millis());
    let mut run = Run {
        client: client.clone(),
        token: token.clone(),
        session: session.clone(),
        commands: 0,
    };

    // 1. raw: a terminal (escape sequences, invalid UTF-8 kept), the cwd
    let (ends, output) = run
        .command(
            &embedded,
            api::ReplKind::Raw,
            api::Mode::Apply,
            r"printf '\033[1;32mgreen\033[0m \377 %s\n' $(pwd); test -t 1 && echo tty; stty size",
            |r| r.set_cwd("/tmp"),
        )
        .await?;
    check(
        ends.values()
            .all(|(s, c, _)| s == "COMPLETED" && c == "succeeded"),
        "raw: every host exits 0",
    )?;
    for host in &embedded {
        let bytes = output.get(host).cloned().unwrap_or_default();
        let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
        check(
            has(b"\x1b[1;32mgreen\x1b[0m \xff /tmp") && has(b"tty") && has(b"24 100"),
            &format!("raw on {host}: bytes as printed in a 100×24 terminal, in /tmp"),
        )?;
    }

    // 2. raw: a failure and the time limit
    let (ends, _) = run
        .command(
            &embedded[..1],
            api::ReplKind::Raw,
            api::Mode::Apply,
            "exit 3",
            |_| {},
        )
        .await?;
    check(
        ends.values()
            .all(|(_, c, e)| c == "failed" && e == "exit status 3"),
        "raw: exit status 3 reported",
    )?;
    let started = std::time::Instant::now();
    let (ends, _) = run
        .command(
            &embedded[..1],
            api::ReplKind::Raw,
            api::Mode::Apply,
            "sleep 600",
            |r| r.set_timeout_sec(3),
        )
        .await?;
    check(
        ends.values()
            .all(|(_, c, e)| c == "failed" && e.starts_with("timed out"))
            && started.elapsed() < Duration::from_secs(60),
        "raw: interrupted at its time limit",
    )?;

    // 3. Regent: Assess then Apply one attribute
    let file = format!("/tmp/regency-repl-check-{session}");
    let attribute = format!(
        "Name: repl check\nBecome: !None\nDetail: !LineInFile\n  FilePath: {file}\n  State: !Present\n    Create: true\n  Line: !Raw \"checked\"\n"
    );
    let (ends, _) = run
        .command(
            &embedded[..1],
            api::ReplKind::Regent,
            api::Mode::Assess,
            &attribute,
            |_| {},
        )
        .await?;
    check(
        ends.values().all(|(_, c, _)| c == "non_compliant"),
        "Regent: Assess finds the line missing",
    )?;
    let (ends, _) = run
        .command(
            &embedded[..1],
            api::ReplKind::Regent,
            api::Mode::Apply,
            &attribute,
            |_| {},
        )
        .await?;
    check(
        ends.values().all(|(_, c, _)| c == "remediated"),
        "Regent: Apply writes it",
    )?;
    let (_, output) = run
        .command(
            &embedded[..1],
            api::ReplKind::Raw,
            api::Mode::Apply,
            &format!("cat {file}; rm -f {file}"),
            |_| {},
        )
        .await?;
    check(
        output
            .get(&embedded[0])
            .is_some_and(|b| b.windows(7).any(|w| w == b"checked")),
        "raw: the file the Regent command wrote",
    )?;

    // 4. Ansible: one module call on an Ansible-bound host (if any)
    if let Some(host) = ansible.first() {
        let (ends, _) = run
            .command(
                std::slice::from_ref(host),
                api::ReplKind::Ansible,
                api::Mode::Assess,
                "ping",
                |_| {},
            )
            .await?;
        check(
            ends.values()
                .all(|(s, c, _)| s == "COMPLETED" && c == "compliant"),
            "Ansible: ping in check mode",
        )?;
    }

    // 5. history and separation from regular jobs
    let mut history = api::ListReplHistoryRequest::new();
    history.set_session_id(session.as_str());
    let entries = client
        .list_repl_history(authed(history, &token))
        .await?
        .into_inner();
    let expected = 3 + 1 + 1 + 2 + 1 + usize::from(!ansible.is_empty());
    check(
        entries.entries().len() == expected,
        &format!("history of the session: {expected} commands × hosts"),
    )?;
    let raw = entries
        .entries()
        .iter()
        .find(|e| {
            e.has_exit_status()
                && e.output_bytes() > 0
                && e.repl().input().to_string().contains("green")
        })
        .map(|e| e.job_id().to_string());
    check(
        raw.is_some(),
        "history: a raw entry with its exit status and output size",
    )?;
    let mut get = api::GetReplOutputRequest::new();
    get.set_job_id(raw.unwrap_or_default().as_str());
    let stored = client
        .get_repl_output(authed(get, &token))
        .await?
        .into_inner();
    check(
        stored.output().windows(5).any(|w| w == b"green"),
        "GetReplOutput: the stored bytes",
    )?;
    let mut by_host = api::ListReplHistoryRequest::new();
    by_host.set_host_id(embedded[0].as_str());
    let host_entries = client
        .list_repl_history(authed(by_host, &token))
        .await?
        .into_inner();
    check(
        host_entries.entries().iter().any(|e| {
            e.job_id()
                .to_string()
                .starts_with(&format!("repl:{session}:"))
        }),
        "the host's REPL history",
    )?;
    let sessions = client
        .list_repl_sessions(authed(api::ListReplSessionsRequest::new(), &token))
        .await?
        .into_inner();
    check(
        sessions.sessions().iter().any(|s| {
            s.session_id() == session.as_str() && s.principal().to_string().contains("admin")
        }),
        "the session is listed, with its user",
    )?;
    // the host's regular jobs and reports leave REPL commands out
    let mut watch = api::WatchJobsRequest::new();
    let mut selector = api::HostSelector::new();
    selector.hosts_mut().push(embedded[0].as_str());
    watch.set_hosts(selector);
    watch.set_since_hours(1);
    let mut jobs = client.watch_jobs(authed(watch, &token)).await?.into_inner();
    let mut leaked = false;
    while let Ok(Some(Ok(event))) = tokio::time::timeout(Duration::from_secs(5), jobs.next()).await
    {
        if event.has_snapshot_done() {
            break;
        }
        if event.has_upsert() && event.upsert().job_id().to_string().starts_with("repl:") {
            leaked = true;
        }
    }
    check(!leaked, "REPL jobs stay out of a host's regular jobs")?;
    let mut reports = api::ListReportsRequest::new();
    reports.set_host_id(embedded[0].as_str());
    reports.set_page_size(500);
    let reports = client
        .list_reports(authed(reports, &token))
        .await?
        .into_inner();
    check(
        !reports
            .reports()
            .iter()
            .any(|r| r.job_id().to_string().starts_with("repl:")),
        "REPL reports stay out of a host's report history",
    )?;
    // 6. an agent-based host: Regent through its channel, raw refused
    if let Some(host) = &agent_host {
        let hosts = std::slice::from_ref(host);
        let probe = format!(
            "Name: repl agent check\nBecome: !None\nDetail: !LineInFile\n  FilePath: /tmp/regency-repl-agent-{session}\n  State: !Absent\n  Line: !Raw \"never\"\n"
        );
        let (ends, _) = run
            .command(
                hosts,
                api::ReplKind::Regent,
                api::Mode::Assess,
                &probe,
                |_| {},
            )
            .await?;
        check(
            ends.values()
                .all(|(s, c, _)| s == "COMPLETED" && c == "compliant"),
            &format!("Regent on agent host {host}: through its channel"),
        )?;
        let (ends, _) = run
            .command(hosts, api::ReplKind::Raw, api::Mode::Apply, "true", |_| {})
            .await?;
        check(
            ends.values()
                .all(|(_, _, e)| e.to_lowercase().contains("unreachable")),
            &format!("raw on agent host {host}: refused (host unreachable)"),
        )?;
    }
    println!("REPL check passed (session {session})");
    Ok(())
}
