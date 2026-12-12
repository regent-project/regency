# regency: Apply in waves (D59)

2026-12-12 · **proposal, for the user's approval** · builds on D3, D4, D7,
D8, D10, D12, D16, D30, D38, D44, D45, D47; drain hooks wait for D46 and D58

User's answers (2026-12-11, D59):

- **Wave mode is optional, never the default.** Today's behaviour (every
  task of a run queued at once) stays the default. Wave mode is chosen per
  run (`RunNow`, the run dialogs) and per schedule.
- **Wave mode** applies the hosts in successive batches (e.g. 1, 5, `25%`,
  the rest), like Ansible's `serial` + `max_fail_percentage`. The rollout
  stops by itself when a wave's failures exceed the threshold. An optional
  pause can separate the waves.

This document proposes the parts D59 left open. Each choice to approve is
marked **Proposed**, and section 9 lists them all.

## 1. Words

- **Rollout:** a run or a schedule's fire time in wave mode. Its id is the
  command id (runs) or `rec:{schedule}:{rev}:{slot}` (schedules, D3/D16).
- **Wave:** one batch of hosts. A host is in exactly one wave. All of its
  tasks (one per assignment, D30) run in that wave.
- **Wave plan:** sizes, failure threshold, pause, failure rule (section 2).

## 2. The wave plan

```yaml
Waves:
  Sizes: [1, 5, 25%]        # the last size repeats until every host is done
  MaxFailures: 0            # per wave: a count or a percentage of the wave
  Pause: 10m                # between waves: none (default), a duration, or Manual
  NonCompliantIsFailure: true
  WaveTimeout: 1h
  First: '{canary="true"}'  # optional: these hosts come first
```

- **Sizes** follow Ansible's `serial` list: a count or a percentage of the
  rollout's hosts. Percentages are rounded down, with a minimum of 1. **The
  last size repeats**, so `[1, 5, 25%]` means 1, 5, then 25 % at a time,
  and `[1, 100%]` means one canary, then the rest. In text fields the plan
  is written `1, 5, 25%`.
- **MaxFailures** follows `max_fail_percentage`: the rollout stops when a
  wave has **more** failed hosts than this. It is a count or a percentage
  of that wave's hosts. **Proposed default: 0** (any failure stops it).
- **Pause:** `Manual` waits for someone to press *Continue*, like Argo
  Rollouts' `pause: {}`. A duration counts from the end of the previous
  wave.
- **WaveTimeout:** a wave whose jobs are not all finished after this long
  counts its unfinished hosts as failed (a lost task cannot hold a rollout
  forever). **Proposed default: 1 h.**
- **Host order: Proposed** = the hosts matching `First` (if set), then the
  others, each part sorted by host id. Ansible uses inventory order;
  regency has no inventory order, and sorting by id keeps the order stable
  and readable.

The plan is a regencylib type (`rollout::WavePlan`) shared by api,
scheduler, recorder and the frontend. Its serde form is also the YAML
above (sourcesync schedules, D50).

## 3. What counts as a failure (open in D59)

A host's outcome in its wave comes from its job docs (D7/D8), one per
assignment. **A host fails if any of its jobs fails.**

| Job | Outcome |
|---|---|
| `COMPLETED`, `Compliant` or `Remediated` | ok |
| `COMPLETED`, `Failed`, or a task error (`HostBusy`, unreachable, engine unavailable…) | **failed** |
| `COMPLETED`, still `NonCompliant` after Apply | **failed** when `NonCompliantIsFailure` (**Proposed: true by default**) |
| `EXPIRED`, `FAILED` (dead-lettered) | **failed** |
| `CANCELLED` because the host is paused (D45) | skipped |
| `CANCELLED` by a user | skipped |
| not finished at `WaveTimeout` | **failed** |

Why still non-compliant after Apply counts as a failure by default: an
Apply that leaves the host non-compliant did not do its job. With
Ansible-style "failed" alone, an Apply that changes nothing would let the
rollout reach every host. The setting can turn this off for states known
to stay partly non-compliant.

Skipped hosts count neither as ok nor as failed. A cancelled job is a
decision someone already took; to stop the rollout, they press *Stop*.

## 4. Who drives a rollout (open in D59)

**Proposed:** the scheduler that owns `bucket(shard_key)` in D3's shard
ownership drives the rollout. `shard_key` is the command id for runs and
the schedule id for schedules, so a schedule's rollouts stay with the
schedule's leader. Nothing else is new: no extra lock and no new service.

**The rollout's state is a document, and the driver keeps none of it in
memory only:**

- `rollout:{id}` docs live in the monthly jobs database (`regency_jobs_YYYYMM`,
  month of `created_at`, D8). They sit next to their jobs and follow the
  same retention.
- recorder stays the only writer (D8). The driving scheduler publishes
  **`RolloutEvent`s on `regency.lifecycle`** (routing key `rollout`); it
  already has the publish right there (D7). This needs no new RabbitMQ
  right. Giving the scheduler publish on `regency.commands` would let it
  send any command kind (rights are per exchange, D4).
