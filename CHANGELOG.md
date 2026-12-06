# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.11.1

v0.11.0 was tagged but never released: its build pointed at an unpublished
regent-sdk and failed. v0.11.1 is the same release, built on the published
regent-sdk 0.30.0; the notes below are v0.11.0's.

**REPL mode.** A *REPL mode* button on the live view freezes the map
(every host in one grey, nothing moves) and opens a console in the right
panel, like ansible-console: pick hosts with a label selector or by
clicking them on the map, then run, on every selected host independently,
one **Regent** attribute (Builder or YAML, Assess / Apply), one **Ansible**
module call (`apt name=htop state=present`, Check / Run), or **raw** shell
commands typed in a terminal. A raw command runs as typed in an SSH
session: in a pseudo-terminal, with no automation engine and no host lock;
its output is kept as received (colours included) and shown as a terminal
would (when a host refuses the terminal, e.g. an SSH key with `no-pty`,
the command still runs without one, as `ssh -t` does, and the result says
*no terminal*). Results appear in a panel over the bottom of the map: on
the left the live progress bar, label filters, label statistics per
outcome and the matching hosts, grouped by identical answers (like
`clush -b`); on the right the output of the group or host looked at. Each
host is marked on the map. REPL commands run in the background of regular
jobs (their own queue and runner slots; a command not picked up within 60 s
expires) and are kept apart: never on the Jobs page, never a host's colour,
with their own history per host and an *Activity → REPL sessions* page.
The live view gains a second display, **By labels**: hosts in nested boxes
by the values of the label keys you choose.

Built on regent-sdk 0.30.0.

**Upgrading:** additive, no migration. Raw commands need the new Cedar
action `repl.raw` (admins only in the shipped roles); Regent / Ansible
commands need `repl.run` (operators and enforcers, with their own Assess /
Apply rights). Restart the recorder once so the new CouchDB views exist.

## scheduler

- Expands REPL commands into one task per selected host on the pool's new
  REPL queue (`regency.tasks.<pool>.repl`, 60 s TTL): raw commands as raw
  tasks, Regent / Ansible ones as ad hoc tasks whose host lock waits at most
  10 s (they report the host busy instead of waiting for a regular job).

## runner

- Consumes its pool's REPL queue apart from regular tasks, with its own
  slots: `[runner] repl_concurrency` (default 16).
- Runs raw commands through regent-sdk's `run_raw` (pseudo-terminal, no
  engine, no host lock); their output goes to the live view as it comes and
  with the report, cut at the `repl_output_max_bytes` setting. A host
  refusing the pseudo-terminal still runs the command, without one; the
  report says so. A raw command
  handed back by a runner is never run again (it may have run already).
- Regent / Ansible REPL commands stop at their time limit (`timeout`
  built-in, default 60 s).

## recorder

- Records REPL commands (job and report documents with their REPL block;
  raw output as the report's `output.bin` attachment) without touching the
  host's document; new views `repl_by_host`, `repl_by_session`,
  `repl_sessions`.

## api

- New RPCs `ReplRun`, `ListReplSessions`, `ListReplHistory`,
  `GetReplOutput`; `WatchLive` follows a REPL session (`session_id`) and
  carries raw output (`raw_output` entries).
- REPL jobs only appear in streams that name them (their job or session):
  not on the map, the Jobs page, host histories or host live views.
- Cedar actions `repl.run` and `repl.raw`; setting `repl_output_max_bytes`.
- `JobSummary.terminal_refused` and `ReplEntry.terminal_refused`: a raw
  command that ran without a terminal.

## agent-gateway

No change.

## sourcesync

No change.

## regencyctl

No change (the runner's existing queue rights cover the REPL queue).

## frontend

- *REPL mode* on the live view: frozen map, targets by selector or click,
  Regent / Ansible / Raw details, a terminal (history, `cd`, `timeout`,
  `clear`, `hosts`, `history`, `help`, Ctrl+C, Ctrl+L) and a result dot per
  host; results in a panel over the bottom of the map, in two columns:
  live outcome bar (a click on a part filters on it), label filters
  (suggesting only the session's hosts), label statistics per outcome
  (click a label to filter on it) and matching hosts grouped by identical
  answers on the left, the output of the group or host looked at on the
  right; explanations as tooltips.
- Live view *By labels*: hosts in nested boxes by the values of chosen
  label keys (drag to reorder), assignments' cards on request, their links
  drawn for the cards clicked.
- Label filters (REPL, assignments, Hosts page): key-value pairs as chips,
  with autocompletion of keys, operators and values (no braces, no
  Builder / Code switch).
- Host page: *REPL history*. *Activity → REPL sessions*.
- Settings: REPL output kept per host.

## all-in-one

- Every change above.
