# The command line: regencyctl

`regencyctl` is regency's command-line client, like `kubectl` or the
`argocd` CLI. You run it from wherever you are (a laptop, a CI job, a
bastion host). It signs in to an instance's API (gRPC), and the same
policies and audit log apply to it as to the web client. Its
`init` command is apart: it sets RabbitMQ and CouchDB up with their
administrator credentials, from `/etc/regency/regencyctl.toml` (see
[Deployment modes](../deployment/modes.md)).

## Signing in

```bash
regencyctl login https://regency.example.com             # user, password, then the 2FA code if enabled
regencyctl login https://regency.example.com --ca-file ca.pem
echo "$TOKEN" | regencyctl login https://regency.example.com --token-stdin   # API token
regencyctl whoami
regencyctl logout
```

`login` creates a **context** (named after the server's host name, or
`--name`) and makes it the current one. Contexts are kept in
`~/.config/regency/config.yaml` (`%APPDATA%\regency\config.yaml` on
Windows, or the path in `REGENCY_CONFIG`). This file holds no secret and
can be shared. The tokens are kept next to it in `credentials.yaml`,
readable by you only.

```bash
regencyctl context list
regencyctl context use lab
regencyctl context rename regency.example.com prod
regencyctl context delete old
```

An `http://` server is refused unless it is on `localhost` or you pass
`--plaintext`: the CLI sends credentials, so it wants an encrypted
link.

**In CI, without files:** set `REGENCY_SERVER`, plus `REGENCY_TOKEN` (or
`REGENCY_TOKEN_FILE`) and optionally `REGENCY_CA_FILE`. Flags
(`--context`, `--server`, `--token-file`) win over environment
variables, and environment variables win over the files.

## Reading the fleet

```bash
regencyctl get hosts                         # every host and its state
regencyctl get hosts -l env=prod,role=~web   # label filters, as in the web client
regencyctl get hosts --state non_compliant
regencyctl get jobs --since-hours 2
regencyctl get assignments | states | sources | schedules | rollouts | pauses | approvals | instances | users | hooks | runbooks
regencyctl describe host web-01
regencyctl describe job <job id>
regencyctl describe runbook purge-logs   # files and commits of its scripts, last run
regencyctl logs <job id>                     # what the job did on its host
regencyctl logs -f <job id>                  # live
```

`-o` chooses the output: `table` (default), `wide`, `json`, `yaml`, or
`name` (ids only, for `xargs`). Fields in `json` and `yaml` keep the
names of the API's messages.

## Running

```bash
regencyctl run assess --assignment demo/web
regencyctl run apply --assignment demo/web --wait
regencyctl run apply -l role=web --waves 1,10%,50% --max-failures 0 --pause 10m
regencyctl run assess --host web-01 --ad-hoc attribute.yaml
regencyctl run apply --host web-01 --runbook recycle-myapp --input pool=MyAppPool
regencyctl cancel <job id>
regencyctl cancel --run <command id>
regencyctl host pause web-01 --reason "hotfix in progress" --for 4h
regencyctl host resume web-01
regencyctl approve <approval id> | reject <id> | withdraw <id>
regencyctl rollout continue|stop|stop-and-cancel|resume <rollout id>
```

Webhooks ([Webhooks](jobs-schedules.md#webhooks), permission `hook.manage`):

```bash
regencyctl hook create disk-full --runbook purge-logs -l '{role="web"}' \
  --input Days=7 --input-from Mount=labels.mountpoint --cooldown 30m
regencyctl hook rotate disk-full      # a new token, printed once
regencyctl hook delete disk-full
```

- When api asks for a confirmation (an Apply in progress by someone else,
  a paused host), a terminal asks you. In a script the command fails with
  exit code 5, unless you pass `--confirm-concurrent` / `--confirm-paused`.
- With `--ticket CHG-1234` (or `REGENCY_TICKET`), every command carries
  that [ticket](access.md#tickets) into the audit log. Instances that
  require one refuse commands without it.
- When your Apply becomes an approval request, the command prints the
  request's id.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | success (`run --wait`: every job ended compliant or remediated) |
| 1 | error (connection, server) |
| 2 | wrong usage |
| 3 | not signed in, not allowed, or a step pending (password to change, second factor to enrol) |
| 4 | not found |
| 5 | a confirmation is needed, change freeze, paused host |
| 10 | `run --wait`: some hosts are still non-compliant |
| 11 | `run --wait`: some jobs failed |
| 124 | `--timeout` reached |

## Shell completion

```bash
regencyctl completion bash > /etc/bash_completion.d/regencyctl
regencyctl completion zsh > "${fpath[1]}/_regencyctl"
```

## For AI agents: `regencyctl mcp`

`regencyctl mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server over stdio. The agent's MCP client starts it, signed in as the
current context (give the agent its own service account and token, with
the *agents* group, see [AI agents and safety](../paths/ai-agents.md)):

```json
{ "mcpServers": { "regency": { "command": "regencyctl", "args": ["--context", "agent", "mcp"] } } }
```

Tools: `whoami`, `list_hosts`, `describe_host`, `list_assignments`,
`list_jobs`, `get_run_log`, `run_assess`, `run_apply`, `run_runbook`
(a runbook by name with its inputs; also needs `runbook.run`).
`run_apply` and `run_runbook` require a reason. It runs at once only if the token's policies grant
`apply.unattended`. With `apply.request` only (the *agents* template),
the Apply becomes an approval request that a person must approve. The
server adds nothing to what the token may do: every call goes through
the API, its policies and its audit log.
