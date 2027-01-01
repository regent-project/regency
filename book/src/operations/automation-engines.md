# Automation engines (Ansible)

Every host is checked by one **automation engine**:

| Engine | Desired state | Runs where |
|---|---|---|
| **Regent** (`embedded`) | regent-sdk attributes ([reference](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/index.html)) | runners, over SSH / SSHOQ (or regops on the host) |
| **Ansible** (`ansible`) | an Ansible role and its vars | runners with ansible-core (`ansible-playbook`, Ansible's own SSH) |

The map, the hover tip and the host panel show each host's engine as a
badge: **R** (Regent) or **A** (Ansible).

![regency with the Ansible engine: the Git source's desired states are two Ansible roles (hardening, webapp) with their vars; a new assignment selects role=frontend: 71 matching hosts bound to Ansible, 514 of another engine greyed out; its stack runs hardening then webapp, with the merged vars and where each comes from. On the map its hosts are never checked; an Assess runs ansible-playbook in check mode, a running host picked in the run panel streams its tasks live, and it ends with compliant, not compliant and partially assessed hosts; an Apply makes them green (both sped up); zoomed in, every host carries its A engine badge, and the commented host's panel lists each Ansible task of its run](../images/demo-ansible.gif)

## Binding hosts and assignments

A host's engine is a field of its definition (`Engine: Ansible` in a Git
hosts file, or the *Engine* selector of the host page and the New host
dialog); it defaults to Regent. It is also the built-in label `engine`, so
assignments can select by it:

```yaml
Selector: '{engine="ansible", role="web"}'
```

An assignment's engine is its desired states' (a stack mixes no engines:
saving one is refused). Hosts it selects that are bound to the other
engine are **never run** by it: they are greyed in its matching-hosts list
and drawn with faint dashed links on the map.

## Ansible desired states

An Ansible desired state is one role and its vars:

```yaml
# desired_states/nginx.yaml (Git source)
!Ansible
Role: nginx
Vars:
  nginx_port: 8080
```

Roles come from **the Git source itself**: put `roles/`,
`requirements.yml` (collections and Galaxy roles, pinned) and, if you vendor
them, `collections/` in the source's path, next to `hosts/`,
`desired_states/` and `assignments/`. An existing Ansible repository only
needs regency's folders added. Runs use the source's **last synced
commit**; every new commit makes the Ansible assignments of that source
*outdated* on their hosts until the next run. Desired states created in
the web UI or through the API name the Git source holding their role
(*Roles from*).

An assignment stacks Ansible states like any others: its roles run in
stack order (a role listed twice runs once, at its first place) and its
vars merge **shallow, last wins**, as Ansible's own default does. The
assignments page and the host panel show the result: roles in run order,
merged vars, and the state each one comes from.

A host may be selected by several Ansible assignments: each is its own run.
The same role in two of them must get the same vars, or the runs would undo
each other: the host is then flagged (conflicting assignments) and gets no
task until it is fixed.

### Playbooks

An Ansible desired state may also be a **playbook** of the source, run as
it is (its plays, `hosts:`, handlers and tags), limited to the task's host:

```yaml
# desired_states/site.yaml
!Ansible
Playbook: site.yml
Vars:            # extra vars (-e): above every other var, as in Ansible
  release: 42
```

A playbook runs alone: an assignment holding it stacks no other state. Two
assignments of a host running the same playbook with different vars
conflict, like roles.

### Inventory, groups, `group_vars`

Name the repository's inventory on the source (*Ansible inventory*, a file
or a folder in its path, e.g. `inventory/`). Regency then:

- reads its groups (static YAML or INI inventories, `children` and host
  ranges such as `web[01:20]` included; dynamic inventory scripts and
  plugins are not run) and gives each host **defined in that source**
  (`hosts/`) the built-in label **`group`**, with every group it belongs
  to: `{group="webservers"}` selects them in an assignment. The host id
  must be its inventory hostname. Users cannot set `group` themselves;
