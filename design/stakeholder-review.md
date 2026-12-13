# regency: multi-role review — senior sysadmin, senior DevOps engineer, senior SRE

2026-12-09 · written at the user's request · replaces `sre-review.md` (renamed
and restructured). Three personas answer the same five questions: the approach,
the current implementation (likes / dislikes), expectations, how the
implementation measures up, and what would convince them to try it. **Part 1**
groups what all three agree on. **Part 2** lists the points where their
interests genuinely conflict. **Part 3** covers AI agents. **Part 4** lists
the decisions the review shows to be missing.

2026-12-10 · checked against the recorded decisions (D1–D39) and the code;
scores, current states and the verdict corrected where the first version
overstated or misread them; Claude's own appreciation merged in (Part 4,
Verdict, TODO-8 onwards). Everything proposed here is a **proposal**: nothing
is accepted until the user records it as a decision.

| Role | Home turf | Optimizing for | Fears |
|---|---|---|---|
| Senior sysadmin | Ops floor, mixed estate (incl. Windows), small team, Saturday change windows | Low cognitive load, simple install/backup, handover, "who do I call" | Another cluster to babysit; the intern breaking prod; Monday-morning lockouts |
| Senior DevOps engineer | CI/CD, GitOps, platform team | Everything scriptable, Git as source of truth, fast feedback, self-service within guardrails | UI-only workflows, human gates blocking pipelines, 20-minute runs |
| Senior SRE | 500–5,000-host fleets, 3 a.m. incidents | Scale, failure modes, HA, audit, blast radius | SPOF, half-configured hosts, unreproducible claims |

## Part 1 — what all three want (common ground)

### 1.1 The approach: agreed, with one shared caveat

All three endorse the same direction: **one control plane** that checks the
fleet (Assess), fixes drift (Apply), shows the fleet live, records everything,
and offers a fleet-wide terminal (REPL) — instead of config management,
monitoring and a terminal in three tools with three inventories, three RBAC
systems and three audit trails to reconcile after an incident. The specific
bets all three would make:

- **Label selectors instead of host lists** (the Kubernetes model). Static
  inventory lists rot; labels join/leave dynamically and double as the RBAC
  and targeting surface.
- **Agentless by default.** The biggest adoption killer for config tools is
  "first install an agent on 2,000 hosts". SSH is already there, audited,
  in the bastion. The regops agent is the escape hatch for networks where
  SSH is banned — not the default.
- **Dual engine (embedded Regent + Ansible).** Nobody throws away ten years of
  roles; running existing Ansible content alongside a faster native engine
  lets teams migrate at their own pace.
- **The REPL is the adoption driver.** All three roles live in terminals; a
  built-in ansible-console/clush-style terminal with output grouped by
  identical result is what gets the tool opened every morning.
- **Compliance, not observability.** regency watches *desired-state
  conformance* — is each host in its declared state right now, and what
  changed — i.e. drift detection, not telemetry. Metrics, logs and traces
  stay in the existing observability stack (Prometheus/Grafana & co.);
  regency integrates with it (alerts on drift, non-compliance) rather than
  replacing it. In the UI and docs, say **"Compliance"** or **"Fleet
  state"**, never the bare word "monitoring".

Shared caveat: "ambitious" is the operative word. Fleet map at thousands of
hosts, queued execution, audit, RBAC, notifications, REPL — each surface is a
hard problem alone. The approach earns trust only if each surface is *boring
and reliable* rather than clever.

### 1.2 Implementation: shared likes

- **Defensible architecture, where every failure mode has a named owner.**
  Duplicates are dropped by idempotency key (D4/D8); a runner that lost the
  broker is fenced by a host lock riding its own SSH connection (D4);
  lifecycle states only move forward, so events may arrive in any order
  (D7); report bytes survive older readers (D6); stateless services,
  RabbitMQ quorum queues between them, one writer (recorder) for CouchDB,
  dead-letter queues. Few tools in the category cover all of these.
- **A data model that refuses to guess.** Labels + priority + stacked desired
  states follow Helm, Loki and Salt habits (D26–D29); conflicting
  definitions or assignments block the host's tasks until fixed (D11, D29) —
  the right default for a tool that can push to thousands of hosts.
- **Fail-closed security by default.** Four security levels where a service
  refuses to start below its configured level (D19), mTLS for agents, Cedar
  policy-as-code RBAC, OIDC/LDAP/TOTP MFA, scoped expiring API tokens,
  before/after audit on catalog, policy, settings, schedule, config and
  notification changes (D39), per-pool runner secrets. Ahead of most
  competitors (AWX included), where MFA and fine-grained RBAC are add-ons.
- **Wire-protocol maturity.** Protobuf reports preserving unknown fields,
  additive JSON evolution with `schema_version`, tasks carrying the SDK
  version that built them so a mismatched runner refuses instead of
  misreading.
- **Retention by construction.** Monthly CouchDB databases: dropping a month
  is dropping a database.
