# Writing runbooks

A **runbook** is a list of **actions** run once per trigger: the place for
scripts, restarts and HTTP calls. A desired state holds attributes only and
stays assessable; an attribute that has no built-in fix names a runbook as its
remediation, and the attribute's own check then decides whether it worked
([core principles](../concepts/regent-sdk.md#remediation-re-check-and-runbooks)).

```yaml
Name: restart-myapp
From: Host                    # Host | Runner, mandatory
Timeout: 5m                   # the whole runbook (default 10m)
Inputs:
  service: { Type: String, Description: systemd unit }
  keep: { Type: Number, Default: 7 }
Actions:
  - Name: keep a trace
    ContinueOnError: true     # go on even when this action fails
    Become: !Sudo
    Detail: !Script
      Interpreter: Bash
      Inline: journalctl -u "$REGENT_INPUT_SERVICE" -n 200 > /var/tmp/hang.log
  - Name: restart
    Become: !Sudo
    Detail: !Service { Name: '{{ inputs.service }}', Do: Restart }
```

- **`From: Host`** runs on the managed host; **`From: Runner`** on the
  machine doing the work (a regency runner, or the machine running `reg`), for
  load balancers, chat or monitoring APIs. Both hold the host's exclusive lock.
- **Success is the exit code.** The first failing action stops the runbook,
  unless it has `ContinueOnError: true`.
- Actions: `!Script`, `!Command`, `!Service`, `!Http`, `!IisAppPool`.

## Scripts from Git

Existing scripts run unchanged from the Git repository where they live.
Declare the repository as a [Git source](sources.md) (it needs none of
regency's folders), then link the script to it: *From Git* in the runbook
editor ([step by step](existing-scripts.md)). As YAML:

```yaml
Detail: !Script
  Interpreter: Bash
  Source: infra-tools                  # the Git source
  Ref: v2.3                            # optional: a tag or a commit
  Entrypoint: tools/purge.sh           # relative to the source's path
  Include: ['tools/lib/**', 'tools/config/*.txt']
  Exclude: ['*_test.sh']
  Args: ['--days', '{{ inputs.days }}']
  StopOnError: false                   # the script's own exit code decides
```

- **Read at synchronization, never when the runbook runs.** Every host gets the
  same version, and Git being unreachable stops no run. Hosts and runners
  need no access to the repository.
- Without `Ref`, the source's branch is followed: **whoever can push to it
  changes what runs.** A commit cannot move; a tag can.
- **When a read fails** (file gone, pattern matching nothing, too large), the
  last good files are kept. A link never read cannot run, and the run is
  refused with the reason.
- A saved link is read within seconds. If you edit it, the former files are not
  used any more.
- `*` stays within one folder in `Include`, `**` crosses folders. Hidden
  files need the dot written. Symbolic links and submodules are refused.
- The files of a runbook are limited to 256 KiB (*Settings*,
  `runbook_files_max_bytes`, at most 1 MiB), as every host of a run gets a copy.
- Opening a runbook shows the files read and their commit, its last run, and
  whether what it runs changed since. Each job names the commits it ran.
- Linking needs `runbook.edit`, and `read` on the linked source. A source
  other runbooks take scripts from cannot be deleted.
- Regency installs nothing: the interpreter and the packages a script needs must
  be on the host, or on the runner for `From: Runner`.

`Description`, `RunbookUrl` and `Guide` (Markdown, on the runbook and on each
action) are for people. They never run, and editing them outdates no host.
They are shown before a run, to its approver, and under the log of a run
that failed (the failed action's guide, else the runbook's). HTML and images
are left out of guides.

## Inputs

| `Type` | Written as | In the environment | In the JSON file |
|---|---|---|---|
| `String` | `pool: MyAppPool` | the text | string |
| `Number` | `keep: 7` | `7` | number |
| `Bool` | `force: true` | `true` / `false` | boolean |
| `List` (of strings) | `databases: [sales, stock]` | a JSON array | array |
| `Secret` | `token: { SecRef: api_token, Provider: files }` | the resolved secret | string |

An input either has a `Default` or is **required**, like a CloudFormation
parameter. Inputs are checked before anything runs: an unknown name, a
missing required one or a value of the wrong type refuses the run. For an
optional input, give a neutral default (`Default: ''`).

Runbooks are not scanned for credentials: write secrets as `Secret` inputs,
never in the script's text.

## What a script receives

| Variable | Value |
|---|---|
| `REGENT_INPUT_<NAME>` | each input, name in upper case |
| `REGENT_VAR_<NAME>` | each host variable (upper case, other characters as `_`: `data-center` → `REGENT_VAR_DATA_CENTER`) |
| `REGENT_HOST_ID`, `REGENT_RUNBOOK`, `REGENT_RUN_ID` | the host, the runbook, the run |
| `REGENT_MODE` | `Remediation` (an attribute named it) or `Direct` (run on its own) |
| `REGENT_ATTRIBUTE`, `REGENT_CHECK_OUTPUT` | remediations only: the attribute, and what its check found |
| `REGENT_CONTEXT_FILE` | path of a JSON file with all of the above, deleted after the action |

```json
{
  "host_id": "web-01",
  "runbook": "restart-myapp",
  "run_id": "run:…",
  "mode": "Remediation",
  "inputs": { "pool": "MyAppPool", "databases": ["sales", "stock"] },
  "vars": { "datacenter": "paris" },
  "attribute": "myapp answers",
  "check_output": "…"
}
```

`attribute` and `check_output` are `null` for a direct run ([source][runbook-env]).

A script's text is **not** templated (unless it sets `Render: true`): read
the variables, which cannot break the script's quoting. The other keys
(`Name`, `Cmd`, `Url`…) are templates: `{{ inputs.service }}`, `{{ host_id }}`,
`{{ datacenter }}`.

## One example per interpreter

Each runbook below takes a `pool` and a list of `databases`. How each
interpreter is called on Linux: [source][interpreters].

| `Interpreter` | Runs | Stops at the first failing line |
|---|---|---|
| `Sh` | `sh -e` | yes |
| `Bash` | `bash -e -o pipefail` | yes, failing pipes included |
| `Python` | `python3`, else `python` | yes (uncaught exception) |
| `Pwsh` | PowerShell 7.3+ | yes, native commands included |
| `PowerShell` | Windows PowerShell 5.1 | cmdlets only, **not native commands** |
| `Cmd` | `cmd.exe` | **no** |

Where a failure is acceptable, say so (`|| true`, `try` / `catch`).

### Sh

```yaml
Name: example-sh
From: Host
Inputs:
  pool: { Type: String }
  databases: { Type: List, Default: [sales, stock] }
Actions:
  - Detail: !Script
      Interpreter: Sh
      Inline: |
        echo "pool $REGENT_INPUT_POOL on $REGENT_HOST_ID"
        # lists: the JSON file, here with jq (to be installed on the host)
        jq -r '.inputs.databases[]' "$REGENT_CONTEXT_FILE" | while read -r db; do
          echo "database $db"
        done
```

### Bash

```yaml
Name: example-bash
From: Host
Inputs:
  pool: { Type: String }
  databases: { Type: List, Default: [sales, stock] }
Actions:
  - Detail: !Script
      Interpreter: Bash
      Inline: |
        mapfile -t databases < <(jq -r '.[]' <<< "$REGENT_INPUT_DATABASES")
        echo "pool $REGENT_INPUT_POOL: ${#databases[@]} databases"
        for db in "${databases[@]}"; do echo "database $db"; done
        # empty for a direct run
        echo "check found: ${REGENT_CHECK_OUTPUT:-nothing}"
```

### Python

```yaml
Name: example-python
From: Host
Inputs:
  pool: { Type: String }
  databases: { Type: List, Default: [sales, stock] }
Actions:
  - Detail: !Script
      Interpreter: Python
      Inline: |
        import json, os
        with open(os.environ["REGENT_CONTEXT_FILE"], encoding="utf-8") as f:
            context = json.load(f)
        print("pool", context["inputs"]["pool"], "on", context["host_id"])
        for db in context["inputs"]["databases"]:
            print("database", db)
```

> The Windows parts of runbooks (the three interpreters below on a Windows
> host, `!IisAppPool`) are recent and have not been exercised on real Windows
> machines yet: try them on a test host first.

### Pwsh

Recommended on Windows; works on Linux too where PowerShell 7.3+ is installed.

```yaml
Name: example-pwsh
From: Host
Inputs:
  pool: { Type: String }
  databases: { Type: List, Default: [sales, stock] }
Actions:
  - Detail: !Script
      Interpreter: Pwsh
      Inline: |
        $context = Get-Content -Raw -Encoding utf8 $env:REGENT_CONTEXT_FILE | ConvertFrom-Json
        Write-Output "pool $env:REGENT_INPUT_POOL on $env:REGENT_HOST_ID"
        foreach ($db in $context.inputs.databases) { Write-Output "database $db" }
```

### PowerShell (5.1)

Check `$LASTEXITCODE` after each native command: 5.1 goes on otherwise.

```yaml
Name: example-powershell
From: Host
Inputs:
  pool: { Type: String }
  databases: { Type: List, Default: [sales, stock] }
Actions:
  - Detail: !Script
      Interpreter: PowerShell
      Inline: |
        $context = Get-Content -Raw -Encoding UTF8 $env:REGENT_CONTEXT_FILE | ConvertFrom-Json
        foreach ($db in $context.inputs.databases) { Write-Output "database $db" }
        & "$env:windir\System32\inetsrv\appcmd.exe" list apppool $env:REGENT_INPUT_POOL
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
```

### Cmd

Only the script's last exit code counts: end each important line with
`|| exit /b 1`. `!NAME!` (delayed expansion) keeps characters such as `&` in a
value from being read as commands. cmd has no JSON reader: keep to simple
inputs, or use `Pwsh`.

```yaml
Name: example-cmd
From: Host
Inputs:
  pool: { Type: String }
Actions:
  - Detail: !Script
      Interpreter: Cmd
      Inline: |
        @echo off
        setlocal EnableDelayedExpansion
        echo pool !REGENT_INPUT_POOL! on !REGENT_HOST_ID!
        "%windir%\System32\inetsrv\appcmd.exe" list apppool "!REGENT_INPUT_POOL!" || exit /b 1
```

## Trying a runbook

`reg` checks and runs runbooks from any machine, without regency:

```bash
reg -r runbooks/ -m validate
reg -i inventory.yaml -r runbooks/ --runbook example-sh --input pool=MyAppPool -m apply
```

In regency: the *Runbooks* page, a Git source's
[`runbooks/`](sources.md), then
[runs, schedules and webhooks](jobs-schedules.md).

[runbook-env]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/runbook/run.rs#L97-L134
[interpreters]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/runbook/script.rs#L383-L402
