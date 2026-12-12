# regency: CouchDB or PostgreSQL — pros and cons

2026-12-10 · written at the user's request (TODO-31 in `open-decisions.md`).
Not a decision: CouchDB stays until the user records one. Builds on the
review's section 2.7 (`stakeholder-review.md`).

## What regency asks of its database

From the code (2026-12-10): `regencylib/src/couch.rs` (764 lines, own
client on `reqwest`), 13 map views in `regencylib/src/databases.rs`, about
30 non-test source files in 10 crates touching CouchDB, 19 places following
a `_changes` feed.

| Need | Where | How CouchDB does it today |
|---|---|---|
| Documents of many shapes, additive evolution (D20) | every database | schemaless JSON docs, readers ignore unknown fields |
| **Change feeds** followed by every service | api, notifier (live views, activity), scheduler (schedules, catalog), agent gateway (pins), every service (`regency_config`, D21) | native `_changes`, resumable from a sequence |
| One writer, everyone else reads | recorder (D8) | `validate_doc_update` refuses other writers; per-database `_security` |
| Deduplication by key | `report:{key}` created once (D4/D8) | `PUT` with a deterministic `_id`, 409 = already recorded |
| Concurrent merges | job / host docs, several recorder replicas | read-merge-write, 409 retry, `_conflicts` merged (D8) |
| Retention | monthly `regency_jobs_YYYYMM`, `_reports_`, `_audit_` | drop whole databases (deleted docs would leave tombstones) |
| Binary payloads | report protobuf bytes, run logs | attachments |
| Queries | by host, by month, by origin, REPL sessions… | 13 map views, `_all_docs` ranges |
| HA, no SPOF | non-negotiable | clustered CouchDB, `n = 3`, multi-master |

## CouchDB

**Pros**
- **Change feeds are native** and resumable: the heart of D1 (api streams
  updates to browsers) works with no extra machinery.
- **Multi-master clustering built in**: any node takes writes, no failover,
  no leader election, no extra coordinator. Fits "no SPOF" directly.
- **Already built and tested:** D1–D39 rest on it; switching costs months,
  staying costs nothing.
- Document model fits D20's additive rule and protobuf-shaped reports;
  attachments hold the original bytes (D6).
- Per-database security matches the least-privilege design (D8 table);
  monthly databases make retention a cheap drop.
- Plain HTTP + JSON: debuggable with `curl`, no driver needed (a WASM or
  any-language client is trivial).
- Small footprint on a single node (one Erlang process, one port).

**Cons**
- **Operability and hiring:** few sysadmins and SREs know it; tooling
  (monitoring, backup, tuning) is thin; the review's SRE persona is
  skeptical.
- **Managed offerings are scarce** (IBM Cloudant only, not compatible on
  every point): no "use your cloud's database" story, unlike PostgreSQL.
- **Backup / restore is not standard:** no `pg_dump` / PITR equivalent;
  backups are file copies of shards or replication to another instance;
  a tested restore (TODO-1 / D40) has to be written by regency.
- **No transactions across documents**: every multi-doc change is a merge
  with retries; conflicts (`_conflicts`) must be resolved by the app (D8).
- **Views are slow to (re)build** on large databases and run in a
  JavaScript server; changing one means a new name (D20) and a rebuild.
- **Server admin needed** to create and drop databases (recorder is
  server admin), and `_all_dbs` too: hard to sell on a **shared, existing
  instance** (D40's "reuse an existing cluster": a DBA will not hand
  regency server admin).
- Compaction must be watched (disk grows between compactions).
- Smaller project, slower release pace (3.x for years).

## PostgreSQL

**Pros**
- **Everyone knows it:** sysadmins, DBAs, SREs; hiring and support are
  easy; every monitoring stack has exporters and dashboards.
- **Managed everywhere** (RDS / Aurora, Cloud SQL, Azure, Scaleway, OVH…)
  and on Kubernetes (CloudNativePG): the best answer to "reuse your existing
  instances" (D40): a database and a few roles on an existing server, no
  superuser needed (partitions can be created by the table owner).
