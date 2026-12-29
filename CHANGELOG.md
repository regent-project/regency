# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.28.0

Fixes from running 0.26 and 0.27 on the lab. Upgrade the recorder first (see api).

New in the documentation: ANSSI compliance on 16 servers, checked before and
after by an independent scanner (OpenSCAP).

## api

- **API tokens created or revoked in quick succession are all kept.** The
  last one used to win: a token already shown stopped working. Upgrade the
  recorder first: an older one does not know these commands.
- **Central configuration:** a valid document is no longer refused ("missing
  field …") because the instance has unset options; clearing one works too.
- The first pause or cancel after a RabbitMQ restart works: the api
  reconnects instead of asking to retry.
- **Deleting a Git source deletes its schedules and policies**, which used to
  stay, enabled and impossible to delete. It needs `schedule.delete` and
  `policy.delete` on them. Those left by an earlier version can now be edited
  or deleted.
- Sessions: *Last used* is never before *Signed in*.

## recorder

- Writes API tokens one by one (`user.token_add`, `user.token_revoke`); an
  account edit keeps the stored tokens.
- Deletes a Git source's schedules and policies with it.

## regencyctl

- `logs -f` ends when the job does.
- `login --ca-file` accepts a relative path and stores the absolute one.
- Output piped to `head` no longer ends in a panic.
- `mcp`: a tool called without a required argument says which one;
  `run_apply` no longer runs without a reason.

## runner

- Uses regent-sdk 0.37.1, like every component. **Package checks:** a missing
  package no longer passes as installed on Fedora 41 and later, nor a package
  removed but not purged on Debian and Ubuntu: the next Assess may report
  hosts that were wrongly compliant.
- `Alloy` and `FluentBit` can be compliant on Debian 12 and later without
  `/etc/apt/sources.list`; `FluentBit` installs `gnupg` and `NodeExporter`
  installs `tar` when missing.
- Package installs get 10 minutes by default (was 1), full upgrades 30
  (was 5).
- Agents get these fixes with regops 0.27.2.

## scheduler

Uses regent-sdk 0.37.1: upgrade it together with the runners, which refuse
tasks built with another version.

## agent-gateway

Uses regent-sdk 0.37.1.

## sourcesync

Uses regent-sdk 0.37.1.

## notifier

No change.

## frontend

No change.

## all-in-one

Contains every change above.
