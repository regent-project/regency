//! Representative development dataset for a running dev stack (dev/README.md;
//! `dev/run_locally` runs it): API source `dataset` with thousands of hosts in
//! labels, a few desired states and assignments selecting hosts by labels
//! (D29: `baseline` for every host but the unassigned `bastion` ones, plus
//! `web`/`db`/`edge`/`cache` where their labels match (`cache` is remediated
//! by the runbook `restart-cache`), and `ssh-managed` for the
//! agentless hosts only, runners' SSH settings, never the regops agents) and
//! schedules, then a first Assess of everything so the map fills at
//! once.
//!
//!   cargo run -p api --example dataset -- [--hosts N] [--url URL] [--no-run]
//!       [--password-file PATH] [--single-pool]
//!       [--ssh ADDR:PORT --ssh-user USER --ssh-key PATH [--host-key SHA256:…]...]
//!       [--agents N --agent-gateway URL --ca-file PATH [--server-name NAME]]
//!       [--ansible-source ID --ansible-repo PATH]
//!
//! Every host is this machine with its own directory
//! `/tmp/regency-dev/hosts/<host>/` (the files its desired states check) and
//! its own lock (`/tmp/regency-dev/locks/<host>`), so hosts are independent
//! for D4's host lock. This machine is reached as Localhost (regency runs
//! here, `dev/run_locally`) or, with `--ssh`, over SSH at ADDR:PORT as USER
//! with the private key at PATH **on the runners' side** (a file secret
//! reference resolved by the runner, D9), its host key checked against the
//! `--host-key` fingerprints (regency runs elsewhere, `dev/run_homelab`).
//! `--single-pool` puts every host in the `default` runner pool (a single
//! runner, e.g. the all-in-one). `--password-file`: the bootstrap admin's
//! password (default `dev/secrets/bootstrap-admin`).
//!
//! `--agents N` adds N **agent-based** hosts (`regops-<region>-NNNN`), each
//! meant for its own local regops agent reporting to the agent gateway at URL
//! (D5, built-in CA enrollment, D13): their files, an enrollment token
//! (issued here, only while the agent has no certificate), the desired state
//! of each one in the Git repository `/tmp/regency-dev/agents-repo/states/`
//! (committed by `dev/run_homelab`) and its regops configuration
//! `/tmp/regency-dev/agents/<host>/config.toml`, the agent gateway's CA at PATH.
//! They are not in the catalog: until regops can take its state from regency
//! (D23), they show as unassigned hosts, with their reports and live logs. Each run rewrites those files with a fixed mix of
//! compliant hosts and drift (on about 4 % of the hosts, `etc/nginx` is
//! read-only with `server_tokens` missing: an Apply cannot fix "hide nginx
//! version" there, the web hosts among them stay not compliant on that one
//! attribute); `legacy` hosts are unreachable SSH hosts
//! (error reports); `edge` hosts belong to the `edge` runner pool.
//! The catalog is only written when it differs (deterministic command ids);
//! hosts beyond `--hosts` are removed from the catalog.
//!
//! `--ansible-source ID --ansible-repo PATH` adds the Git source ID at PATH
//! (on regency's side; `dev/ansible-demo/`, whose roles and `!Ansible`
//! states act on these same files) and `app-*` hosts bound to the Ansible
//! engine (D33; runner pool `ansible`), their `etc/webapp/app.conf` drifting
//! on some of them. No assignment selects them for Ansible: the Ansible demo
//! creates it in the web UI.

#[path = "common/client.rs"]
mod client;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use regencylib::api::regency_client::RegencyClient;
use regencylib::labels::LabelSelector;
use regencylib::model::*;
use regencylib::proto as api;
use regent_sdk::DesiredState;
use regent_sdk::engine::EngineKind;
use regent_sdk::hosts::lock::HostLockSettings;
use regent_sdk::hosts::managed_host::ManagedHostBuilder;
use regent_sdk::hosts::transports::ssh2::{Ssh2Auth, Ssh2HostKey};
use regent_sdk::hosts::transports::{Connection, TargetUser};
use regent_sdk::secrets::SecretReference;
use tonic::Request;
use tonic::transport::Channel;

const SOURCE: &str = "dataset";
const ROOT: &str = "/tmp/regency-dev";
/// Bump when the generated definitions change (part of the command ids).
const VERSION: &str = "v4";

/// (inventory, share of the hosts, runner pool, role)
const INVENTORIES: &[(&str, u32, Option<&str>, &str)] = &[
    ("web", 22, None, "frontend"),
    ("api", 16, None, "api"),
    ("worker", 12, None, "batch"),
    ("k8s", 18, None, "platform"),
    ("db", 5, None, "database"),
    ("cache", 6, None, "database"),
    ("queue", 3, None, "platform"),
    ("monitoring", 2, None, "platform"),
    ("ci", 4, None, "tooling"),
    ("bastion", 1, None, "tooling"),
    ("edge", 8, Some("edge"), "edge"),
    ("legacy", 3, None, "legacy"),
];
const REGIONS: &[&str] = &["eu-west-1", "us-east-1", "ap-southeast-1"];
const TEAMS: &[&str] = &["payments", "search", "identity", "platform", "data"];

