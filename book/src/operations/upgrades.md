# Upgrades

regency has one version: every service, `regencyctl`, the web client and
the all-in-one package are released together (GitHub release `v<version>`).

**Before 1.0:** a minor release (0.x.0) may change configuration keys,
messages or stored documents without a migration tool; its release notes
list what to do, sometimes a reinstall. Patch releases (0.x.y) only fix
bugs. Compatibility guarantees come with 1.0.

- **Helm** (chart not released yet; from a clone): `helm upgrade regency deploy/helm/regency`;
  `regencyctl init` runs again as a hook.
- **One-line install** (all-in-one on one machine): run the installer
  again, see [Quick start → Upgrade](../getting-started/quick-start.md#upgrade).
- **Packages:** upgrade the packages; each service restarts itself
  (systemd). Run `regencyctl init` after upgrading `regencyctl`.
- **Images:** change the tags, restart.

Rolling upgrades are supported: during an upgrade, a service works with the
previous version of the others, so services can be upgraded one at a time.

When a version moves to another regent-sdk, a runner still on the other SDK
version refuses the tasks built with the new one, and records why, until it
is upgraded too; the next firing runs normally.

Read the release notes (`CHANGELOG.md`, the GitHub release `v<version>`)
for actions required by a version.