- passes the inventory to every Ansible run of the source's content, so the
  host's groups and the `group_vars/` / `host_vars/` next to the inventory
  apply with Ansible's own precedence (below an assignment's vars and a
  playbook's extra vars). Connection settings come from regency, not from
  the inventory.

### Vault

Runners decrypt Ansible Vault content with `[ansible] vault_password` (a
secret reference, e.g. `{ SecRef = "ansible-vault", Provider = "files" }`);
regops with its `[Ansible] vault_password`. The password is never written
in a task, a log or a report: `ansible-playbook` gets it from its environment
([source][vault]).

## Assess and Apply

- **Assess** runs the play in check mode (`--check --diff`): tasks that
  would change the host make it *non compliant*. Check mode cannot run
  `command` / `shell` tasks: when some were skipped and nothing else would
  change, the host is **partially assessed** (hatched green), with the
  unchecked tasks listed. It is never shown compliant
  ([source][partial]).
- **Apply** runs the play. Facts are always gathered.
- **Cancel** stops the run between tasks: the running task ends, notified
  handlers still run ([source][strategy]).

The live view and the run logs show each Ansible task (`role : task`) with
its status (ok, changed, would change, failed, skipped, not checked) and
its module, message and diff size.

To run one Ansible module once, use the [REPL](repl.md) in *Ansible* mode.

## Runners

Ansible runs on the **runners** (controller side), not on the hosts: the
host needs Python and SSH, like any Ansible target. The runner keeps the
regency host lock for the whole run.

- **Images:** `regency-runner-ansible` (ansible-core, `ansible.posix`,
  `community.general`; pool `ansible`). For more collections' Python
  dependencies, build your own image `FROM` it (nothing is installed with
  pip at run time).
- **Packages:** install `ansible-core` next to `regency-runner` (it is a
  recommended package) and set `pool = "ansible"` on those runners. The
  all-in-one starts an Ansible runner by itself when `ansible-playbook` is
  installed.
- **Quick start with Docker:** its image has no Ansible; add it, then start
  the quick start again with your image:

  ```bash
  docker build -t regency-aio:ansible - <<'EOF'
  FROM ghcr.io/regent-project/regency-aio:latest
  USER root
  RUN apt-get update \
   && apt-get install -y --no-install-recommends ansible-core openssh-client \
   && rm -rf /var/lib/apt/lists/*
  USER regency
  EOF
  REGENCY_AIO_IMAGE=regency-aio:ansible \
    docker compose -f deploy/compose/quickstart.yaml up -d
  ```
- **Helm:** `services.runnerAnsible.enabled: true`.

Hosts bound to Ansible go to the pool `ansible` unless their definition
names a pool (`[scheduler] ansible_pool` changes that default). A runner
without ansible-core reports `EngineUnavailable` for an Ansible task.

Runner settings, `[ansible]` in `runner.toml`:

| Key | Default | Meaning |
|---|---|---|
| `program_dir` | `PATH` | folder of `ansible-playbook` / `ansible-galaxy` |
| `content_cache` | `/var/lib/regency/runner/ansible-cache` | repository mirrors and prepared revisions |
| `cache_revisions` | 32 | prepared revisions kept |
| `galaxy_servers` | Ansible's | `[[ansible.galaxy_servers]]` with `name`, `url`, `token` (secret reference), `auth_url` |
| `keyring` | — | GPG keyring for collection signatures |
| `cancel_grace_sec` | 30 | time a cancelled run may take to stop between tasks before it is interrupted |
| `diff_max_bytes` | 65536 | diff size kept per task in reports |

`requirements.yml` is installed once per (repository, revision). The
runner's external [security level](security.md) adds rules: from level 2,
Galaxy servers over `https` and every collection pinned to an exact
version; at level 3, collection signatures checked (`keyring` required).

ansible-core is GPLv3: regency runs it as a separate program and never
links it.

[vault]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/engine/ansible/run.rs#L642-L648
[partial]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/engine/ansible/callback.rs#L257-L263
[strategy]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/engine/ansible/regent_strategy.py#L38-L51
