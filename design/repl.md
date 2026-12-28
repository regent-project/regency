# regency: REPL mode (D34)

2026-12-04 · **approved by the user (2026-12-04)** · builds on D4, D7,
D9, D12, D19, D23, D24, D29, D31, D33; needs two regent-sdk additions (raw
commands, Ansible module calls)

User's request (2026-12-04): an ansible-console-like REPL fully integrated
into regency, opened from the map ("REPL mode"), on the hosts a label selector
picks, with three modes: **Regent** (embedded engine: one attribute),
**Ansible** (one Ansible unit) and **Raw** (shell commands, each one run
on every selected host independently). It is a special case, not regular use.
Its results are stored like jobs but kept apart, and each host has a REPL
history.

User's answers (2026-12-04):

- **Raw uses no automation engine**, neither embedded nor Ansible. It is
  really a command typed on the host, and its **output is captured as is**.
- **Raw runs in a PTY**, like an interactive SSH session: one byte stream
  (stdout and stderr interleaved in order, ANSI codes), rendered as a
  terminal.
- **Raw takes no host lock** (a person typing on the host takes none).
- **REPL mode is background work: it must not interfere with regular jobs.**
- Raw = independent commands with a tracked working directory (each line its
  own execution, `cd` tracked and prepended), not a persistent remote shell.
- Ansible unit = **one module call** (`apt name=htop state=present`), as in
  ansible-console (regent-sdk addition).
- Permissions: new Cedar actions `repl.run` (Regent/Ansible) and `repl.raw`
  (raw; admin template only).
- Storage: the existing monthly jobs/reports databases with a `repl` marker
  and their own views (same retention).

Follow-up answers (2026-12-04): defaults 60 s command timeout / 60 s queue
expiry / 10 s lock wait; a click on the map toggles a host; one confirmation
above a threshold the user sets in the frontend; dots + folded transcript;
built-ins without refusing interactive programs; `repl_output_max_bytes`
1 MiB on the Settings page; `repl_concurrency` 16; `vt100` screen
emulator; ansible-console syntax; the SDK additions implemented in the
checkout for the user's review. Every item below is decided.

## Principles

- **Kept apart from regular work everywhere it matters:**
  - **queue:** REPL tasks get their own queue, `regency.tasks.<pool>.repl`.
    They never enter the Assess queue or the Apply partitions, so they never
    queue in front of a regular job;
  - **runner capacity:** a separate pool of slots, `[runner]
    repl_concurrency`, never counted against regular tasks;
  - **jobs and colours:** never on the Jobs page, never a host's colour;
  - **dead letters and staleness:** a short TTL, so a delayed REPL command
    expires instead of running late.
- Everything else is reused: `run` command → scheduler → task → runner →
  `regency.reports` → recorder; job lifecycle (D7); cancellation through
  `regency.control`; D9 checks (references only); D19 levels; Cedar.
  - Raw commands run through **regent-sdk's connection** (Localhost, SSH,
    SSHOQ: the same credentials, host key checks and `Become`-free login as
    every task), with none of its engine machinery.
- Keys: `repl:{session_id}:{command_id}:{host_id}`; origin = `session_id`.

## Raw mode

### What runs on the host

