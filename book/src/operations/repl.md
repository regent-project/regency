# REPL mode

REPL mode is regency's console, like `ansible-console`: you pick hosts, then
type commands that run on every one of them independently. It is meant for
investigating and one-off fixes, not for managing hosts: desired states,
assignments and schedules stay the way to do that.

![REPL mode in raw mode, on the map laid out by env and role: entering it turns every host grey; label filters env="prod", role="api" and region="us-east-1" select 26 hosts, ringed on the map; ping runs on all of them at once; the results panel shows the progress bar, label statistics per outcome and the matching hosts, and the terminals of several hosts are opened side by side, each following the next command](../images/demo-repl.gif)

## Entering and leaving

On the live view, **REPL mode** (toolbar) freezes the map: every host is
drawn in one grey whatever its state, and nothing moves or appears until you
leave. The right panel becomes the console. **Exit REPL** (the same
button) brings the map back to life. Commands still running go on and
stay in the history. The address keeps `?repl=1`, so a reload stays in REPL
mode.

## 1. Targets

- **Label filters**: label filters, as in Grafana's Loki stream selector: key-value pairs
  (`env = "prod"`), each shown as a chip once set, no braces. Type a pair, or
  let the suggestions guide you: label keys, then operators, then the key's
  known values, each with how many hosts have it (↑ / ↓, Enter or Tab to
  accept, Ctrl+Space to show them again). A pair becomes a chip when a value
  is picked or when you press Enter (`env=prod` works too); click a chip to
  edit it, × to remove it, Backspace in the empty field to take the last one
  back.
- **All hosts**, first suggestion of the empty field (or type `*` or `all`):
  every host, whatever its labels. Adding a label filter replaces it. An
  empty field selects no host.
- **Clicks on the map**: a click adds or removes a host. Clicked hosts are
  listed as chips and added to what the selector matches.

Selected hosts are ringed on the map. Hosts that match but no runner can
reach are crossed out (⊘), with the reason on hover: hosts defined
differently by two sources, and agent-based hosts without a host definition
whose agent takes no task from regency
([`accept_tasks`](agent-based-hosts.md)). *Raw* commands never reach
agent-based hosts yet. The count shown is a preview; the api resolves the selection again
when you send.

A command goes to every selected host at once, however many there are.

## 2. Mode

| Mode | Runs | Buttons |
|---|---|---|
| **Regent** | one attribute (or a few), with the Builder or as YAML | Assess, Apply |
| **Ansible** | one module call: `apt name=htop state=present` (a name without a dot gets `ansible.builtin.`), or YAML `Module:` / `Args:` / `Become:` | Check (check mode), Run |
| **Raw** | shell commands typed in a terminal | Enter |

Regent and Ansible commands run on any host, whatever its engine binding.
Ansible ones go to the Ansible runner pool and can use the modules of the
runner's collections (no repository). They are ad hoc: their results never
change a host's colour.

## Raw commands

A raw command runs **as typed**, as in `ssh -t host '<command>'`: through the
login user's shell, in a pseudo-terminal, with no automation engine. Type
`sudo` yourself when you need it; it must not ask for a password. The output
is kept as received, colours included ([source][raw-sdk]), and shown as a terminal
would.

- **No host lock**: like a person logged in on the host, a raw command may
  run during a regular job.
- **Independent lines**: each line is its own session. Only the directory
  carries over (`cd`), not variables, aliases or background jobs.
- **No input**: keystrokes do not reach a running command. A program waiting
  for input runs until its time limit or Ctrl+C.
- **Never twice**: a command handed back by a runner (runner stopped, broker
  link lost) is not run again, since it may have run already. It is reported
  as not run ([source][never-twice]).

