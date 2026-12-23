# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.21.0

Web client and runbook inputs.

## scheduler

- Runbook inputs without a `Default` are required (see frontend).

## runner

No change.

## recorder

No change.

## api

- The comment given with an Apply or a runbook run (`RunNowRequest.reason`)
  is kept in the audit log; it was dropped unless the run needed an approval.

## agent-gateway

No change.

## sourcesync

No change.

## notifier

No change.

## regencyctl

- Help and errors say *ticket*, as the option does (`--ticket`).

## frontend

- Items of a list are viewed, created and edited in a dialog above the list,
  which stays behind, slightly blurred: runbooks (and their run form),
  webhooks, schedules, desired states, assignments, sources, users and API
  tokens, policies, notification rules, credentials, secret providers. So
  are job logs and live views, a host's reports, REPL sessions and commands,
  an instance's effective configuration and the changes of the audit log.
  Escape, × or a click beside it closes a dialog, asking first when
  something was typed; errors show in the dialog.
- The sidebar entry *States* is now *Desired states*.
- Policies are a table; a policy's text opens in the dialog.
- Script editor: the dark theme uses the One Dark colours of the Zed editor;
  larger text and more space between lines in both themes.
- Raw content (YAML, JSON, TOML, scripts, Cedar policies) is edited in that
  editor and shown in its colours everywhere: desired states, vars, ad hoc
  attributes, REPL, policies, central configuration, reports, diffs,
  snippets to paste.
- One layout for every page: the title with its actions on the right, then
  the list. An item opens from its name; Delete is red everywhere, Apply is
  filled red everywhere. Explanatory texts are gone, labels and messages are
  short; confirmations are toasts.
- Shorter paths: *Assess*, *Apply* and *Pause Apply* at the top of a host's
  page and of its panel on the map; *Assess* and *Apply* on each row of Needs
  attention; the audit log filters as you type; lists refresh by themselves
  (no *Refresh* button); an assignment's compliance and comments are in its
  dialog; *Change freeze* and *Pause Apply* are dialogs.
- A host's page shows its desired state coloured with the last job's results,
  and hides what is empty (jobs in progress, certificate, REPL history).
- Running a runbook: hosts are picked by labels only (`host` is one), with the
  number of matching hosts; the reason is now a *Comment*, at the top. The
  runbook's own inputs are in a box of their own, prefilled with their
  defaults, each with its description and a control fitting its type (also
  in the schedule and webhook forms). What a field shows is what runs: a
  cleared text is empty, not its default.
- **A runbook input without a `Default` is required**, as a CloudFormation
  parameter; `Required` no longer matters. An input with neither used to be
  left unset: give it a `Default` to keep it optional (applied by api, the
  scheduler and the web client).
- *Change reference* is now *Ticket*, the name used by the audit log,
  `regencyctl --ticket` and `require_ticket`.
- Everything a page names is a link to it: sources, desired states,
  assignments, runbooks, schedules, webhooks, hosts, credentials, secret
  providers, accounts, shipped roles, service instances. The item opens
  above the page you are on, which stays as it is. Host counts,
  label selectors and labels lead to those hosts, a job's origin to its
  schedule, webhook or run, a ticket to everything done under it.
- Sources: *Items* counts the hosts, desired states, assignments and runbooks
  of each source, each leading to them.
- A host opens above the page you are on, like every other item
  (`/hosts?open=<id>`; `/hosts/<id>` still works).
- An open item has its own address (`?open=…`), to share or bookmark.

## all-in-one

No change.
