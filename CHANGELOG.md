# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.25.0

A simpler web client: the Live view and the REPL show less and lead straight to
hosts and assignments. Nothing to do when upgrading from 0.24.0.

## scheduler

No change.

## runner

No change.

## recorder

No change.

## api

- The start-page preference `attention` is gone: it is read as the default
  page (Live view).
- The map preference `links` is gone; stored values are ignored.

## agent-gateway

No change.

## sourcesync

No change.

## notifier

No change.

## regencyctl

No change.

## frontend

- **All hosts** in the label filters of the REPL, runbook runs, runbook
  schedules and webhooks: first suggestion of the empty field, or type `*` or
  `all`. An empty field still selects no host.
- The **Needs attention** page is removed, with its menu entry, its `g a`
  shortcut and its start-page choice. The top bar's host states all open the
  Hosts page filtered on that state; `/attention` redirects to Hosts.
- REPL results are simpler: progress bar, label filters and a plain list of
  hosts. Label statistics and the grouping of identical outputs are gone. A
  host's details are the tooltip of its name and of its tab. Its name, and
  the ⓘ of its tab, open the host above the map.
- The REPL's bottom panel lists the hosts the **next command** goes to, before
  anything is run (*not run*), apart from the session's other hosts, 100 per page.
- Live view: a click on a host opens it above the map, no longer in the right
  panel. A host found with the search box, or opened with `/?host=<id>`, is
  ringed and centred.
- Assignment cards on the Live view have **Assess**, **Apply** and **Edit**,
  which opens the assignment above the map (**Open** when it comes from Git).
  *Delete* is on the Assignments page only. *Run* and its ad hoc dialog are
  gone: use the REPL to run one attribute or one Ansible module.
- Assignment cards on the Live view show the assignment's **priority** and a
  compliance bar in place of the percentage circle. A new **Assignment order**
  panel, at the top left of the map, lists every assignment by priority.
- Simpler Live view toolbar: the *Links grouped / per host* choice, the
  *Fold / Unfold* button and *+ Assignment* are gone. Links are always grouped
  (hover a host or click a ribbon for the hosts' own links), a click on a
  group's caption still folds that group, and assignments are created on the
  Assignments page. The *REPL* button stays at the right end.
- The *REPL mode* banner over the map and the REPL panel's *Exit* are gone:
  *Exit REPL* in the toolbar leaves, asking first while commands are running.

## all-in-one

No change.