- **Deployment forms.** One-liner (`install.sh`) for a lab, Compose for small
  installs, deb/rpm/MSI for bare metal and Windows, a Helm chart in the
  repository (not released nor linted yet, see TODO-7); broker and DB on
  localhost-only ports, credentials in a root-readable env file, logs to
  journald.
- **Engineering hygiene.** Dated decision records, design docs, a real book,
  testcontainers, structured JSON logs whose shared field names (`job_id`,
  `host_id`, `command_id`…) follow a job across services (OTLP traces are
  not implemented yet), `/healthz` `/readyz` `/metrics` everywhere.

### 1.3 Implementation: shared concerns

- **The stack is heavy to operate.** RabbitMQ cluster + CouchDB cluster + N
  services is a real control plane: broker sizing, quorum tuning, compaction
  and view performance at fleet-scale report rates. "No SPOF" is only true
  with 3-node clusters; the all-in-one connects to external RabbitMQ and
  CouchDB (D20) and is not HA. All three want a plain "when NOT to run this
  architecture" statement and supported single-node limits.
- **CouchDB as system of record is unusual.** The `_changes` feed is clearly
  why, but backup/restore tooling, compaction at 10k hosts, and hiring all
  become your problem. Needs a stronger justification plus a DR runbook
  (see 2.7 and TODO-1).
- **SSHOQ/SSH3 is a PoC.** Must stay opt-in; SSH remains the default transport.
- **Ansible-on-runners supply-chain surface.** Every runner needs ansible-core,
  Git and maybe Galaxy per commit; locked requirements / vendored collections
  should be the default posture (D33 already requires pinned versions from
  level 2 and signature verification at 3).
- **Self-documented rough edges** (in `users.md`, D39 "Left"): session token
  in localStorage instead of an HttpOnly cookie, per-replica lockout
  counters (N replicas = N× the limit) and per-replica TOTP replay
  protection, WebAuthn/SAML/SCIM pending. Exactly what a pentest finds
  first (TODO-13).
- **Performance claims need reproduction.** The README's "about 0.5 s per
  Regent host vs 12 s per Ansible host" (16 runs at a time, one bench) is
  plausible, but SSH latency, bastions and host load dominate in real
  fleets — publish the benchmark methodology.

### 1.4 Shared expectations (non-negotiables, all three roles)

1. **Assess (dry-run) everywhere, diffs before changes, idempotent Apply.** No
   preview = no production.
2. **Immutable audit trail with before/after, exportable to a SIEM.**
3. **RBAC + SSO + MFA** out of the box.
4. **Blast-radius controls:** host locks, conflict detection, approval
   workflow, change freezes, canary applies via label subsets.
5. **API-first:** everything the UI does must be scriptable (gRPC API +
   regencyctl), including bulk operations.
6. **GitOps:** the catalog lives in Git with PR-based review; the UI is a
   live view over reviewed state.
7. **Control-plane operability:** metrics, health, structured logs, and a
   backup/restore + DR runbook with a *tested* restore.
8. **Upgrade/compatibility story:** additive wire evolution plus an LTS
   policy and a tested mixed-version window.
9. **Honest limits:** docs that say when not to use it, per-component sizing,
   and support that is not only a Discord link for production fleets.

### 1.5 Implementation vs expectations — shared scoreboard

| Expectation | Implemented? | Notes |
|---|---|---|
| Assess/Apply, idempotency, diffs, locks | Mostly | Idempotency keys, forward-only job states, connection-bound locks. But the SDK's `Command` attribute always assesses non-compliant (`regent-sdk/src/state/attribute/shell/command.rs`): an assignment holding one is never green and re-runs the command at every Apply (TODO-17). An Ansible Assess runs tasks marked `check_mode: false` for real. |
| Immutable audit, before/after | Partially | D37/D39: written best effort (an entry can be lost without error), before/after only for catalog, policy, settings, schedule, config and subscription commands, kept in monthly databases dropped with jobs after `retention_months` (default 3). PCI asks 1 year, SOX 7. The SIEM path exists (every entry is also a log line, target `regency::audit`) but is not documented as such (TODO-12). |
| RBAC + SSO + MFA | Yes, ahead | Cedar, OIDC/LDAP, TOTP. Pending: WebAuthn, SAML, SCIM, cookie sessions, cluster-wide lockout (TODO-13). |
| Blast-radius controls | Partially | Locks, conflicts, freezes: yes. Approval only during a change freeze (D38); canary via selectors is manual, no wave rollout with a failure threshold (TODO-8, TODO-11). |
| API-first | Mostly | gRPC/gRPC-Web for everything the UI does; regencyctl has only `init` (its scope is deferred, D15). Bulk operations = selectors. |
| GitOps | Partially | sourcesync pulls hosts, desired states and assignments from Git (read-only in regency, D11); schedules, policies and settings cannot live in Git; no apply-on-merge trigger (TODO-10). |
| Control-plane operability | Partially | Metrics/health/logs yes; DR + tested restore is the gap. |
| Upgrade/compat | Partially | Additive schemas, SDK-version-checked tasks, unknown-field-preserving protobuf. But 0.9.0 was a clean break without migration, and there is no LTS policy nor a tested mixed-version window (TODO-18). |
| Honest limits / sizing | Partially | Good design docs; missing "when not to use", reproduced benchmarks, single-node limits. |
| Compliance vs observability scope | Yes, if kept to desired-state conformance | Integrate with the observability stack (alert on drift), don't replace it. |