- The doc holds the plan, the **ordered host list fixed at the start**,
  the hosts of each wave as it starts, each wave's start/end and counts,
  the state, and the user's actions. recorder merges events
  **forward-only**, like job docs (D7): the wave index only grows, the
  first host list recorded wins, and a terminal state is kept.
- **Handover = re-read:** a new shard owner reads the active rollouts of
  its shards and continues from the doc. Two drivers at once (D3's brief
  double leader) publish the same wave with the same task keys
  (`run:{command}:{host}:{assignment}`, `rec:…`). Duplicates are dropped
  at recording (D4/D8); at worst one Apply runs twice, and the second only
  finds the host compliant.

**Reading jobs:** the scheduler gains read access to the jobs databases
(current and previous month). It follows `rollout:` docs through
`_changes` with a `_selector` on `type`, so job docs do not flood its
feed. For each active rollout it reads the current wave's job docs through
the `by_origin` view every 5 s. Active rollouts are few, so this costs
little.

The progress computation is one pure function in regencylib,
`rollout::progress(doc, jobs, now) -> Progress`: the next wave, whether the
current one is over, its counts, and whether to stop, pause or go on.
api uses the same function to show a rollout, so the UI and the driver
never disagree.

### Lifecycle of a rollout

```
started → wave 1 running → (pause | waiting for Continue) → wave 2 running → … → completed
                       ↘ stopped (failures over threshold | user | not authorized)
```

- **States:** `RUNNING`, `PAUSED` (timed pause), `WAITING` (manual pause,
  or held by a change freeze), `STOPPED` (with the reason), `COMPLETED`.
  A stopped rollout can be **resumed** (section 6). That is the one way
  back from a terminal-looking state, so `STOPPED` is not terminal in the
  merge; `COMPLETED` is.
- **Starting a run rollout:** `RunNow` with a plan publishes the `run`
  command as today, plus the plan (`RunCommand.waves`). The scheduler
  replica that receives it (any replica, D10) resolves the hosts, publishes
  `RolloutEvent::Started` and acks. A retried command has the same id: the
  first `Started` wins. The owner sees the doc in its feed and starts
  wave 1.
- **A schedule's fire time:** the schedule's leader publishes `Started`
  for `rec:{schedule}:{rev}:{slot}` and drives it. If the previous rollout
  of that schedule is still active, the new slot is **skipped and
  recorded** (`STOPPED`, "previous rollout still running"). This matches
  D3: never two overlapping or late fire times.
- **Each wave:** right before publishing it, the driver re-checks every
  host of the wave:
  - a host no longer selected, newly conflicting (D11/D29) or of another
    engine (D33) is skipped (recorded with its reason);
  - a paused host (D45) is skipped by the existing D45 path;
  - hosts added to the selection after the start are **not** added. As in
    Ansible, the host list is fixed when the play starts. The next run
    picks them up.
- Wave tasks get **no TTL** (like runs today). Recurring tasks lose their
  slot TTL in wave mode, since a rollout can outlast its slot. The overlap
  rule above prevents late fire times instead.

## 5. Rights, approvals, freezes

- **Starting:** the same as a run without waves (D47): `apply.unattended`
  on every host, or `apply.request` turns the whole rollout (plan
  included) into one approval request. When it is approved, the rollout
  starts.
- **Each wave re-checks the author** (like schedules, D12): if the author
  may no longer `apply.unattended` on that wave's hosts, the rollout stops
  ("not authorized: …"). This applies to the requester of an approved
  rollout too.
- **Change freeze (D38) — Proposed:** a run rollout **does not start a new
  wave during a freeze**. It goes to `WAITING` ("change freeze") and
  continues by itself when the freeze ends, unless its author has
  `freeze.bypass` (D47). Waves already running finish. Schedule rollouts
  keep going, as D38 says for schedules.
- **Controls** (section 6), checked by api:
  - *Stop*: the author, or anyone with `cancel` on the rollout's hosts.
  - *Continue* and *Resume*: `apply.unattended` on the next wave's hosts,
    because they start new Applies.
  - Every control is audited (D44) with its ticket.

## 6. Controls

New command **`rollout.control { rollout_id, action }`**, applied by
recorder to the doc (a command like the others, D10; routed by a new
`rollout.*` binding):

- **Stop:** no further wave starts. *Stop and cancel* also cancels the
  current wave's jobs that are still queued or running, through the
  existing D7 cancel path (api, `regency.control`).
- **Continue:** ends a manual pause or skips the rest of a timed pause.
- **Resume:** restarts a stopped rollout at the next wave. The failures
  that stopped it are accepted: the doc records `accepted_through: n`.
  Failed hosts are **not** retried; a new run on them does that.

## 7. API and UI

