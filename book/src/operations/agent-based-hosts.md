# Agent-based hosts (regops)

[regops](https://github.com/regent-project/regops) is a GitOps agent: it
pulls a desired state from Git, assesses or applies it on its own host in
a loop, and can report every pass to regency's **agent gateway**. The host then
appears in regency like any other, with its history.

## On the regops host

**Hosts → New host**, connection type *Regops agent*, issues an enrollment
token for a host id and gives the commands writing the agent gateway's CA
certificate and the token, and the configuration below, filled in (with
`server_name` when the agent gateway's address is not in its certificate).

`/etc/regops/config.toml` (`C:\ProgramData\regops\config.toml` on Windows):

```toml
Reporting = "Regency"

[Regency]
endpoint = "https://regency.example.com:8443"
ca_cert_path = "/etc/regops/regency-ca.pem"   # CA of the agent gateway's server certificate
host_id = "web-01"                            # default: the hostname
tls_mode = "BuiltInCa"                        # or ExternalCa, SelfSigned
enrollment_token_path = "/etc/regops/regency-enrollment.token"
labels = { env = "prod", kind = "web" }       # regops 0.17.0+
```

Reports wait in a local spool until the agent gateway accepts them, so they
survive a network outage; the compliance loop never waits for the network.
The spool keeps the latest 1,000 reports (`spool_max_entries`), then drops the
oldest ([source][spool]).

## In the fleet: labels, assignments, freshness

With each pass (regops 0.17.0 and later), the agent also reports:

- its **labels** (`labels` above): like a host definition's, they give the
  host the [assignments](assignments.md) whose selectors match them
  ([Labels](hosts.md#labels)). Change them in the configuration and the
  host moves at its next pass. If the host also has a definition in the
  catalog, both sets of labels apply (the definition's win on the same
  key), and its built-in `source` label includes `regops`;
- where its desired state comes from: its `[Git]` repository (without
  credentials), branch and file, the commit it applied, and the state
  itself.

On the map, an agent-based host is a **diamond**, coloured by its own last
pass (compliant or not), whether or not an assignment selects it: it
checks the state of its own repository. Without an assignment it stays in
*Unassigned*.

**Repository freshness.** When its repository and branch are those of one
of regency's Git sources (see [Sources](sources.md); URLs compared without
scheme, credentials or `.git`), regency knows the latest commit and shows
the host as **up to date** or **behind** (an amber outline on the map): a
host that stays behind has trouble pulling (credentials, network, a broken
local copy). Otherwise its freshness is **unknown**: regency polls no other
repository.

**Drift.** When an assignment selects the host, regency compares the state
it applied with its [effective desired state](assignments.md) and
shows what differs (missing, different and extra attributes) on its panel
and page: a warning, not a colour. Hosts whose state comes from regency
(below) apply their assignments' states themselves and have no drift.

## Desired state and tasks from regency

regops 0.20.0 and later can take its desired state from regency instead of
Git, and run the jobs regency sends it: useful for hosts regency cannot
reach (only outbound 443 open, behind NAT, in another network zone).

```toml
[Regency]
# ...as above, plus:
state_source = "Regency"   # default "Git"
accept_tasks = true        # run Assess / Apply jobs and ad hoc runs sent by regency
task_concurrency = 4
accept_raw = false         # run the REPL's raw shell commands (needs accept_tasks)
```

- **State.** The agent keeps a stream open to the agent gateway, which
  sends the host's state for each [assignment](assignments.md) selecting it
  (by its labels), at connection and whenever it changes (a new commit, an
  edit, a pause). The agent stores the last state on disk
  (`/var/lib/regops/state.json`) ([source][store]) and keeps applying it when regency is
  unreachable. It runs one pass per assignment, so each assignment's
  colour on the map is the host's own. While the host is
  [paused](hosts.md), its passes only assess.
- **Jobs.** With `accept_tasks`, jobs started from regency (the map's
  Assess / Apply, schedules, ad hoc runs, REPL *Regent* and *Ansible*
  modes) reach the host through the same connection: runners hand them to
  the agent gateway instead of connecting over SSH. A host whose agent has
  no connection when the job is created gets no job (logged by the
  scheduler); one whose connection drops before the job reaches it fails
  at once (*host unreachable*, recorded, not retried). The host panel shows what its agent accepts
  (*Channel*).
- **Raw commands.** With `accept_raw` too (regops 0.21.0 and later), the
  REPL's *Raw* commands reach the host the same way: each line runs as
  typed, in a terminal, as the user regops runs as (`regops` with the
  packages, with the sudo rights you give it), without the host lock.
  Who may send them is decided in regency (the `repl.raw` permission).
  Leave it off on hosts where nobody should get a shell from regency: the
  agent itself refuses them ([source][accept-raw]).
- The drift warning concerns agents applying their own Git repository;
  those taking their state from regency get none.
- A state the agent cannot read (sent by a newer regency) is kept as it was
  and recorded as a failed job: upgrade regops.

A host defined in the catalog with a connection is still reached over SSH;
the channel is used only for hosts without one.

## Identities: three modes

| Mode | How a host gets its certificate | Security level |
|---|---|---|
| **External CA** | your PKI (Vault, step-ca, cert-manager…) issues it, SAN = host id | 1–3 |
| **Built-in CA** | an admin issues an **enrollment token** for the host id; regops enrolls once, then renews its short-lived certificate itself | 1–3 |
| **Self-signed** | regops generates it and logs its fingerprint; an admin **approves** it on the host page (pending until then) | 1–2 |

Enrollment tokens come from **Hosts → New host** or the API
(`IssueEnrollmentToken`, bound to one host id, short expiry); a certificate
is signed for that host id only ([source][sign]). With the
all-in-one image and the Helm chart, the built-in CA is generated for you;
the agent gateway publishes its certificate (shown by **New host**), to give
regops as `ca_cert_path`. The all-in-one's agent gateway certificate names
`localhost`, `regency` and the machine's hostname, FQDN and IP addresses;
the agents' agent gateway URL is the web UI's host unless **Settings → Agent gateway
URL** says otherwise.

**Autosign** (like Puppet's `autosign.conf`): **Settings → Sign-in and
accounts → Autosign** lists host id patterns (`lab-*`, `ci-??`); a
self-signed certificate whose host id matches one is approved at first
contact instead of waiting for an admin. It is a trust on first use, so it
works only while the agent gateway's external security level is 0 or 1
([source][autosign]).

The agent gateway refuses a report whose host id differs from the certificate
([source][cert-match]).
Deleting a host's data also drops its pinned fingerprint.

## Agentless and agent-based at once

A host may run regops and also be defined in the catalog (reached by
runners): give regops the same `host_id`. regops and runners share the host lock, so a remediation from
one never overlaps work from the other.

[spool]: https://github.com/regent-project/regops/blob/v0.28.0/src/reporting/spool.rs#L24-L61
[store]: https://github.com/regent-project/regops/blob/v0.28.0/src/agent.rs#L214-L227
[accept-raw]: https://github.com/regent-project/regops/blob/v0.28.0/src/agent.rs#L880-L888
[sign]: https://github.com/regent-project/regency/blob/v0.29.0/agent-gateway/src/ca.rs#L36-L69
[autosign]: https://github.com/regent-project/regency/blob/v0.29.0/agent-gateway/src/main.rs#L177
[cert-match]: https://github.com/regent-project/regency/blob/v0.29.0/agent-gateway/src/service.rs#L140-L161