The right panel holds the **targets**, the **mode** and the **action** (for
raw commands, the terminal's prompt). Built-in answers appear under the
prompt.

Built-ins, handled by the console itself:

| Built-in | Does |
|---|---|
| `cd <dir>` | runs `cd <dir> && pwd` on the hosts; the prompt moves when they all agree |
| `timeout <30s\|10m\|1h>` | time limit of the next commands (default 60 s, at most 24 h) |
| `clear` (Ctrl+L) | clears the terminal (not the history) |
| `hosts` | lists the selected hosts |
| `history` | lists the lines typed in this browser (↑ / ↓ browse them) |
| `help` | this summary |

Ctrl+C interrupts the running command: Ctrl+C is written to its terminal,
and the session is closed 5 s later if the command is still running.

## Results

Results appear in a panel over the bottom of the map (drag its top edge
to resize it; the map keeps its size and zoom), in two columns. The left
one holds the live bar, the label filters and the list of hosts. The right column shows the output of the host you pick.

In **Raw** mode the right column works like an editor's split view, to
compare hosts side by side:

- its first tab (in italics) shows what you pick in the left column, and
  changes with your next pick;
- **drag a host** from the left column onto the right one. Drop it in the
  middle of a box to add it there as a tab, near an edge to split the box:
  left or right side by side, top or bottom one above the other. The
  highlighted area shows where it will go. A box too small to split only
  takes tabs;
- a host's tab shows its outputs to every command of the session, newest
  first, and follows the next commands;
- drag a **tab** to another box (or an edge of one) to move it; close it
  with its × or a middle click. A box whose last tab closes goes away, and
  its neighbour takes the room;
- drag the line between two boxes to resize them.

The arrangement is kept in the browser for the session.

In the left column, hosts are listed by name in two groups:

- **Next command**: exactly the hosts your next command goes to. It follows
  the label selector and your clicks on the map, before anything is run. A
  hollow dot and *not run* mark a host without a result in this session;
- **Not targeted**: hosts that got an earlier command of the session but
  would not get the next one. Their output stays available.

Each group shows 100 hosts per page.

Above them:

- **label filters** (the same field as the targets) keep only some hosts;
- a **live bar**, like a run's progress bar, counts the hosts those filters
  keep by their latest outcome (succeeded, changed, failed, running,
  pending). The title, *Results (29 / 29)*, always counts every host of the
  session: done / total. Click a part to keep only those hosts, click it
  again to show all: for the failures in one region, filter on
  `region = "ap-southeast-1"` and click the red part.

Both only change what is listed, never who gets the command: a group hiding
hosts says so (*Next command · 2 of 5 shown*).

Click a host's row to show its commands' outcomes on the right, newest first, as
a terminal shows them; it is ringed on the map. Hover a host in the list, or
its tab, for its details: engine, state, agent, assignments, labels, last
report.

The host's name is a link: it opens the host's page above the map, the
session staying as it is. On a tab, the ⓘ does the same. Click anywhere else
on the row (or the tab) to see the output.

### Gathering identical output

Tick **Gather identical output** to read the results as `clush -b` prints
them. Off by default, remembered by the browser. The first tab on the right
then shows, for each command, newest first:

```text
web-[01-24] (24)
5.14.0-503.el9.x86_64
web-[25-26] (2)
5.14.0-427.el9.x86_64
db-01: exit status 127
```

- Nothing but the count of finished hosts appears until every host is done.
- Hosts are gathered when both their output **and** their exit status are the
  same. Successes come first, then by exit status; the largest group first.
- Host names are folded like ClusterShell's node sets, with their number.
- A host that printed nothing has no block. Non-zero exit statuses, time limits
  and errors are listed at the end.
- The label filters and the live bar apply: only the hosts kept are gathered.

Click a line of host names to highlight these hosts on the map, again to stop.
The other tabs still follow one host each.

Hovering a host on the map shows its own outcomes in this session.

Each host of the latest command also gets a small dot on the map:

| Dot | Means |
|---|---|
| hollow | pending |
| job colour | running |
| green | exit 0 / compliant |
| blue | changed / remediated |
| red | failed (non-zero exit, error, time limit) |

## Background work

REPL commands never get in the way of regular jobs:

- Each runner pool has its own **REPL queue**. A command not picked up
  within 60 s expires and never runs late.
- Runners give REPL commands their own slots: `[runner] repl_concurrency`,
  default 16.
- A Regent or Ansible REPL command still takes the host lock, which keeps an
  Assess or a second Apply from running during an Apply. It waits for the
  lock at most 10 s, then reports *host busy*. A regular job arriving while
  a REPL Apply holds the lock waits for it.

These limits in the code: [60 s and 10 s][repl-ttl].

## Agent-based hosts

A host managed by [regops](agent-based-hosts.md) can take *Regent*,
*Ansible* and *Raw* REPL commands.

When you send a command, regency picks a route for each host:

- **Over SSH / SSHOQ**: the host has a host definition with a connection.
  This is the route for every agentless host, and for an agent-based host
  that also has such a definition.
- **Through its agent**: the host has no such definition, and its regops
  takes tasks from regency (`accept_tasks = true` in its `[Regency]`
  section, off by default). The host has no inbound port to open: regops
  keeps a connection open to the agent gateway (gRPC, mutual TLS, outbound
  443), and the command comes back down that connection.

```text
REPL panel → api → scheduler (picks a route per host)
                       ↓
              RabbitMQ[REPL queue]
                       ↓
                    runner
         ┌─────────────┴─────────────┐
    SSH / SSHOQ               through its agent
         ↓                           ↓
  agentless host             RabbitMQ[agents]
                                     ↓
                    agent gateway (holding the host)
                                     ⇅ channel opened by
                                     ⇅ regops (mTLS, outbound)
                    regops: runs the attribute,
                    module or raw command
                                     ↓ report, kept on
                                     ↓ disk until sent
                              agent gateway
                     ┌───────────────┴──────────────┐
          RabbitMQ[agents.replies]          RabbitMQ[reports]
                     ↓                              ↓
           runner ("done";            recorder → CouchDB
           raw: output, end)                  ↓
                                        results panel
```

- The runner neither connects to the host nor holds the agent's
  connection. It hands the command to the agent gateway, through the
  broker, and waits for regops' answer. regops runs the command on the
  host itself, under the host lock like any Regent or Ansible command.
- The result looks the same whichever route a host took: the same
  dots and history.
- Hosts that can be reached neither over SSH nor through their agent (no
  connection, `accept_tasks` off, agent not connected) are crossed out (⊘)
  in the targets. If an agent loses its connection after you send the
  command, that host fails straight away with *host unreachable*. The
  failure is recorded and the command isn't retried.
- **Raw commands** go through the agent when its regops also accepts them
  (`accept_raw = true`, off by default, regops 0.21.0 or later). regops
  runs the line in a terminal as the user it runs as, without the host
  lock, and sends its output back as it comes, then how it ended (exit
  status, time limit, interrupt). These go back to the runner on
  `RabbitMQ[agents.replies]`, the left branch above. The runner makes the
  report itself, as over SSH: nothing goes through regops' disk spool.
  In raw mode, agent-based hosts whose agent doesn't accept raw commands
  are crossed out (⊘) with the reason. If the agent never says how a
  command ended (connection lost), the result says the outcome is unknown
  and keeps the output received so far. A raw command is never run twice.

## History and permissions

Every command is kept with the jobs, in the same monthly databases and with
the same retention, but apart from them. It never appears on the Jobs page
or in a host's job history. The **host page** has a *REPL history* section,
and **Activity → REPL sessions** lists every session with its commands. Raw
output is kept up to `repl_output_max_bytes` per host and command
(Settings, default 1 MiB, the beginning kept).

| Cedar action | Allows | Shipped roles |
|---|---|---|
| `repl.run` | Regent and Ansible commands (with `assess` / `apply.unattended` for the mode) | operators, enforcers, admins |
| `repl.raw` | raw commands (a shell on every selected host) | admins |
| `repl.read_raw` | reading raw commands' output (history, live, search) | operators, enforcers, admins |

Anyone who may read a host sees its REPL history. Raw output can hold
secrets printed on the host, so reading it also needs `repl.read_raw`:
without it, a raw command shows its input and result but *Output hidden*.

**Searching raw output:** *Activity → REPL sessions* has a search box
over the output of every raw command within retention, on every host and
in every session (only hosts whose output you may read). Terminal colours
and cursor moves are left out; each match lists its first five lines. One
search reads at most 5,000 commands' output (256 MiB), newest first: it
says when older output was not searched.

[raw-sdk]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/hosts/raw.rs#L1-L8
[never-twice]: https://github.com/regent-project/regency/blob/v0.29.0/runner/src/executor.rs#L608-L633
[repl-ttl]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/repl.rs#L26-L35
