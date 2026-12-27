# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.26.0

A smoother first start, after trying the quick start as a newcomer.

## scheduler

No change.

## runner

No change.

## recorder

No change.

## api

- The map preference `flow` is gone; stored values are ignored.

## agent-gateway

- The `REGENCY_AGENT_GATEWAY_*` variables work: they were silently ignored.
  The image sets `REGENCY_AGENT_GATEWAY_LISTEN=0.0.0.0:8443`, which now wins
  over `listen` in a mounted file: set the variable to use another port.

## sourcesync

No change.

## notifier

No change.

## regencyctl

- `init` ignores the `REGENCY_*` variables of other services instead of
  refusing to start (*unknown field `api`*).

## frontend

- REPL results: **Gather identical output** (off by default) shows them as
  `clush -b` does: hosts with the same output and exit status once, under
  their folded names (`web-[01-26] (26)`).
- **Add host** preselects the runners' key again: the dialog switched to
  *Credential* when it opened before the key was read, and stayed there.
- A host just added shows up in the Hosts list without reloading the page.
- The Live view of an instance without hosts or assignments says how to start,
  with an **Add host** button.
- Live view: when a schedule fires, its assignment's own bar starts again
  from zero and fills up as the hosts are checked, instead of being
  greyed out above a second progress bar.
- Live view: assignment cards show their compliance bar without the *X
  compliant*, *Y not compliant* line (the counts are on hover); the
  **Assignment order** panel shows priorities as the cards do (*priority 10*).
- Live view: the small arrows moving along the links are gone, with their
  *Moving links* choice in the Profile: a link's own arrowhead gives its
  direction, and blue shows a job in progress.
- Live view: a new default organization, hosts in the middle and assignments
  around them, each near the hosts it selects. What was moved by hand in the
  former one is forgotten.
- Live view: drag a link to bend it, as many times as needed: its points stay
  where they are put, whatever is moved, and are kept by the browser, like
  moved cards. Double-click a point to remove it, or the link to make it
  straight again.
- Live view by labels: a box's title no longer overlaps its host count in
  small boxes; its statistics are now under the title, with the same bar as an
  assignment's card.

## all-in-one

- A service's variable (e.g. `REGENCY_API_SESSION_TTL_SEC`) no longer keeps
  the all-in-one from starting.
