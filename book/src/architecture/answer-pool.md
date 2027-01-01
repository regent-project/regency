# Answer pool

To check a host, regency runs many small read-only commands on it: is this
package installed, is this service active, what does this file contain.

The **answer pool** groups them. The controller (a runner, regops or `reg`)
first collects the questions of every attribute of the desired state, and asks
them all to the host in one script per user (the login user, `root` through
`sudo`) ([source][fill]). Only then does it go through the desired state: each attribute looks
for its answers in the pool first, and asks the host directly for what is not
there ([source][lookup]).

```mermaid
sequenceDiagram
    participant D as Desired state
    participant C as Controller
    participant H as Managed host

    Note over D,H: 1. Fill the answer pool
    D->>C: list of attributes
    Note over C: batch their questions<br/>into scripts
    C->>H: run the scripts
    H-->>C: all the answers
    Note over C: keep them in<br/>the answer pool

    Note over D,H: 2. Run the desired state
    loop each attribute
        D->>C: what it needs to know
        alt priority 1: answer pool
            Note over C: read it from<br/>the answer pool
        else priority 2: managed host
            C->>H: run the command
            H-->>C: answer
        end
        C-->>D: compliant or not
    end
```

Verdicts, reports and live view are the same, with less work for the host: one
`sudo` for many commands. The pool is part of regent-sdk (0.38.0
and later), so runners, regops and `reg` all use it. It is on by default
([source][pool-default]) and
needs nothing on the host but `sh`.

## Example: an Assess

The scripts, outputs and logs on this page were recorded on a Debian 13 host
reached over SSH.

The desired state has three attributes. On the host, `/etc/motd` was changed
by hand.

```yaml
Attributes:
  - Name: nginx package
    Become: !Sudo
    Detail: !Apt
      Package: nginx
      State: Present

  - Name: message of the day
    Become: !Sudo
    Detail: !Template
      Template: !InLine "Managed by regency\n"
      Destination: /etc/motd

  - Name: nginx service
    Become: !Sudo
    Detail: !Service
      Name: nginx
      State: Started
      Enabled: true
```

These attributes need eight commands (the source of [those of
`Template`][template-commands]). Five do not need `root`, even with
`Become: !Sudo`: they go in a first script, the other three in a second one.

### First script, as the login user

The command run over SSH is `sh -s 2>&1`. The script is sent on its standard
input ([source][script]):

```sh
printf '\nregent-4682D62100A13BF8 start\n'
exec 2>/dev/null
sh -c 'command -v '\''apt-get'\'' 2>&1' </dev/null
printf '\nregent-4682D62100A13BF8 0 %d\n' "$?"
sh -c 'command -v '\''dpkg'\'' 2>&1' </dev/null
printf '\nregent-4682D62100A13BF8 1 %d\n' "$?"
sh -c ''\''dpkg-query'\'' '\''-W'\'' '\''-f=${db:Status-Abbrev}\n'\'' '\''nginx'\'' | grep -q '\''^.i '\'' 2>&1' </dev/null
printf '\nregent-4682D62100A13BF8 2 %d\n' "$?"
sh -c 'systemctl is-active nginx 2>&1' </dev/null
printf '\nregent-4682D62100A13BF8 3 %d\n' "$?"
sh -c 'systemctl is-enabled nginx 2>&1' </dev/null
printf '\nregent-4682D62100A13BF8 4 %d\n' "$?"
exit 0
```

What the host sends back:

```text

regent-4682D62100A13BF8 start
/usr/bin/apt-get

regent-4682D62100A13BF8 0 0
/usr/bin/dpkg

regent-4682D62100A13BF8 1 0

regent-4682D62100A13BF8 2 0
active

regent-4682D62100A13BF8 3 0
enabled

regent-4682D62100A13BF8 4 0
```

### Second script, as root

The command is `sudo -n sh -c 'sh -s' 2>&1`:

```sh
printf '\nregent-688FCC4E82921680 start\n'
exec 2>/dev/null
sh -c 'test -f /etc/motd' 2>&1 </dev/null
printf '\nregent-688FCC4E82921680 0 %d\n' "$?"
sh -c 'test -f /etc/motd && cat /etc/motd' 2>&1 </dev/null
printf '\nregent-688FCC4E82921680 1 %d\n' "$?"
sh -c 'command -v '\''systemctl'\''' 2>&1 </dev/null
printf '\nregent-688FCC4E82921680 2 %d\n' "$?"
exit 0
```

```text

regent-688FCC4E82921680 start

regent-688FCC4E82921680 0 0
Changed by hand

regent-688FCC4E82921680 1 0
/usr/bin/systemctl

regent-688FCC4E82921680 2 0
```

### Reading the output

- `regent-688FCC4E82921680` is a **marker**, random for each script ([source][marker]): the
  content of a file cannot be mistaken for it.
- After each command, a line gives the marker, the command's number and its
  exit code. `regent-688FCC4E82921680 1 0`: command 1 ended with exit code 0.
- What comes before that line, up to the previous one, is the command's
  output. The line break just before the marker is not part of it
  ([source][reader]).
- What comes before `start` is ignored, such as a warning from `sudo`.
- Each command has its own `sh -c` and an empty input: a syntax error or an
  `exit` in one command does not affect the others.

### The pool

| Run as | Command | Exit code | Output |
|---|---|---|---|
| login user | `command -v 'apt-get'` | 0 | `/usr/bin/apt-get` |
| login user | `command -v 'dpkg'` | 0 | `/usr/bin/dpkg` |
| login user | `'dpkg-query' '-W' … 'nginx' \| grep -q '^.i '` | 0 | |
| login user | `systemctl is-active nginx` | 0 | `active` |
| login user | `systemctl is-enabled nginx` | 0 | `enabled` |
| root | `test -f /etc/motd` | 0 | |
| root | `test -f /etc/motd && cat /etc/motd` | 0 | `Changed by hand` |
| root | `command -v 'systemctl'` | 0 | `/usr/bin/systemctl` |

The pool holds raw answers ([source][raw-answer]), not verdicts: each attribute interprets them as if
it had just run the command. A command needed by several attributes is sent
once ([source][once]).

The live view and the run log show each command under its attribute, as
without the pool:

```text
[shop-01] ==> attribute #2: message of the day
[shop-01]     $ test -f /etc/motd
[shop-01]     exit 0
[shop-01]     $ test -f /etc/motd && cat /etc/motd
[shop-01]     | Changed by hand
[shop-01]     exit 0
[shop-01]     not compliant (1 remediation)
[shop-01] ==> attribute #3: nginx service
[shop-01]     $ systemctl is-active nginx
[shop-01]     | active
[shop-01]     exit 0
```

## Example: an Apply

A remediation changes the host, so the answers read before it may be wrong.
**The pool is emptied at the first remediation** ([source][emptied]), and filled again for the
attributes that follow. With the same desired state and the same drift:

1. The two scripts above fill the pool.
2. `nginx package` is compliant.
3. `message of the day` is not. The pool is emptied. The remediation and its
   re-check run directly on the host:

   ```text
   [shop-01]     -> remediation: Destination file content is wrong
   [shop-01]     $ printf 'Managed by regency\n' > /etc/motd
   [shop-01]     exit 0
   [shop-01]     $ cat /etc/motd
   [shop-01]     | Managed by regency
   [shop-01]     exit 0
   [shop-01]     remediation succeeded
   [shop-01]     $ test -f /etc/motd
   [shop-01]     exit 0
   [shop-01]     $ test -f /etc/motd && cat /etc/motd
   [shop-01]     | Managed by regency
   [shop-01]     exit 0
   [shop-01]     re-check: compliant
   ```

