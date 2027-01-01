# Hosts and labels

## Host definitions

A host definition gives regency everything it needs to reach a host:

| Field | Meaning |
|---|---|
| host id | the global identity of the host (unique across sources) |
| endpoint | address and port (`10.0.0.5:22`), or `localhost` |
| connection | `Ssh2`, `Sshoq` or `Localhost`, with secret references |
| labels | `key=value` pairs: they decide which [assignments](assignments.md) the host gets |
| runner pool | which runners reach it (default `default`) |
| host vars | variables for templates |

Definitions come from [sources](sources.md): Git repositories (read-only in
regency), the API, or the web UI: **Hosts → New host** (connection type
*SSH*, *SSHOQ* or *Regops agent*) for a host reached with the runners' key (SSHOQ
authenticates with the same key) or running the regops agent; a host's page (**Hosts →** the host) shows its
definitions; **Edit** and **New definition** open the same dialog,
prefilled (a localhost connection, a stored authentication or host key,
host vars and host lock are kept unless changed), and **Delete** removes
one.

The **Hosts** page lists every host, whether regency has seen it (it has
reports) or only defined it: a defined host that never ran shows as
*Never run* until its first job, and the *Defined by* column shows its
sources (`regops` for a host whose agent reports by itself, `—` for a host
known only from its reports). Deleting a definition never deletes the
host's history.

## The runners' SSH key

A runner with `[runner] ssh_key` set (the all-in-one and the packages set
it) generates an ed25519 key there at its first start and publishes its
public key; **Hosts → New host** shows the chosen runner pool's keys, with the command
authorizing it on a host. Runners of one pool on several machines each
have their own key at the same path: authorize every key of the pool. The
host definition refers to the key by its path (a `files` secret reference),
never by its content.

A host defined but never run has no state yet: it shows on the map and in
the Hosts table after its first job. Opening it (`/hosts?open=<id>`) already shows
its effective desired state, with Assess and Apply.

## Credentials

Instead of the runners' key, a host definition may name a **credential**
(`credential:{source}:{name}` in the catalog, managed on *Administration
→ Secrets* or created from *New host*): a secret reference with its kind
(SSH key + user, password, SSHOQ bearer token). The definition stores a
copy of the authentication, but the scheduler takes the credential's
current one whenever it builds a task: rotating a key means editing one
credential. A definition naming a credential that does not exist, or that
does not fit its connection (a token on an SSH host), is refused, and a
credential still named by hosts cannot be deleted. Host definitions from
Git sources cannot name credentials yet.

## Labels

Labels are what regency selects hosts by, as Loki selects streams and
Kubernetes selects pods: an [assignment](assignments.md) applies to the
hosts its label selector matches, so labelling a host is how it gets its
desired states (`role=web` → the `web` assignment). Runs, live views and
access policies select hosts the same way.

```text
{}                                   every host
{env="prod"}                         hosts labelled env=prod
{env="prod", role=~"web|api"}        ... whose role is web or api
{env="prod", role!="db"}             ... whose role is not db
{host="web-01"}                      one host
```

A host without the label reads as `""` (so `{env!="prod"}` includes hosts
without `env`). Every host also has **built-in labels**: `host` (its
id), `source` (the sources defining it; `=` holds if one of them
matches, `!=` if none does), `engine` (the automation engine checking
it: `embedded` for Regent, `ansible`; see
[Automation engines](automation-engines.md)) and `group` (its groups in
its Git source's Ansible inventory, several values like `source`; see
[Automation engines](automation-engines.md)). Hosts cannot set these
themselves.

Nothing is stored about which assignments a host gets: change a host's
labels, or an assignment's selector, and the hosts follow at once
(effective states, runs, the map, access policies). connection,
variables and runner pool belong to each host.

