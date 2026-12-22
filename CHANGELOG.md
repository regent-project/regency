# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.19.0

**Runbook triggers** (D65): besides an attribute's remediation and runs by
hand, a runbook can now run **on a schedule** and **when monitoring
alerts** (incoming webhooks from Alertmanager, Grafana or any tool posting
JSON).

- **Runbook schedules:** on the Schedules page, *Job* → *Runbook*: a
  runbook, its inputs, and its hosts (an assignment's, or a label
  selection). It is an Apply like any runbook run (`runbook.run` and
  `apply.unattended` checked when saved and at each firing; paused hosts,
  change freeze). Git sources: `Runbook:` and `Selector:` in
  `schedules/*.yaml`.
- **Webhooks:** the Runbooks page's new *Webhooks* tab (or `regencyctl
  hook create|rotate|delete`), permission `hook.manage` (admins). Monitoring
  posts to `POST /hooks/v1/<id>` with a bearer token (shown once); each
  firing alert's host, if it is in the webhook's label selection, gets one
  runbook run per cooldown window, made as the person who saved the
  webhook (their rights checked at every call; an approval request when
  they only have `apply.request`).
- **Notification rules** can limit *Host remediated* to some attributes.
- Hosts whose last Apply left an attribute aside because its runbook
  needs a runner are marked on the map (a red **R**) and listed in *Needs
  attention*.
- The desired-state explorer shows `RestartOn`, `ReloadOn` and `Liveness`.

Upgrading: rolling, no data change. recorder binds `hook.*` on its
commands queue (an added binding, declared at its start).

## scheduler

- Runbook schedules: hosts from an assignment or a label selector, the
  runbook and its inputs resolved at each firing (a firing whose runbook is
  gone or whose inputs no longer fit is skipped and logged), the author
  re-checked for `runbook.run`.

## runner

No change.

## recorder

- `hook.upsert`, `hook.delete`, `hook.called` (webhooks in
  `regency_schedules`, their call counts kept across edits); runbook
  schedules checked (`selector` / `runbook`).
- Job notes list the attributes an Apply remediated.

## api

- `Schedule.label_selector` (15) and `Schedule.runbook` (16).
- `ListHooks`, `UpsertHook` (returns the token when one is made),
  `DeleteHook`; `POST /hooks/v1/{id}` (Alertmanager / Grafana or generic
  JSON; answers 202 / 401 / 404 / 429; one call = one run per host and
  window, audited with ticket `hook:<id>`). Cedar action `hook.manage`.
- `Subscription.attributes` (13); `StateNotes.remediated` (5).

## agent-gateway

No change.

## sourcesync

- `schedules/*.yaml`: `Runbook: { Name, Inputs }` and `Selector:` (instead
  of `Assignment:`); `Mode` defaults to Apply for a runbook.

## notifier

- *Host remediated* rules filtered by attribute names.

## regencyctl

- `hook create|rotate|delete`, `get hooks`; `get schedules` shows runbook
  schedules and label selections.

## frontend

- Schedules: *Runbook* jobs (runbook, typed inputs, assignment or labels).
- Runbooks: *Webhooks* tab (form, token shown once with an Alertmanager
  receiver snippet, rotate, delete); each runbook's schedules.
- Notification rules: attribute filter for *Host remediated*.
- Map badge and *Needs attention* reason *Needs a runner*; explorer notes
  for `RestartOn` / `ReloadOn` / `Liveness`.

## all-in-one

No change beyond the components above.