const BASELINE: &str = r#"---
Attributes:
  - Name: login banner
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/motd"
      State: !Present
        Create: true
      Line: !Raw "Managed by regency: unauthorized access is prohibited"
  - Name: no root login over SSH
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/ssh/sshd_config"
      State: !Absent
        FileMustExistAnyway: false
      Line: !Raw "PermitRootLogin yes"
  - Name: swappiness
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/sysctl.conf"
      State: !Present
        Create: true
      Line: !Raw "vm.swappiness = 10"
  - Name: inventory check
    Become: !None
    Timeout: 20s
    Detail: !Debug
      Msg: "baseline checked on {{ host }}"
"#;

const WEB: &str = r#"---
Attributes:
  - Name: nginx workers
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/nginx/nginx.conf"
      State: !Present
        Create: true
      Line: !Raw "worker_processes auto;"
  - Name: hide nginx version
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/nginx/nginx.conf"
      State: !Present
        Create: true
      Line: !Raw "server_tokens off;"
"#;

const DB: &str = r#"---
Attributes:
  - Name: connection limit
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/postgresql/postgresql.conf"
      State: !Present
        Create: true
      Line: !Raw "max_connections = 500"
  - Name: TLS only
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/postgresql/postgresql.conf"
      State: !Present
        Create: true
      Line: !Raw "ssl = on"
"#;

const EDGE: &str = r#"---
Attributes:
  - Name: drop invalid packets
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/firewall.rules"
      State: !Present
        Create: true
      Line: !Raw "-A INPUT -m conntrack --ctstate INVALID -j DROP"
  - Name: edge cache warm-up
    Become: !None
    Timeout: 20s
    Detail: !Debug
      Msg: "edge {{ host }} ready"
"#;

/// Its remediation is a runbook (D63): the check only tells the cache is
/// hung, `restart-cache` brings it back, then the attribute is checked again.
const CACHE: &str = r#"---
Attributes:
  - Name: cache answers
    Become: !None
    Timeout: 20s
    Detail: !CommandCheck
      Cmd: "grep -qx 'state=serving' '/tmp/regency-dev/hosts/{{ host }}/run/cache.status'"
    Remediate: !Runbook
      Name: restart-cache
      Inputs: { dir: "/tmp/regency-dev/hosts/{{ host }}" }
"#;

const RESTART_CACHE: &str = r#"---
Name: restart-cache
From: Host
Timeout: 1m
Inputs:
  dir: { Type: String, Description: "the host's directory" }
Actions:
  - Name: keep a trace
    ContinueOnError: true
    Detail: !Script
      Interpreter: Bash
      Inline: |
        #!/bin/bash
        # what the cache looked like before the restart
        mkdir -p "$REGENT_INPUT_DIR/log"
        {
          echo "$(date -Is) $REGENT_ATTRIBUTE: failed"
          cat "$REGENT_INPUT_DIR/run/cache.status"
        } >> "$REGENT_INPUT_DIR/log/cache-restarts.log"
  - Name: restart the cache
    Detail: !Script
      Interpreter: Bash
      Inline: |
        #!/bin/bash
        status="$REGENT_INPUT_DIR/run/cache.status"
        echo "stopping the cache on $REGENT_HOST_ID"
        rm -f "$status"
        sleep 2
        echo "starting it again"
        echo "state=serving" > "$status"
"#;

/// FNV-1a: stable across runs and machines.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Stable pseudo-random value of a host, in 0..100.
fn roll(host: &str, salt: &str) -> u64 {
    fnv(&format!("{salt}:{host}")) % 100
}

struct Host {
    id: String,
    labels: BTreeMap<String, String>,
    engine: EngineKind,
    /// Runner pool of its group (`edge`), unless `--single-pool`.
    pool: Option<&'static str>,
    unreachable: bool,
}

/// Share of the `app` hosts (`--ansible-source`), like [`INVENTORIES`].
const APP_SHARE: u32 = 3;

fn hosts(total: u32, ansible: bool) -> Vec<Host> {
    let shares: u32 = INVENTORIES.iter().map(|i| i.1).sum();
    let mut list = Vec::new();
    let app = ansible.then_some(("app", APP_SHARE, None, "frontend"));
    for (inventory, share, pool, role) in INVENTORIES.iter().chain(app.as_ref()) {
        let count = (total * share).div_ceil(shares).max(1);
        for n in 1..=count {
            let region = REGIONS[(n as usize) % REGIONS.len()];
            let short: String = region.split('-').map(|p| &p[..1]).collect();
            let id = format!("{inventory}-{short}-{n:04}");
            let env = match roll(&id, "env") {
                0..70 => "prod",
                70..90 => "staging",
                _ => "dev",
            };
            let mut labels: BTreeMap<String, String> = [
                ("kind".to_string(), inventory.to_string()),
                ("env".to_string(), env.to_string()),
                ("region".to_string(), region.to_string()),
                ("role".to_string(), role.to_string()),
            ]
            .into();
            if !matches!(*inventory, "bastion" | "monitoring" | "legacy") {
                let team = TEAMS[roll(&id, "team") as usize % TEAMS.len()];
                labels.insert("team".into(), team.into());
            }
            // labels putting a few hosts in two assignments' groups (dashed
            // links on the map)
            if *inventory == "k8s" || (*inventory == "worker" && n % 5 == 0) {
                labels.insert("platform".into(), "k8s".into());
            }
            if *inventory == "db" || (*inventory == "cache" && n % 4 == 0) {
                labels.insert("storage".into(), "db".into());
            }
            let engine = if *inventory == "app" {
                EngineKind::Ansible
            } else {
                EngineKind::Embedded
            };
            list.push(Host {
                id,
                labels,
                engine,
                pool: *pool,
                unreachable: *inventory == "legacy",
            });
        }
    }
    list
}

