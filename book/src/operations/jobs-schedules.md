# Running jobs and schedules

## Run now

From the map (an assignment's card, or its row on a group's card), an
assignment's row in **Assignments**, or a host's page: **Assess** or
**Apply**. An assignment runs its own desired state on its hosts, and
nothing else; a host runs each of its assignments, one job each
([Assignments](assignments.md)). Hosts without an assignment, or with
conflicting assignments, are skipped.
Over the API, `RunNow` takes a host selector, so one command can target a
whole assignment, a label selector (`{env="prod", role=~"web|api"}`) or
every `env=prod` host; with `ad_hoc_yaml` it runs a
hand-written attribute once instead (history only). Each host gets one job
per assignment run (one for a hand-written attribute); follow them
in **Jobs** (live, last 24 hours), where queued and running jobs can be
**cancelled**.

## Schedules

A schedule runs an assignment on its hosts at a given interval or cron time (that assignment's
desired state only):

| Field | Example |
|---|---|
| schedule | every 900 seconds, or cron `0 3 * * *` in `Europe/Paris` |
| assignment | `infra/web` |
| mode | Assess or Apply |
| pool | optional override of the hosts' runner pool |

Schedules are managed on the **Schedules** page (Activity), or through the API
(`UpsertSchedule`, `DeleteSchedule`, `ListSchedules`).

Rules worth knowing:

- Firings are aligned to the clock (`every 15 min` fires at :00, :15, :30,
  :45) and **missed firings are not replayed**: after an outage, only the
  current slot runs.
- A recurring task that cannot start before the next firing expires
  (`EXPIRED`) instead of piling up.
- The assignment's hosts and its desired state are resolved at each
  firing (latest revisions), and the order's **author is re-checked** against the current
  policies: if they may no longer run it, the firing is skipped and recorded.
- Editing a schedule changes its revision; jobs of the new revision get new
  keys.

## Reading reports

A job's report tells you:

| State | Meaning |
|---|---|
| compliant | Assess: nothing to change |
| not compliant | Assess: the listed remediations are needed |
| remediated | Apply: remediations applied and verified |
| failed | Apply: some remediation failed (see the actions) |
| cancelled | stopped by a cancellation; the actions done so far are listed |
| error | the task could not run: connection, host busy, refused by a security level, inline credentials… |

The full report (every attribute, remediation and action) is on the host
page, under **History → Details**.
