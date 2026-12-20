# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.17.0

**Raw REPL commands reach agent-based hosts** (regent-sdk 0.32.0, regops
0.21.0): a host managed by regops with `accept_tasks = true` and
`accept_raw = true` takes the REPL's raw shell commands through its agent
connection, like hosts reached over SSH.

Upgrading: scheduler and runners must run the same version (a runner
refuses tasks built with another regent-sdk and records why), so upgrade
them together; the all-in-one does. Hosts need regops 0.21.0 with
`accept_raw = true`; older agents keep refusing raw commands (recorded as
refused by the host's agent).

## scheduler

- Built with regent-sdk 0.32.0 (its tasks carry that version).

## runner

- A raw REPL command for an agent-based host is sent to its agent (through
  the agent gateway) instead of being recorded as *host unreachable*. Its
  output reaches the live view as it comes and its report is the same as
  over SSH (exit status, time limit, interrupt, no terminal). A host not
  connected fails at once (*host unreachable*); when the agent never says
  how the command ended (connection lost), the report says the outcome is
  unknown, with the output received so far. A raw command is never run
  twice.

## recorder

No change.

## api

No change.

## agent-gateway

- Forwards the end of agents' raw commands (`RawDone`) to the runner that
  sent them.

## sourcesync

No change.

## notifier

No change.

## regencyctl

No change.

## frontend

- REPL, raw mode: agent-based hosts whose agent accepts raw commands are
  targets; the others are listed as excluded with the reason (*takes no
  task from regency*, *takes no raw command (accept_raw)*).

## all-in-one

- Every change above.
- Book: *REPL → Agent-based hosts* describes both routes and the flow of a
  command through an agent; *Agent-based hosts* documents `accept_raw`;
  narrower flow schemas in the architecture overview and concepts pages.