### 1.6 What would convince all three to try it

1. **One-liner install on a throwaway lab** — 10 VMs, minutes to a live fleet
   map. Nobody reads docs before clicking.
2. **Existing Ansible roles run unchanged** through the Ansible engine, with a
   side-by-side Assess against the Regent engine on the same hosts (today
   role stacks only, no Vault: TODO-16).
3. **A live failure drill:** kill a runner mid-Apply, kill a RabbitMQ node,
   push a conflicting assignment — the fleet stays consistent and the audit
   log tells the whole story. Tools earn trust in the failure case.
4. **The REPL on real hosts** — `uptime` across 200 machines, output grouped
   by identical result.
5. **Credible answers:** published benchmark methodology, backup/restore and
   DR runbook with tested restore, sizing at 5k–10k hosts, the security-fix
   plan (cookie sessions, lockout), and an honest "don't use regency for X".
6. **A migration story, not a rip-and-replace** — regency next to the existing
   Ansible/Salt/Puppet during transition.
7. **One explicit sentence in the docs:** if the control plane is down for a
   day, hosts keep their last applied state; drift just goes unnoticed until
   it's back (agentless hosts are not touched; regops hosts keep applying
   their own Git repository). That is the right failure mode — say so.

## Part 2 — where the three roles conflict

Real tensions, not stylistic ones. For each: who wants what, and where the
current implementation stands.

### 2.1 Git-PR + CI as the only change path vs UI + CAB ticket workflow

- **DevOps:** catalog changes go through PRs and CI only; the UI is a
  read/live view. Anything else is shadow IT.
- **Sysadmin:** during a Saturday change window I work in the UI; forcing a
  PR for an emergency fix means bypassing the tool entirely.
- **SRE:** wants both, with the audit log reconciling them.
- **Current state:** each catalog item has one owner, its source (D11):
  Git-sourced items are read-only in regency, API/frontend items are edited
  in the UI. So a fix in the UI means a *separate* item, and if it carries
  an attribute with the same `Name` (or the same target) as a Git one with
  different content, it is a D29 conflict that **blocks every task** of the
  host — the emergency path is closed, not shadow IT. Commands carry no
  change-ticket reference. Proposals: TODO-9 (pause enforcement on a host),
  TODO-10 (more items in Git), a ticket field on commands (TODO-12).

### 2.2 Zero-touch auto-apply in CI vs human approval and change freezes

- **DevOps:** merge to main → apply, no human in the loop; approvals break
  pipelines.
- **Sysadmin / SRE:** freezes and second-person approval exist precisely
  because auto-apply at 5 p.m. Friday has taken down fleets.
- **Current state:** approval exists **only during a change freeze** (D38):
  outside a freeze nobody can be required to get one, and during a freeze
  every `RunNow` Apply needs one (schedules keep running), CI included —
  Cedar answers permit/deny and cannot say "needs approval". There is also
  no "merge → apply" trigger: sourcesync updates the catalog, then only
  schedules or a `RunNow` apply it. Proposals: TODO-8 (approval as policy,
  freeze bypass for CI), TODO-10 (apply on change).

### 2.3 Single-node simplicity vs full HA cluster vs Kubernetes-native

- **Sysadmin:** for a 50–300-host estate, one box with one documented backup
  procedure is the supported path; a 3-node RabbitMQ + CouchDB cluster is a
  rejection reason, not a feature.
- **SRE:** production means N replicas and quorum clusters; no SPOF.
- **DevOps:** Helm on Kubernetes, stateless services, cattle-not-pets.
- **Current state:** all-in-one (deb/rpm, OCI image), Compose, per-service
  packages and a Helm chart exist in the repository; only deb/rpm are
  released (TODO-7). Missing: an explicit *supported single-node* path with
  stated limits and a tested backup/restore — the sysadmin's actual
  requirement, and the SRE's DR requirement too (TODO-1).

### 2.4 Agentless SSH vs agent-based pull (network topology decides)

- **Sysadmin:** agentless — SSH is already deployed, nothing to install, no
  new attack surface per host.
- **DevOps / SRE in segmented networks:** hosts should *pull* from the
  control plane (only outbound 443 needed); inbound SSH from the control
  plane into prod or a DMZ is a firewall hole they will not open. Also the
  better fit for SSH-restricted or Windows-heavy estates.
