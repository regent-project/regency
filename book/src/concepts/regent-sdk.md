# regent-sdk: core principles

regency does not invent its own configuration language: it runs
[regent-sdk](https://github.com/regent-project/regent-sdk), a Rust library
("configuration management as a library"). Everything regency does to a host
is a regent-sdk operation.

## Desired states and attributes

A **desired state** describes what a host should look like. It is a list of
**attributes**, each one a building block with its own typed parameters.
Every attribute, its parameters and a YAML example are in the
[attribute reference](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/index.html) (regent-sdk's API documentation;
each category below links to its part):

| Category | Attributes (examples) |
|---|---|
| [system](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/system/index.html) | services, users, groups, cron, hostname, storage |
| [package](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/package/index.html) | apt, yum/dnf, pacman, repositories |
| [utilities](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/utilities/index.html) | line in file, templates (Tera), ping, debug |
| [network](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/network/index.html) | iptables, DNS, DHCP |
| [probe](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/probe/index.html) | is it answering: `HttpCheck`, `TcpCheck`, `CommandCheck`, `ProbeCheck` (groups of probes) |
| [containers](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/container/index.html), [GPU](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/gpu/index.html), [observability](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/observability/index.html), [AI](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/ai/index.html) | Docker/Podman/Apptainer, NVIDIA drivers, Fluent Bit, OpenTelemetry Collector, Grafana Alloy, Ollama… |

Desired states are written in YAML (or built in Rust). YAML uses tags for
variants (`!Present`, `!Raw`…) and PascalCase keys:

```yaml
Attributes:
  - Name: nginx installed
    Become: !Sudo
    Detail: !Apt
      Package: nginx
      State: Present
  - Name: SSH root login disabled
    Become: !Sudo
    Detail: !LineInFile
      FilePath: /etc/ssh/sshd_config
      Line: !Raw PermitRootLogin no
      State: !Present
        Position: !InsertAfter EOF
```

## Remediation, re-check and runbooks

A desired state holds **attributes only**: everything in it can be
assessed. How an Apply remediates an attribute:

- with the attribute's **built-in logic** (install the package, write the
  line), or with a **runbook** it names (`Remediate: !Runbook { Name: …,
  Inputs: … }`), for what has no built-in fix;
- then the attribute is **checked again** (`Recheck`, on by default)
  ([source][recheck]): a runbook that ended well is not enough, the attribute's
  check decides whether the host is fixed. A remediation that fails is
  reported as failed, without a re-check;
- after **3 failed remediations** in a row (`RemediationLimit`, `0` = no
  limit), the next Applies leave the attribute non-compliant without
  touching it, and say so (*limit reached*) ([source][limit]), until someone resets the
  count (host page, *Failed remediations*).

A service reloads or restarts after a change declaratively, like Puppet's
`subscribe`:

```yaml
Attributes:
  - Name: nginx config
    Become: !Sudo
    Detail: !LineInFile
      FilePath: /etc/nginx/conf.d/app.conf
      Line: !Raw "client_max_body_size 20m;"
      State: !Present
        Position: !InsertAfter EOF
  - Name: nginx
    Become: !Sudo
    Detail: !Service
      Name: nginx
      State: Started
      ReloadOn: [nginx config]   # reloaded when "nginx config" was remediated in this Apply
```

An application that hangs without stopping is found by a probe and fixed
by a runbook:

```yaml
Attributes:
  - Name: myapp answers
    Become: !Sudo
    Detail: !HttpCheck { Url: 'http://localhost/myapp/health', Status: [200] }
    Remediate: !Runbook
      Name: recycle-myapp
      Inputs: { pool: MyAppPool }
```

A **runbook** holds **actions only** (scripts, service and IIS pool
operations, HTTP calls): no check, no idempotency of its own, run once per
trigger. It says where it runs (`From: Host` or `From: Runner`, mandatory),
declares typed inputs (`String`, `Number`, `Bool`, `List`, `Secret`), and
its scripts get them as environment variables (`REGENT_INPUT_<NAME>`,
`REGENT_HOST_ID`, `REGENT_ATTRIBUTE`, `REGENT_CHECK_OUTPUT`…) and as a JSON
file (`REGENT_CONTEXT_FILE`) ([source][runbook-env]). Success is the exit code; the first failing
line of a script stops it (`|| true` where you want otherwise), the first
failing action stops the runbook (`ContinueOnError: true` per action).