- **Proto (additive):**
  - `RunNowRequest.waves = 10` (`WavePlan`), `Schedule.waves`;
  - `WavePlan { repeated WaveSize sizes; WaveSize max_failures;
    oneof pause { uint64 pause_sec; bool manual }; bool
    non_compliant_is_failure; uint64 wave_timeout_sec; string first }`;
  - RPCs `ListRollouts` (by state / origin, newest first), `WatchRollout`
    (snapshot + updates, as `WatchJobs`) and `ControlRollout`;
  - `Accepted.rollout_id`.
- **Run dialogs** (map assignment card Apply, host selection, Schedules
  form): an *In waves* switch, off by default. Under it: sizes
  (`1, 5, 25%`), max failures, pause (none / duration / manual), *Canaries
  first* (label filter, `selectorinput`). A preview line shows the waves
  for the current selection: "4 waves: 1, 5, 25, 21 hosts".
- **Rollout panel** (right panel of the map, the run's page, `/rollouts/{id}`):
  one row per wave with its hosts' outcome bar (ok / failed / skipped /
  running / waiting), the state and reason, a countdown for timed pauses,
  and the buttons *Continue*, *Stop*, *Stop and cancel*, *Resume*. On the
  map, the current wave's hosts are ringed and the next wave's are marked.
- **Activity (D38):** rollouts appear like runs, and their controls like
  other commands.
- **Notifier (D38):** new events `rollout_stopped` (warning),
  `rollout_waiting` (info: a manual pause or a freeze needs someone) and
  `rollout_completed` (info).
- **regencyctl (D42):** `regencyctl rollout list|show|continue|stop|resume`,
  to add to `design/regencyctl.md`.

## 8. Assess and drain hooks (open in D59)

- **Assess in waves — Proposed: no.** Assess is read-only, shares the
  host lock and changes nothing, so nothing is gained by rolling it out
  slowly. Load is already capped by the runners' concurrency. api refuses a
  plan on an Assess run or schedule (`INVALID_ARGUMENT`). This can be added
  later without breaking anything.
- **Drain hooks — Proposed: not in this design.** They need D46 (actions)
  for the hook itself and D58 (workload-manager labels) to wait on the
  node's state. A shape to decide later, once both exist:

  ```yaml
  Waves:
    Sizes: [1, 10%]
    Drain:
      Before: drain-node          # an action (D46) run on the host first
      WaitFor: '{slurm_state="drain"}'
      WaitTimeout: 6h
      After: resume-node          # an action run after the host's Apply
  ```

  The driver would run `Before`, wait until the host's labels match
  `WaitFor`, apply, then run `After`. Until then, users drain hosts with
  their usual tools and pause them in regency (D45).

## 9. To approve

1. Plan fields and defaults: last size repeats, `MaxFailures` 0 (count or
   % of the wave), `Pause` none / duration / `Manual`, `WaveTimeout` 1 h,
   host order `First` then host id.
2. Failures: failed jobs, dead-lettered jobs, unfinished at timeout, and
   **non-compliant after Apply by default** (`NonCompliantIsFailure`).
   Paused or cancelled hosts are skipped.
3. Driver: the scheduler owning the rollout's shard. State in `rollout:`
   docs in the jobs databases, written by recorder from `RolloutEvent`s on
   `regency.lifecycle`. The scheduler gains read on the jobs databases.
4. Host list fixed at the start; hosts are re-checked before each wave.
5. A schedule's new slot is skipped while its previous rollout is active.
6. Controls Stop / Stop and cancel / Continue / Resume (no retry of failed
   hosts). Rights: Stop = author or `cancel`; Continue and Resume =
   `apply.unattended`.
7. Run rollouts wait during a change freeze (unless `freeze.bypass`);
   schedule rollouts keep going.
8. No waves for Assess. Drain hooks left for after D46 and D58.

## 10. Order of work (once approved)

1. regencylib: `rollout` module (`WavePlan` with text form, `RolloutDoc`
   and merge, `RolloutEvent`, `progress`, `classify`) with unit tests;
   `RunCommand.waves`, `Schedule.waves`, `rollout.control`; jobs DB
   readers += scheduler; a `rollouts` view.
2. recorder: `RolloutEvent` on the lifecycle queue, `rollout.control`
   (binding `rollout.*`).
3. scheduler: `Started` from `run` commands, rollout driver per owned
   shard, schedule overlap rule, freeze hold.
4. api: `RunNow` / `UpsertSchedule` plans and checks, `ListRollouts`,
   `WatchRollout`, `ControlRollout`, audit.
5. notifier events; frontend (dialogs, rollout panel, map marks); book
   page `operations/waves.md`; CHANGELOG.
6. Integration tests (scheduler + recorder + api) and a lab rollout on
   `dev/run_managed`.

**Upgrading:** recorder must be upgraded before the scheduler. An older
recorder dead-letters `rollout` lifecycle messages (it binds `#` on
`regency.lifecycle` but cannot decode them). `regencyctl init` must add
the scheduler to the jobs databases' readers. Runs and schedules without a
plan are unchanged.
