# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.27.0

The same way of doing things on every page of the web client: lists, forms,
buttons and wording. A red number now leads to its cause.

**Before upgrading**, if a Git source reads regency's `packs/` folder or a
script uses the CSV of the compliance report, read the two notes below.

**Catalog.** The ready-made desired states (Linux base, ANSSI-BP-028 and
others) are in the [catalog](https://github.com/regent-project/catalog)
repository, no longer in regency's `packs/` folder. A Git source reading
`packs/ops` or `packs/anssi` must be changed to
`https://github.com/regent-project/catalog.git`, path `operations/linux-base`
or `security/anssi-bp-028`. Assignments must follow the new state names:
`sshd` is now `sshd-hardening`, `sshd-no-root-login` and `sshd-keys-only`;
`sysctl` is now `sysctl-network` and `sysctl-kernel`. A few rules were renamed
too: an exception matching no rule any more is flagged on the host's page.

**Compliance report.** In the CSV, the exceptions of an assignment have the
kind `rule` instead of `waiver`. The downloaded files are named
`regency-compliance-…` instead of `regency-evidence-…`. The permission is
still `evidence.export`.

## scheduler

No change.

## runner

No change.

## recorder

- Keeps, for each webhook, why its alerts were ignored.

## api

- `GetComplianceHistory` lists the failures of one day (`failing_on`).
- `ListHooks` says why alerts were ignored (`ignored_by`): count, latest hosts
  and latest error per reason. An authenticated webhook call that is not
  understood, or whose account may no longer run it, now counts as ignored.
- `ListSchedules` gives the next run (`next_fire`), cron schedules included.

## agent-gateway

No change.

## sourcesync

No change.

## notifier

No change.

## regencyctl

No change.

## frontend

**Finding what is wrong**

- **Why?** next to a compliance strip (assignments and hosts), or a click on
  one of its days, lists what ended that day not compliant: the hosts, the
  attributes that failed and the job's log.
- The Assignments page shows how many hosts comply with each assignment, and
  **Why?** lists those that do not. On Jobs, *Went wrong* keeps the jobs that
  failed or found a host not compliant; the red counts of Schedules, Rollouts
  and Activity open their failed jobs.
- Webhooks: **Why?** next to the ignored alerts gives the reasons and the
  latest hosts.

**Forms**

- Forms are numbered steps, and the large ones have one layout: the general
  part on top, then what you edit next to what it acts on (matching hosts,
  or what uses it). It applies to assignments, desired states, runbooks and
  their runs, schedules, webhooks, notification rules and the host page.
- Fields rarely filled in are under **More options**, whose title says what is
  set there.
- Hosts, assignments and runner pools are picked from lists instead of typed.
  Groups, e-mail addresses and remediated attributes are chips with
  suggestions. The automation engine is chosen from the same list everywhere.
- An assignment's desired states are a numbered list reordered by drag and
  drop; its last row searches the catalog as you type. Runbook actions, table
  columns, the sidebar and the map's label keys are reordered the same way.
- *New host* and the map's dialogs ask before discarding what you typed, like
  every other form.
- A schedule defined in Git opens in the same form, read-only.
- Durations are written `15m` or `1h30m` everywhere: also for how often a
  source is read and for the sign-in lockout.

**Lists**

- Every list has a search, the same buttons in the same order, and a sentence
  when it is empty. Hosts have their buttons on each row too.
- Accounts, schedules, webhooks and notification rules have the same *State*
  column and an Enable / Disable button.
- A host is deleted the same way from the list and from its page: **Delete**
  removes its definitions, jobs and reports. **Remove definition** removes one
  definition and keeps the history. A host defined in Git is removed there
  first.
- Schedules show the next run of cron expressions too. Dates in lists are
  relative, with the full date on hover.

**Names**

- The rules an assignment leaves out (*waivers*) are now called **Exceptions**.
- *Administration → Evidence* is now **Compliance report**.
- *Add host* is now **New host**.
- Fewer titles and hints; links to the documentation next to the less obvious
  settings. The map's legend is folded until you open it.

**Fixes**

- *New host* shows what is wrong in its own window.
- The id of an existing source can no longer be edited: saving created a second
  source.
- Editing an assignment no longer clears a comment being written.
- Schedules: the buttons of a row no longer leave the page on a laptop.

## all-in-one

No change.
