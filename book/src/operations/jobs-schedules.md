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

A **runbook** can also be run on its own: *Runbooks* page, **Run…**
(hosts by id or labels, its inputs, a reason), `regencyctl run apply
--runbook <name> --input key=value`, or `RunNow` with `runbook`. It is an
Apply (exclusive host lock, change freeze, paused hosts, approvals as for
any Apply) and needs the `runbook.run` permission besides the Apply rights
(`apply.unattended`, or `apply.request` for an approval). Its jobs are
history only (never a host's colour); find them in **Jobs** with
`runbook:<name>`. Runbooks are created and edited on the *Runbooks* page
(scripts in a code editor, pasted or uploaded; permission `runbook.edit`
on their source) or in a Git source's `runbooks/`.

An Apply of an assignment, or an Apply schedule, can also go **in
waves**: a few hosts first, then more, stopping by itself on failures
([Apply in waves](waves.md)).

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

### On each change

A schedule's recurrence can also be **on each change** (like Argo CD's
auto-sync): it runs once each time its assignment's revision changes, that
is, a new commit of its desired states or Ansible content, or an edit of
the assignment or its states in regency. A commit that leaves the
assignment unchanged runs nothing.

- The scheduler waits until the revision has not changed for
  `[scheduler] on_change_settle_sec` (30 s by default), since a sync
  writes its documents one by one.
- Each revision runs once (task keys `chg:{schedule}:{revision}:{host}`).
  A restarted or new scheduler finds the jobs of a revision already run in
  the jobs databases and does not run it again.
- Its tasks do not expire: a revision that runs late is followed by the
  next one anyway.
- Creating such a schedule runs the current revision at once.

## Reading reports

A job's report tells you:

| State | Meaning |
|---|---|
| compliant | Assess: nothing to change |
| not compliant | Assess: the listed remediations are needed |
| remediated | Apply: remediations applied and verified |
| failed | Apply: some remediation failed (see its changes) |
| cancelled | stopped by a cancellation; the changes made so far are listed |
| error | the task could not run: connection, host busy, refused by a security level, inline credentials… |

The full report (every attribute, remediation, change and action) is on the host
page, under **History → Details**.

## The Jobs page

**Activity → Jobs** lists the jobs of the last 24 hours, live. On a busy
fleet it holds only the newest ones and says so (*newest jobs only*). Its
search box filters what is listed, and also reads every job of the hosts
whose id holds the first word you type, however old within the 24 hours:
type a host id (or part of it) to see all of that host's jobs.
`regencyctl get jobs` warns likewise, and lists all the jobs of the hosts
selected with `-l '{host="…"}'`.