- **Current state: only half supported.** regops reports to regency over
  mTLS and joins labels and assignments (D28), but:
  - it applies the state of **its own Git repository**: assignments only
    produce a drift warning on it (pulling the effective state from regency
    is D23's open item);
  - the REPL and ad hoc runs go through runners over SSH, so they **cannot
    reach** a host that only has outbound 443.

  In the networks this role describes, regency's two selling points
  (assignments and the REPL) do not work yet. This needs SDK and protocol
  work (TODO-15), plus a decision guide per network zone (locks, secrets,
  reachability) once both paths are complete.

### 2.5 Raw REPL "just fix it now" vs fully controlled, audited change

- **Sysadmin:** a fleet terminal where I can type `systemctl restart foo`
  immediately is the whole point; locking/auditing every keystroke is absurd.
- **SRE / DevOps:** uncontrolled raw commands on prod bypass review, locks and
  conflict detection — the root cause of "I don't know what changed on prod".
- **Current state:** a compromise is already built (D34) — Raw mode takes no
  host lock, runs on its own queue and runner slots, is recorded per host and
  per session, and Cedar `repl.raw` is restricted to the admin template. Two
  holes before it survives an audit:
  - raw output is stored as is (the SDK does not redact it,
    `regent-sdk/src/hosts/raw.rs`), and **anyone with `read` on the host**
    reads it (`ListReplHistory`, `GetReplOutput`): an admin's `cat` of a
    secret file is visible to viewers (TODO-14);
  - output is browsable per host and session, not searchable across the
    fleet; it is kept `retention_months` like jobs.

  Also, a raw fix is undone by the next scheduled Apply of a conflicting
  desired state, unless enforcement can be paused on the host (TODO-9).

### 2.6 Source of truth: Git vs the catalog/UI

- **DevOps:** Git is the single source of truth; the CouchDB catalog is a
  derived, reconcilable cache. UI edits are drift.
- **Sysadmin:** the UI/catalog is what I see and trust on Saturday night.
- **Current state:** there are no two writers of one item: every catalog
  item belongs to one source (D11), Git items are read-only in regency, and
  recorder is the only CouchDB writer for both paths. The rules between
  items of different sources are explicit: identical host definitions merge,
  different ones flag the host (D11); assignments add up, identical
  attributes count once, differing ones are a conflict (D29). The DevOps
  gap is coverage: **schedules, policies, settings and users exist only in
  the catalog**, never in Git (TODO-10). The sysadmin gap is the emergency
  path (2.1, TODO-9).

### 2.7 Minor: CouchDB vs a boring Postgres — proposal (not decided)

- **SRE:** skeptical of CouchDB operability and hiring.
- **DevOps:** neutral-to-positive on the `_changes` feed; wants boring tooling
  around it.
- **Sysadmin:** does not care which database, only that `backup.sh` works and
  is tested.
- **Status:** proposal, 2026-12-09. CouchDB is still a non-negotiable
  requirement in CLAUDE.md and underlies D1, D3, D8, D13, D21 and D24;
  switching needs its own design document and a decision record (D40)
  approved by the user. Until then, CouchDB stays.
- **Proposal: PostgreSQL, on operability grounds.** The choke points are
  known: `regencylib/src/couch.rs` (client, `follow` for feeds), 13 map views
  in `databases.rs`, recorder's monthly database create/drop, and the feeds
  followed by **every** service — api and notifier (live views, activity),
  scheduler (schedules, catalog), agent gateway (certificate pins), recorder,
  and every service through `regencylib::central` (`regency_config`, D21).
  Mapping:

  | CouchDB feature in use | PostgreSQL equivalent |
  |---|---|
  | Document store (catalog, users, policies, settings) | JSONB columns / normalized tables; report protobuf bytes → `BYTEA` |
  | `_changes` feeds (every service) | One outbox table numbered by a `bigserial`, written in the same transaction as the row; readers follow it from their last position, reading only up to the oldest transaction still in progress (`pg_snapshot_xmin`), with `LISTEN/NOTIFY` as a wake-up |
  | 13 map views | SQL, GIN indexes on JSONB, materialized views |
  | Monthly databases = retention | Native declarative partitioning by month; retention = `DROP` / `DETACH PARTITION` |
  | Single writer via `validate_doc_update` | DB roles/grants: recorder owns tables, others `SELECT`-only — stricter, more standard |
  | `n=3` multi-master | Streaming replication + automatic failover |
  | Conflict merge (D8) | Still needed in another form: recorder runs as several replicas, so concurrent read-merge-writes race; row locks (`SELECT … FOR UPDATE`) or a version column replace the 409 retry loop |

  Traps to avoid in that design:
  - polling on `updated_at` skips rows (transactions commit out of timestamp
    order);
  - one logical replication slot per stateless replica: a replica that dies
    leaves its slot, which retains WAL until the disk is full;
  - Patroni needs etcd, Consul or Kubernetes: one more cluster, the
    sysadmin's first objection; the design must say which HA it supports
    without one (or accept it explicitly).

  The three architecture rules (RabbitMQ carries the work, recorder is the
  only writer, browser only talks to api) and Part 1 survive. Gains:
  SQL/joins, atomic multi-row transactions, hiring, tested backup/PITR
  (`pg_dump` + WAL). Cost: the outbox, failover tooling, and a migration of
  every feed consumer. A `Store` trait behind `couch.rs` makes it
  incremental; the real work is in `databases.rs` (views → SQL), the feed
  consumers, recorder retention, and `regencyctl init` (roles/grants).

## Part 3 — AI agents and real infrastructure: concerns and responses

2026-12-09 · added after the AI-era discussion. Premise: all three roles are
reluctant to let an AI agent near configuration — but the reluctance targets
**ungated write access**, not AI per se. Read access (fleet state, history)
is acceptable to all three; Assess too, with one caveat: it runs on the
hosts, and an Ansible Assess executes tasks marked `check_mode: false`, so it
is only as harmless as the reviewed role content. Write access is acceptable
only through regency's controlled, audited path.

### 3.1 The concern, per role

- **Sysadmin:** deepest reluctance, most justified — their lived experience is
  "prod changed and nobody knows what". An AI agent is the ultimate version of
  that. Acceptance condition: the AI can do nothing the tool cannot log —
  recorded REPL/API path only, approval on Applies, before/after audit they
  can show an auditor (the Part 2.5 compromise).
- **DevOps:** ambivalent in a specific way — CI auto-apply is their daily
  bread, so an agent is "just another CI identity" *if* it goes through the
  same PR/pipeline gates (2.1, 2.2). The fear is an agent **bypassing the
  pipeline**, not the agent itself.
- **SRE:** reluctant at fleet scale, where one bad Apply is an outage, but
  pragmatic — humans cause most incidents too. Acceptance condition: blast
  radius controls — Assess-first, diffs, canary via labels, host locks, and
  the ability to cancel a run mid-flight (`regency.control`). If the AI is
  as firable as a runner, they will allow it.

### 3.2 The response: regency reduces the AI risk instead of adding to it

Today an AI agent with SSH keys can touch hosts with zero record — that is
the status quo. If the agent instead operates **through** regency (TODO-5 +
TODO-6), every action lands in the audit trail under a policy-gated identity,
with conflict detection, host locks, approvals and cancellation as circuit
breakers. The shared non-negotiables (1.4 items 1–4) are exactly the AI
guardrails — once their gaps are closed (approval outside a freeze, TODO-8;
an audit that cannot lose entries, TODO-12):

1. Assess/dry-run first — an agent must preview diffs before any Apply.
2. Before/after audit — agent, CI and human actions are labeled
   differently (TODO-5 actor kind).
3. Cedar RBAC with a distinct agent actor — scoped tokens, approval required
   by default for agent-initiated Applies on prod selectors (TODO-5, which
   needs TODO-8).
4. Blast radius — canary via label subsets (waves: TODO-11), host-level
   locks, mid-run cancellation through `regency.control`.
5. Agent command path = the audited REPL/API surface only (Part 2.5), never
   raw SSH around the tool; MCP/API exposes read-only state + Assess first,
   Apply gated (TODO-6).
6. Everything an agent reads from hosts (command output, reports, comments)
   is untrusted input that can carry injected instructions; that is why the
   agent's write path needs approval whatever the agent claims.

### 3.3 Documentation requirement (feeds TODO-2)

Each role path in the book ("As a sysadmin, I …", "As a DevOps engineer, I …",
"As an SRE, I …") must carry an **"AI agents and safety"** page stating, in
role-appropriate terms: what an agent may do (read state, Assess), what it
may not do without approval (Apply on prod), which identity it runs under,
what is logged and where to see it, and how to revoke it (token / policy /
autosign). The sysadmin page leads with "nothing the AI does is invisible";
the DevOps page leads with "the agent goes through the same gates as CI"; the
SRE page leads with "blast radius and how to kill a run".

## Part 4 — missing decisions

Moved to `open-decisions.md` (TODO-8 to TODO-19, with every other open
decision of the project). The TODO numbers used in this review refer to
that file.

## Verdict

All three roles would try regency under the same conditions (Part 1.6). Its
architecture and fail-closed security posture are the shared pitch, and
stronger than most tools in the category. Most conflicts of Part 2 are
policy questions that existing machinery can answer (2.1, 2.2, 2.5, 2.6:
TODO-8 to TODO-14). **One is architectural: 2.4.** Pull-model hosts get
neither assignments nor the REPL, so regency's two selling points fail in
segmented networks until TODO-15 is done. The PostgreSQL proposal (2.7)
would be the other architectural change, and is not decided.

Gaps to close first, in order:

1. Audit write order and retention (TODO-12): cheap, and the first thing an
   auditor checks.
2. Host pause and approval as policy (TODO-9, TODO-8): they settle 2.1, 2.2
   and 2.6 better than any documentation.
3. DR runbook with a tested restore, the supported single-node story
   (TODO-1).
4. Pull-model completion (TODO-15): the largest piece of work.
5. Reproducible benchmarks, the security-fix list (TODO-13, TODO-19), a
   support answer beyond Discord.
6. PostgreSQL only after these, and only with its own design.

The risk is breadth, not design: D1–D39 cover a control plane, a UI, a
REPL, notifications, collaboration and identity management, and the lab has
not run D36–D39 yet. Freezing new surfaces until the gaps above are closed
and a failure drill (1.6 item 3) has run on the lab is what will convince
the SRE — the hardest of the three to convince.

## TODO

TODO-1 to TODO-7 moved to `open-decisions.md`, with the rest of the
project's open decisions.

## Other target audiences

2026-12-10 · roles beyond the three personas that would have use cases for
regency, grouped by how well it already serves them. Gaps are proposals,
not decisions.

### Well served today (mostly a matter of positioning)

- **Security / compliance engineer.** Assessing a fleet against a written
  baseline is exactly Assess: a CIS / ANSSI hardening baseline becomes an
  assignment, and the map shows who drifts. D19's security levels, Cedar
  and the before/after audit speak their language. Gaps: no ready-made
  baseline content (CIS packs), no compliance evidence export for auditors,
  and audit retention (TODO-12) hurts them first.
- **Change / release manager (ITIL, CAB).** Change freezes, two-person
  approval (D38), the audit log and the activity feed. Gaps: a change-ticket
  reference on commands (TODO-12), approval outside a freeze (TODO-8),
  ServiceNow / Jira integration.
- **Incident responder.** The raw REPL as a fleet-wide query during an
  incident ("which hosts have this file / process / package version?"), and
  the report history as a record of what changed and when. Gap: REPL output
  is browsable per host and session, not searchable (TODO-14).
- **NOC / first-line support.** Read-only map, Needs attention view,
  notifications; the shipped `viewers` / `operators` Cedar roles exist for
  them. Gap: a safe list of allowed REPL commands (like sudoers): Cedar's
  `repl.raw` is all or nothing today.

### Strong fit, not represented in the review

- **HPC / GPU / ML infrastructure engineer.** regent-sdk already ships
  NVIDIA driver, NVIDIA container toolkit, Apptainer / Enroot, Ollama and
  ONNX attributes (`src/state/attribute/{gpu,ai,container}`). GPU clusters
  are large, uniform fleets where labels (`gpu=h100`, `rack=…`) and "is
  every node on the same driver?" matter, and where Ansible feels slow.
  - **Context: the workload manager** (Slurm, PBS Pro, LSF, HTCondor, or
    Kubernetes with Kueue / Volcano for ML) — what HPC calls the
    "scheduler", unrelated to regency's own `scheduler` service. It decides
    which user jobs run on which compute nodes, often for days. Nodes stay
    reachable over SSH for admins, so connectivity is not the problem.
  - **Gap: changing a node without killing jobs.** A driver or kernel
    change on a busy GPU node kills the training job running there. The
    usual procedure is *drain* (`scontrol update nodename=… state=drain
    reason=…`: no new jobs; running ones finish), wait until the node is
    idle, Apply, check, *resume*. regency would need: Apply waves
    (TODO-11) with pre/post hooks per host (drain, wait idle, resume), or
    a workload-manager integration doing the same.
  - **Gap: node state as labels** (`slurm_state=idle|alloc|drain`,
    partition), so a selector can target "idle nodes only" and the map
    shows what is safe to change.
  - Fit with D4: an Assess is harmless on a busy node; an Apply should
    respect the drain whatever regency's host lock says.
- **Edge / retail / branch fleets** (shops, kiosks, factories, ships).
  Thousands of hosts behind NAT or flaky links: the pull model's home
  ground. Blocked by TODO-15 (regops receiving assignments, offline
  tolerance); enrollment at install time is partly covered (D13 enrollment
  tokens, D39 autosign).
- **Cloud engineer (AWS / GCP / Azure estate)** (added 2026-12-12).
  Thinks in cloud primitives — IaC (Terraform / Pulumi / Crossplane), cloud
  APIs, tags, IAM, VPC topology, autoscaling, managed services, cost — and
  overlaps DevOps on GitOps and SRE on scale/audit. Today regency reaches
  cloud VMs only as SSH hosts, with cloud secrets integrations (AWS Secrets
  Manager, GCP Secret Manager in `regent-sdk/src/secrets/remote/`).
  - **Boundary: provisioning vs configuration.** Terraform & co. own the
    cloud resources; regency configures what runs on the VMs. Both claim
    "GitOps for infrastructure", so the split must be stated explicitly —
    otherwise cloud engineers read regency as a competitor to their IaC.
    Gap: a "regency vs Terraform" boundary page in the book.
  - **Gap: cloud inventory → labels.** Cloud tags (`Environment=prod`,
    `Team=payments`) should become host labels automatically, like
    Kubernetes node labels; today labels come from Git / API / workload
    managers only, so selectors cannot track dynamic cloud fleets and the
    map misrepresents what exists.
  - **Gap: ephemeral hosts.** Autoscaled VMs churn in minutes; continuous
    Assess/Apply on them is noise. Either image-baked config (golden AMI +
    cloud-init) with Assess-only, or explicit lifecycle — enrollment on
    boot (D13 tokens), decommission and certificate cleanup on termination.
    Not handled today.
  - **Conflict with the self-hosted stack:** their default answer to the
    RabbitMQ + CouchDB quorum clusters is managed services (Amazon MQ,
    Cloud SQL / CosmosDB…) — the same tension as 2.7, from the
    managed-services side, and their answer to the sysadmin's "no cluster
    to babysit" (2.3).
  - **Immutable vs mutable:** they lean rebuild-don't-patch (golden images),
    which sits next to Apply-on-running-host and the raw REPL (2.5).
  - Explicitly out of scope, and say so: provisioning, cloud security groups /
    VPC, cost visibility — that is the IaC tool's job.
  - Fit: **hybrid and multi-cloud estates** ("bare-metal, cloud VMs, or a
    mix", README). Pure-cloud estates are better served by cloud-native
    tooling (SSM, baked AMIs, cloud Config).
- **Platform engineer (internal developer platform).** Offers "app teams
  own their hosts' desired states" as a service; Cedar on sources and
  assignments already scopes by team. Gaps: a per-team view of the fleet,
  self-service onboarding, quotas.
- **Application / product teams.** Do not want to learn regency: they want
  to change *their* hosts' state through a PR in *their* repository and see
  it applied. A Git source per team + Cedar scoped to `{team="x"}` +
  apply on merge (TODO-10).

### Would need real work

- **Managed service provider (MSP).** Many customers, one control plane.
  Needs strict multi-tenancy: host ids, secrets, runner pools, users and
  audit isolated per tenant. `host_id` is global (D9); Cedar and runner
  pools give partial isolation only. An architectural decision, not a
  policy one.
- **Network engineer.** Host-side iptables / DNS / DHCP attributes exist,
  but switches and routers are not managed hosts (no NETCONF / network
  CLI). Out of scope unless an engine for them is added (D33 allows one).
- **Windows desktop / endpoint admin.** Laptops offline most of the time
  (Intune / SCCM territory). regops on Windows exists (D22), but this needs
  pull + offline tolerance (TODO-15) and another scale model; later, if
  ever.

### Read-only stakeholders

- **External auditor.** Time-bounded read-only access and evidence exports
  (compliance over a period, who changed what). Today: an account with
  `audit.read`, no export.
- **IT manager / CISO.** Compliance trends over months, per team or label,
  not the live map. Limited by retention; no trend reporting.

### What it changes for the review

Six audiences would move priorities: the security / compliance engineer
(baseline content, evidence export), the HPC / GPU engineer (drain-aware
Apply waves: raises TODO-11), the edge fleet operator (raises TODO-15),
platform / application teams (per-team scoping, TODO-10), the MSP
(multi-tenancy: a decision to record before anyone promises it), and the
cloud engineer (cloud inventory → labels as a new source kind, plus the
"regency vs Terraform" boundary doc; added 2026-12-12).

### Market gaps

2026-12-10 · which audiences already have a clear leader, and where none
holds the ground. From Claude's knowledge, checked with a web search on
that date (sources below); vendor claims not verified independently.

**Clear leaders (integrate, don't compete):**

| Audience | Leader(s) | For regency |
|---|---|---|
| Sysadmin, config management | **Ansible** (AWX / Automation Platform as UI). Puppet split in late 2024 (Perforce restricted its packages; community fork **OpenVox**); Salt under Broadcom is focused on its paid Tanzu Salt with a reduced team | Compete on what Ansible lacks (live fleet state, speed, REPL), not against it: the Ansible engine (D33) is the right bet. Puppet / Salt users looking for a way out are a migration audience (TODO-4) |
| Change manager | ServiceNow, Jira Service Management | Ticket references and approvals (TODO-8, TODO-12) |
| Incident responder | osquery / Fleet, Velociraptor, EDR products | REPL is a bonus, not a reason to adopt |
| NOC / first-line | Monitoring, PagerDuty, Rundeck | Notifications (D38) |
| Network engineer | Ansible, NetBox / Nautobot, Cisco NSO | Out of scope |
| Windows endpoints | Intune, SCCM | Out of scope |
| Auditor / CISO | GRC tools (Vanta, Drata, ServiceNow GRC) | Feed them evidence, don't build GRC |

**No clear leader (where regency has a chance), best first:**

1. **GitOps for VMs and bare metal — the widest gap.** Kubernetes has Argo
   CD and Flux (Git → continuous reconciliation → live drift view → UI).
   The search found no equivalent that reconciles plain servers without
   Kubernetes: Spinnaker targets bare metal but runs deployment pipelines,
   not desired state; teams assemble Ansible + CI + cron + a dashboard, or
   run Puppet / Salt agents (pull, but not Git-native, weak UIs). "Argo CD
   for servers" is almost what regency is; missing: apply on merge and Git
   for every item type (TODO-10).
2. **On-prem GPU / HPC fleets.** National labs have long-standing tools
   (Warewulf, OpenHPC; xCAT's original maintainers stopped in 2023, a
   community consortium maintains it and points to Confluent as its
   successor). **NVIDIA Base Command Manager** (formerly Bright) is the
   closest to a leader: free for an organization's own use (up to 8 GPUs
   per node, any number of nodes, no support, renewed yearly), but closed
   and NVIDIA-centred. Companies building their own GPU clusters and small
   GPU clouds mostly script it themselves; drain-aware changes are often
   manual (Slurm's `scontrol reboot ASAP nextstate=resume` covers reboots
   only). The SDK's GPU / AI attributes already point there; missing:
   drain-aware waves and workload-manager labels (Other target audiences,
   TODO-11).
3. **Compliance with remediation on servers — narrower than it looks.**
   Detection has leaders (Tenable, Qualys, Rapid7, OpenSCAP, Wazuh, Chef
   InSpec). Closing the loop exists in pieces: OpenSCAP generates Ansible
   remediation playbooks for RHEL, Wazuh can run remediation scripts after
   its configuration checks, Puppet Enterprise Advanced sells CIS scanning
   with remediation (commercial, Puppet-only). The open gap is
   **vendor-neutral, multi-distribution, one tool for check → fix → verify
   with an audit trail and a live view**. Missing: baseline content (CIS
   packs) and evidence export.
4. **Edge / branch Linux fleets.** Fragmented, each tool strong in its
   niche: Mender / Balena (device OTA), AWS Greengrass and Azure Arc (one
   cloud), Canonical Landscape (Ubuntu), **Red Hat Edge Manager** (the
   flightctl project, generally available since 1.0, RHEL / image-mode
   only, integrated with Ansible Automation Platform). No leader for "any
   distribution, server-class, behind NAT, desired state + live view".
   Needs TODO-15 first.
5. **AI agents operating server fleets.** Generic **MCP gateways** are
   appearing (allowlists, per-tool approval, audit: Docker MCP Gateway and
   others), and the MCP specification leaves approval and structured audit
   to implementers. None is specific to server fleets: none knows hosts,
   desired states, locks, blast radius or cancellation. regency would be
   the domain-specific layer behind such a gateway (TODO-5, TODO-6, TODO-8).
   Early: the leader will be decided within a year or two.

**Partly served:** platform engineering (Backstage leads the portal; VM /
bare-metal self-service behind it is fragmented: regency as a backend, not a
competitor); MSPs (RMM tools — NinjaOne, ConnectWise, N-able, Datto — lead,
but for Windows endpoints; multi-tenant Linux server management has no
leader, and needs multi-tenancy first).

**Conclusion.** Best demand / competition ratio: **GitOps for servers**
(widest, closest to what regency is), **on-prem GPU fleets** (growing,
poorly tooled, SDK content exists), **compliance with remediation**
(security budget, auditors' story; narrower than first thought). Edge and
AI-agent access depend on TODO-15 and TODO-5/6/8; MSP waits for a
multi-tenancy decision.

Sources (2026-12-10):
[ArgoCD alternatives 2026](https://fortem.dev/blog/argocd-alternative/),
[Argo CD alternatives (Spinnaker targets)](https://www.bunnyshell.com/comparisons/argocd-alternatives/),
[NVIDIA BCM free license](https://developer.nvidia.com/blog/nvidia-base-command-manager-offers-free-kickstart-for-ai-cluster-management),
[BCM licensing](https://docs.nvidia.com/base-command-manager/bcm-licensing-and-support/),
[xCAT end of life](https://www.hpcwire.com/off-the-wire/xcat-project-end-of-life-planned-for-01-dec-2023/),
[xCAT docs](https://xcat-docs.readthedocs.io/),
[Red Hat Edge Manager announcement](https://www.redhat.com/en/about/press-releases/red-hat-introduces-red-hat-edge-manager-overseeing-fleets-devices),
[Red Hat Edge Manager compatibility](https://docs.redhat.com/en/documentation/red_hat_edge_manager/1.4/plan-version_compatibility_matrix),
[Salt Project Q&A 2025-01](https://saltproject.io/blog/2025-01-16-open-hour/),
[OpenVox fork](https://thenewstack.io/openvox-the-community-driven-fork-of-puppet-has-arrived/),
[OpenSCAP CIS remediation](https://www.redhat.com/en/blog/center-internet-security-cis-compliance-red-hat-enterprise-linux-using-openscap),
[Wazuh hardening](https://wazuh.com/blog/automating-linux-endpoint-hardening-with-wazuh/),
[MCP governance landscape 2026](https://dxheroes.io/insights/mcp-governance-landscape-early-2026),
[MCP enterprise readiness](https://bex.co/blog/2026/09/23/mcp-enterprise-readiness-audit-trails-sso-gateway).
