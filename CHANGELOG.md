# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.20.0

**`From: Runner` runbooks on agent-based hosts** (D65, regent-sdk 0.35.0):
a task regency sends to a regops agent over its channel (`accept_tasks`)
now runs the `From: Runner` runbooks it names on the runner that sent it,
instead of refusing them, whatever started the task (an Apply's
remediation, a runbook run, a schedule, a webhook). The runner runs only
what its own task holds; the agent only says which runbook of the task and
what the attribute's check found. Remediation limits of agent-based hosts
now use regency's counts (*Failed remediations* on the host page, *Reset*),
as for agentless hosts.

Needs regops 0.24.0 on the hosts for both; older agents keep refusing
`From: Runner` runbooks and counting locally.

Upgrading: rolling, no data change. regent-sdk 0.35.0: tasks are read with
the same SDK only (D20), so runners and schedulers of 0.19.0 and 0.20.0
refuse each other's tasks during the upgrade (recorded as errors). Upgrade
agent gateways together with runners: a 0.19.0 gateway drops a 0.24.0
agent's runbook requests (the runbook then waits until the task is
cancelled).

## scheduler

No change (regent-sdk 0.35.0).

## runner

- Answers an agent's request to run a `From: Runner` runbook of the task it
  sent (`RegentTask::run_runner_runbook`), concurrently with the task, under
  the task's cancellation, with its live output; the answer goes back
  through the agent gateway.
- Tasks sent to agents carry the host's remediation counts.

## recorder

No change (regent-sdk 0.35.0).

## api

- `DeleteCatalogItem` without a source id deletes the item from its own
  source (it was accepted, then refused by recorder: nothing happened); a
  source id other than the item's is refused at once.

## agent-gateway

- Forwards an agent's runbook requests to the runner holding its task, and
  the runner's answers back to the agent.

## sourcesync

No change (regent-sdk 0.35.0).

## notifier

No change (regent-sdk 0.35.0).

## regencyctl

No change (regent-sdk 0.35.0).

## frontend

- Runbooks page and a host's definitions: rows shown before the sources
  were loaded kept an unknown source ("?") and offered Edit / Delete even
  for Git items; they now follow the sources and stay read-only until the
  source is known.
- Runbooks page: typing in an action's script editor lost every character
  after the first (the editor was rebuilt at each keystroke).

## all-in-one

Every component above.
