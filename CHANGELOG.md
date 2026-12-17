# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.14.1

**Container images for every component**, from the all-in-one to a lone
runner, are now published with each release to
`ghcr.io/regent-project/regency-<image>` (`<version>`, `<major>.<minor>`,
`latest`): the Docker quick start works without building anything.

## scheduler

No change.

## runner

- Image `regency-runner` and, with ansible-core, `regency-runner-ansible`.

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

- Image `regency-frontend` (the web client alone, on nginx).

## all-in-one

- Image `regency-aio`, used by `deploy/compose/quickstart.yaml`.
- Book: running one component on its own (a runner in another zone).
- Images run on Debian 13 (was 12) and are built from the release's
  binaries; `deploy/docker/docker-bake.hcl` builds all of them from source.
- Source builds of the images take `CARGO_BUILD_JOBS` (bake variable or
  build argument) to fit machines with little memory.
