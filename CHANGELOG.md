# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.24.0

Runbooks run existing scripts from Git repositories, unchanged
(regent-sdk 0.37.0).

**Upgrade the agents to regops 0.26.0 or later first:** an older one
refuses a runbook using the new fields. Upgrade every service together, as
tasks need the same regent-sdk on the scheduler and the runners.

## scheduler

- Runs a linked script with the files read from its Git source. A script never
  read is refused, with the reason.
- Tasks, jobs and reports name the version of the runbooks an Apply may run,
  with the commit of each script taken from Git.

## runner

- regent-sdk 0.37.0.

## recorder

- Editing a runbook's `Description`, `RunbookUrl` or `Guide` no longer
  marks hosts as outdated.

## api

- A script can be linked to a declared Git source: `Source`, `Ref` (tag or
  commit), `Entrypoint`, `Include`, `Exclude`. It needs `runbook.edit`, and
  `read` on the source. A source whose scripts are used by other runbooks cannot
  be deleted.
- New RPC `DescribeRunbook`: files and commit of the linked scripts, last read
  error, last run, and whether what runs changed since.
- New setting `runbook_files_max_bytes` (default 256 KiB, at most 1 MiB).

## agent-gateway

- regent-sdk 0.37.0.

## sourcesync

- Reads linked scripts at each synchronization, and within seconds of a link
  being saved. A failed read keeps the last good files. Tags are fetched too.
- Runbooks of a source's `runbooks/` folder can take several files
  (`Include`, `Exclude`).
- **Breaking:** in `runbooks/`, a script's `File` is now `Entrypoint`. Until
  it is renamed, the file is reported as an error and the runbook
  synchronized before stays in use.

## notifier

No change.

## regencyctl

- `get runbooks` and `describe runbook <name>`.

## frontend

- Runbook editor: a script is written here or taken **from Git** (source, tag
  or commit, entrypoint, files to include), with the files read, their commit
  and the last error. Arguments, working directory and other interpreters
  (`perl`, `ruby`…) too.
- `Description`, `RunbookUrl` and `Guide` (Markdown): edited with the runbook,
  shown in the run dialog, to approvers, and under the log of a failed run.
- A runbook shows its last run and whether it changed since; a job's log
  names the commit of the scripts it ran.
- *Settings*: size limit of a runbook's files.

## all-in-one

No change.
