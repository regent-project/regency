# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.18.0

**Runbooks** (regent-sdk 0.34.0, D63, D64): desired states hold attributes
only, each one assessable; what has no built-in fix is remediated by a
**runbook** it names (`Remediate: !Runbook { Name, Inputs }`), then checked
again. Runbooks are catalog items (the new *Runbooks* page with a code
editor, or a Git source's `runbooks/`), named uniquely across the fleet,
and can be run on their own on selected hosts. An attribute whose
remediation failed 3 times in a row is left alone (*limit reached*) until
someone resets its count on the host page.

**Clean break.** regent-sdk 0.33.0 removed D46's actions and `Exec`:
desired states with `Action:` steps, `OnChange`, `RunOnAssess`,
`IgnoreErrors` or `!Exec` no longer load (Git sources report them as
errors, the catalog's stored ones are unreadable). Rewrite them:

- a reload or restart after a change → `ReloadOn` / `RestartOn` on the
  `Service` attribute;
- a guarded command (`Exec` with `Unless` / `Creates`) → a check
  (`CommandCheck`, `HttpCheck`, `TcpCheck`, `ProbeCheck`) remediated by a
  runbook;
- an unconditional command → a runbook, run on demand.

Upgrading: every service at once (the task format changed: a runner
refuses tasks of another regent-sdk and records why); the all-in-one does.
Agent-based hosts need regops 0.22.0 or later. `failed_actions` is gone
from the API (fields reserved); the frontend and `regencyctl` of this
release use the new `notes` (limit reached, needs a runner, runbooks run).

## scheduler

- Built with regent-sdk 0.34.0. Tasks carry the runbooks their attributes
  name and, for an Apply, the host's remediation failure counts for that
  assignment (read from host docs).
- A state naming a runbook that does not exist, or that two sources define
  differently, makes its hosts invalid (no task, reason logged); the
  runbooks' revisions are part of the assignment's revision.
- `run` commands may run a runbook on its own (`runbook`): one Apply task
  per selected host, key `run:{command}:{host}`, pauses respected; refused
  (logged) when the runbook is unknown or ambiguous.

## runner

- Runs runbooks (embedded engine): remediations, runbook tasks, re-checks
  and the remediation limit, from regent-sdk 0.34.0. Agent-based hosts get
  the runbooks through their channel.

## recorder

- Reports and jobs carry the runbook of a runbook run (`runbook`); reports
  keep the remediation failure counts, and host docs the newest counts per
  assignment (`remediations`).
- New command `host.reset_remediations` (all of a host's counts, one
  assignment's or one attribute's).
- Catalog items of type `runbook`.

## api

- `RunNow` takes `runbook` (name + inputs as JSON, checked against the
  runbook's declared inputs): an Apply needing `runbook.run` besides D47's
  rights; change freeze, paused hosts, approvals and tickets as for any
  Apply.
- New RPC `ResetRemediations` (`apply.unattended` on the host, audited).
- Saving a runbook needs `runbook.edit` on its source and is refused when
  another source defines the same name differently; deleting the last
  definition of a runbook still named by desired states is refused.
- `HostSummary.remediations` (failure counts), `JobSummary.runbook`;
  `StateNotes` replace `failed_actions` (limit reached, needs a runner,
  runbooks run, the runbook run's summary). `GetAttributeSchema` no longer
  returns an action schema.
- Live view: re-checks, limits reached and runbook steps (started, each
  action, finished).
- Cedar: actions `runbook.run` (enforcer and admin templates) and
  `runbook.edit` (admin).

## agent-gateway

- Agents' state stream and channel tasks carry the runbooks their states
  name (regops 0.22.0+ runs them).

## sourcesync

- Reads `runbooks/<name>.yaml` (name = file name; scripts given as `File`
  relative to `runbooks/` are stored inline; optional `Description`).

## notifier

- New events `host_remediated`, `remediation_limit_reached` and
  `misconfigured_remediation` (a `From: Runner` runbook on a host applied
  by its agent alone); `action_failed` is gone.

## regencyctl

- `run apply --runbook <name> --input key=value…`; MCP tool `run_runbook`.

## frontend

- *Runbooks* page: list (where it runs, actions, inputs, desired states
  naming it), editor (scripts in CodeMirror 6 with the interpreter's
  syntax, paste or upload; Service, IIS pool and other actions; typed
  inputs), run dialog built from the declared inputs, history in Jobs
  (`runbook:<name>`). Windows PowerShell 5.1 and cmd scripts are flagged.
- Host page: *Failed remediations* with *Reset*; marks *limit reached*,
  *needs a runner*, *runbook*; the desired state explorer shows which
  runbook remediates an attribute.
- Live view and run logs show re-checks, limits and runbook steps.
- The ad hoc builder lost its action forms.

## all-in-one

- Ships the code editor bundle with the web client.
