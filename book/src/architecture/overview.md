# Architecture overview

```text
Commands
  web UI / API → api → RabbitMQ[commands]
                              ↓
                scheduler (runs) / recorder (writes)

Jobs
  scheduler (schedules from CouchDB, runs)
      ↓
  RabbitMQ[tasks]
      ↓
  runner ── SSH / SSHOQ ──→ agentless hosts
      ↓
  RabbitMQ[agents] → agent gateway ⇄ agent-based hosts
                                     (regops: desired
                                      state, jobs)

Reports and live view
  agent-based hosts (regops)
      ↓ gRPC, mTLS
  agent gateway ─┐
  runner ────────┴→ RabbitMQ[reports] → recorder
                                           ↓
                                        CouchDB
                                           ↓ _changes
  web UI ⇐ gRPC-Web stream ⇐ api (filters) ┘
```

Three rules shape everything:

1. **RabbitMQ carries all the work.** Services never call each other; they
   publish messages to exchanges and consume from replicated (quorum)
   queues ([source][quorum]). A message is acknowledged only after its effect is
   durable.
2. **recorder is the only writer of CouchDB.** Every change of state —
   reports, job events, catalog edits, settings, users, policies,
   configuration — goes through recorder as a message. Everyone else only
   reads ([source][validate-update]).
3. **The browser only talks to api.** api follows CouchDB's change
   feeds, filters what each user may see, and streams it; commands from the
   UI become messages.

## Components

| Component | Role | State |
|---|---|---|
| [scheduler](services.md#scheduler) | fires schedules, expands "run now" commands into tasks | none |
| [runner](services.md#runner) | runs tasks against agentless hosts (and hands those of agent-based hosts to the agent gateway), publishes reports | none |
| [agent_gateway](services.md#agent-gateway) | gRPC gateway of agent-based hosts (regops), mTLS: their reports, their desired state, the jobs sent to them | none |
| [sourcesync](services.md#sourcesync) | syncs Git sources into the catalog | Git clones (cache) |
| [notifier](services.md#notifier) | follows CouchDB, sends notifications (e-mail, Slack, PagerDuty, webhook) | none |
| [recorder](services.md#recorder) | writes everything to CouchDB, retention | none |
| [api](services.md#api) | API (gRPC, gRPC-Web), authentication, authorization, live views, web client | none |
| web client | Leptos single-page application (WebAssembly), served by api or any web server | — |
| regencyctl | admin CLI: `init` sets up RabbitMQ and CouchDB | — |
| regency-aio | supervisor of the all-in-one image | — |
| RabbitMQ | exchanges, quorum queues, the `regency.control` stream | cluster |
| CouchDB | catalog, schedules, jobs, reports, hosts, users, policies, settings, configuration | cluster |

All services are written in Rust and share one library (`regencylib`):
message formats, the CouchDB model, the RabbitMQ topology, shard ownership,
security checks, configuration and logging.

[quorum]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/topology.rs#L194-L206
[validate-update]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/databases.rs#L99-L103
