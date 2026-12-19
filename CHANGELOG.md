# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.16.0

**Uninstall from the installer** (keeping the data or not), and no more
`admin` password that does not sign in after reinstalling over the data of
an earlier installation.

## scheduler

No change.

## runner

No change.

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

- `init` warns when the bootstrap admin already exists with another password
  than the configured one (an account kept from an earlier installation:
  the configured password does not sign in). A password changed by its user
  since is logged as such, without a warning.

## frontend

No change.

## all-in-one

- **Uninstall from the installer**, two ways: `--uninstall` removes regency
  and keeps its configuration, secrets and data (running the installer
  again brings everything back); `--uninstall --delete-data` deletes
  everything regency brought, after a confirmation (`--yes` skips it):
  RabbitMQ and CouchDB too when the installer installed them, otherwise
  only regency's accounts, queues and databases in them.
- **Earlier data found at install:** when CouchDB still holds the data of an
  earlier installation whose `/var/lib/regency` is gone, the installer no
  longer prints a generated `admin` password that does not sign in (the
  account kept its earlier password). It asks whether to reuse that data
  (default; also without a terminal) or delete it; `--reuse-data` /
  `--delete-data` answer without asking. Reused: the summary says `admin`
  keeps the earlier installation's password.
- The quick start's Uninstall section describes both ways, reinstalling
  over earlier data, and the manual steps.
