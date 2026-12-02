# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.9.0

**Standard terminology.** regency now speaks the vocabulary sysadmins know
from Kubernetes, PowerShell DSC, Ansible, Puppet and Salt: *desired state*
(was expected state), *Apply* (was Reach), *schedules* (were recurring
orders / CronJob), *reports* (were outcomes), *Cancel* (was Abort),
*ad hoc* runs (were one-shot), *agent-based* / *agentless* hosts (were
proactive / passive). Three services are renamed: **api** (was backend),
**agent-gateway** (was endpoint) and **recorder** (was dbwriter). Built on
regent-sdk 0.27.0.

**Upgrading: this release is a clean break.** Names changed on the wire
(RabbitMQ exchanges and queues, commands, Cedar actions), in CouchDB
(databases and documents), in configuration files and in packages, and
nothing is migrated. A rolling upgrade is not possible:

1. Back up what you want to recreate by hand: schedules, Cedar policies,
   users and API tokens, settings, API/UI catalog items.
2. Stop every regency service and remove the 0.8 packages
   (`regency-backend`, `regency-endpoint`, `regency-dbwriter` and the
   others, or `regency-all-in-one`).
3. Delete regency's RabbitMQ vhost and its CouchDB databases (`regency_*`).
4. Install 0.9.0. Configuration files are renamed: `/etc/regency/api.toml`
   (was `backend.toml`, section `[api]`, was `[backend]`),
   `agent-gateway.toml` (was `endpoint.toml`, section `[agent_gateway]`),
   `recorder.toml` (was `dbwriter.toml`, section `[recorder]`); environment
   variables follow (`REGENCY_API_*`, `REGENCY_AGENT_GATEWAY_*`,
   `REGENCY_RECORDER_*`). Runner keys `reach_concurrency` and
   `reach_prefetch` are now `apply_concurrency` and `apply_prefetch`.
5. Run `regencyctl init`, then recreate what you backed up.
6. Update your Git sources: `expected_states/` is now `desired_states/`;
   in assignments, `ExpectedStates` / `ExpectedState` are now
   `DesiredStates` / `DesiredState`; in desired states and host files,
   follow regent-sdk 0.27.0 (`Privilege: !WithSudo` is now `Become: !Sudo`,
   `HostConnectionMethod` is now `Connection`, `DefaultConnectionMethod` is now
   `DefaultConnection`).
7. Upgrade regops agents to 0.18.0: they report with the `ReportRun` RPC
   (regent-sdk 0.27.0). Older agents cannot report to this release.

Stored Cedar policies use the new action names: `apply` (was `reach`),
`cancel` (was `abort`), `schedule.upsert` / `schedule.delete` (were
`order.*`), and the entity `Schedule` (was `Order`).

## scheduler

- Recurring orders are now **schedules** (database `regency_schedules`,
  commands `schedule.upsert` / `schedule.delete`). A schedule's timing
  (`every` or cron) is its *recurrence*.
- Reach is now **Apply**: Apply partitions, routing key `apply`.

## runner

- Apply (was Reach) partitions and settings: `apply_concurrency`,
  `apply_prefetch`; the tasks metric's label is `mode` (was `job`).
- Cancellations (were aborts) are read from the `regency.control` stream.
- Reports (were outcomes) are published on `regency.reports`.

## recorder

- Renamed from dbwriter (binary `regency-recorder`, package
  `regency-recorder`, configuration `recorder.toml`).
- Reports are stored in `regency_reports_YYYYMM` (`report:` documents);
  job states are `PENDING`, `RUNNING`, `CANCELLING`, `COMPLETED`,
  `CANCELLED`, `EXPIRED`, `FAILED` (were `STARTED`, `ABORT_REQUIRED`,
  `FINISHED`, `ABORTED`). Documents carry `mode` (`Assess` / `Apply`, was
  `job`).

## api

- Renamed from backend (binary `regency-api`, package `regency-api`,
  configuration `api.toml`).
- gRPC API: `CancelJob` (was `AbortJob`), `ListSchedules` /
  `UpsertSchedule` / `DeleteSchedule` (were `*Order*`), `ListReports` /
  `GetReport` (were `*Outcome*`), enum `Mode` (`MODE_ASSESS` / `MODE_APPLY`,
  was `JobKind`), fields `mode` (were `job`) and `ad_hoc*` (were
  `one_shot*`). Setting `agent_gateway_url` (was `endpoint_url`).

## agent-gateway

- Renamed from endpoint (binary `regency-agent-gateway`, package
  `regency-agent-gateway`, configuration `agent-gateway.toml`).
- Serves regent-sdk 0.27.0's `Reporting.ReportRun` (was `ReportOutcome`).

## sourcesync

- Git layout: `desired_states/` (was `expected_states/`); assignments use
  `DesiredStates` / `DesiredState`.

## regencyctl

- `init` creates the renamed accounts, exchanges, queues and databases.

## frontend

- Wording: desired state, Apply, Cancel, ad hoc run, agent-based /
  agentless hosts, reports.
- The CronJob page is now **Schedules** (`/schedules`).
- Settings: *Agent gateway URL* (was Endpoint URL).

## all-in-one

- Runs the renamed services (`api`, `agent-gateway`, `recorder`) with their
  renamed configuration files.
