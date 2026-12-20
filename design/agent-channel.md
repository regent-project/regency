# regency: agent channel (D51)

2026-12-11 · **approved by the user (2026-12-11)** · builds on D4, D5,
D6, D7, D9, D13, D19, D20, D23, D24, D28, D30, D34, D45; needs regent-sdk
additions (`Reporting` service) and regops changes, both for the user's
review

User's answers (2026-12-11, D51):

- **State pull = a stream**: the agent gateway pushes each host's effective
  state to regops. regops gains a state source `Git | Regency`.
- **Regency unreachable: keep the last state** and keep applying it.
- **The agent gateway stays a gateway; runners route through it.** It
  never consumes task queues.

Follow-up answers (2026-12-11): **routing through RabbitMQ bindings** (the
broker keeps the list of which replica holds which host); a host that is
not connected makes the task **fail at once** (`HostUnreachable`).

Goal: agent-based hosts (regops, outbound 443 only) take part in
assignments, colours per assignment, ad hoc runs and the REPL, like
agentless hosts. Every item below is decided.

## Principles

- **Every connection is opened by the host**, over the mTLS connection it
  already has (D13). Nothing new is opened towards the host.
- **regops builds its own `RegentTask`** (Localhost, as for its passes, D5).
  Only the desired state, the mode and the ids travel. A `RegentTask`'s
  serde layout depends on the SDK version, but regops hosts upgrade
  independently (D6), so it is never sent as is.
- **Reports keep their one path:** `ReportRun` + regops' spool, published
  by the agent gateway (D5). The channel only carries work and acks.
- **Executing is opt-in on the host.** Today a compromised agent gateway can
  only receive. With the channel it could run commands on every connected
  host. regops therefore accepts tasks only if its config allows it.

## 1. State pull

### RPC (regent-sdk `Reporting`, additive)

```proto
// Server stream: the host's desired state, sent at once, then on every change.
rpc WatchDesiredState(WatchDesiredStateRequest) returns (stream DesiredStateUpdate);

message WatchDesiredStateRequest {
  // What the host already has (resume): no update is sent while it matches.
  string effective_revision = 1;
  ReporterInfo reporter = 2;          // agent, versions (sdk_version decides decoding)
}

message DesiredStateUpdate {
  string effective_revision = 1;      // hash of every assignment's revision
  repeated AssignmentState assignments = 2;
  Pause pause = 3;                    // D45; unset = not paused
  uint64 run_log_max_bytes = 4;       // D24 setting
}

message AssignmentState {
  string assignment = 1;              // "{source_id}/{name}"
  string revision = 2;                // D30 revision
  string engine_state_json = 3;       // EngineState, SDK serde JSON
}

message Pause { string reason = 1; int64 until = 2; string by = 3; }
```

- The state is **SDK serde JSON**, like `ReporterInfo.desired_state_json`
  (D28). The protobuf mirror covers reports, not desired states.