/// How the runners reach this machine (`--ssh`), Localhost otherwise.
struct SshTarget {
    endpoint: String,
    user: String,
    key: String,
    host_keys: Vec<String>,
}

fn builder(host: &Host, ssh: Option<&SshTarget>) -> ManagedHostBuilder {
    let (endpoint, method) = if host.unreachable {
        // nothing listens on port 1: an error report (connection refused)
        let key = SecretReference::from("dev/secrets/legacy-ssh-key", None);
        (
            "127.0.0.1:1",
            Connection::Ssh2(Ssh2Auth::key("deploy", key)),
        )
    } else if let Some(ssh) = ssh {
        let mut auth = Ssh2Auth::key(&ssh.user, SecretReference::from(&ssh.key, None));
        if !ssh.host_keys.is_empty() {
            auth = auth.with_host_key(Ssh2HostKey::Fingerprints(ssh.host_keys.clone()));
        }
        (ssh.endpoint.as_str(), Connection::Ssh2(auth))
    } else {
        (
            "localhost",
            Connection::Localhost(TargetUser::current_user()),
        )
    };
    let mut builder = ManagedHostBuilder::new(&host.id, endpoint, Some(method));
    builder.host_vars = Some([("host".to_string(), host.id.clone())].into());
    builder.set_host_lock(Some(HostLockSettings {
        path: format!("{ROOT}/locks/{}", host.id),
        ..Default::default()
    }));
    builder
}

/// Write the host's files: most hosts compliant, some drifting.
fn prepare_files(host: &Host) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = Path::new(ROOT).join("hosts").join(&host.id);
    for dir in ["etc/ssh", "etc/nginx", "etc/postgresql", "run"] {
        std::fs::create_dir_all(root.join(dir))?;
    }
    // writable again, should an earlier run have locked it
    let nginx_dir = root.join("etc/nginx");
    std::fs::set_permissions(&nginx_dir, std::fs::Permissions::from_mode(0o755))?;
    if let Ok(meta) = std::fs::metadata(nginx_dir.join("nginx.conf")) {
        let mut mode = meta.permissions();
        mode.set_mode(0o644);
        std::fs::set_permissions(nginx_dir.join("nginx.conf"), mode)?;
    }
    let drift = |what: &str, percent: u64| roll(&host.id, what) < percent;
    // a host an Apply cannot fix: its nginx configuration is read-only
    let locked = drift("nginx-locked", 4);
    let mut motd = String::from("Welcome\n");
    if !drift("motd", 12) {
        motd.push_str("Managed by regency: unauthorized access is prohibited\n");
    }
    let mut sshd = String::from("Port 22\nPasswordAuthentication no\n");
    if drift("sshd", 6) {
        sshd.push_str("PermitRootLogin yes\n");
    }
    if !drift("sshd-alive", 10) {
        sshd.push_str("ClientAliveInterval 30\n");
    }
    if !drift("sshd-startups", 7) {
        sshd.push_str("MaxStartups 100:30:200\n");
    }
    let swappiness = if drift("sysctl", 8) { 60 } else { 10 };
    let mut nginx = String::from("worker_processes auto;\n");
    if !locked && !drift("nginx", 15) {
        nginx.push_str("server_tokens off;\n");
    }
    let mut postgres = String::from("max_connections = 500\n");
    if !drift("postgres", 20) {
        postgres.push_str("ssl = on\n");
    }
    let firewall = if drift("firewall", 25) {
        "-A INPUT -j ACCEPT\n"
    } else {
        "-A INPUT -m conntrack --ctstate INVALID -j DROP\n"
    };
    std::fs::write(root.join("etc/motd"), motd)?;
    std::fs::write(root.join("etc/ssh/sshd_config"), sshd)?;
    std::fs::write(
        root.join("etc/sysctl.conf"),
        format!("vm.swappiness = {swappiness}\n"),
    )?;
    std::fs::write(root.join("etc/nginx/nginx.conf"), nginx)?;
    if locked {
        std::fs::set_permissions(
            nginx_dir.join("nginx.conf"),
            std::fs::Permissions::from_mode(0o444),
        )?;
        std::fs::set_permissions(&nginx_dir, std::fs::Permissions::from_mode(0o555))?;
    }
    std::fs::write(root.join("etc/postgresql/postgresql.conf"), postgres)?;
    std::fs::write(root.join("etc/firewall.rules"), firewall)?;
    let cache = if drift("cache-hung", 30) {
        "hung"
    } else {
        "serving"
    };
    std::fs::write(root.join("run/cache.status"), format!("state={cache}\n"))?;
    if host.engine == EngineKind::Ansible {
        let webapp = root.join("etc/webapp");
        if drift("webapp-missing", 10) {
            let _ = std::fs::remove_dir_all(&webapp);
        } else {
            std::fs::create_dir_all(&webapp)?;
            let workers = if drift("webapp", 25) { 2 } else { 4 };
            std::fs::write(
                webapp.join("app.conf"),
                format!("listen = 8080\nworkers = {workers}\n"),
            )?;
        }
    }
    Ok(())
}