```yaml
Name: recycle-myapp
From: Host
Inputs:
  pool: { Type: String }
Actions:
  - Name: recycle
    Detail: !IisAppPool { Name: '{{ inputs.pool }}', Do: Recycle }
  - Name: log it
    Detail: !Script
      Interpreter: Pwsh
      Inline: Write-Output "recycled $env:REGENT_INPUT_POOL on $env:REGENT_HOST_ID"
```

Interpreters: `Sh`, `Bash`, `Pwsh` (PowerShell 7.3+), `PowerShell`
(Windows PowerShell 5.1), `Python`, `Cmd`. `Cmd` and Windows PowerShell 5.1
cannot stop at every failing line: prefer `Pwsh`. Inputs in detail, with an
example for each: [Writing runbooks](../operations/runbooks.md).

In regency, runbooks are catalog items (the *Runbooks* page, or a Git
source's `runbooks/` folder), named uniquely across the fleet, and can also
be run on their own on selected hosts (see
[Running jobs and schedules](../operations/jobs-schedules.md)).

On agent-based hosts (regops accepting tasks), a task sent by regency runs
its `From: Runner` runbooks on the runner that sent it: regops asks for
them over its channel, and the runner runs only what its own task holds.
A pass regops starts by itself (its repository's state, or the last state
received) has no runner: such runbooks are refused there, and the host
shows *needs a runner*. Remediation counts (`RemediationLimit`) are
regency's for every task it sends, agents included.

## Assess and Apply

regent-sdk works in two modes:

- **Assess** — a read-only compliance check. Each attribute compares the host
  with its desired state and lists the *remediations* that would be needed.
  Nothing is changed.
- **Apply** — assess, then apply the remediations, and check them again. A host
  that is already compliant is left untouched.

Operations are **idempotent** wherever possible: applying to a compliant host
twice does nothing the second time. This is what lets regency retry safely.

## Hosts and connections

A host is reached through a **connection**:

| Method | Use |
|---|---|
| `Localhost` | the machine running regent-sdk (regops uses it) |
| `Ssh2` | SSH (password or key; host key verification with `HostKey`) |
| `Sshoq` | SSH over QUIC/HTTP3 |

Windows hosts are supported for a growing set of attributes (services, users,
local groups, hostname, command checks, files and templates, IIS pools and
sites, Windows features) with the SDK's `windows` feature. The IIS, feature,
probe and runbook parts have not been exercised on real Windows hosts yet.

## Secrets are references

Credentials never appear in desired states or inventories: they are
**secret references** (`{ SecRef: ops_key, Provider: files }`) resolved by a
*secret provider* where the work runs (files, environment variables, AWS
Secrets Manager, Google Secret Manager…). regency enforces this: a
connection with an inline login and password is refused ([source][inline]).

## Tasks and reports

A **task** (`RegentTask`) bundles one host, one desired state and a mode
(Assess or Apply). It can be serialized, sent to a worker and run there; it
always returns an **report** (`RegentTaskReport`): the compliance status,
the remediations done (and the runbooks run), and any error. regency is, at heart, a
distributed system that moves tasks to runners and reports back to a
database.

## The host lock

On any host, several assessments may run at once, but a remediation runs
alone ([source][lock-mode]). regent-sdk enforces it with a lock taken **on the host itself**
(`flock` on Linux ([source][flock]), a lock file on Windows), shared by every regent process —
regency runners and the regops agent alike. A busy host makes the task fail
with "host busy", which is recorded like any other report.

[recheck]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/managed_host.rs#L1831-L1846
[limit]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/runbook/history.rs#L82-L90
[runbook-env]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/runbook/run.rs#L97-L134
[inline]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/validate.rs#L8-L40
[lock-mode]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/managed_host.rs#L817-L829
[flock]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/lock.rs#L238-L255