- **Version skew:** an assignment that regops' SDK cannot decode (an
  attribute newer than regops) is not applied. regops keeps that
  assignment's previous state, if it has one, and reports an error report
  for it (`StateNotUnderstood`, carrying regops' SDK version). The host is
  shown as needing a regops upgrade.
- The agent gateway composes the state with `regencylib::assignment` from
  `regency_catalog` (read access since D23) and the host's labels (host
  definitions + the agent's own, D28). It follows `_changes` and pushes an
  update to each connected host whose effective revision changed.
- **Conflicts (D29):** a host with an invalid effective state gets no
  update, so regops keeps its last state. The UI already flags the host.
- Keepalive: HTTP/2 pings. regops reconnects with backoff and jitter, and
  resumes with its `effective_revision`.

### regops

- `[Regency] state_source = "Git" | "Regency"` (default `Git`: today's
  behaviour). With `Regency`, `[Git]` is not needed.
- **Last state on disk:** `/var/lib/regops/state.json` (the last
  `DesiredStateUpdate`), written atomically. At start, regops applies it
  until the stream answers. With no stored state and no connection, it
  does nothing and logs it.
- **Its own loop runs each assignment as a separate pass** (D30: one task =
  one assignment). Each pass's report carries `assignment` + `revision`
  (new `ReporterInfo` fields 10 and 11). The agent gateway copies them into
  the report envelope (field 10 and the checked revision, as runners do).
  So colours per assignment, *outdated* and history work as for agentless
  hosts, and D28's drift check is not needed for these hosts.
- **Pause:** while paused, passes in `Apply` mode run as Assess and are
  reported as skipped Applies (D45). The pause is lifted when `until`
  passes, even offline.
- **Secrets** in the state are references (D9), resolved by regops' own
  secret providers. Missing providers make the attribute fail as on a
  runner.
- Ansible states (D33/D48) need the content: regops clones the Git source
  named by the state, at the revision carried by the state, with its own
  credentials. A host with no access to that repository reports
  `ContentUnavailable`. **Open point:** serving content through the agent
  gateway would avoid that, but is out of scope here.

## 2. Task channel

### RPC (regent-sdk `Reporting`, additive)

```proto
// Bidirectional, opened by the host, kept open.
rpc Channel(stream AgentMessage) returns (stream GatewayMessage);

message AgentMessage {
  oneof kind {
    Hello hello = 1;        // first message: capabilities and state
    Accepted accepted = 2;  // task or raw command started (or already done)
    Refused refused = 3;    // not allowed by config, busy, not understood
    Done done = 4;          // its report is confirmed (sent through ReportRun)
    RawOutput raw_output = 5;
  }
}

message Hello {
  ReporterInfo reporter = 1;
  bool accepts_tasks = 2;
  bool accepts_raw = 3;
  uint32 concurrency = 4;
  repeated string in_flight = 5;     // keys still running (after a reconnect)
  repeated string recently_done = 6; // keys done in the last 24 h
}

message GatewayMessage {
  oneof kind {
    RunTask run_task = 1;   // key, mode, assignment, revision, engine_state_json, created_at, ad_hoc
    RunRaw run_raw = 2;     // D34: key, command, cwd, timeout, output limit
    Cancel cancel = 3;      // D7: key
  }
}
```

### Routing: RabbitMQ is the registry

A host is connected to one agent gateway replica, and a runner must reach
that one. Proposal: **the broker's bindings are the registry.**

- New durable topic exchange **`regency.agents`**. Each agent gateway
  replica declares an exclusive, auto-delete queue
  `agent-gateway.<instance>`. When a host opens its `Channel`, the replica
  binds that queue to the host id. When the channel closes, it unbinds.
- A runner publishes the work to `regency.agents` with routing key =
  `host_id`, using `mandatory` and a confirm:
  - **unroutable** (returned) = the host is not connected. The task ends at
    once with the error report `HostUnreachable` (recorded, not retried).
    No waiting: the host applies its assignments itself from the state
    stream when it comes back, so nothing is lost by failing fast.
  - **routed**: the replica holding the host forwards the message on the
    channel.
- **Replies** (accepted, refused, done, raw output) go back to the runner
  through a new exchange `regency.agents.replies`, routed by runner
  instance, into an exclusive queue `runner.replies.<instance>`.
- A host briefly bound on two replicas (reconnect race) gets the work
  twice. regops drops duplicates by key (it remembers keys for 24 h and
  answers `Accepted` / `Done` for a key it already has).
- Chosen over direct gRPC from runner to replica: that needs replica
  addresses (pod IPs, headless services), which goes against "no
  deployment-specific primitive". Chosen over the gateway consuming task
  queues: that is what the user ruled out. The gateway only consumes its
  own delivery queue.

### Runner

- **Which hosts go through the channel:** the scheduler marks the task
  header `route = agent` when the host's definition has no connection (or
  there is no definition) and its agent reported `accepts_tasks`. That
  needs scheduler read access to `regency_state` (host docs: the `agent`
  part, D28), which api already has. Otherwise `route = direct`, as today.
- Agent tasks stay in the normal task queues (D4: Assess shared, Apply
  partitioned per host, pools). Any runner can carry them: it only talks
  to RabbitMQ.
- The runner publishes the `RunTask` and waits for `Done`. It **acks the
  task only after `Done`**. `Done` means the agent gateway confirmed the
  report's publish, so D4's "ack after the report is confirmed" holds. The
  runner does not publish the report: the agent gateway already did.
- `RUNNING` lifecycle event: published by the runner on `Accepted`.
  `Refused` → an error report published by the runner (reason).
- **Lost channel mid-run:** the run goes on, on the host. Its report
  reaches regency through the spool. The runner waits up to the task's
  `consumer_timeout`. If the host reconnects, its `Hello.in_flight` /
  `recently_done` settles the key. If the wait times out, the runner
  nacks, the task is redelivered and regops answers from its key memory.
  A host that never comes back ends `FAILED` by the delivery limit (D7).
- **Cancellation (D7):** the runner follows `regency.control` as today
  and forwards a `Cancel` for its agent tasks. regops cancels between
  attributes.
- Agent tasks hold a runner slot while waiting. They count against
  `[runner] agent_concurrency` (default 256), separate from
  `apply_concurrency` (the work happens on the host).

### REPL (D34)

- Raw commands use `RunRaw`. regops runs them with the SDK's
  `ManagedHost::run_raw` on localhost (PTY, no host lock).
