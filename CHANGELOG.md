# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.26.1

The container images of 0.26.0 were only partly published: use this release.

## scheduler

No change.

## runner

- The Ansible runner image takes its collections from their Git
  repositories, at pinned versions (`ansible.posix` 2.2.2,
  `community.general` 14.1.0): an Ansible Galaxy outage stopped the images
  of 0.26.0.

## recorder

No change.

## api

No change.

## agent-gateway

No change.

## sourcesync

No change.

## notifier

No change.

## regencyctl

No change.

## frontend

- Times are relative to the server's clock: on a computer whose clock was
  wrong, a report just received read *in 6 min*.

## all-in-one

No change.
