# Services

Every service is a single binary (`regency-<service>`), configured by a TOML
file, environment variables and the [central configuration](../operations/configuration.md),
exposing `/healthz`, `/readyz` and Prometheus `/metrics` on a health port.

## scheduler

- Holds **schedules** (stored in CouchDB). They are spread over
  *shards* (256 by default); each shard is led by exactly one scheduler at a
  time, which fires the shard's schedules. Leadership is an exclusive RabbitMQ
  queue ([source][lock-queue]): it disappears when its holder's connection does.
- Firing is aligned to wall-clock slots (`every 15 min` fires at :00, :15…) ([source][slot]),
  so two schedulers briefly leading the same shard produce the same task
  keys, and the duplicate is recorded once. Missed slots are never replayed.
- Expands **run now** commands from api into one task per selected host.
- Re-checks the order's author against the current policies at every firing
  ([source][author]).
- Publishes tasks on `regency.tasks`, then a `PENDING` event.

## runner

- Consumes tasks of its **pool** (`default` unless configured): assessments
  from one shared queue, remediations from per-host partitions it owns, so a
  host never has two remediations in flight.
- Resolves secret references with **its own** secret providers: a runner
  pool can hold credentials no other pool has.
- Checks every task against its [security level](../operations/security.md)
  (e.g. at level 2, SSH hosts must declare their host key) ([source][check-host]).
- Sends the read-only commands of a host's checks together, in a few scripts:
  see [Answer pool](answer-pool.md).
- Publishes `RUNNING`, then the report; acknowledges the task only once the
  report is safely in RabbitMQ ([source][ack]).
- Follows the `regency.control` stream to cancel queued or running tasks.
- Tasks of **agent-based hosts** (no host definition with a connection, an
  agent that accepts jobs) go to the agent gateway holding the host's
  channel instead of over SSH; the runner acknowledges them once the agent
  says it is done (its report comes through the agent gateway), and
  forwards cancellations.

## agent-gateway

- gRPC server for **regops** agents: `ReportRun`, `Enroll`,
  `RenewCertificate`, always over TLS with client certificates.
- Three trust modes, usable together: an **external CA** (your PKI), the
  **built-in CA** (enrollment tokens issued by an admin, short-lived
  certificates renewed automatically), and **pinned self-signed**
  certificates approved in the UI.
- Refuses a report whose host id differs from the certificate identity
  ([source][cert-match]);
  forwards the host's bytes unchanged.
- `WatchDesiredState`: streams each agent its desired state (one per
  assignment selecting it, with its revision and the host's pause), at
  connection and whenever it changes.
- `Channel`: holds each agent's connection for jobs; binds the host's id
  to its own queue on `regency.agents`, forwards runners' tasks and
  cancellations to the agent, and the agent's answers back to the runner.

## sourcesync

- Polls each Git source at its interval (or on demand), reads
  `hosts/`, `desired_states/`, `assignments/` (and, when enabled,
  `schedules/` and `policies/`) under the source's path, plus the Ansible
  inventory the source names (its groups become the hosts' `group` label),
  and publishes the differences as catalog commands with the commit sha.
- Sources are sharded across replicas like the scheduler's schedules.

## notifier

- Follows the same CouchDB feeds as api and notices what the notification rules
  ask for: jobs failing, hosts turning non-compliant, failed or silent,
  certificates waiting, Applies starting or waiting for approval.
- Sends each event once, whatever the number of replicas (events are
  sharded like the scheduler's schedules), grouped per rule, by
  e-mail, Slack, PagerDuty or webhook.

## recorder

- Consumes reports, job events, dead-lettered tasks, commands and instance
  statuses, and writes them to CouchDB with deterministic merges (safe
  against concurrent writers and redeliveries).
- Runs **retention**: monthly databases of jobs and reports older than the
  retention setting are dropped (hosts are never removed by retention).

## api

- The single API: gRPC for programs, gRPC-Web for browsers, and optionally
  the web client's files on the same port.
- Authentication: local accounts, API tokens, OIDC providers, and the
  bootstrap admin. Authorization: Cedar policies.
- Live views: the client opens a stream with a query (a host selection, a
  job, a schedule…); api sends a snapshot, then every change.
- Commands are validated, authorized, then published; api answers
  "accepted" and the result appears in the live views.

[lock-queue]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/shard.rs#L241-L259
[slot]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/recurrence.rs#L92-L112
[author]: https://github.com/regent-project/regency/blob/v0.29.0/scheduler/src/schedules.rs#L299-L329
[check-host]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/security.rs#L218-L261
[ack]: https://github.com/regent-project/regency/blob/v0.29.0/runner/src/executor.rs#L571-L581
[cert-match]: https://github.com/regent-project/regency/blob/v0.29.0/agent-gateway/src/service.rs#L140-L161
