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
| [shell](https://docs.rs/regent-sdk/latest/regent_sdk/state/attribute/shell/index.html) | guarded commands (`Exec`: `Unless` / `Creates`) |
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

## Actions

Next to attributes, a desired state holds **actions**: commands with no
check, run because something changed (like Puppet's `refreshonly` exec,
Ansible's handlers or Salt's `onchanges`). Rule of thumb: what later steps
depend on is state (an attribute); what reacts to a change (reload,
restart, cache flush) is an action.

```yaml
Attributes:
  - Name: nginx config
    Become: !Sudo
    Detail: !LineInFile
      FilePath: /etc/nginx/conf.d/app.conf
      Line: !Raw "client_max_body_size 20m;"
      State: !Present
        Position: !InsertAfter EOF
  - Name: reload nginx
    Become: !Sudo
    OnChange: [nginx config]     # the default trigger: earlier attributes remediated in this run
    Action: !Command
      Cmd: systemctl reload nginx
```

- An action runs only on Apply, when one of its `OnChange` attributes was
  remediated in the same run (`Always: true` runs it on every Apply;
  `RunOnAssess: true` lets it run in Assess too).
- Its result never changes the host's compliance and the run always goes
  on; a failed action is shown on the job and the host (*failed actions*)
  and can be notified, unless it has `IgnoreErrors: true`.
- A command that must be checked belongs in the `Exec` attribute
  (`Cmd` with `Unless: <check command>` or `Creates: <path>`): assessed,
  and a failure counts like any remediation failure.

## Assess and Apply

regent-sdk works in two modes:

- **Assess** — a read-only compliance check. Each attribute compares the host
  with its desired state and lists the *remediations* that would be needed.
  Nothing is changed.
- **Apply** — assess, then apply the remediations, and verify them. A host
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
local groups, hostname, commands, files and templates) with the SDK's
`windows` feature.

## Secrets are references

Credentials never appear in desired states or inventories: they are
**secret references** (`{ SecRef: ops_key, Provider: files }`) resolved by a
*secret provider* where the work runs (files, environment variables, AWS
Secrets Manager, Google Secret Manager…). regency enforces this: anything
carrying a plaintext credential is refused.

## Tasks and reports

A **task** (`RegentTask`) bundles one host, one desired state and a mode
(Assess or Apply). It can be serialized, sent to a worker and run there; it
always returns an **report** (`RegentTaskReport`): the compliance status,
the remediations or actions done, and any error. regency is, at heart, a
distributed system that moves tasks to runners and reports back to a
database.

## The host lock

On any host, several assessments may run at once, but a remediation runs
alone. regent-sdk enforces it with a lock taken **on the host itself**
(`flock` on Linux, a lock file on Windows), shared by every regent process —
regency runners and the regops agent alike. A busy host makes the task fail
with "host busy", which is recorded like any other report.
