# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.23.0

Approvals cover the content of runbooks.

## scheduler

- A runbook run, or an ad hoc attribute remediated by a runbook, uses the
  runbook sent with the run instead of the catalog's current one.

## runner

No change.

## recorder

No change.

## api

- **Approvals cover the runbook's content.** A request kept only the
  runbook's name: an edit made before the approved run started ran without
  having been approved. The request now holds the runbook as it was when
  asked. Upgrade api and scheduler together; requests pending during the
  upgrade still use the current runbook: withdraw them and ask again.
- An ad hoc attribute naming an unknown runbook is refused at once (the run
  was accepted, then dropped by the scheduler).

## agent-gateway

No change.

## sourcesync

No change.

## notifier

No change.

## regencyctl

No change.

## frontend

- The Approvals page shows the runbook a request will run, and says when it
  has been edited since.

## all-in-one

No change.
