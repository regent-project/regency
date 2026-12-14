# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.13.0

regent-sdk 0.31.1. Desired states hold **actions** next to attributes
(regent-sdk's `Action`, like Puppet's `refreshonly` exec or Ansible's
handlers), agent-based hosts get their desired state and their tasks from
regency, and an existing Ansible repository runs as it is.

Breaking changes (clean break, no migration):

- The `Command` attribute is gone (regent-sdk 0.31.0): write it as an action
  (`Action: !Command`, run when an earlier attribute changed, `Always: true`
  to run it on every Apply) or as the new guarded attribute `Exec` (`Cmd` +
  `Unless` / `Creates`). Desired states, ad hoc runs and REPL lines using
  `Detail: !Command` are refused until rewritten.
- Services of this release need the topology of `regencyctl init` 0.13.0
  (new exchanges `regency.agents`, `regency.agents.replies` and their
  permissions): run it again before starting them.

## scheduler

- Tasks for an agent-based host (no host definition with a connection, its
  regops connected with `accept_tasks`) are routed through its agent's
  channel; agent-based hosts that cannot take tasks are skipped and logged.
- Reads `regency_state` (agents and their channels).
- Ansible playbooks and the source's Ansible inventory reach the runs.

## runner

- Runs tasks of agent-based hosts through the agent gateway (exchange
  `regency.agents`, answers on its own `runner.replies.<instance>` queue):
  `RUNNING` when the agent accepts, acknowledged when it is done, cancels
  forwarded. A host with no open channel is recorded as `HostUnreachable`.
  Settings `[runner] agent_concurrency` (256) and `agent_wait_sec` (1800).
- Raw REPL commands do not reach agent-based hosts yet (`HostUnreachable`).
- Fix: a `LineInFile` `!Absent` Apply removing a line from the middle of
  a file no longer ends as *failed* although the line was deleted
  (regent-sdk 0.31.1).

## recorder

- Reports record their failed actions; command `host.agent_channel` (from the
  agent gateway only) stores what an agent accepts on its host document.

## api

- Actions in effective states, blame, ad hoc runs and run logs; host and job
  summaries list failed actions (`failed_actions`).
- `HostSummary.agent_channel`: what the host's agent accepts over its
  channel.
- Host definitions cannot set Ansible groups (they come from Git).
- Drift is only reported for agents applying their own Git repository, not
  for those taking their state from regency.
- `WatchJobs` filtered to up to 200 hosts reads each host's jobs, so none
  is left out on a busy fleet; a cut snapshot is announced
  (`JobEvent.snapshot_truncated`).

## agent-gateway

- `WatchDesiredState`: streams each agent-based host its desired state per
  assignment (with revisions, its pause and the run log limit), at connection
  and on every change.
- `Channel`: carries runners' tasks to the host and its answers back
  (exchange `regency.agents`, one queue per replica bound to its connected
  hosts). Reports of those tasks keep the task's origin.
- Reads `regency_catalog` and `regency_schedules` (pauses).

## sourcesync

- Fixed: Git sources' `hosts/`, `schedules/` and `policies/` folders were
  never read (only `desired_states/`, `assignments/` and the former
  `inventories/`).
- A Git source may name its **Ansible inventory** (`ansible_inventory`: a
  file or folder, static YAML or INI): its groups become the hosts' built-in
  label `group` (several values; `{group="webservers"}`), and Ansible runs
  use it, with its `group_vars` / `host_vars`. Dynamic inventories are not
  run.
- Ansible desired states may be a **playbook** of the source
  (`!Ansible { Playbook: site.yml, Vars: {..} }`), run as it is on each
  host, alone in its assignment.

## notifier

- New event `action_failed`: a job completed with failed actions (not for
  actions with `IgnoreErrors`).

## regencyctl

- `init` declares the exchanges `regency.agents` / `regency.agents.replies`
  and grants runners and the agent gateway their rights on them.
- `get jobs` warns when the api left older jobs of the period out.

## frontend

- Actions in desired states, run logs, the live view and the host panel; a
  mark on jobs and hosts with failed actions; notification event *Actions
  failed*.
- Host panel: an agent-based host's channel; *Ansible groups* line.
- REPL: agent-based hosts whose agent takes tasks can be targeted in the
  *Regent* and *Ansible* modes.
- Jobs page: the search also reads every job of the hosts whose id holds
  its first word; a list cut to the newest jobs says so.
- Sources: *Ansible inventory* field. Desired states: an Ansible state is a
  role or a playbook.
- Fix: a user whose password must be changed (set by an admin, or
  expired) got an empty Profile page and could not go on; that page now
  shows toasts and confirmations, and its *Log out* ends the session.

## all-in-one

- Every component above.
