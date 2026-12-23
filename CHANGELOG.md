# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.22.0

Updated to regent-sdk v0.36.0 (from v0.35.0).

## scheduler

- Tasks are built with regent-sdk 0.36.0: upgrade the runners in the same
  rollout. A runner still on 0.21.0 refuses these tasks and records an error
  report instead of running them (and the other way around).

## runner

- Runs tasks of regent-sdk 0.36.0 only (see scheduler).
- A runbook input without a `Default` is required, checked by regent-sdk
  itself; `Required` in a runbook is accepted and ignored.

## recorder

No change.

## api

No change.

## agent-gateway

- Agent-based hosts: upgrade regops to 0.25.0. An older regops still runs the
  runbooks it receives, but leaves an input that has no `Default` and no value
  unset instead of refusing the run.

## sourcesync

No change.

## notifier

No change.

## regencyctl

No change.

## frontend

No change.

## all-in-one

No change.
