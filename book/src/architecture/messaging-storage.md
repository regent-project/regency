# Messaging and storage

## RabbitMQ

| Exchange / stream | Carries | Consumed by |
|---|---|---|
| `regency.tasks` | tasks (JSON) | runners (`regency.tasks.<pool>.assess`, `regency.tasks.<pool>.<P>.<N>`) |
| `regency.reports` | reports (protobuf) | recorder |
| `regency.lifecycle` | job events (`PENDING`, `RUNNING`, …) | recorder |
| `regency.commands` | commands (run, order, catalog, settings, users, policies, configuration…) | scheduler (`run`), recorder (the rest), sourcesync (`source.refresh`) |
| `regency.status` | instance statuses | recorder |
| `regency.agents` | tasks and cancels for agent-based hosts (routing key = host id) | the agent gateway replica holding the host's channel (`agent-gateway.<instance>`, bound per connected host) |
| `regency.agents.replies` | agents' answers (accepted, refused, done) | the runner that sent the task (`runner.replies.<instance>`) |
| `regency.dead` | dead letters | recorder (`regency.dead`), kept for inspection (`regency.dead.parked`) |
| stream `regency.control` | cancel request | runners |

- Every work queue is a **quorum queue** (replicated) ([source][quorum]). Publishers wait for the
  broker's confirmation and use `mandatory` (an unroutable message is an
  error, never silently dropped) ([source][publish]).
- A task for an agent-based host that no agent gateway replica holds is
  unroutable: the runner records it at once as *host unreachable*.
- Each service account may publish only on the exchanges it needs and
  consume only its own queues (least privilege, set by `regencyctl init`)
  ([source][permissions]).
- A message that keeps failing is dead-lettered after a delivery limit; a
  recurring task that waited longer than its slot expires and is recorded
  as `EXPIRED`.

## CouchDB

| Database | Holds |
|---|---|
| `regency_catalog` | sources, host definitions, desired states, assignments |
| `regency_schedules` | schedules |
| `regency_state` | hosts (existence and latest state, their agent's report and channel), instance statuses, certificate pins |
| `regency_jobs_YYYYMM` | jobs (lifecycle), one database per month |
| `regency_reports_YYYYMM` | reports (history, with the original protobuf bytes) |
| `regency_users` | local accounts and API tokens (hashed) |
| `regency_policies` | Cedar policies |
| `regency_settings` | settings (retention, deny list) |
| `regency_config` | central service configuration |

Every database refuses writes from anyone but recorder (and CouchDB server
admins) ([source][validate-update]). Monthly databases
make retention cheap: dropping a month is dropping a database.

## Message evolution

Reports are protobuf and keep unknown fields, so hosts running different
regent-sdk versions coexist. JSON messages carry a `schema_version` and only
change additively within a version. Tasks also carry the regent-sdk version
that built them: a runner with another SDK version refuses the task (the job
records why) instead of misreading it ([source][other-sdk]).

[quorum]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/topology.rs#L194-L206
[publish]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/amqp.rs#L209-L243
[permissions]: https://github.com/regent-project/regency/blob/v0.29.0/regencyctl/src/permissions.rs#L35-L131
[validate-update]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/databases.rs#L99-L103
[other-sdk]: https://github.com/regent-project/regency/blob/v0.29.0/runner/src/executor.rs#L960-L993