fn authed<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

fn doc_id(body: &CatalogBody) -> String {
    match body {
        CatalogBody::Source(s) => format!("source:{}", s.source_id),
        CatalogBody::Inventory(i) => format!("inventory:{}:{}", i.source_id, i.name),
        CatalogBody::Hostdef(h) => format!("hostdef:{}:{}", h.source_id, h.host_id),
        CatalogBody::DesiredState(e) => format!("desired_state:{}:{}", e.source_id, e.name),
        CatalogBody::Assignment(a) => format!("assignment:{}:{}", a.source_id, a.name),
        CatalogBody::SourceRevision(r) => format!("source_revision:{}", r.source_id),
        CatalogBody::Labels(l) => format!("labels:{}:{}", l.source_id, l.host_id),
        CatalogBody::CollectorStatus(c) => format!("collector:{}", c.source_id),
        CatalogBody::Credential(c) => format!("credential:{}:{}", c.source_id, c.name),
        CatalogBody::Runbook(r) => format!("runbook:{}:{}", r.source_id, r.name()),
        CatalogBody::RunbookFiles(f) => {
            regencylib::model::runbook_files_doc_id(&f.source_id, &f.runbook)
        }
    }
}

/// D64: what `dev/failure_drill` runs on hosts: a line per run in
/// `<dir>/drill/<tag>` (counted by the drill), then a pause; a second tag
/// written by a second action (cancellation stops between actions).
const DRILL_RUNBOOK: &str = r#"---
Name: drill-mark
From: Host
Timeout: 5m
Inputs:
  dir: { Type: String }
  tag: { Type: String }
  seconds: { Type: Number, Default: 0 }
  then: { Type: String }
Actions:
  - Name: mark
    Detail: !Script
      Interpreter: Sh
      Inline: |
        mkdir -p "$REGENT_INPUT_DIR/drill"
        echo "$REGENT_INPUT_TAG" >> "$REGENT_INPUT_DIR/drill/$REGENT_INPUT_TAG"
        sleep "$REGENT_INPUT_SECONDS"
  - Name: second mark
    Detail: !Script
      Interpreter: Sh
      Inline: |
        [ -n "${REGENT_INPUT_THEN:-}" ] || exit 0
        echo "$REGENT_INPUT_THEN" >> "$REGENT_INPUT_DIR/drill/$REGENT_INPUT_THEN"
"#;

/// What runners need from the sshd of the hosts they reach (agentless hosts
/// only: regops agents are never reached over SSH).
const SSH_MANAGED: &str = r#"---
Attributes:
  - Name: SSH keep-alive
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/ssh/sshd_config"
      State: !Present
        Create: true
      Line: !Raw "ClientAliveInterval 30"
  - Name: SSH connection bursts
    Become: !None
    Timeout: 20s
    Detail: !LineInFile
      FilePath: "/tmp/regency-dev/hosts/{{ host }}/etc/ssh/sshd_config"
      State: !Present
        Create: true
      Line: !Raw "MaxStartups 100:30:200"
"#;

fn selector(assignments: &[&str]) -> api::HostSelector {
    let mut selector = api::HostSelector::new();
    for assignment in assignments {
        selector
            .assignments_mut()
            .push(format!("{SOURCE}/{assignment}").as_str());
    }
    selector
}

