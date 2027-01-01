# Assignments and effective desired states

An **assignment** says what some hosts should look like: a **label
selector** (the hosts it applies to, in the style of Loki or Kubernetes),
a **priority** and a **stack of desired states**, like Helm values files
(`-f values.yaml -f prod.yaml`): the first state is the base, and each next
one overrides the previous ones. The result is the assignment's **final
desired state**.

| Field | Example |
|---|---|
| hosts | `{role=~"web\|api", env="prod"}` (`{}` = every host) |
| priority | `10` (order among a host's assignments, lower first; default 0) |
| desired states | `infra/nginx`, then `infra/nginx-prod` |

A host gets **every** assignment whose selector matches its labels, like a
Salt top file targeting grains or Ansible groups: adding the label
`monitoring="true"` to a host gives it the `monitoring` assignment, nothing
else to edit. Their final states add up into the host's **effective
desired state**. A host has a state **per assignment** (did it comply
with that assignment's state when last checked?), and its colour on the
map is the worst of them: a host is green when it complies with each of
its assignments, and nothing else.

Like the rest of the catalog, assignments come from a Git source
(`assignments/*.yaml`, read-only in regency, see [Sources](sources.md)),
the API, or the web UI: **Assignments** creates, edits and deletes them.
Its *Compliance* column counts the hosts that comply with each assignment and
those that do not; **Why?** lists the latter with the attributes that failed.
The desired states are picked from the catalog, so they are created first
(**Desired states**). On top, the assignment's properties: the priority (with the source
and name of a new assignment), its compliance over the last 30 days
([what failed on a day](compliance.md#compliance-history-and-trends)) and the
team's comments. Below, two columns, **Hosts** and
**Desired states**. The hosts are chosen with label filters, as in Grafana's Loki stream selector: key-value pairs
(`env = "prod"`), each shown as a chip once set, no braces. Type a pair, or
let the suggestions guide you: label keys, then operators, then the key's
known values, each with how many hosts have it (↑ / ↓, Enter or Tab to
accept, Ctrl+Space to show them again). A pair becomes a chip when a value
is picked or when you press Enter (`env=prod` works too); click a chip to
edit it, × to remove it, Backspace in the empty field to take the last one
back. No filter selects every host. The
stack is a numbered list, base first, each state overriding those above it:
drag a row to move it, the others show the new order meanwhile (or press
↑ / ↓ on its handle), × removes it. **+** lists the other desired states; type to narrow
the list. Below them, the left column lists the hosts the selector
selects, and **Final desired state** shows the result as you edit: the
suspected conflicts and every attribute with its origin. **Exceptions** leaves rules out on these
hosts, each with a reason ([Exceptions](compliance.md#exceptions)). Clicking an
assignment's name shows the result read-only.

![Creating an assignment in the web UI: in the dialog above the Assignments list, label filters env="prod", role="api" and region="eu-west-1", picked from the labels in use, narrow the matching hosts from 697 to 27; the desired state dataset/db is added, the final desired state lists its two attributes with where they come from, and the assignment is saved](../images/assignment.gif)

*Creating an assignment: three label filters select the production API hosts
of one region (27 of 697), and the desired state `dataset/db` gives the final
state, each attribute with where it comes from.*

## Selectors

| Matcher | Holds when |
|---|---|
| `key="value"` | the label equals `value` |
| `key!="value"` | it does not (a missing label reads as `""`) |
| `key=~"re"` | it matches the regular expression (anchored: the whole value) |
| `key!~"re"` | it does not |

All the matchers must hold. Every host also has the built-in labels
`host` (its id), `source` (the sources defining it, `regops` for a
reporting agent), `engine` and `group` (its Ansible groups):
`{host="web-01"}` is one host, `{group="webservers"}` an Ansible group.

Assignments can also be created, edited and connected to hosts on the
map, by relabelling hosts or changing a selector: see
[Editing on the map](hosts.md#editing-on-the-map).

## Overrides inside a stack: the last state wins

1. The states are taken in order, base first.
2. Their attributes are added in that order.
3. An attribute whose `Name` already came from an earlier state
   **replaces** it, in place: `nginx-prod` can override `nginx`'s attribute
   named `nginx workers`.
4. Unnamed attributes are always added.

The code: [`compose`][compose].

Each attribute of the final state shows the state it comes from and, if
it replaced attributes of the same `Name`, the states it overrides (like
`git blame`): `nginx workers` · `infra/nginx-prod` · *overrides
infra/nginx*.

## Several assignments on a host: they add up

A host's assignments are applied by **priority** (lower first, like the
`10-`, `20-` prefixes of a `conf.d` directory), then by name. Their final
states are added in that order, and each attribute shows the assignment it
comes from. An override is intended inside one stack, never between
assignments, so:

- an attribute **identical** to one of an earlier assignment (same content,
  whatever its `Name`, so a typo'd name is still caught) is applied once,
  marked *also in* the later assignments;
- the same `Name` with another content, or the same target with another
  content (service `httpd` *Started* in one assignment, *Stopped* in
  another; two different `LineInFile` on the same line of the same file) is
  a **conflict**: the host is *invalid* (amber on the map, the conflict
  named on its panel) and **no task is built for it** until an assignment
  or a state is fixed ([source][add-up]). To override on purpose, put both states in one
  stack.

"Baseline everywhere, nginx on the web hosts" is two assignments:
`baseline` on `{}` and `web` on `{role="web"}`. A web host that should not
get a baseline attribute is the case for one stack: `[baseline, web]` on
the web hosts, and `baseline` on `{role!="web"}`.

Two assignments with the **same priority and the same name** (from two
sources) cannot be ordered: saving one through the web UI or the API is
refused until the priority or the name of one of them is changed, a Git
source reports it as an error on the file, and a host they would both
select is *invalid*.

Each assignment has a revision (a hash of the assignment, its stack and its
states' revisions) ([source][revision]): it changes whenever one of them changes.

## Suspected conflicts

Inside one stack, regency points out what looks like a mistake, without
refusing it (saving and running stay allowed; the ⚠ marks the attributes
involved; between assignments the same cases are conflicts, see above):

- two attributes with different `Name`s acting on the same thing
  differently: service `httpd` *Started* in one, *Stopped* in another; a
  package present and absent; two `LineInFile` on the same line of the same
  file; two `Hostname`;
- the same attribute twice, under two names;
- an override changing an attribute's nature (a `Service` replaced by a
  `LineInFile` of the same `Name`).

To silence one, give both attributes the same `Name` (the later one then
overrides the earlier one), or remove one.

## What the colours mean

| State | Meaning |
|---|---|
| compliant / not compliant | the host's last check of an assignment, at its **current** revision |
| outdated | the last check was against an older version of the assignment: assess it again |
| unassigned | no assignment selects the host: nothing is checked on it (grey, never green) |
| invalid | conflicting or ambiguous assignments, or a state of a stack is missing (see above) |

The table applies to each assignment of a host; the host's own colour is
the worst of them (a host never checked against one of its assignments
stays grey). The host panel, page and hover tip list its state per
assignment; the host page also shows its assignments in order, each with
its stack, and the effective state's attributes, each tagged with its
state and assignment.

## Assess and Apply

Assess and Apply of an **assignment** (its card on the map, its row in
**Assignments**, a schedule) run that assignment's final state only, on the
hosts it selects: "apply this state, because these hosts carry these
labels". The hosts' other assignments are not touched, and their colours
for them do not change. This is safe because assignments never override
each other: an attribute set differently by two assignments is a conflict,
and a host with conflicting assignments gets no job at all.

Assess and Apply of a **host** (its page) run each of its assignments, one
job each.

Schedules reference an assignment, a mode and a schedule (see
[Running jobs and schedules](jobs-schedules.md)).

## Ad hoc attributes

To check or fix something once, without adding it to a desired state, use
the [REPL](repl.md) in *Regent* mode: it runs one attribute (Assess or
Apply) on the hosts you select and never changes a host's colour.

## Agent-based hosts

A host running regops joins assignments by the labels its agent reports,
but still applies the state of its own Git repository; regency warns when
that state differs from its effective state (see [Agent-based
hosts](agent-based-hosts.md#in-the-fleet-labels-assignments-freshness)).
Pulling the final state from regency needs a new regops release.

[compose]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/assignment.rs#L829-L890
[add-up]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/assignment.rs#L742-L819
[revision]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/assignment.rs#L406-L439