4. Two new scripts ask again what `nginx service` needs. As `root`:

   ```sh
   printf '\nregent-B7C67C9DD0871CB5 start\n'
   exec 2>/dev/null
   sh -c 'command -v '\''systemctl'\''' 2>&1 </dev/null
   printf '\nregent-B7C67C9DD0871CB5 0 %d\n' "$?"
   exit 0
   ```

   As the login user:

   ```sh
   printf '\nregent-4DC8B104F77EFE4B start\n'
   exec 2>/dev/null
   sh -c 'systemctl is-active nginx 2>&1' </dev/null
   printf '\nregent-4DC8B104F77EFE4B 0 %d\n' "$?"
   sh -c 'systemctl is-enabled nginx 2>&1' </dev/null
   printf '\nregent-4DC8B104F77EFE4B 1 %d\n' "$?"
   exit 0
   ```

After a remediation, the pool is filled for the next attribute only, then for
2, 4, 8… attributes as long as nothing changes ([source][window]). A new host, where nearly
everything is remediated, is not read in full after each change.

The pool is also emptied, in an Assess too:

- after a check that runs your own command (`CommandCheck`, or a `!Command`
  probe) ([source][own-commands]): it may have changed the host;
- after an attribute that waited with `Retries` ([source][retries]): the host may have changed
  meanwhile.

## What goes through the pool

| | |
|---|---|
| Pooled | `Apt`, `YumDnf`, `Pacman`, `Service`, `Template`, `LineInFile`, `User`, `Group`, `Hostname` |
| Run one by one | other attributes, your own commands, network checks, `Apt: !SystemUpToDate` (it refreshes the package lists), remediations and re-checks |
| Not concerned | runbooks, raw commands of the [REPL](../operations/repl.md), Ansible, Windows hosts |

## When something goes wrong

A command without an answer in the pool is run on the host by its attribute.
It costs time, never a wrong verdict.

| Case | What happens |
|---|---|
| a command fails | its exit code is its answer, as when run alone |
| a command is stuck (`cat` on a dead NFS mount) | after 30 s without output, the script is abandoned; the answers received are kept, the other commands run one by one, and the stuck one reaches its own attribute's timeout ([source][stuck]) |
| the connection is lost, or `sudo` refuses | the commands run one by one, and the attribute concerned reports the error |
| the login needs `su` with a password | no pool for these commands: the password takes the standard input ([source][su]) |

## On the host

`sudo` logs one line per script instead of one per command. The same Assess,
with the pool:

```text
admin : PWD=/home/admin ; USER=root ; COMMAND=/usr/bin/sh -c 'sh -s'
```

and without:

```text
admin : PWD=/home/admin ; USER=root ; COMMAND=/usr/bin/sh -c 'test -f /etc/motd'
admin : PWD=/home/admin ; USER=root ; COMMAND=/usr/bin/sh -c 'test -f /etc/motd && cat /etc/motd'
admin : PWD=/home/admin ; USER=root ; COMMAND=/usr/bin/sh -c 'command -v \'systemctl\''
```

If you audit `sudo` on your hosts, the detail of the commands is in the run
log. The `sudo` rights needed are the same: `sh` as root.

## Settings

Per host, in a `hosts/` file of a [Git source](../operations/sources.md) or in
an inventory of `reg`. The values shown are the defaults
([source][pool-settings]):

```yaml
Hosts:
  - Id: web-01
    Endpoint: 10.0.1.11:22
    AnswerPool:
      CommandsPerScript: 200   # more commands: several scripts
      SilenceTimeout: 30s      # without output for this long, a script is abandoned
```

To turn it off, for instance to find out whether it causes a problem:

```yaml
    AnswerPool: null
```

regops has no setting for it: the pool is always on, with the defaults.

[fill]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L146-L210
[lookup]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L383-L392
[pool-default]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/managed_host.rs#L151-L153
[template-commands]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/state/attribute/utilities/template.rs#L208-L221
[script]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L467-L485
[marker]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L171
[reader]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L514-L556
[raw-answer]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L547-L552
[once]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L154-L159
[emptied]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L310-L320
[window]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L287-L308
[own-commands]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/state/attribute/mod.rs#L246-L254
[retries]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/managed_host.rs#L2322-L2335
[stuck]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L189-L206
[su]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/transports/mod.rs#L780-L782
[pool-settings]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/pool.rs#L47-L71