- Output: regops sends `RawOutput` chunks on the channel, then `RawDone`
  (the SDK's `RawResult`: exit, stop, output size, terminal refused). The
  agent gateway forwards both to the runner on `regency.agents.replies`;
  the runner feeds the live view (`ReplOutputBatch` on `regency.live`) and
  builds the report as for SSH (see the implementation notes, 0.17.0).
- Regent / Ansible REPL tasks are `RunTask`s with the REPL key and marker.
- `accepts_raw` is separate from `accepts_tasks` (a site may allow
  assignments but no shell).

### regops config

```toml
[Regency]
state_source = "Regency"   # "Git" (default) | "Regency"
accept_tasks = true        # ad hoc runs, schedules (default false)
accept_raw = false         # REPL raw shell (default false)
task_concurrency = 4
```

regops takes the host lock (D4) for every task, like its passes. Tasks
and its own loop are serialized by that lock.

## Security (D19)

- Same mTLS identity as reports (D13). Every message the agent gateway
  forwards is for the authenticated host only. Every `AgentMessage` key
  must be one the replica sent to that host.
- **Opt-in on the host** (`accept_tasks`, `accept_raw`, default false):
  the host owner decides whether regency may push work, beyond the state
  it pulls.
- **Level 3 (proposal, later):** tasks signed by the scheduler (api for
  REPL), with a key the agent gateway does not hold, and verified by
  regops. Then a compromised agent gateway cannot forge work. Not in the
  first version.
- Cedar is unchanged: api and the scheduler already authorize the hosts
  of every run (D12). D41/D47 apply as for agentless hosts.

## Topology and permissions (added)

| Principal | write (publish) | read (consume) |
|---|---|---|
| runner | `regency.agents`, `regency.lifecycle` | `runner.replies.<instance>` |
| agent gateway | `regency.agents.replies`, `regency.live`, `regency.reports` | `agent-gateway.<instance>` (+ bind on `regency.agents`) |
| scheduler | — | CouchDB `regency_state` (read) |

## Network-zone guide (book)

| Host kind | Reached by | Host lock | Secrets resolved by | Needs |
|---|---|---|---|---|
| agentless | runner over SSH / SSHOQ | runner's connection | runner pool | inbound SSH from the pool |
| agent, Git | nothing (regops pulls Git) | regops | regops | outbound Git + 443 to the gateway |
| agent, Regency | agent gateway (channel) | regops | regops | outbound 443 to the gateway |

## Limits

- An agent host's Ansible content still comes from Git (above).
- Offline hosts get no ad hoc runs: they fail at once (`HostUnreachable`).
- A host with several replicas' bindings for a moment may receive work
  twice. regops' key memory makes that harmless.

## Order of work

1. regent-sdk: `WatchDesiredState`, `Channel`, `ReporterInfo` 10–11,
   `StateNotUnderstood` (checkout, for the user's review, then published).
2. regencylib: `regency.agents` topology, task header `route`, agent
   messages, the composition for one host.
3. agent gateway: `WatchDesiredState`, `Channel`, bindings, replies,
   raw output.
4. regops: state source `Regency`, last state, per-assignment passes,
   pause, channel (tasks, raw, cancel), key memory.
5. scheduler (`route`, read `regency_state`), runner (agent route,
   replies, waiting, cancel), recorder (assignment from agent reports).
6. Frontend: route shown on the host page, `HostUnreachable`,
   "regops upgrade needed"; book; tests (stream resume, last state kept,
   skew, task and REPL through the gateway, lost channel, duplicates).

## Implementation notes (SDK, 2026-12-13)

Step 1 of the order of work is in the regent-sdk checkout (0.31.0, for the
user's review). Fields the design left as a summary:

- `RunTask { key, mode ("Assess" | "Apply"), assignment, revision,
  engine_state_json, created_at (Unix ms), ad_hoc, repl, live,
  run_log_max_bytes }`; `RunRaw { key, command, cwd, timeout_ms,
  output_max_bytes, rows, cols }`; `Cancel { key }`.
- `Accepted { key, already_done }`, `Refused { key, reason (NOT_ALLOWED,
  BUSY, NOT_UNDERSTOOD, INVALID), message }`, `Done { key }`,
  `RawOutput { key, seq, data }`.
- `Pause.until = 0` means until resumed.
- Besides `StateNotUnderstood`, the SDK gains `RegentError::HostUnreachable`
  so the runner's "host not connected" report is a plain SDK error.
- Tested by `tests/grpc_reporting.rs` (stream resume, a task and its
  answers on the channel, in process).

## Implementation notes (regency 0.13.0, regops 0.20.0, 2026-12-14)

Steps 2–6, against the published regent-sdk 0.31.0:

- **Routing state.** On a `Hello`, the agent gateway publishes a
  `host.agent_channel` command (only when what the agent accepts changed);
  recorder stores it as `HostDoc.channel` (`accepts_tasks`, `accepts_raw`,
  `at`). The scheduler follows `regency_state` and routes a task to the
  agent (`TaskHeader.route = Agent`) when the host has no host definition
  with a connection and its agent accepts tasks
  (`selector::resolve_with_agents`); others are `unreachable` (logged,
  counted as skipped). api shows it as `HostSummary.agent_channel` (36).
- **Runner ⇄ gateway.** Runner → `regency.agents` (key = host id,
  `mandatory`: unroutable = `HostUnreachable` report), properties
  `reply_to` = runner instance, headers `host_id` and `task_header` (the
  `TaskHeader` JSON). Answers come back on `regency.agents.replies`, routed
  by instance to the runner's exclusive `runner.replies.<instance>`. A
  gateway replica that lost the host answers `Refused` with
  `regencylib::agent::NOT_CONNECTED`, recorded as `HostUnreachable`.
  Agent tasks of Apply partitions use their own slots
  (`[runner] agent_concurrency`), so waiting on agents never holds the SSH
  slots; `agent_wait_sec` bounds the wait (then requeued).
- **Task headers in the gateway** are kept in memory per replica (24 h): a
  report reaching another replica falls back to the origin read from the key
  (`run:` / `rec:` / `chg:` / `repl:`) and the reporter's assignment.
- **State stream.** The gateway follows `regency_catalog`, the pauses
  (`regency_schedules`) and the host docs (`agent-gateway/src/fleet.rs`); an
  update's effective revision hashes every assignment@revision, the pause
  and the run log limit; debounced 500 ms, re-checked every 30 s.
- **regops** (`src/agent.rs`): `[Regency] state_source = "Regency"`,
  `state_file` (default `/var/lib/regops/state.json`, atomic writes),
  `accept_tasks`, `task_concurrency` (4). While paused, Apply passes run as
  Assess. An assignment it cannot decode keeps its previous state and is
  reported as `StateNotUnderstood` (key
  `state:{host}:{assignment}:{revision}`).
- ~~**SDK gap: raw REPL output has no end message.**~~ Closed in regent-sdk
  0.32.0 / regops 0.21.0 / regency 0.17.0 (below).
- Tested by `agent-gateway/tests/agent_gateway.rs` (state stream, channel
  announcement, a task forwarded and answered, header kept on its report,
  unbound once closed), `runner/tests/runner.rs` (unroutable agent task) and
  regops' `the_state_and_the_tasks_come_from_regency`. Not run on the lab.

## Implementation notes (regency 0.17.0, regent-sdk 0.32.0, regops 0.21.0)

Raw REPL commands through the channel (user, 2026-12-20).

- **SDK:** `AgentMessage.raw_done = 6`, `RawDone { key, RawResult result }`
  (the existing `RawResult` message: "reuse types"). A separate message, not
  a field of `Done`: `Done` means "the report is confirmed", and a raw
  command has no report from the agent.
- **regops:** `accept_raw` honoured; `Hello.accepts_raw` from it. A raw
  command runs on localhost (`ManagedHost::run_raw`: PTY, no host lock, no
  task slot), output forwarded in chunks of at most 32 KiB, up to
  `RunRaw.output_max_bytes` (counted beyond, not sent), then `RawDone`.
  Raw keys are remembered for 24 h (a duplicate is dropped) but never
  listed in `recently_done` (that would announce a report). Nothing is
  spooled; a `RawDone` that cannot be sent is lost (the runner then reports
  an unknown outcome). `accept_raw` without `accept_tasks` logs a warning:
  the scheduler routes only to agents accepting tasks.
- **Agent gateway:** unchanged; `agent::answer_key` knows `RawDone`.
- **Runner** (`run_raw_on_agent`): `RunRaw` (`agent::run_raw`: line with
  its working directory, time limit, PTY size, `repl_output_max_bytes`)
  published like a task, without the task-header AMQP header. Answers:
  `Accepted` → `RUNNING`; `RawOutput` (in `seq` order, repeats dropped) →
  the report's output and the live view; `RawDone` → the report
  (`finish_raw`, as over SSH); `Refused` → refused report. Unroutable →
  *host unreachable*. No end within time limit + interrupt grace + 30 s,
  or the runner stopping (a `Cancel` is sent) → a report saying the outcome
  is unknown, with the output received. Never requeued once sent; a
  redelivery is refused as before. It holds a REPL slot
  (`repl_concurrency`).
- **Scheduler:** unchanged. A host whose agent does not accept raw
  commands is still routed to it and its agent refuses (`NOT_ALLOWED`),
  recorded as refused: the scheduler publishes no reports, so checking
  `accepts_raw` there would drop the command silently. The web client
  excludes such hosts up front (`repl::targets`, from
  `HostSummary.agent_channel`).