/// (assignment, selector, priority, desired states base first): like a
/// Salt top file, a host gets every assignment matching its labels (D29);
/// bastion is left unassigned like hosts not managed yet (grey on the map).
const ASSIGNMENTS: &[(&str, &str, i32, &[&str])] = &[
    ("baseline", r#"{kind!="bastion"}"#, 0, &["baseline"]),
    ("web", r#"{kind=~"web|api"}"#, 10, &["web"]),
    ("db", r#"{storage="db"}"#, 10, &["db"]),
    ("edge", r#"{kind="edge"}"#, 10, &["edge"]),
    ("cache", r#"{kind="cache"}"#, 10, &["cache"]),
    // agentless hosts only: a reporting agent's hosts carry `source="regops"`
    (
        "ssh-managed",
        r#"{kind!="bastion", source!="regops"}"#,
        5,
        &["ssh-managed"],
    ),
];

enum Every {
    Seconds(u64),
    Cron(&'static str, &'static str),
}

struct ScheduleSpec {
    id: &'static str,
    every: Every,
    assignment: &'static str,
    job: api::Mode,
    enabled: bool,
}

fn schedules() -> Vec<ScheduleSpec> {
    vec![
        ScheduleSpec {
            id: "dataset-baseline-assess",
            every: Every::Seconds(600),
            assignment: "baseline",
            job: api::Mode::Assess,
            enabled: true,
        },
        ScheduleSpec {
            id: "dataset-web-assess",
            every: Every::Seconds(300),
            assignment: "web",
            job: api::Mode::Assess,
            enabled: true,
        },
        ScheduleSpec {
            id: "dataset-db-assess",
            every: Every::Cron("*/15 * * * *", "UTC"),
            assignment: "db",
            job: api::Mode::Assess,
            enabled: true,
        },
        ScheduleSpec {
            id: "dataset-edge-apply",
            every: Every::Cron("0 3 * * *", "Europe/Paris"),
            assignment: "edge",
            job: api::Mode::Apply,
            enabled: true,
        },
        ScheduleSpec {
            id: "dataset-baseline-apply",
            every: Every::Seconds(3600),
            assignment: "baseline",
            job: api::Mode::Apply,
            enabled: false,
        },
    ]
}

struct Args {
    url: String,
    hosts: u32,
    run: bool,
    password_file: String,
    single_pool: bool,
    ssh: Option<SshTarget>,
    agents: Option<Agents>,
    /// `--ansible-source ID --ansible-repo PATH`
    ansible: Option<(String, String)>,
}

/// Agent-based hosts, one regops agent each (`--agents`).
struct Agents {
    count: u32,
    endpoint: String,
    ca_file: String,
    server_name: Option<String>,
}

fn args() -> anyhow::Result<Args> {
    let mut parsed = Args {
        url: "http://127.0.0.1:8080".into(),
        hosts: 3000,
        run: true,
        password_file: "dev/secrets/bootstrap-admin".into(),
        single_pool: false,
        ssh: None,
        agents: None,
        ansible: None,
    };
    let (mut ssh, mut ssh_user, mut ssh_key, mut host_keys) = (None, None, None, Vec::new());
    let (mut agents, mut endpoint, mut ca_file, mut server_name) = (None, None, None, None);
    let (mut ansible_source, mut ansible_repo) = (None, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| anyhow::anyhow!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--hosts" => parsed.hosts = value()?.parse()?,
            "--url" => parsed.url = value()?,
            "--no-run" => parsed.run = false,
            "--password-file" => parsed.password_file = value()?,
            "--single-pool" => parsed.single_pool = true,
            "--ssh" => ssh = Some(value()?),
            "--ssh-user" => ssh_user = Some(value()?),
            "--ssh-key" => ssh_key = Some(value()?),
            "--host-key" => host_keys.push(value()?),
            "--agents" => agents = Some(value()?.parse::<u32>()?),
            "--agent-gateway" => endpoint = Some(value()?),
            "--ca-file" => ca_file = Some(value()?),
            "--server-name" => server_name = Some(value()?),
            "--ansible-source" => ansible_source = Some(value()?),
            "--ansible-repo" => ansible_repo = Some(value()?),
            other => anyhow::bail!(
                "unknown argument {other} (--hosts N, --url URL, --no-run, --password-file PATH, \
                 --single-pool, --ssh ADDR:PORT, --ssh-user USER, --ssh-key PATH, --host-key FP, \
                 --agents N, --agent-gateway URL, --ca-file PATH, --server-name NAME, \
                 --ansible-source ID, --ansible-repo PATH)"
            ),
        }
    }
    anyhow::ensure!(parsed.hosts >= 1, "--hosts must be at least 1");
    match (ssh, ssh_user, ssh_key) {
        (Some(endpoint), Some(user), Some(key)) => {
            parsed.ssh = Some(SshTarget {
                endpoint,
                user,
                key,
                host_keys,
            })
        }
        (None, None, None) => {
            anyhow::ensure!(host_keys.is_empty(), "--host-key needs --ssh");
        }
        _ => anyhow::bail!("--ssh, --ssh-user and --ssh-key go together"),
    }
    match (agents, endpoint, ca_file) {
        (Some(0), ..) | (None, None, None) => {}
        (Some(count), Some(endpoint), Some(ca_file)) => {
            parsed.agents = Some(Agents {
                count,
                endpoint,
                ca_file,
                server_name,
            })
        }
        _ => anyhow::bail!("--agents needs --agent-gateway and --ca-file"),
    }
    match (ansible_source, ansible_repo) {
        (Some(source), Some(repo)) => parsed.ansible = Some((source, repo)),
        (None, None) => {}
        _ => anyhow::bail!("--ansible-source and --ansible-repo go together"),
    }
    Ok(parsed)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = args()?;
    let password = std::fs::read_to_string(&args.password_file)
        .map_err(|e| anyhow::anyhow!("{}: {e}", args.password_file))?;
    let mut client = client::connect(&args.url).await?;
    let mut login = api::LoginRequest::new();
    login.set_username("admin");
    login.set_password(password.trim());
    let token = client.login(login).await?.into_inner().token().to_string();

    let hosts = hosts(args.hosts, args.ansible.is_some());
    std::fs::create_dir_all(format!("{ROOT}/locks"))?;
    for host in hosts.iter().filter(|h| !h.unreachable) {
        prepare_files(host)?;
    }
    println!(
        "{} hosts, files written under {ROOT}/hosts (compliant and drifting)",
        hosts.len()
    );

    let mut items = vec![CatalogBody::Source(SourceDef {
        source_id: SOURCE.into(),
        kind: SourceKind::Api,
        repo: None,
        branch: None,
        path: None,
        poll_interval_sec: 300,
        credentials: None,
        sync: Default::default(),
        collector: None,
        ansible_inventory: None,
    })];
    for (name, yaml) in [
        ("baseline", BASELINE),
        ("web", WEB),
        ("db", DB),
        ("edge", EDGE),
        ("cache", CACHE),
        ("ssh-managed", SSH_MANAGED),
    ] {
        items.push(CatalogBody::DesiredState(DesiredStateDef {
            source_id: SOURCE.into(),
            name: name.into(),
            state: DesiredState::from_raw_yaml(yaml)
                .map_err(|e| anyhow::anyhow!("desired state {name}: {e:?}"))?
                .into(),
        }));
    }
    for (yaml, description) in [
        (DRILL_RUNBOOK, "dev/failure_drill: marks a run on the host"),
        (
            RESTART_CACHE,
            "Restarts a hung cache: remediation of the desired state cache",
        ),
    ] {
        let mut runbook = regent_sdk::Runbook::from_yaml(yaml)
            .map_err(|e| anyhow::anyhow!("runbook ({description}): {e:?}"))?;
        runbook.description = Some(description.into());
        items.push(CatalogBody::Runbook(RunbookDef {
            source_id: SOURCE.into(),
            runbook,
        }));
    }
    for (name, selector, priority, states) in ASSIGNMENTS {
        items.push(CatalogBody::Assignment(AssignmentDef {
            source_id: SOURCE.into(),
            name: (*name).into(),
            selector: LabelSelector::parse(selector).map_err(anyhow::Error::msg)?,
            priority: *priority,
            desired_states: states.iter().map(|s| format!("{SOURCE}/{s}")).collect(),
            exclude: Vec::new(),
        }));
    }
    for host in &hosts {
        items.push(CatalogBody::Hostdef(HostDef {
            source_id: SOURCE.into(),
            host_id: host.id.clone(),
            builder: builder(host, args.ssh.as_ref()),
            labels: host.labels.clone(),
            pool: host.pool.filter(|_| !args.single_pool).map(str::to_string),
            engine: host.engine,
            groups: Vec::new(),
            collected_sources: Vec::new(),
            credential: None,
        }));
    }
    if let Some((source, repo)) = &args.ansible {
        ensure_git_source(&mut client, &token, source, repo).await?;
    }
    sync_catalog(&mut client, &token, items).await?;
    if let Some(agents) = &args.agents {
        prepare_agents(&mut client, &token, agents).await?;
    }
    sync_schedules(&mut client, &token).await?;

    if args.run {
        // first assessment of everything (every assignment of every host,
        // one job each, D30), so the map is not all "unknown"
        let stamp = chrono::Utc::now().timestamp();
        let mut run = api::RunNowRequest::new();
        run.set_command_id(format!("dataset-assess-{stamp}").as_str());
        let every: Vec<&str> = ASSIGNMENTS.iter().map(|a| a.0).collect();
        run.set_selector(selector(&every));
        run.set_mode(api::Mode::Assess);
        client.run_now(authed(run, &token)).await?;
        println!("first Assess sent (every assignment of every host)");
    }
    Ok(())
}

/// Agent-based hosts: one regops agent each, set up under `{ROOT}/agents/`.
async fn prepare_agents(
    client: &mut RegencyClient<Channel>,
    token: &str,
    agents: &Agents,
) -> anyhow::Result<()> {
    let repo = Path::new(ROOT).join("agents-repo");
    std::fs::create_dir_all(repo.join("states"))?;
    let mut ids = BTreeSet::new();
    let mut issued = 0;
    for n in 1..=agents.count {
        let region = REGIONS[(n as usize) % REGIONS.len()];
        let short: String = region.split('-').map(|p| &p[..1]).collect();
        let id = format!("regops-{short}-{n:04}");
        let host = Host {
            id: id.clone(),
            labels: BTreeMap::new(),
            engine: EngineKind::Embedded,
            pool: None,
            unreachable: false,
        };
        prepare_files(&host)?;
        // a third of them also check the web layer, a third the database one
        let layers: &[&str] = match n % 3 {
            0 => &[BASELINE, WEB],
            1 => &[BASELINE, DB],
            _ => &[BASELINE],
        };
        let mut state = String::from("---\nAttributes:\n");
        for layer in layers {
            let body = layer.split_once("Attributes:\n").map_or("", |(_, b)| b);
            state.push_str(body);
        }
        // regops reads it as is: no host variables
        let state = state.replace("{{ host }}", &id);
        DesiredState::from_raw_yaml(&state)
            .map_err(|e| anyhow::anyhow!("desired state of {id}: {e:?}"))?;
        write_if_changed(&repo.join("states").join(format!("{id}.yaml")), &state)?;

        let dir = Path::new(ROOT).join("agents").join(&id);
        std::fs::create_dir_all(dir.join("spool"))?;
        // one agent in four remediates
        let mode = if n % 4 == 0 { "Apply" } else { "Assess" };
        // D51: one agent in two takes its state and its tasks from regency
        let from_regency = if n % 2 == 0 {
            format!(
                "state_source = \"Regency\"\nstate_file = \"{}/state.json\"\naccept_tasks = true\nhost_vars = {{ host = {id:?} }}\n",
                dir.display()
            )
        } else {
            String::new()
        };
        let server_name = agents
            .server_name
            .as_ref()
            .map(|name| format!("server_name = {name:?}\n"))
            .unwrap_or_default();
        let config = format!(
            r#"# regops agent of the dev dataset (api/examples/dataset.rs, dev/run_homelab)
Reporting = "Regency"

[Git]
repo = "{repo}"
branch = "main"
local_path = "{dir}/repo"
desired_state_path = "states/{id}.yaml"

[SystemIntegration]
log_level = "Info"
log_format = "Raw"

[Behavior]
mode = "{mode}"
interval_sec = 60
auto_update = false

[HostLock]
path = "{ROOT}/locks/{id}"

[Regency]
endpoint = "{endpoint}"
host_id = "{id}"
{server_name}ca_cert_path = "{ca}"
tls_mode = "BuiltInCa"
cert_path = "{dir}/client.pem"
key_path = "{dir}/client.key"
enrollment_token_path = "{dir}/enrollment.token"
spool_dir = "{dir}/spool"
{from_regency}"#,
            repo = repo.display(),
            dir = dir.display(),
            endpoint = agents.endpoint,
            ca = agents.ca_file,
        );
        write_if_changed(&dir.join("config.toml"), &config)?;
        // the token only serves the first enrollment; then regops renews
        // its certificate itself
        if !dir.join("client.pem").exists() {
            let mut request = api::IssueEnrollmentTokenRequest::new();
            request.set_host_id(id.as_str());
            request.set_ttl_sec(86_400);
            let response = client
                .issue_enrollment_token(authed(request, token))
                .await?
                .into_inner();
            write_secret(&dir.join("enrollment.token"), &response.token().to_string())?;
            issued += 1;
        }
        ids.insert(id);
    }
    // agents of a larger previous run: their state files go (the agents
    // themselves are only started by dev/run_homelab, from the configs)
    for entry in std::fs::read_dir(repo.join("states"))? {
        let path = entry?.path();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if !ids.contains(stem) {
            std::fs::remove_file(&path)?;
        }
    }
    for entry in std::fs::read_dir(Path::new(ROOT).join("agents"))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if path.is_dir() && !ids.contains(name) {
            std::fs::remove_dir_all(&path)?;
        }
    }
    println!(
        "{} regops agents prepared under {ROOT}/agents ({issued} enrollment tokens issued)",
        agents.count
    );
    Ok(())
}

fn write_if_changed(path: &Path, content: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(path).ok().as_deref() == Some(content) {
        return Ok(());
    }
    std::fs::write(path, content)
}

/// Written readable by its owner only.
fn write_secret(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(content.as_bytes())
}

/// Upsert the items whose JSON differs from the catalog, delete the
/// source's hosts that are no longer generated.
async fn sync_catalog(
    client: &mut RegencyClient<Channel>,
    token: &str,
    items: Vec<CatalogBody>,
) -> anyhow::Result<()> {
    let current = catalog(client, token).await?;
    let source_exists = current.contains_key(&format!("source:{SOURCE}"));
    let wanted: BTreeSet<String> = items.iter().map(doc_id).collect();

    let mut upserts = 0;
    let mut expected = BTreeMap::new();
    for body in items {
        let id = doc_id(&body);
        let item = CatalogItem {
            body,
            revision: VERSION.into(),
        };
        let json = serde_json::to_value(&item)?;
        let same = current
            .get(&id)
            .is_some_and(|stored| same_item(&json, stored));
        expected.insert(id.clone(), json.clone());
        if same {
            continue;
        }
        let mut request = api::UpsertCatalogItemRequest::new();
        request.set_command_id(format!("dataset:{VERSION}:{id}:{}", fingerprint(&json)).as_str());
        request.set_item_json(serde_json::to_string(&item)?.as_str());
        client.upsert_catalog_item(authed(request, token)).await?;
        upserts += 1;
        if !source_exists && id.starts_with("source:") {
            // items of a source are refused until the source exists
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    let mut deletes = 0;
    for id in current.keys().filter(|id| !wanted.contains(*id)) {
        let mut request = api::DeleteCatalogItemRequest::new();
        request.set_command_id(format!("dataset:{VERSION}:delete:{id}").as_str());
        request.set_doc_id(id.as_str());
        request.set_source_id(SOURCE);
        client.delete_catalog_item(authed(request, token)).await?;
        deletes += 1;
    }
    println!("catalog: {upserts} items upserted, {deletes} deleted, the rest unchanged");
    if upserts + deletes == 0 {
        return Ok(());
    }
    // commands are applied asynchronously (api -> RabbitMQ -> recorder):
    // wait for the catalog before running anything on it
    let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
    loop {
        let current = catalog(client, token).await?;
        let pending: Vec<&String> = expected
            .iter()
            .filter(|(id, json)| !current.get(*id).is_some_and(|s| same_item(json, s)))
            .map(|(id, _)| id)
            .chain(current.keys().filter(|id| !expected.contains_key(*id)))
            .collect();
        let first: Vec<&str> = pending.iter().take(5).map(|id| id.as_str()).collect();
        let pending = pending.len();
        if pending == 0 {
            println!("catalog written by recorder");
            return Ok(());
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "{pending} catalog items still not written after 10 min (see recorder's logs): {}",
            first.join(", ")
        );
        println!(
            "waiting for recorder: {pending} catalog items to go ({})",
            first.join(", ")
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// The Git source holding the Ansible roles and states (`--ansible-source`),
/// written when it differs; sourcesync then syncs its states.
async fn ensure_git_source(
    client: &mut RegencyClient<Channel>,
    token: &str,
    source: &str,
    repo: &str,
) -> anyhow::Result<()> {
    let id = format!("source:{source}");
    let item = CatalogItem {
        body: CatalogBody::Source(SourceDef {
            source_id: source.into(),
            kind: SourceKind::Git,
            repo: Some(repo.into()),
            branch: Some("main".into()),
            path: None,
            poll_interval_sec: 60,
            credentials: None,
            sync: Default::default(),
            collector: None,
            ansible_inventory: None,
        }),
        revision: VERSION.into(),
    };
    let json = serde_json::to_value(&item)?;
    let stored = catalog_of(client, token, source).await?;
    if stored.get(&id).is_some_and(|s| same_item(&json, s)) {
        return Ok(());
    }
    let mut request = api::UpsertCatalogItemRequest::new();
    request.set_command_id(format!("dataset:{VERSION}:{id}:{}", fingerprint(&json)).as_str());
    request.set_item_json(serde_json::to_string(&item)?.as_str());
    client.upsert_catalog_item(authed(request, token)).await?;
    println!("Git source {source} ({repo}) written");
    Ok(())
}

/// The source's catalog items, by doc id.
async fn catalog(
    client: &mut RegencyClient<Channel>,
    token: &str,
) -> anyhow::Result<BTreeMap<String, serde_json::Value>> {
    catalog_of(client, token, SOURCE).await
}

async fn catalog_of(
    client: &mut RegencyClient<Channel>,
    token: &str,
    source: &str,
) -> anyhow::Result<BTreeMap<String, serde_json::Value>> {
    let mut request = api::ListCatalogRequest::new();
    request.set_source_id(source);
    Ok(client
        .list_catalog(authed(request, token))
        .await?
        .into_inner()
        .items()
        .iter()
        .filter_map(|entry| {
            let item = serde_json::from_str(&entry.item_json().to_string()).ok()?;
            Some((entry.doc_id().to_string(), item))
        })
        .collect())
}

/// Same content, ignoring the fields recorder adds to stored items.
fn same_item(wanted: &serde_json::Value, stored: &serde_json::Value) -> bool {
    wanted
        .as_object()
        .is_some_and(|o| o.iter().all(|(k, v)| stored.get(k) == Some(v)))
}

/// Content hash, so a changed item gets a new command id.
fn fingerprint(json: &serde_json::Value) -> String {
    format!("{:016x}", fnv(&json.to_string()))
}

async fn sync_schedules(client: &mut RegencyClient<Channel>, token: &str) -> anyhow::Result<()> {
    for spec in schedules() {
        let mut schedule = api::Schedule::new();
        schedule.set_schedule_id(spec.id);
        match spec.every {
            Every::Seconds(seconds) => schedule.set_every_seconds(seconds),
            Every::Cron(expression, timezone) => {
                let mut cron = api::CronRecurrence::new();
                cron.set_expression(expression);
                cron.set_timezone(timezone);
                schedule.set_cron(cron);
            }
        }
        schedule.set_assignment(format!("{SOURCE}/{}", spec.assignment).as_str());
        schedule.set_mode(spec.job);
        schedule.set_enabled(spec.enabled);
        let mut request = api::UpsertScheduleRequest::new();
        // same id on every run: recorder's write is idempotent
        request.set_command_id(format!("dataset:{VERSION}:schedule:{}", spec.id).as_str());
        request.set_schedule(schedule);
        client.upsert_schedule(authed(request, token)).await?;
    }
    // schedules of older dataset versions
    for id in ["dataset-staging-apply"] {
        let mut request = api::DeleteScheduleRequest::new();
        request.set_command_id(format!("dataset:{VERSION}:schedule-delete:{id}").as_str());
        request.set_schedule_id(id);
        client.delete_schedule(authed(request, token)).await?;
    }
    println!("{} schedules defined", schedules().len());
    Ok(())
}
