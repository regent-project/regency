# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.29.0

Faster checks of agentless hosts, above all distant ones. Upgrade the
scheduler, the runners, sourcesync and the api together: they share the
regent-sdk version.

## runner

- Uses regent-sdk 0.38.0, like every component. **Faster:** the read-only
  commands of most attributes are sent to a host together. Checking a compliant
  host with 53 attributes takes 2.0 s instead of 15.7 s on a 50 ms network,
  0.7 s instead of 2.3 s on a 1 ms one. Same verdicts, reports and live view.
  `AnswerPool: null` in a host's definition turns it off.
- On the host, sudo logs one `sh -s` line for a group of commands; each command
  stays in the run's log.
- **Security, SSH with a `sudo` password:** the password was in the command
  line, which every user of the host can read. It is now sent on the command's
  standard input. Hosts reached over SSHOQ still get it the former way.
- **`Service` with `Enabled: false`** disabled the service, then enabled it
  again, at every Apply.
- `LineInFile` gets 5 seconds by default (was 1): on a slow network, it failed
  the whole Assess.
- Agents get these changes with regops 0.28.0.

## scheduler

Uses regent-sdk 0.38.0: upgrade it together with the runners, which refuse
tasks built with another version.

## recorder

Uses regent-sdk 0.38.0.

## api

Uses regent-sdk 0.38.0.

## agent-gateway

Uses regent-sdk 0.38.0.

## sourcesync

Uses regent-sdk 0.38.0. Hosts defined in Git accept `AnswerPool`.

## notifier

No change.

## regencyctl

No change.

## frontend

No change.

## all-in-one

Contains every change above.
