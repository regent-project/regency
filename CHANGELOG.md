# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Unreleased

Documentation: the ready-made desired states (Linux base, ANSSI-BP-028 and
others) are in the [catalog](https://github.com/regent-project/catalog)
repository, no longer in regency's `packs/` folder. A Git source reading
`packs/ops` or `packs/anssi` must be changed to
`https://github.com/regent-project/catalog.git`, path `operations/linux-base`
or `security/anssi-bp-028`. Assignments must follow the new state names:
`sshd` is now `sshd-hardening`, `sshd-no-root-login` and `sshd-keys-only`;
`sysctl` is now `sysctl-network` and `sysctl-kernel`. A few rules were renamed
too: a waiver matching no rule any more is flagged on the host's page.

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

No change.

## frontend

No change.

## all-in-one

No change.
