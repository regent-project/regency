# regency: automation engines (D33, regency side)

2026-12-02 · approved by the user (every *Proposed* item included) · implemented 2026-12-03 (see CLAUDE.md, D33) · builds on regent-sdk 0.28.1
(`regent-sdk/design/automation-engines.md`, published)

Already decided (D33 in `CLAUDE.md`): engine field on host definitions,
exposed as built-in label `engine`; assignments bound to an engine; greyed
incompatible hosts; one task per (host, assignment); Ansible on the runner,
dedicated runner image and pool; `PartiallyAssessed` own colour; step
events in the live view; engine badge on the map; ad hoc runs with another
engine allowed with a warning.

User's answers (2026-12-02):

- Ansible roles come from **the Git source itself**: `roles/`,
  `requirements.yml` and `collections/` sit in the source's path, next to
  `hosts/`, `desired_states/` and `assignments/`; runs use the source's last
  synced commit. API/frontend Ansible states name the Git source holding
  their roles.
- An assignment's engine is **derived from its desired states**; a stack
  mixing engines is refused.
- Two Ansible assignments of one host running **the same role**: same merged
  vars = fine, different vars = conflict (D29: no task until fixed).
- An Ansible assignment's **revision includes the content commit**: every
  synced commit marks its hosts outdated until their next run.

Items marked *Proposed* were approved by the user with the rest (2026-12-02).

## Catalog (regencylib `model`)

### Host definitions

`HostDef` gains `engine: EngineKind` (regent-sdk's enum; default `Embedded`,
omitted when embedded, so existing documents read unchanged).

Built-in label `engine` = `EngineKind::as_str()` (`embedded` / `ansible`),
next to `host` and `source` (D26): users cannot set it, selectors use it
(`{engine="ansible"}`). A host defined by several sources with different
engines is a **conflicting definition** (D11): no task.

Agent-based hosts (D28): the engine of the newest pass's report
(`RegentTaskReport::engine`, `EngineInfo`), kept on the host doc's `agent`;
a report without `engine` (SDK < 0.28) is embedded. A definition wins on the
same key, as for labels.

Git (`hosts/*.yaml`): `Engine: Ansible` at file level (copied into each host)
or per host, like `Pool` and `Labels`.

### Desired states

`DesiredStateDef.state` becomes a regency enum, same YAML conventions as the
SDK (an untagged `DesiredState` stays embedded, so existing files and
documents read unchanged):

```rust
pub enum CatalogState {
    Embedded(DesiredState),
    Ansible(AnsibleDesiredState),
}
pub struct AnsibleDesiredState {
    #[serde(flatten)]
    pub layer: AnsibleLayer,          // regent-sdk: Role + Vars (reuse types)
    pub content: Option<String>,      // Git source holding the role; None = own source
}
```

```yaml
# desired_states/web.yaml in a Git source
!Ansible
Role: nginx
Vars: { nginx_port: 8080 }
```

- A Git-sourced Ansible state takes its roles from its own source
  (`Content` refused there: *Proposed*, keeps "the source itself" strict).
- An API/frontend Ansible state must name `Content: <git source id>`.
- The role must exist at sync time? *Proposed*: no check by sourcesync
  (a role may come from `requirements.yml` or a collection FQCN); a missing
  role fails the run with the SDK's error.

### Assignments

No new field. `Assignments` (regencylib `assignment`) computes each
assignment's engine from its states; a stack mixing engines (or naming
Ansible states of different content sources) is invalid: api refuses it on
save; from Git, sourcesync reports it as an error and keeps the previous
version (same rule as other invalid files).

`final_state` returns an engine state:

- embedded: unchanged (D27 composition, blame, warnings);
- Ansible: an `AnsibleState { source, stack }`: `source` = the content Git
  source's repo, path, credentials and **last synced commit**
  (`source_head:{id}`, D28); `stack` = the states' layers in stack order. The
  SDK merges vars (shallow, last wins) and runs each role once.

