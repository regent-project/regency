# Migrating from Ansible, Puppet, Salt, Chef

regency does not ask you to rewrite everything on day one. The usual path:

1. **Import the inventory** (your hosts and their groups become hosts and
   labels).
2. **Assess side by side**: regency checks the hosts with read-only runs
   while your current tool keeps applying. Nothing changes on the hosts.
3. **Switch Apply over**, one assignment at a time, once the Assess results
   match what you expect. Then stop the old tool for those hosts.

| You have | In regency |
|---|---|
| Ansible inventory group, Puppet node group, Salt top-file target, Chef role or environment | a **label** on hosts, and an **assignment** selecting it (`{role="web"}`) |
| Ansible role, Puppet class, Salt state, Chef recipe | a **desired state** (Regent attributes, or the Ansible role itself) |
| `group_vars` / Hiera / pillar / attributes | the assignment's vars (Ansible), or overrides by attribute name in a stack of desired states |
| `ansible-playbook --check`, `puppet agent --noop`, `salt '*' state.apply test=True`, `chef-client --why-run` | **Assess** |
| a normal run | **Apply** |
| Puppet agent / Salt minion / chef-client daemon | the **regops** agent ([Agent-based hosts](agent-based-hosts.md)), or nothing: runners connect over SSH |
| `puppet agent --disable "reason"` | [Pause Apply on a host](hosts.md#pausing-apply-on-a-host) |
| AWX / Tower / Foreman / Salt master | regency itself: schedules, the live view, history, policies, audit |

## From Ansible

Your repository runs **as it is**: put it behind a Git source
([Sources](sources.md)) and bind the hosts to the Ansible engine
([Automation engines](automation-engines.md)).

- **Inventory:** name it on the source (*Ansible inventory*: a file or
  folder of the repository, static INI or YAML). Every host the source
  defines in `hosts/` and the inventory lists gets the reserved label
  **`group`**, with one value per group (`{group="webservers"}` selects a
  group; nested groups count). Host ids must be the inventory hostnames.
  The inventory does not define hosts: their connections come from
  `hosts/`. Dynamic inventories (scripts, plugins) are not run.
- **Roles and playbooks:** a desired state is a stack of roles with vars,
  or one of your **playbooks**, run limited to the task's host:

  ```yaml
  # desired_states/site.yaml
  !Ansible
  Playbook: site.yml
  ```

- **`group_vars/` and `host_vars/`** next to the inventory or the playbooks
  are read with Ansible's own precedence; an assignment's vars sit above
  them.
- **Vault:** set `[ansible] vault_password` on the runners (and
  `[Ansible] vault_password` in regops) as a secret reference. The
  password reaches `ansible-playbook` through the run's environment, never
  a file, a task, a log or a report.
- **Collections:** `requirements.yml` (pinned) or a vendored
  `collections/`, installed by the runners once per commit.
- **Which `ansible-playbook`:** the runner uses the one on its `PATH`, or
  the folder in `[ansible] program_dir` (a virtualenv's `bin/`, for
  example). The Ansible runner image ships ansible-core; on a package
  install, `apt install ansible-core` (or `pip install ansible-core` in a
  venv and point `program_dir` at it). The Services page shows the
  version each runner found.

Side by side: create the assignments with an **Assess** schedule only.
Assess is `ansible-playbook --check --diff`; tasks Ansible cannot check
(`command`, `shell`) leave the host *partially assessed* rather than
compliant. When the results look right, add an Apply schedule and remove
the host from AWX / cron.

## From Puppet, Salt and Chef

There is no automatic conversion of manifests, states or recipes. Most of
what a base profile does (packages, services, files, lines in files, users,
cron) maps to Regent attributes one to one:

| Puppet | Salt | Chef | Regent attribute |
|---|---|---|---|
| `package` | `pkg.installed` | `package` | `Apt`, `YumDnf`, `Pacman` |
| `service` | `service.running` | `service` | `Service` |
| `file` (content) | `file.managed` | `template`, `cookbook_file` | `Template` (Tera) |
| `file_line` | `file.line` / `file.replace` | `line` (cookbook) | `LineInFile` |
| `user`, `group` | `user.present`, `group.present` | `user`, `group` | `User`, `Group` |
| `cron` | `cron.present` | `cron` | `Cron` |
| `exec` + `unless` / `creates` | `cmd.run` + `unless` / `creates` | `execute` + `not_if` / `creates` | a check (`CommandCheck`, `HttpCheck`…) remediated by a **runbook** (`Remediate: !Runbook`) |
| `notify` / `subscribe` → service restart | `onchanges`, `watch` | `notifies` | `ReloadOn` / `RestartOn` on the `Service` attribute |

Write the base first, Assess it next to the old tool, then move one role at
a time. Hiera / pillar / attribute values become either host variables
(Tera) or a role's override state stacked on top of the base
([Assignments](assignments.md)).

## Importing the inventory

- **Ansible:** the source's own inventory gives the `group` label (above).
  For hosts regency should also reach over SSH, list them in `hosts/`
  (a regent-sdk inventory file: `Hosts`, `DefaultConnection`), which can
  usually be generated from `ansible-inventory --list`.
- **Puppet (PuppetDB), Salt (grains), Chef (nodes):** export the node list
  with its facts (`puppet query`, `salt '*' grains.items --out=json`,
  `knife node list`), turn the facts you select on into `Labels:` in a
  `hosts/` file, and commit it. Keep labels few and meaningful: role,
  environment, site.
- **Agents:** hosts that only reach out (no inbound SSH) get the regops
  agent; it reports its own labels.