**Remove definition** (one per source on the host's page) never deletes the
host's history. To remove a host with its definitions, jobs and reports, use
**Delete**, on its row or on its page. A host defined in Git is removed there
first. A host that reports again (regops still running) comes back as a new
host.

## Conflicting definitions

The same host id may appear in several sources. Identical definitions merge
(their labels are combined). Different definitions mark the host
**conflicting**: it is flagged on the map and in the table, and no task is
built for it until the sources agree ([source][conflicting]).

## Runner pools

A pool is a set of runners serving some hosts — typically a network zone
(`dmz`, `factory-1`). Runners of a pool only take tasks of their pool, and
hold only the credentials of their hosts. Set the pool on a host
definition (in Git, on a whole `hosts/` file), or override it in a schedule.

## Host selectors

Assignments (and the orders running them) select their hosts with their
label selector. "Run now" and the live views can also name host ids,
`label=value` pairs, a label selector or assignments (`<source>/<name>`).
Everything is resolved when it fires: a host whose labels now match is
picked up by the next firing.

## The live views

- **Map** (home page): each host is drawn once. Hosts are grouped by the
  exact set of assignments selecting them (hosts without one in
  *(unassigned)*). A host has a state for each of its assignments, and
  its dot shows the worst of them ([Assignments](assignments.md)): grey
  when unassigned, never checked, or checked against an older version of
  an assignment. The map is a graph: each assignment a card (its hosts, its
  priority, and a bar of its compliant, not compliant and not checked
  hosts), with the
  hosts in the middle and the assignments around them, each near the hosts it
  selects; each
  group of hosts inside a light outline
  (point at it to see its assignments, one per line, and its counts), a small pie when folded. Links are
  *grouped*: one plain ribbon per group and assignment, as wide as its
  hosts, its arrow pointing from the assignment to the hosts it constrains. A ribbon
  is straight; **drag** it to bend it
  through a point (which then stays there, whatever you move), drag it elsewhere to add another one, or drag a point (the
  small circles shown on hover) to move it. **Double-click** a point to remove
  it, or the ribbon elsewhere to make it straight again. Hover or click an assignment's card to see, on each
  of its ribbons, how many hosts are in each state for it (Ctrl / Cmd +
  click selects several; Escape or a click on empty space drops them).
  Hover a ribbon to see the same statistics for that ribbon only. Hover a
  host, or click a ribbon, to see the hosts' own links,
  each coloured with the host's state for that assignment only; Escape
  closes them. In a
  group with both kinds, agent-based hosts (regops) are on the left and
  agentless ones (reached by runners) on the right: two half-ring lobes
  either side of the group, like ∞.
  **Assess** and **Apply** (an assignment's card) run that assignment's desired state only, on its hosts: the
  hosts' other assignments are not touched; Apply, which changes the
  hosts, stands out in orange.
  **Edit** opens the assignment above the map (**Open** when it comes from
  Git: read only). Once confirmed, the run opens in the right panel and
  is followed live: whether the command was accepted, LIVE then COMPLETED,
  a progress bar, counts and its hosts (those needing attention first;
  click one to see it). The browser keeps a run until all its jobs have
  ended: after a reload, or back from another page, its panel opens again,
  and a **Job in progress** button per run, at the right end of the
  toolbar, brings its panel back after closing it or looking at a host. A
  click on a group's card folds or unfolds its hosts (they glide back
  under it, or out of it). **Drag** a card, a host or a group of hosts
  (grab it anywhere inside its outline) to move it (a host then follows
  its group); drag empty space to pan. Pick several things
  with **Ctrl + click** (Cmd on macOS) or **Shift + drag** (a selection
  rectangle; with Ctrl it adds to the picked ones), then drag any of them
  to move them all; **Escape** or a click elsewhere unpicks everything.
  The browser remembers the arrangement, per display; **Auto-arrange**
  puts everything back in the automatic layout, and **Center** zooms and
  pans to fit the whole map in view without moving anything. A host with
  a job in progress (pending, running or cancellation requested) turns light blue
  until it finishes; so do the links (ribbons and per-host links) from the
  assignment that job runs (Assess / Apply) to that host. When a schedule fires, its assignment's card gets a clock badge
  on its corner (fired by a schedule, not by a click), a running
  outline (blue for Assess, orange for Apply), and its own bar
  starts again from zero and fills up as the hosts are checked
  ("336/2291 done"; the schedule and the counts on hover). Once every job
  of that firing has ended, the card shows its hosts' states as usual. Zoom with the wheel, pan by dragging;
  hovering a host shows a tip next to the cursor; clicking it opens the
  host above the map, which stays as it is. The right panel (a run, a
  group's labels, the REPL) floats over the map; drag its left edge to
  resize it. Agent-based hosts
  are diamonds ([Agent-based hosts](agent-based-hosts.md)).
- **Assignment order**: a panel at the top left of the map, under the search
  box, lists every assignment with its priority, in the order they are
  applied (lower first, then by name). Point at one to highlight its card,
  click it to open it. It folds, like the legend; the browser remembers it.
- **Map by labels**: the toolbar's first choice switches the map from
  *By assignment* (the graph above) to *By labels*. Pick label keys with
  **+**: hosts are drawn in boxes, one per value of the first key
  (`env=prod`, `env=dev`, …, then *env not set*), each split into boxes
  by the next key, and so on; hosts sit in the innermost boxes. Under
  its title, a box gives its host count, how many are not compliant, and
  the same compliance bar as an assignment's card. Drag a
  key's chip to change the nesting order, × removes it. Tick
  **Assignments** to show the assignments' cards above the boxes; their
  links are drawn only for the cards you click: a click shows a card's
  links, another click on the same card hides them, so several cards'
  links can be shown at once (Escape hides them all); each link is in
  the host's state for that assignment. The browser
  remembers the display.
- **Hosts**: a live table with filters, all applied together: a plain
  search (words found anywhere in the host's id, state, labels,
  assignments or error; no syntax), a state, an assignment (or
  *Unassigned*) and a label selector (`{kind=~"web|api", env!="dev"}`,
  written by hand or built from the hosts' labels, as on the Assignments
  page).
- **Host page**: state, failing attributes and needed remediations,
  certificate status (agent-based hosts), report history with full details,
  and its **effective desired state**: its assignments in order, each with
  its stack,
  Assess / Apply now, and its attributes, one folded row each, named after
  the attribute type and its name, tagged with the assignment each comes
  from.

## Pausing Apply on a host

During an incident you may fix a host by hand; the next scheduled Apply
would undo the fix. **Pause Apply** on the host page (like
`puppet agent --disable "reason"`): give a reason (shown to everyone) and
how long (1 hour to 1 week, or until resumed). While a host is paused:

- **Applies are skipped**, whether from a schedule, a run, or already
  queued when you paused it. Each skipped Apply is recorded as a job
  `CANCELLED` with "skipped: host paused by … : <reason>" (not a failure,
  no colour change) ([source][pause]).
- **Assess keeps running**: the host's colour shows how far it drifted
  from its desired state, which is what you need before resuming.
- **An Apply started by hand asks first** ("Apply is paused on some
  hosts… Apply anyway?"). Confirming needs the right to pause those hosts;
  the Apply then runs on them anyway.
- REPL commands are not affected (they are a person at work on the host).

The host shows an amber pause badge on the map, an *Apply paused* tag in
the Hosts table and the pause in its panel and hover tip. *Resume Apply*
on the host page ends the pause; a pause with an end stops counting by
itself at that time. Notification rules can send *Apply was paused on a
host* and *A host's pause expired*.

Pausing and resuming need the Cedar action `host.pause` (operators,
enforcers and admins in the shipped roles) and are audited like every
change. Agent-based hosts apply their own repository: a pause shows on
them but does not stop regops yet.

## Editing on the map

The map edits assignments and labels where they are drawn. A group of
hosts stands for the labels its hosts share; a selector is an AND of
filters, so making an assignment select more or fewer hosts can change
either the hosts or the selector, and the map asks which each time:

- **Connect:** drag from the handle at the bottom of an assignment's card
  to a group of hosts (or one host). *Label the hosts* sets on them the
  labels the selector's `key="value"` filters need (refused when another
  filter would still fail, e.g. a regex or a `!=`); *Change its selector*
  offers a selector matching the assignment's hosts and the new ones (the
  labels they all share, else a `host=~"…"` list), which you can edit.
- **Disconnect:** click a ribbon to select it, then its **×** (or press
  Delete). *Relabel the hosts* removes a label one of the selector's
  `=` / `=~` filters needs (pick which); *Change its selector* adds an
  exclusion (a label value only those hosts have, else `host!~"…"`).
- **Preview:** before anything is saved, each option lists, per
  assignment, the hosts that would join and leave it. It is computed by
  the browser from the labels it knows; the scheduler resolves selections
  again when it runs them.
- **A group's labels:** click inside a group of hosts: the labels they
  share, editable; applying changes them on every host of the group (same
  preview).
- **Assignments:** **Edit** on a card opens the assignment above the map.
  They are created and deleted on the Assignments page.

Relabelling writes a host's definition, and only when the host has exactly
one, from an API/frontend source: hosts defined in Git, by several sources
(changing one definition would make them conflict) or only by their regops
agent are left unchanged and listed with the reason. A label reported by a
regops agent cannot be removed this way (the agent would set it again):
change it in the agent's `[Regency] labels`. Assignments from Git sources
are read-only on the map too.

[conflicting]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/selector.rs#L316-L327
[pause]: https://github.com/regent-project/regency/blob/v0.29.0/scheduler/src/dispatch.rs#L478-L492