- The line the user typed, executed as an **SSH exec request with a PTY**
  (`pty-req`: `TERM=xterm-256color`, the terminal's width × height). sshd runs
  it through the login user's shell, exactly as `ssh -t host '<line>'`.
  - **No** engine, facts gathering, host lock, `Become` wrapping, or
    redaction.
  - The only addition is the tracked directory: `cd -- '<cwd>' && <line>`,
    omitted while the prompt is at the login directory. This is what the
    user's earlier `cd` would have done in a real shell.
- Privileges: the user types `sudo` like anywhere else. Passwordless sudo
  works. A password prompt waits until the timeout or Ctrl+C (stdin is not
  forwarded, see below).
- **Localhost** hosts: the line runs under a local PTY (`openpty`) through
  the target user's login shell (`$SHELL -c`). **SSHOQ**: the same as SSH
  (exec + PTY on its session).
- **Output captured as is:** the raw bytes of the PTY, unmodified (no UTF-8
  decoding, no line splitting), with the exit status or exit signal.
- Timeout per command (built-in `timeout`; default 60 s). At the
  timeout, or on Ctrl+C, the runner writes `\x03` (interrupt) to the PTY, then
  closes the channel after 5 s (sshd hangs up the process group).

### regent-sdk addition (checkout, reviewed and published by the user)

`ManagedHost` has no public way to run a plain command today. Also,
`CommandResult` holds `String`s decoded lossily, and live `Output` events
are redacted lines. Raw mode needs its own byte path:

- `hosts::raw`:
  `ManagedHost::run_raw(&mut self, line: &str, options: &RawOptions,
  on_output: &mut (dyn FnMut(&[u8]) + Send), cancel: CancellationToken)
  -> RawResult` (always a result, like `RegentTask::run`)
  - `RawOptions { pty: PtySize { cols, rows }, timeout, interrupt_grace }`
    (defaults 80 × 24, 60 s, 5 s)
  - `RawResult { host_id, started_at, finished_at,
    outcome: Result<RawExit, RegentError>, stopped: Option<RawStop>,
    output_bytes }`, `RawExit::{Status(u32), Signal(String), Closed}`,
    `RawStop::{Cancelled, TimedOut}`
  - `Transport::run_raw` (default: not supported) implemented by the three
    transports; `libc` became a regular dependency (openpty).
  - It connects (or reuses the connection), runs the line, and gives the
    bytes as they come. It takes no lock and gathers no facts. It is built
    from the same `ManagedHostBuilder` as tasks, so connection, credentials
    and host key checks (D19) are shared.
- Implemented by the three transports (russh `request_pty` + `exec`; SSHOQ
  the same; localhost `openpty`).
- `RawResult` gets a protobuf mirror under feature `proto` (D6: the SDK owns
  the result types on the wire).

### Pipeline (raw)

- **Task:** a raw task is not a `RegentTask`. `regencylib::messages::RawTask`
  (JSON, like tasks, D6) holds the task header (D20 SDK guard; `kind =
  repl-raw`), the host's `ManagedHostBuilder` (SDK serde), `line`, `cwd`,
  PTY size and timeout.
- **Output streaming:** batches of raw bytes (≤ 200 ms or 32 KiB) on the
  `regency.live` stream as a regency message `ReplOutput { job_id, host_id,
  seq, at, bytes }`, told apart from the SDK's `ReportLiveRequest` by a
  message application property. It is best effort, like D24. api's `WatchLive`
  gains a `repl_output` variant.
- **Result:** published on `regency.reports` with routing key `repl`. The
  report envelope gains `raw_result` (the SDK's `RawResult`) and `output`
  (bytes, beginning kept up to `repl_output_max_bytes`, a setting on the
  Settings page, default 1 MiB, with a `truncated` flag). The recorder's queue gets a binding for
  `repl`.

## Regent and Ansible modes

- **Regent:** the ad hoc dialog's editors (Builder / Code, `builder.rs`,
  checked by `ConvertAttributes`): one attribute or a list, with **Assess**
  and **Apply**. Allowed on an Ansible-bound host, with D33's warning.
- **Ansible:** one line `module key=value …` (`ansible.builtin.` added to
  bare names; full names such as `community.general.ufw` kept), or YAML (`Module:` + `Args:`), with **Check**
  (`--check --diff`) and **Run**, plus a `become` toggle. It runs on the
  Ansible runner pool (D33's `ansible_pool`), whatever the host's binding
  (warning on embedded-bound hosts). Modules come from the runner image's
  collections only (no Git content).
  - **SDK addition:** `AnsibleModuleCall { module, args, become }` with
    `from_line` (ansible-console syntax) in a new `EngineState::AnsibleModule`
    variant (YAML `!AnsibleModule { Module, Args, Become }`; kind Ansible).
    Implementation note: not `AnsibleState::Module`, as turning the
    `AnsibleState` struct into an enum would break regency, regops and the
    protobuf representation (protogen refuses it); the new variant is
    additive. Run as a generated one-task play: the same callback, strategy
    plugin, process group, lock and facts; no content cache or Git fetch.
- Both are ad hoc `RegentTask`s (D23: history only) on the REPL queue.
- **They keep the host lock**, which D4's safety requires: no Assess during a
  remediation, one Apply at a time. To stay in the background, they yield:
  - A REPL task waits at most 10 s for the lock, then reports
    *host busy with a regular job* (`HostBusy`, shown as such) instead of
    waiting for minutes like regular tasks.
  - **User's decision (2026-12-04):** a regular job arriving while a REPL
    Apply holds the lock **waits** for it (bounded by the REPL command's
    timeout); the lock rule is not relaxed.

## Targets

- **Selector:** a D29 `HostSelector` (label selector built with
  `labelpicker::SelectorBuilder`, or text), plus hosts clicked on the map
  (a click toggles the host in an explicit list under the
  selector; the two are combined with OR).
- **Eligible:** hosts with a host definition that a runner can reach. Hosts
  that match but are excluded are shown with the reason:
  - agent-based only (no host definition);
  - conflicting definitions (D11);
  - Ansible mode with no Ansible runner in the pool.
- **Large-selection guard:** one confirmation showing the host count above
  `repl_confirm_hosts` (`regency_settings`, set by the user on the Settings
  page; default 10). The guard is in the browser.
- Resolved by api at send time; each command records the host list it ran
  on.

## Pipeline (all modes)

### api

- New RPC **`ReplRun`** (D17: one typed RPC, one Cedar action per kind):

  ```proto
  message ReplRunRequest {
    string command_id = 1;
    string session_id = 2;
    HostSelector selector = 3;
    ReplKind kind = 4;      // RAW, REGENT, ANSIBLE
    Mode mode = 5;          // REGENT / ANSIBLE only
    string input = 6;       // the raw line, attribute YAML, or module call
    string cwd = 7;         // RAW
    uint32 cols = 8;        // RAW: PTY size
    uint32 rows = 9;
    bool become = 10;       // ANSIBLE
    uint32 timeout_sec = 11;
  }
  ```

- Cedar per resolved host: `repl.raw` for RAW; `repl.run` + `assess`/`apply`
  for REGENT/ANSIBLE.
- It publishes the existing `run` command with the additive field `repl {
  session_id, kind, input, cwd, cols, rows, become, timeout, principal }`.
- Reads: `ListReplSessions` and `ListReplHistory` (by host or by session,
  paginated); `GetReplOutput` (the stored bytes); live output through
  `WatchLive` and `WatchJobs` (origin = session).
- `WatchJobs` leaves REPL jobs out unless `include_repl` (additive).

### scheduler

- It expands `run` + `repl` into one `RawTask` or ad hoc `RegentTask` per
  eligible host, published with key `<pool>.repl` (the REPL queue), with a
  per-message TTL (60 s; an expired command is recorded
  `EXPIRED`, never run late). There is no assignment and no effective state.

### runner

- It consumes `regency.tasks.<pool>.repl` with its own prefetch and
  `[runner] repl_concurrency` (default 16; central config, D21), separate from Assess
  and from `apply_concurrency`.
- `RawTask` → `run_raw`. `RegentTask` → `run` with the short lock wait.
- Lifecycle events and cancellation as for every task (D7). D19 checks per
  task: the same connection rules (host key from level 2, no passwords at 3).

### recorder, CouchDB

- Job and report docs: `kind: "repl"` and the `repl` block, including the
  **principal**. Job docs do not record who started a run today; REPL
  history needs it. They stay `ad_hoc` (never the host's state or colour).
- A raw report doc holds the exit status or signal, timings, output size,
  `truncated`, and its first 4 KiB as base64 for lists. The full
  output is attachment `output.bin`, the exact bytes.
- Views (new names, D20): `repl_by_host`, `repl_by_session`, `repl_sessions`
  (by principal and start, reduce: hosts, commands, last activity).
- Retention: the same monthly databases.

### Topology and permissions

- Queue `regency.tasks.<pool>.repl` (quorum, competing consumers, bound to
  `regency.tasks` with key `<pool>.repl`; declared by the scheduler like its
  other pool queues). The recorder binds `repl` on `regency.reports`. No new
  exchange: the existing publish/consume rights cover it (D4, D24).
- Cedar actions `repl.run`, `repl.raw` (`policy.cedarschema`). Templates:
  operator gets `repl.run` (Assess), enforcer gets `repl.run` (Apply), admin
  gets `repl.raw`. The bootstrap admin may do everything.
- api logs every REPL command (`principal`, `command_id`, `session_id`,
  `kind`, host count, input).

## Frontend

### Entering REPL mode

- A **REPL mode** button at the right end of the map toolbar (terminal icon).
  It stays in the URL (`/?repl=1`). A session id is generated per entry.
- **Frozen map:**
  - every host is drawn in one neutral grey;
  - links and ribbons are grey, the flow animation stops, and job colours
    are hidden;
  - incoming host events are buffered, so nothing moves or appears;
  - the assignment cards' run buttons and edit handles are hidden;
  - the panel's header reads *REPL mode* with **Exit REPL** (explanations are tooltips, user 2026-12-05).
- On exit, the buffered updates are applied. Running REPL commands continue
  and stay in the history; exiting asks for confirmation if some are still
  running.

### Hosts on the map

- **Selected:** light grey, with the accent ring of `Frame.preview` (D32).
- **Not selected:** dimmed.
- **Matched but excluded:** hatched with ⊘, and the reason in the hover tip.
- **Result of the latest command:** a small dot at the upper-right
  corner. Pending is hollow, running uses the job colour, exit 0 / compliant
  is green, non-zero / failed is red, and remediated is blue. The host stays
  grey. Hovering shows its output; clicking scrolls the transcript to it.
- A regular job in progress on a selected host is noted in the hover tip and
  the transcript header (raw commands may overlap it: no lock).

### Right panel (kept open; wider, resizable)

1. **Targets**: the selector, clicked host chips, and counts.
2. **Mode**: **Regent** · **Ansible** · **Raw**.
3. **Details**:
   - Regent: Builder / Code, with Assess / Apply.
   - Ansible: module line or YAML, with Check / Run and `become`.
   - Raw: a **terminal** (dark, monospace, CloudShell-like):
     - prompt `/etc $` (no host count, user 2026-12-05);
     - history with ↑ / ↓ (kept per browser);
     - Ctrl+C interrupts the running command, Ctrl+L clears;
     - its width and height give the PTY size.

**Built-ins** (handled by the REPL, never sent as typed):

- `cd <dir>`: runs `cd -- '<dir>' && pwd`. The prompt moves when every host
  succeeds and they agree.
- `timeout <duration>`, `clear`, `hosts`, `history`, `help`.
- Nothing else is intercepted: interactive and full-screen programs are
  sent as typed and run until they exit, the timeout or Ctrl+C.
- Keystrokes are not forwarded to running commands in this version.

### Rendering results

One block per command in the transcript, the same for every mode:

```
alice@[12 hosts]:/etc $ systemctl status nginx --no-pager | head -3
  ✓ 10  ✗ 2  · 0.4–1.1 s
  ── web-01, web-02, web-03 … (10) ──  exit 0
  ● nginx.service - A high performance web server
  ── db-01, db-02 (2) ──  exit 4
  Unit nginx.service could not be found.
```

- The **raw output is rendered by a terminal screen emulator in Rust**:
  the `vt100` crate (WASM-friendly) replays the bytes into a screen grid of
  the PTY's size plus scrollback (colours, cursor moves, clears), drawn as
  styled HTML. Full-screen output shows as the terminal would have (a `top`
  stopped at the timeout shows its last screen). No xterm.js.
- **Hosts with identical bytes and exit status are folded** together (like
  `clush -b`), with the host names expandable. A *per host* toggle unfolds
  them, and output streams in live.
- Regent / Ansible blocks fold on the per-host verdict and changes, with the
  live steps on demand.
- The header shows the counts, duration range, pending hosts, ⚠ truncated,
  and *host busy* (Regent/Ansible lock yield).

### History

- **Host page:** a **REPL** tab: time, user, mode, input, exit / verdict,
  output (rendered by the same emulator).
- **Activity → REPL sessions** (`/repl`): sessions by user and time, each
  replaying its transcript read-only.
- REPL jobs appear on neither the Jobs page nor the map's activity column.

## Limits

- No persistent shell: `export`, `source`, aliases and background jobs do
  not carry over between lines (user's answer); only `cd` does.
- No stdin forwarding in this version, so programs waiting for input end at
  the timeout or Ctrl+C.
- Latency: a broker hop plus an SSH connection per command and host (no
  facts, no lock for raw). Keeping runners' connections warm per session is
  a possible later step.
- Raw commands may run during a regular Apply (no lock, user's answer). That
  is the same as an admin logged in on the host.

## Order of work

1. regent-sdk (checkout, user's review and publication): `hosts::raw`
   (`run_raw`, `RawResult` + proto), then `EngineState::AnsibleModule`.
2. regencylib: `repl` block, `RawTask`, `ReplOutput`, envelope fields, keys,
   REPL queue topology, views, Cedar actions and templates, settings.
3. api: `ReplRun`, `ListReplSessions`, `ListReplHistory`, `GetReplOutput`,
   `WatchLive` / `WatchJobs` changes.
4. scheduler, runner (REPL consumer, `run_raw`, short lock wait for engine
   modes), recorder (docs, attachment, views).
5. frontend: frozen map, panel, terminal + `vte` renderer, folded
   transcript, host tab, sessions page.
6. Tests: unit (quoting, built-ins, folding, ANSI rendering, keys),
   integration (raw bytes end to end including invalid UTF-8 and ANSI, no
   lock taken during an Apply, REPL queue separate, Cedar, expiry), then
   the lab.

## Implementation notes (2026-12-05, where the code differs)

- SDK: the module call is `EngineState::AnsibleModule(AnsibleModuleCall)`,
  not `AnsibleState::Module` (see above). Both additions ship in regent-sdk
  **0.29.0** (published 2026-12-04); regency pins `=0.29.0`.
- No `include_repl` flag on `WatchJobs`: a REPL job only matches a filter
  naming it (its job id, or its session as origin), never a host selection.
  The same rule applies to `WatchLive` by host and `ListReports`.
- `WatchLive` gained a `session_id` target (one stream for a whole session,
  checked per entry against the host's read rights) instead of one stream
  per job.
- Raw output on `regency.live`: `ReplOutputBatch` (field 15, so it starts
  with byte `0x7A`); readers that only know SDK batches decode an empty
  `ReportLiveRequest`.
- A raw command delivered again (`redelivered`) is never run: it is
  reported as not run, since it may have run already.
- `ReplInfo` carries the command's `timeout_sec`; Regent / Ansible REPL
  commands are cancelled at that limit (their report reads *cancelled*).
- The browser keeps up to 512 KiB of live output per host and command; the
  host page's REPL history fetches what was stored (`GetReplOutput`).
- A `cd` the hosts disagree on leaves the prompt where it was, marked
  `(?)` with the reason on hover.
- Recorder: raw reports store `raw_result.pb` (the SDK `RawResult`) and
  `output.bin`; REPL reports never touch the host document.
- Targets have a **Builder / Code** toggle (the selector as text), like the
  Assignments form.
- **A refused terminal** (user's decision, 2026-12-05): a host may refuse
  the pseudo-terminal (an SSH key with `no-pty`, as the lab bench had). The
  command then runs anyway, without one, as `ssh -t` does, and says so:
  regent-sdk **0.30.0** (checkout, for the user's review and publication)
  adds `RawResult::terminal_refused` (SSH only: SSHOQ servers do not answer
  the request) and makes `Transport::run_raw` return a `RawEnd`. Regency's
  side (the flag on the report and in the transcript) waits for that
  release. The lab bench's runner key no longer has `no-pty`
  (the lab).
- **Results layout** (user's decision, 2026-12-05, replacing the folded
  transcript): the right panel holds 1. Targets, 2. Mode, 3. Action (the
  builder of the chosen mode; built-in answers under the terminal's prompt).
  The results live in a **bottom panel**, below the map and the right panel
  (resizable, height remembered): tabs, **Grouped** by default (one tab per
  set of hosts that answered the same to every command of the session, like
  `clush -b`) or **Per host**; a tab lists its commands' outcomes, newest
  first. The tab's hosts are lit on the frozen map; the host looked at (a
  one-host tab, or a host chip clicked in a group tab) is ringed on the map
  and summed up in one line on top of the tab (engine, state, agent,
  assignments, labels, last report). Hovering a host on the map in REPL mode
  shows its own outcomes in this session only.
- **Selector field** (user's decision, 2026-12-05): in the REPL targets and
  the assignment form, the label selector is one text field with
  autocompletion, like Grafana's Loki label filter (no Builder / Code
  switch): keys at the start of a matcher, operators after a known key,
  the key's values (substring match) in a value, each with its host count;
  accepting fills in braces and quotes (`frontend/src/selectorinput.rs`).
  The Hosts page keeps its chip builder.
- **Follow-ups (user, 2026-12-05):** no host-count confirmation at all
  (setting `repl_confirm_hosts` removed); the results panel floats over the
  map's bottom (resizing it never resizes the map nor changes its zoom);
  its Grouped / Per host choice is replaced by its own label filters and a
  live outcome bar (counts of the filtered hosts by latest outcome, "X of
  Y done"; a click on a part keeps only those hosts, again: all); tabs are
  always grouped by identical outcomes. The REPL right panel follows the
  width its splitter knows (no hidden resize area inside it).
- **Label filters everywhere** (REPL targets and results, assignment form,
  Hosts page): key-value pairs as chips like Grafana's stream selector, no
  braces shown; a pair becomes a chip once set (a value picked, or Enter;
  unquoted values accepted; a pasted selector splits into chips), click to
  edit, × to remove, Backspace takes the last one back; errors only for a
  pair the user validated. No chips = no host (REPL) or every host
  (assignment). The former chip builder (`labelpicker::SelectorBuilder`)
  is gone.
- Label statistics in the results (user, 2026-12-05): per outcome group (or
  the bar part chosen), the label pairs of its hosts, most frequent first,
  as bars with counts (`repl::label_stats`); `host` and pairs common to
  every host of the action left out; a click adds the pair to the results'
  filter. Purpose: see at once where an action worked or not (a region cut
  off = its failed hosts share `region`).
- **Gathering identical output is an option** (user, 2026-12-27), matching
  `clush -b`: v0.25.0 shows the results per host only; *Gather identical
  output* (off by default, kept per browser) turns the preview tab into a
  digest per command (`repl::gather`): shown once every host is done, grouped
  by output and exit status, by exit status then largest group first, host
  names folded (`nodeset.rs`), hosts without output left out, non-zero
  statuses listed at the end.
