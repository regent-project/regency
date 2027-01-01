# regency: configuration management at scale

regent-sdk manages one host at a time. regency turns it into a service for
a whole fleet.

## What regency adds

| Need | regency's answer |
|---|---|
| Thousands of hosts | tasks are distributed through RabbitMQ to any number of runners |
| Regular checks | **schedules** (every N minutes, or cron) fire tasks automatically |
| History and live state | every report is stored in CouchDB; the web UI shows the fleet live |
| Several sources of truth | hosts, desired states and assignments from Git, the API or the UI, in one catalog |
| Hosts that pull their own configuration | regops agents report to regency's agent gateway |
| Access control | users, groups, API tokens, OIDC, and Cedar policies |
| Production operations | replicated services, clustered infrastructure, packages, images, Helm |

## Distributed by design

regency is a set of small, stateless services. None of them is special:
every one can run several replicas, and losing one never loses work.

- Work is **queued**, not called: a task waits in a replicated queue until a
  runner takes it; if the runner dies, another one picks the task up.
- Delivery is **at least once** and every task has an **idempotency key**:
  a task run twice is recorded once.
- Where exactly one actor must do something (firing a schedule,
  running a remediation on a host), regency uses **ownership through
  RabbitMQ**: exclusive queues act as locks that vanish when their holder
  disconnects ([source][lock-queue]), so there is no lease to renew and no clock to trust.
- The host lock (in regent-sdk) protects hosts even from a runner that lost
  its connection to RabbitMQ but still talks to the host.

## Agentless and agent-based hosts

```text
agentless:
  scheduler ─▶ RabbitMQ ─▶ runner ──SSH/SSHOQ──▶ host

agent-based:
  host (regops, pulls Git) ──gRPC/mTLS──▶ agent gateway
    ─▶ RabbitMQ
```

Both produce exactly the same report format, so the rest of regency never
needs to know how a host is managed. A host can be both: regops keeps it
compliant between runs, and regency runners can still assess it on demand.

## One host, one identity

A host has one global `host_id`, whatever the sources defining it.
Its history, its live state and its remediation queue are tied to that id.
If two sources describe the same host differently, regency flags the host as
*conflicting* and refuses to touch it until the sources agree
([source][conflicting]) — it never
connects with credentials that might be wrong.

[lock-queue]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/shard.rs#L241-L259
[conflicting]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/selector.rs#L316-L327