- **Backup and PITR are standard** (`pg_dump`, `pg_basebackup`, WAL
  archiving, pgBackRest, Barman): the DR runbook mostly points to them.
- **Transactions and SQL:** job + host + report written atomically, joins
  for the UI's tables, constraints; much of D8's merge code becomes
  `INSERT … ON CONFLICT` and row locks.
- **Declarative partitioning by month:** retention = `DROP` / `DETACH
  PARTITION`, one table instead of one database per month (and api can
  list partitions without admin rights).
- Roles and grants (recorder owns, others `SELECT`) replace
  `validate_doc_update`: stricter and standard; row-level security if
  multi-tenancy comes (TODO-30).
- JSONB keeps the flexible, additive document shape where wanted;
  `BYTEA` holds protobuf bytes.
- Mature Rust drivers (`sqlx`, `tokio-postgres`).

**Cons**
- **No native change feed for many stateless readers.** It must be built:
  an outbox table numbered by a `bigserial`, written in the same
  transaction, read up to the oldest transaction still in progress
  (`pg_snapshot_xmin`, else rows committed out of order are skipped),
  `LISTEN/NOTIFY` as a wake-up only. Logical replication slots are a trap
  for stateless replicas (a dead replica's slot retains WAL until the disk
  is full).
- **HA is not built in:** one primary; automatic failover needs Patroni
  (which needs etcd / Consul / Kubernetes: one more cluster, the
  sysadmin's first objection), CloudNativePG (Kubernetes only, against the
  deployment-agnostic rule), or a managed service. A self-hosted,
  non-Kubernetes HA setup is heavier than CouchDB's.
- **Writes go to one node:** fine at regency's write rates (recorder
  batches), but a primary failure pauses recording until failover (reports
  wait in RabbitMQ, so nothing is lost).
- **Migrations:** a schema means migration files and ordering across
  rolling upgrades (D20); JSONB columns soften it.
- **Cost of switching:** couch.rs, the 13 views, recorder's merges and
  retention, every feed consumer, `regencyctl init` (roles, grants), test
  infrastructure (testcontainers), dev compose, all-in-one, Helm chart, the
  book. Months of work and a migration for existing installs (or a clean
  break, still allowed: TODO-18 deferred).

## Side by side

| Criterion | CouchDB | PostgreSQL |
|---|---|---|
| Change feeds for stateless readers | native | to build (outbox) |
| HA without extra components | yes (multi-master) | no (Patroni + etcd, or managed, or Kubernetes) |
| Single node (D40) | simple | simple |
| Reuse an existing instance (D40) | needs server admin | a database + roles, no superuser |
| Managed offerings | Cloudant only | everywhere |
| Backup / PITR | file copies or replication, to document | standard tools |
| Transactions | per document | full |
| Retention | drop monthly databases | drop monthly partitions |
| Knowledge on the market | rare | ubiquitous |
| Work already done | all | none |

## Options

1. **Stay on CouchDB**, and close its gaps: a documented and tested
   backup/restore (D40), the server-admin requirement explained (or reduced:
   pre-created monthly databases for a year ahead by `regencyctl init`, so
   recorder can run without server admin on a shared instance).
2. **Switch to PostgreSQL** (with a clean break): best long-term
   operability, but months of work and a self-hosted HA story weaker than
   today's unless Patroni or a managed database is accepted.
3. **Both, behind a `Store` trait:** CouchDB for existing installs,
   PostgreSQL for those who already run it. The most flexible and the most
   expensive: every feature tested twice, forever.

## Assessment

The decisive arguments are not technical capability (both can do the job)
but **who operates it**: PostgreSQL wins on familiarity, managed offerings,
backup and reuse of existing instances (the D40 goal); CouchDB wins on
built-in multi-master HA and native feeds, and on cost (zero). If the
target users are small teams running single-node or reusing their
company's databases, PostgreSQL fits them better; if the target is
self-hosted HA without Kubernetes or a managed service, CouchDB is simpler.
A decision is cheaper now (clean breaks still allowed) than after 1.0.
