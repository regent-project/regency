# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.10.0

**Automation engines: Ansible next to Regent.** A host is now checked by
one automation engine: **Regent** (regent-sdk's attributes, as before) or
**Ansible**. An Ansible desired state is a role and its vars; an
assignment stacks them like any desired state (roles run in stack order,
vars merged shallow, last wins, as Ansible does), and runners run
`ansible-playbook` against the host: check mode for Assess, a normal run
for Apply. Roles come from the Git source itself (`roles/`,
`requirements.yml`, `collections/` next to regency's folders, at the
source's last synced commit), so an existing Ansible repository only needs
regency's folders added. Built on regent-sdk 0.28.2 (0.28.0 could not
prepare a second commit of a source for Ansible; 0.28.1 got the runner's
address penalized by the hosts' sshd, OpenSSH 9.8+, when it checked their
host keys).

**Upgrading:** additive, no migration. Hosts default to the Regent engine.
To run Ansible, deploy runners with ansible-core (the `runner-ansible`
image, or `ansible-core` installed next to the runner package): hosts bound
to Ansible go to the pool `ansible` unless their definition names one.
Upgrade every service together (tasks and catalog items carry regent-sdk
0.28's serde layout).

## scheduler

- Builds the task of each (host, assignment) for the assignment's engine:
  an Ansible task runs the stack's roles at the content source's last
  synced commit (skipped while that source was never synced).
- Assignments of another engine than a host's are never run on it
  (metric label `incompatible_engine`).
- `[scheduler] ansible_pool` (default `ansible`): pool of Ansible-bound
  hosts whose definition names none. An ad hoc run of the other engine
  goes to that engine's default pool.
- The task header carries the task's engine.

## runner

- Runs Ansible tasks when `ansible-playbook` is found (`ansible-playbook
  --version` at startup); advertises its engines and Ansible version in its
  instance status. Without it, Ansible tasks get regent-sdk's
  `EngineUnavailable` report.
- New `[ansible]` section: `program_dir`, `content_cache` (default
  `/var/lib/regency/runner/ansible-cache`), `cache_revisions`,
  `galaxy_servers` (tokens as secret references), `keyring`,
  `cancel_grace_sec`, `diff_max_bytes`.
- Galaxy rules from the external security level: `https` servers and
  pinned `requirements.yml` versions from level 2, collection signatures at
  level 3 (an Ansible runner refuses to start at level 3 without
  `[ansible] keyring`).
- Packages recommend `ansible-core`; the systemd unit sets `HOME` to the
  runner's state directory (Ansible writes `~/.ansible`).

## recorder

- New compliance `partially_assessed`: an Ansible assessment found nothing
  to change but could not check every task (check mode skips `command` /
  `shell`); its items are the unchecked tasks.
- Report documents keep the engine that ran (`engine`: kind and version);
  agent-based hosts' agent records keep their engine.
- On each sync of a Git source, writes the catalog item
  `source_revision:<source>` when the commit changes (scheduler and api
  read the roles' commit from the catalog).

## api

- `HostSummary`: `engine`, `incompatible_assignments` (assignments
  selecting the host but bound to another engine).
- `GetEffectiveState` / `ComposeStates`: Ansible compositions (roles in run
  order, merged vars, what each comes from, warnings).
- `RunNow` ad hoc: an Ansible role (`!Ansible {Role, Vars, Content}`) as
  well as attributes.
- Catalog checks: an Ansible desired state names the Git source holding
  its role; a stack never mixes engines.
- Live view: Ansible tasks as `step_started` / `step_finished` entries.
- Fixed: on a busy fleet, live views of hosts (`WatchHosts`: the map, the
  Hosts page) kept hosts' former assignments and labels after a catalog
  change (a new assignment, a relabelled host) until the page was
  reloaded: a host change arriving first hid the catalog change.

## agent-gateway

No change.

## sourcesync

- `hosts/*.yaml`: `Engine: Ansible` (file level or per host; default
  `Embedded`, shown as Regent).
- `desired_states/*.yaml`: an Ansible role and its vars (`!Ansible` with
  `Role`, `Vars`), taken from the source's own `roles/`.

## regencyctl

- Fixed: `init` refused the shipped configurations ("unknown service account
  [accounts.agent_gateway]") since 0.9.0, so a new all-in-one never became
  ready. `[accounts.agent_gateway]` and `[accounts.agent-gateway]` now name
  the same account, and its CouchDB user is created again.

## frontend

- Engine badge on every host (map, hover tip, host panel): **R** for
  Regent, **A** for Ansible.
- `partially_assessed`: the compliant colour, hatched.
- Hosts selected by an assignment of another engine: greyed in the
  matching-hosts lists, faint dashed links on the map.
- Desired states: Regent attributes or an Ansible role (role, Git source,
  vars as YAML). Assignments and host panels show Ansible stacks (roles,
  merged vars, where each comes from).
- Host definitions and the Add host dialog (SSH): engine selector.
- Ad hoc dialog: an *Ansible* tab, and a warning when the run's engine
  differs from some hosts'.
- Live view and run logs show Ansible tasks with their status.

## all-in-one

- Starts an Ansible runner (pool `ansible`) when `ansible-playbook` is
  installed; `regencyctl init` declares the pool `ansible`.
- New image target `runner-ansible` (ansible-core, `ansible.posix`,
  `community.general`); the Helm chart can deploy those runners
  (`services.runnerAnsible.enabled`).
