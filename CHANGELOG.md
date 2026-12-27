# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Unreleased

## scheduler

No change.

## runner

No change.

## recorder

No change.

## api

- The map preference `flow` is gone; stored values are ignored.

## agent-gateway

No change.

## sourcesync

No change.

## notifier

No change.

## regencyctl

No change.

## frontend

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

No change.
