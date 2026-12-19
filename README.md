<div align="center">
  <img src="frontend/regent-logo.png" alt="regency" width="140" />
  <h1>regency</h1>
  <p><strong>Desired state for servers, with a live fleet map.</strong><br/>
  <em>GitOps for VMs and bare metal.</em></p>

  [![Release](https://img.shields.io/github/v/release/regent-project/regency?include_prereleases)](https://github.com/regent-project/regency/releases)
  [![CI](https://github.com/regent-project/regency/actions/workflows/ci.yml/badge.svg)](https://github.com/regent-project/regency/actions/workflows/ci.yml)
  [![Discord](https://img.shields.io/badge/Discord-Join%20our%20server-5865F2?logo=discord&logoColor=white)](https://discord.gg/2gxAW7uzsx)

  <img src="book/src/images/demo.gif" alt="regency, dark theme, graph display: 3,283 hosts on a test bench (one machine running regency, another the managed hosts), each assignment a card linked to the groups of hosts it selects; hovering the baseline card shows how many of its hosts are in each state; finding a commented host shows the team's note first, then zooming in shows each host's name, its engine badge (R for Regent) and an i badge on commented hosts, the hover tip starting with the note; then an Apply of baseline, started from its card: the masthead shows who runs what, its links to the hosts turn blue while their jobs run and most hosts turn green, the run panel following it live until all 2,318 jobs are done (sped up; the failed jobs are hosts that cannot be fixed or are unreachable on purpose); then one fixed host: its assignments, engine and last known state, the fixed attribute marked" width="900" />
</div>

regency is the fleet-scale control plane of
[regent-sdk](https://github.com/regent-project/regent-sdk): describe what your
hosts should look like, and regency checks them (**Assess**), fixes them
(**Apply**), records every report and shows the whole fleet live. Whether you
run bare-metal fleets, cloud VMs, or a mix — agentless over SSH or with a
lightweight agent — regency gives you one control plane with a live fleet map,
a built-in terminal, and full audit history. Built for sysadmins, DevOps and
SRE teams managing hundreds to thousands of machines.

**Try it on your real hosts without risk:** Assess is read-only. regency
shows every host's drift and changes nothing until someone runs Apply (and
the shipped *operator* role cannot). Apache-2.0.

> **Status: pre-1.0.** regency is released often. Until 1.0, a minor release
> may still change configuration or stored data without a migration tool;
> its release notes say what to do. Patch releases only fix bugs. See
> [Upgrades](book/src/operations/upgrades.md).

## What it changes

| Your daily pain | How regency addresses it |
|---|---|
| "I maintain host lists in spreadsheets" | Label selectors — add/remove a label and the host joins/leaves instantly |
| "Ansible runs take 20 minutes at scale" | The embedded engine runs native Rust attributes inside the runner, over one SSH connection per host: no Python on the host, no fact gathering, no process per host. Your Ansible roles still run unchanged |
| "I SSH into boxes to check things manually" | **REPL mode**: a terminal on any set of hosts, right from the fleet map. Run shell commands, Ansible modules, or Regent attributes across hundreds of hosts at once |
| "I don't know what changed on prod" | Every Assess/Apply is recorded with full diffs; **audit trail** shows who changed what, when, before/after |
| "A bad push took down 50 servers" | Conflict detection refuses to act on ambiguous hosts; host-level locking prevents concurrent runs; **apply approval workflow** for change freezes |
| "My team doesn't know what others are doing" | **Activity stream** ("alice is applying web-prod right now"), **notifications** (Slack/PagerDuty/email on failures), **comments** on hosts and assignments |
| "I can't prove compliance to auditors" | Full report history, **auth-event audit log** (logins, token ops, policy changes), Cedar policy-as-code RBAC with OIDC/SSO and **MFA** |
| "We're outgrowing single-node tools" | Stateless, replicated services — no single point of failure. Released as deb/rpm packages and container images; Helm chart and Windows MSI in the repository |

## Hosts selected by labels, PromQL-style

You don't maintain lists of hosts. Each host carries labels, and each
**assignment** selects its hosts as a Kubernetes Service selects pods, with
selectors written like in PromQL (`=`, `!=`, `=~`, `!~`). A host gets every
assignment that matches it:

```yaml
# assignments/web.yaml
Selector: '{role="web", env=~"prod|staging"}'   # '{}' = every host
Priority: 10                                     # lower runs first
DesiredStates: [nginx, nginx-prod]               # the last one wins
```

Label a host `role=web` and it gets the web desired states on its next
run. Remove the label and it no longer does. A host's assignments add up
by priority. If two of them set the same attribute differently, regency
reports the conflict and runs nothing on that host until it is fixed.
Hosts running the regops agent report their own labels, so they are
selected the same way.

<p align="center"><img src="book/src/images/assignment.gif" alt="Building an assignment in the web UI: label filters kind=~"web|api" then env="prod" narrow the matching hosts from 2,479 to 658 live; the desired states baseline, web and prod-tuning are stacked (the last wins) and the final desired state shows each attribute's origin, swappiness from prod-tuning overriding baseline" width="900" /></p>

The same in the web UI: label filters picked from the labels in use narrow
the matching hosts as you type, and the stack of desired states shows its
final state, each attribute with the state it comes from and the ones it
overrides.

## REPL: a terminal on your fleet

<img src="book/src/images/demo-repl.gif" alt="REPL live interactive view - raw mode" width="900" />

Open **REPL mode** from the fleet map, select hosts with a label selector
(or click them on the map), and get a live terminal across all of them at
once — like `ansible-console` or `clush`, but built in:

- **Raw** mode: type shell commands, output streams back grouped by
  identical results (like `clush -b`), rendered in a real terminal emulator.
- **Ansible** mode: run one-off module calls (`apt name=htop state=present`)
  with check/run and `become`.
- **Regent** mode: assess or apply a one-off attribute.

REPL runs on a **separate queue** — it never interferes with scheduled jobs.
Every command is recorded with full per-host history, searchable by session
or host.

Hosts can also be checked by **Ansible**: desired states are roles from a
Git source, and assignments, runs, live views and reports work the same
way ([Automation engines](book/src/operations/automation-engines.md)).
Already using Ansible? Bring your roles — regency runs them natively
alongside its faster embedded engine.

<p align="center"><img src="book/src/images/demo-ansible.gif" alt="regency with the Ansible engine: the Git source's desired states are two Ansible roles (hardening, webapp) with their vars; a new assignment selects role=frontend: 71 matching hosts bound to Ansible, 514 of another engine greyed out; its stack runs hardening then webapp, with the merged vars and where each comes from. On the map its hosts are never checked; an Assess runs ansible-playbook in check mode, a running host picked in the run panel streams its tasks live, and it ends with compliant, not compliant and partially assessed hosts; an Apply makes them green (both sped up); zoomed in, every host carries its A engine badge, and the commented host's panel lists each Ansible task of its run" width="900" /></p>

### Why prefer the embedded engine at scale

Ansible is the way in for existing roles. For a large fleet, the embedded
engine (regent-sdk's own attributes, shown as **Regent**) fits a
distributed control plane better:

- **Self-contained tasks.** A Regent task carries its whole desired state in
  the message. An Ansible run first needs its roles: each runner clones the
  Git source at the synced commit and installs its `requirements.yml` once per
  commit, so every runner needs Git (and maybe Galaxy) access, and the first
  run of each commit waits for it.
- **Cheaper runs.** A Regent run is a few async tasks inside the runner
  process. An Ansible run starts an `ansible-playbook` process (Python,
  facts gathered every time) and opens its own SSH sessions.
- **Any runner, any pool.** Every runner can run Regent tasks: a single
  binary, no interpreter. Ansible tasks need runners with ansible-core,
  in a pool of their own.
- **Stronger fencing.** A Regent run does all its work on the SSH
  connection that holds the host's lock: if the runner dies or loses the
  broker, the lock goes and nothing keeps acting on the host. Ansible's
  SSH sessions are separate, so they may outlive a crashed runner briefly.
- **Complete assessments.** Every Regent attribute knows how to check itself
  without changing anything. Ansible's check mode skips `command` and
  `shell` tasks, so an Assess can only be *partially assessed*.
- **One versioned contract.** Tasks, reports and live events are regent-sdk
  types at one pinned version, mirrored in protobuf. With Ansible, results
  also depend on the ansible-core version and collections each runner has.

## Built for teams, not just individuals

- **Activity stream**: see who is running what, right now — like Ansible
  Tower's activity view.
- **Notifications**: push to Slack, PagerDuty, email, or any webhook on job
  failures, hosts going non-compliant, or applies starting on watched
  assignments, with fleet-wide rules managed by admins.
- **Comments** on hosts, jobs, and assignments — the ops handover mechanism.
- **Apply approval workflow**: require a second person's approval during
  change freezes or when another apply is in progress. Authorization goes
  through Cedar policies.
- **Shareable links**: the full filter state lives in the URL — send a
  teammate exactly the view you're looking at.
- **Enterprise auth**: OIDC/SSO (Keycloak, Entra ID, Google, Authentik…),
  LDAP/AD with group mappings, **MFA** (TOTP), password lifecycle (lockout,
  expiry, history, forced change, self-service change), API tokens with
  expiry and read-only scope, **auth-event audit log** with before/after
  of every change, and an inventory of the secret references in use.

## Security

regency has **four security levels**, from *open* (local trial) to
*hardened* (production), set per service for internal and external links.
Both default to hardened — a service that can't meet its configured level
refuses to start.

- **Hardened mode**: mutual TLS everywhere, TLS 1.3 only, short-lived
  credentials, SSH host key verification, no plaintext secrets, Galaxy
  signature verification for Ansible content.
- **Authentication**: local accounts, API tokens with expiry/scopes,
  OIDC/SSO, LDAP/AD, **MFA** (TOTP).
- **Authorization**: Cedar policy-as-code with resource hierarchy
  (Source ⊃ Assignment ⊃ Host), per-resource scoping, four built-in roles
  (viewer → operator → enforcer → admin).
- **Agent identity**: mTLS certificates with pending-fingerprint approval,
  revocation lists, and autosign policies.

## Quick start

The one-liner to install a full regency system, including RabbitMQ, CouchDB and every regency component.

```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh | sh
```

It asks for sudo when needed, takes a few minutes, and prints the web UI's
address and the generated password of `admin` at the end. Choose that
password (and a release other than the latest, with `--version x.y.z`) with
options:

```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh \
  | sh -s -- --admin-password 'choose-a-password'
```

Running it again is safe: it upgrades regency (see [upgrade](https://regent-project.github.io/regency/getting-started/quick-start.html#upgrade) and [uninstall](https://regent-project.github.io/regency/getting-started/quick-start.html#uninstall)). This is a single-node setup
for trying regency: HTTPS with a certificate of regency's own CA (your
browser warns at the first visit; the installer prints its fingerprint).
Gave the machine a DNS name? Add it to the certificate with
`sh -s -- --tls-names regency-srv.example.com`, or serve your own
certificate with `--tls-cert <file> --tls-key <file>`. Prefer Docker
or Kubernetes? See [deployment options](#deploy-it-your-way) below, or the
[quick start](https://regent-project.github.io/regency/getting-started/quick-start.html).

### Where to connect

| What | Address | Login |
|---|---|---|
| **Web UI** (and gRPC API) | `https://<machine>:8080` | `admin` / the password printed at the end (also in `/var/lib/regency/secrets/bootstrap-admin`) |
| **regops agents** (agent-based hosts) | `https://<machine>:8443` | mTLS; built-in CA in `/var/lib/regency/tls/ca.pem` |
| **RabbitMQ** management UI | `http://localhost:15672` | `RABBITMQ_ADMIN_USER` / `RABBITMQ_ADMIN_PASSWORD` |
| **CouchDB** (Fauxton UI) | `http://localhost:5984/_utils` | `COUCHDB_ADMIN_USER` / `COUCHDB_ADMIN_PASSWORD` |

RabbitMQ (AMQP 5672, streams 5552, management 15672) and CouchDB (5984)
listen on **localhost only**. Their admin credentials were generated by the
installer and are kept in `/etc/regency/all-in-one.env`:

```bash
sudo grep -E '^(RABBITMQ|COUCHDB)_ADMIN_' /etc/regency/all-in-one.env
```

From your workstation, reach them through an SSH tunnel, then open
<http://localhost:15672> and <http://localhost:5984/_utils>:

```bash
ssh -L 15672:localhost:15672 -L 5984:localhost:5984 <user>@<machine>
```

These admin accounts are for inspection and administration; the regency
services use their own least-privilege accounts. Logs:
`journalctl -u regency-all-in-one -f`.

## Architecture

<p align="center"><img src="book/src/images/architecture.svg" alt="regency architecture" width="900" /></p>

Every service is stateless and runs as many replicas as needed: no single
point of failure. Work is **queued** through RabbitMQ, delivery is
at-least-once with **idempotency keys**, and **host-level locks** prevent
concurrent runs — even if a runner crashes mid-task.

## Observability and day-2 operations

- **Triage view**: the "needs attention" dashboard — non-compliant, error,
  never-run, cert-pending hosts at a glance.
- **Structured JSON logs** on every service, ready for Loki, Elasticsearch,
  or any log platform; shared IDs trace a job end-to-end from scheduler
  through runner to recorder.
- **Prometheus metrics** (`/metrics`) plus `/healthz` and `/readyz` on
  every service.
- **Live fleet map** with host search (Ctrl+K), sortable/paginated tables,
  and **bulk Assess/Apply** across filtered host sets.
- **Schedules**: cron or interval-based runs with missed-firing protection,
  "run now" trigger, and author re-authorization at each firing.
- **Export**: CSV/JSON export of hosts and jobs, respecting active filters.
- **Audit trail**: who changed what, when, with before/after diffs on every
  catalog item (states, assignments, sources, users, policies).

## Deploy it your way

| Form | Best for |
|---|---|
| [One-liner all-in-one](#quick-start) | Trying it in minutes |
| [Docker Compose](book/src/deployment/compose.md) (images for every component, from the all-in-one to a lone runner) | Small installs, labs |
| [deb / rpm packages](book/src/deployment/packages.md) | Bare metal, VMs |
| [Helm chart on Kubernetes](book/src/deployment/helm.md) (in the repository, not released yet) | Production |
| [Windows MSI](book/src/deployment/windows.md) (build them yourself, not released yet) | Windows servers |

Every form runs the same binaries with the same configuration — mix and
match (e.g., runners on bare metal in a DMZ, control plane on Kubernetes).
Start on a single node and grow to a cluster, or plug into the RabbitMQ and
CouchDB you already run: see
[deployment modes](book/src/deployment/modes.md).

## Documentation

Everything else (concepts, deployment, operations, reference) is in
**[the book](https://regent-project.github.io/regency/)**.

## Community and contributing

Questions, ideas and feedback: join us on
**[Discord](https://discord.gg/2gxAW7uzsx)**.

Contributions are welcome: open an
[issue](https://github.com/regent-project/regency/issues) to discuss a change,
then a pull request. [Development](book/src/project/development.md) explains
how to build, test and run the whole stack locally (`dev/run_locally`).