Revision of an Ansible assignment = hash of the assignment, its states'
revisions **and the content commit** (user's answer).

Composition of a host's assignments (D29 `add_up`):

- every assignment selecting a host must have the host's engine; the others
  are **incompatible**: not part of its effective state, no task, no link
  state, listed and greyed (below);
- embedded: unchanged;
- Ansible: two assignments running the same role with the same merged vars
  are fine (each run applies it); different merged vars = conflict, the host
  is flagged and gets no task (user's answer). Blame for Ansible = which
  state each role and each var comes from.

Ambiguity (same priority + name) is unchanged.

### Drift (D28)

Agent-based Ansible hosts: *Proposed*: no drift check in this release (the
agent reports roles and vars, not a finite list of attributes); drift stays
embedded-only.

## sourcesync

- `hosts/`: `Engine`.
- `desired_states/`: tagged `!Ansible` states.
- The source path doubles as the Ansible content path (`roles/`,
  `requirements.yml`, `collections/`); sourcesync does not read them.
- Every sync publishes `catalog.source_synced` as today; its commit is the
  content revision of the next Ansible tasks.

## scheduler

- Builds `RegentTask::from(builder, EngineState, mode)` from the
  assignment's final state.
- Skips incompatible (host, assignment) pairs, recorded like other skipped
  hosts.
- Ansible tasks of a source never synced (no `source_head`) are skipped and
  recorded (*Proposed*).
- **Pool:** an Ansible-bound host without an explicit pool goes to the pool
  `[scheduler] ansible_pool` (*Proposed*, default `ansible`), so the
  embedded runners never see its tasks; an explicit pool (host or schedule)
  wins.
- Task header gains `engine` (additive, D20), so a runner refuses an engine
  it was not built with before deserializing.

## runner

- `regent-sdk` with `features = ["ansible"]` in the runner crate (Unix
  only; the Windows build keeps embedded only).
- `[ansible]` section: `program_dir` (where `ansible-playbook` is; default
  `PATH`), `content_cache` (default `/var/lib/regency/runner/ansible-cache`),
  `content_cache_size`, `galaxy_servers` (tokens as `SecretReference`s),
  `keyring`, `cancel_grace_sec`. Mapped to the SDK's `EngineSettings`, set on
  each task (`set_engine_settings`).
- `GalaxyPolicy` from the runner's external security level (D19): 2 =
  `require_https` + `require_pinned_versions`, 3 = + `verify_signatures`
  (refuses to start at 3 without `keyring`).
- At startup a runner checks `ansible-playbook` (SDK `check_available`) and
  advertises its engines in its instance status (`advertised.engines`,
  D21/D25), so the UI can show which pools run Ansible.
- A task for an engine the runner lacks: report `EngineUnavailable`
  (the SDK does it), recorded as `error`.
- Content credentials: the content source's `credentials` reference,
  resolved by the runner's `SecretProvidersPool` (D9).

## recorder

- `compliance` gains `partially_assessed` (from
  `ManagedHostStatus::is_partially_assessed`), with the unchecked tasks as
  its items.
- Report docs and host docs gain `engine` (from the report's `EngineInfo`:
  kind, version).
- Host doc `agent.engine` (agent-based hosts).

## api

- `HostSummary`: `engine` (field 32), `incompatible_assignments` (33).
- `AssignmentStatus` / assignment listings: `engine`.
- `GetEffectiveState` / `ComposeStates`: Ansible stacks (roles, merged vars,
  blame per role / var).
- `RunNow` ad hoc: `ad_hoc_yaml` accepts an Ansible state
  (`!Ansible { Role, Vars, Content }`) besides embedded attributes; a warning
  flag in the reply when its engine differs from a target host's
  (*Proposed*: the UI shows the warning before sending; api accepts both).
- Cedar: no change (engine is a label; policies may use it like any label).
- Validation of the `engine` label key: built-in, refused in user labels.

## frontend

- **Badge:** **R** (black on light grey `#d9d9d9`, user 2026-12-07) / **A** (white on
  black) at each host's lower-right corner from the host-name zoom; larger in
  the hover tip and the host panel.
- **Greyed hosts:** incompatible hosts in an assignment's matching-hosts
  lists and on the map: drawn faded, no link, not selectable for that
  assignment, tooltip "bound to <engine>".
- **`partially_assessed`:** *Proposed* colour: the "ok" green with a hatched
  fill (a compliant-looking but incomplete check), pill text "Partially
  assessed"; severity 2 (like `outdated`: worse than compliant, better than
  cancelled).
- **Live view and run logs:** `StepStarted` / `StepFinished` lines
  (`role : task`, status pill, diff of `Remediation::Ansible` unfolding).
- **Desired states page:** an engine switch (Regent / Ansible); Ansible
  form = role, vars (YAML), content source (API/frontend states).
- **Host page / Add host:** engine selector (Regent / Ansible), a note that
  Ansible hosts need an Ansible runner pool.
- **Ad hoc dialog:** engine switch; the short warning when it differs from
  a selected host's engine.

## Deployment

- `deploy/docker/Dockerfile`: target `runner-ansible`, `FROM` the runner
  stage plus Python, ansible-core, `ansible.posix`, `community.general`
  (ansible-core's GPLv3 source offered as the image documentation says).
- deb/rpm: the runner package needs no Python; a `regency-runner-ansible`
  package? *Proposed*: no; the runner deb recommends `ansible-core`, and the
  Ansible engine is available when it is installed.
- Helm / compose: an `ansible` runner pool (one replica) when enabled.
- all-in-one: runs one embedded runner; *Proposed*: also an Ansible pool
  runner when `ansible-playbook` is found at first start.

## regops (separate checkout, reviewed by the user)

Superseded by the user's answers (2026-12-03): no `[Engine]` section; the state file holds the stack (see CLAUDE.md, D33). Former draft: `[Engine]` section: `Kind = "Embedded" | "Ansible"`; for Ansible, `Roles`
(stack: `Role` + `Vars`) and the content path inside its Git checkout;
`ansible_connection: local`; its report carries `EngineInfo` (SDK). Feature
`ansible` in its packages (`Recommends: ansible-core`). Detailed with the
user before implementation.

## Order of work

1. regencylib (model, labels, assignment, messages) + sourcesync, with unit
   tests.
2. scheduler, runner, recorder, api, with their integration tests.
3. frontend.
4. Dockerfile / packaging; `dev/run_managed` with an Ansible pool.
5. regops `[Engine]`.
