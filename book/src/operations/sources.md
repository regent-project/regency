# Sources (Git)

A **source** is where catalog items come from:

| Kind | Items edited in |
|---|---|
| `git` | the Git repository (read-only in regency) |
| `api` | the API |
| `frontend` | the web UI |

## Git repository layout

```text
<path>/
  hosts/
    web.yaml
    databases.yaml
  desired_states/
    base.yaml
    nginx.yaml
  assignments/
    base.yaml
    web.yaml
  runbooks/             # optional, see below
    recycle-myapp.yaml
    scripts/dump.ps1
  schedules/            # optional, see below
  policies/             # optional, see below
  roles/                # Ansible roles (optional, see Automation engines)
  requirements.yml      # collections and Galaxy roles they need
  inventory/            # an Ansible inventory, if the source names it
```

A hosts file is a regent-sdk inventory file (the format `reg` reads), with
regency's optional `Labels`, `Pool` and `Engine` (`Embedded`, the default,
or `Ansible`), for the whole file and on each host. Values at the top of the file (connection, variables, labels,
pool) are copied into each of its hosts; a host's own values win. The
file name means nothing.

```yaml
# hosts/web.yaml
Pool: dmz
Labels: { role: web }
DefaultConnection: !Ssh2
  AuthMethod: !Key
    Username: ops
    Key: { SecRef: /etc/regency/host-secrets/ops_ed25519, Provider: files }
  HostKey: !KnownHostsFile /etc/regency/known_hosts
GlobalVars:
  ntp_server: ntp.example.com
Hosts:
  - Id: web-01
    Endpoint: 10.0.1.11:22
    Labels: { env: prod }
  - Id: web-02
    Endpoint: 10.0.1.12:22
    Labels: { env: staging }
```

Desired states are regent-sdk desired states, named after their file
(`infra/nginx` for `desired_states/nginx.yaml` in source `infra`), or
Ansible roles with their vars, taken from this source's `roles/`:

```yaml
# desired_states/nginx.yaml
!Ansible
Role: nginx
Vars: { nginx_port: 8080 }
```

An assignment ([Assignments](assignments.md)) gives the hosts its label
selector matches ([Labels](hosts.md#labels)) a stack of desired states,
base first, each one overriding the previous ones; names without a `/`
refer to this source. A host gets every assignment matching it, applied by
`Priority` (lower first, default 0), then by name:

```yaml
# assignments/web.yaml
Selector: '{role="web", env=~"prod|staging"}'   # '{}' = every host
Priority: 10
DesiredStates:                # base first, the last wins
  - nginx
  - nginx-prod                # or other-source/name
# DesiredState: nginx        # shorthand for a single state
Exclude:                      # rules left out on these hosts (optional)
  - Rule: nginx-server-tokens
    Reason: kept for the load balancer's health check, CHG-1234
```

See [Compliance](../operations/compliance.md#exceptions) for exceptions.

An assignment with the same `Priority` and name as another source's
cannot be ordered against it: it is reported as an error and not synced
until one of them changes.

A runbook ([regent-sdk](../concepts/regent-sdk.md#remediation-re-check-and-runbooks))
is named after its file, which must match its `Name`; an optional
`Description` is shown in the UI. A script may sit in its own file, with the
files it needs, given relative to `runbooks/`:

```yaml
# runbooks/recycle-myapp.yaml
Name: recycle-myapp
Description: recycle the pool when the app hangs
From: Host
Inputs:
  pool: { Type: String }
Actions:
  - Detail: !IisAppPool { Name: '{{ inputs.pool }}', Do: Recycle }
  - Name: dump the state
    Detail: !Script { Interpreter: Pwsh, Entrypoint: scripts/dump.ps1, Include: ['scripts/lib/*'] }
```

For scripts elsewhere in the repository, or in another one, name their
source: [Scripts from Git](runbooks.md#scripts-from-git).

Inputs and one example per interpreter:
[Writing runbooks](runbooks.md).

Runbook names are unique across the fleet: an attribute finds its runbook
by name, whatever the source. Two sources defining the same name
differently make every desired state naming it unusable (its hosts are
flagged, no task) until they agree.

Files end in `.yaml` or `.yml`; subdirectories are ignored (except
`runbooks/`, whose scripts may sit in subfolders). Files in a
former layout (hosts listed in `inventories/`, an `inventories/` folder of
selectors, assignments with `Inventory` or `Hosts`) are reported as
errors, and like any file error they never delete what the source defined
before: move the hosts to `hosts/`, then put each inventory's selector in
the assignments using it (`Selector:`) and delete `inventories/`.

## Schedules and policies in Git

A Git source can also hold **schedules** and **Cedar policies**, when an
administrator turns them on for it (the source's form, *Schedules from
schedules/* and *Policies from policies/*). They are off by default: whoever
can commit to those folders runs jobs or grants rights.

```text
<path>/
  schedules/
    web-nightly.yaml
  policies/
    web-team.cedar
```

```yaml
# schedules/web-nightly.yaml
Assignment: web            # this source's, or <source>/<name>
Mode: Apply                # Assess (default) or Apply
Cron: "0 3 * * *"          # or Every: 15m, or OnChange: true
Timezone: Europe/Paris     # with Cron only; UTC by default
Pool: dmz                  # optional
Enabled: true              # default
```

```yaml
# schedules/purge-logs.yaml: a runbook schedule
Selector: '{role="web"}'   # or Assignment: …
Runbook: { Name: purge-logs, Inputs: { Days: 7 } }
Every: 1d                  # Mode is Apply (leave it out)
```

- Their ids are `<source>.<file name>` (`infra.web-nightly`). They are
  read-only in regency (edited in Git), like the source's other items. A
  schedule or policy of the same id made in regency is never replaced:
  the file is reported as an error.
- **Schedules run as the administrator who turned them on** (the last one
  to save the source with *Schedules* ticked). Their rights are checked at
  each run, as for any schedule. Saving the source again makes them run as
  you.
- Policies are checked against the schema like policies written on the
  **Policies** page; a file that does not validate is an error.
- Settings and users are never read from Git.

## Adding a source

**Administration → Sources → New source**: id, repository URL, branch, path
inside the repository, poll interval, and the credentials as a secret
reference resolved by sourcesync (an access token). **Sync now** forces an
immediate synchronization.

sourcesync applies only the differences, tagged with the commit sha. A file
with errors is reported and never deletes what it defined before ([source][no-delete]).

At security level 2 and above, sourcesync only accepts `https://`
repositories (or local paths) ([source][git-url]).

[no-delete]: https://github.com/regent-project/regency/blob/v0.29.0/sourcesync/src/main.rs#L619-L621
[git-url]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/security.rs#L263-L275
