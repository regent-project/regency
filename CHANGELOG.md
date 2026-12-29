# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Unreleased

Fixes from running 0.26 and 0.27 on the lab.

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

## scheduler, runner, agent gateway, sourcesync, notifier, frontend, all-in-one

No change.
