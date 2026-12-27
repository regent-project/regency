# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.26.2

Fixes found by following the first drift, HPC and Ansible guides as a newcomer.

## scheduler

No change.

## runner

No change.

## recorder

- Keeps the outcome of each Git source's last synchronization.

## api

- `ListCatalog`: a host definition also carries the labels regency computes
  for it (Ansible groups, Slurm, PBS and Kubernetes labels), in `computed`.

## agent-gateway

No change.

## sourcesync

- A source whose repository address was changed kept reading the former
  repository; it now reads the new one.
- An edited source is read at once, no longer at its next poll.
- The outcome of each synchronization of a Git source is published: when it
  was read, or why it could not be, and the files with errors.

## notifier

No change.

## regencyctl

No change.

## frontend

- Assignments, schedules, runbooks and webhooks count the hosts selected by
  Ansible group (`{group="web"}`) or workload-manager label
  (`{slurm_state="drained"}`): they showed no host, and Assess and Apply
  were disabled.
- Sources: a Slurm or PBS source read over SSH can be saved with the host
  written as documented (`!Ssh2`, `!Key`…); a runbook action takes such YAML
  too. *Last sync* shows when a Git source was read, or its error.
- A failed check shows what it found on its line (`exit 1: 61`), and the log
  no longer prints the script regency wraps checks in.
- **Apply** on a host's page asks first, as everywhere else.
- New items are no longer saved into a Slurm, PBS or Kubernetes source.

## all-in-one

No change.
