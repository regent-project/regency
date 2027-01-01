# Apply in waves

By default an Apply runs on every selected host at once. **In waves**
(like Ansible's `serial` with `max_fail_percentage`), it runs on a few
hosts first, then on more, and stops by itself when a wave fails on more
hosts than you allow. Waves are optional: you choose them for a run (the
*Apply* dialog of an assignment on the map) or for an Apply schedule
(*Schedules* page). Assess never goes in waves.

## The plan

| Field | Meaning | Default |
|---|---|---|
| Wave sizes | Hosts per wave, as counts or percentages of all the hosts: `1, 10%, 50%`. The last size repeats until every host is done. | — |
| Failures allowed per wave | A count or a percentage of the wave: `0`, `2`, `10%`. A wave with more failed hosts stops the rollout ([source][stop]). | `0` |
| Pause between waves | None, a duration (`10m`), or `manual`: wait until someone presses *Continue*. | none |
| First | A label selector of the hosts going first (canaries), e.g. `{canary="true"}`. Then the others, by host id. | — |
| Still non-compliant is not a failure | By default, a host still non-compliant after its Apply counts as failed. | off |
| Wave timeout | Hosts of a wave not finished after this count as failed. | 1 h |

A host **fails** when its job failed, expired or was dead-lettered, when
its report is an error or a failed remediation, when it is still
non-compliant after the Apply (unless you said otherwise), or when it did
not finish within the wave timeout. Hosts whose Apply was skipped (paused
hosts, cancelled jobs) count as skipped, not failed ([source][outcome]).

In a Git source, a schedule takes the plan under `Waves`:

```yaml
Assignment: web
Mode: Apply
Every: 1d
Waves:
  Sizes: [1, "10%", "50%"]
  MaxFailures: "10%"
  Pause: 10m          # or Manual
  First: '{canary="true"}'
  NonCompliantIsFailure: false
  WaveTimeout: 1800
```

## How it runs

- The **hosts are fixed when the rollout starts**, in rollout order. Before
  each wave they are checked again: a host no longer selected, or on
  which the author may no longer Apply, is skipped (with the reason)
  ([source][eligible]).
- One scheduler drives each rollout (the leader of its shard): if it stops,
  another one takes over and carries on where the rollout is.
- **A change freeze holds the next wave** of a run (unless its author has
  `freeze.bypass`); rollouts of schedules keep going, like schedules do.
- A schedule's next fire time is **skipped while its previous rollout is
  still going** (recorded as a stopped rollout saying so).

## Following and controlling a rollout

*Activity → Rollouts* lists them: plan, waves done out of planned, the
counts of the wave in progress, state (`running`, `paused` until a time,
`waiting` for Continue or for the end of a freeze, `stopped` with why,
`completed`) and buttons:

| Button | Does | Who |
|---|---|---|
| Stop | No new wave; the wave in progress finishes. | its author, or whoever may `cancel` on its hosts |
| Stop and cancel | Stop, and cancel the jobs of the wave in progress. | same |
| Continue | Start the next wave now (ends a pause, answers `manual`). | `apply.unattended` on the hosts left |
| Resume | Restart a stopped rollout, accepting the failures so far. Failed hosts are not retried. | same |

The [notifier](teamwork.md) can tell you when a rollout **stops**, **waits
for Continue** or **completes** (events `rollout_stopped`,
`rollout_waiting`, `rollout_completed`).

API: `RunNowRequest.waves`, `Schedule.waves`, `ListRollouts`, `GetRollout`,
`ControlRollout`; `Accepted.rollout_id` is set when a run starts a rollout.
Rollouts are `rollout:{id}` documents of the monthly jobs databases (same
retention).

[stop]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/rollout.rs#L774-L789
[outcome]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/rollout.rs#L669-L732
[eligible]: https://github.com/regent-project/regency/blob/v0.29.0/scheduler/src/rollouts.rs#L545-L604
