# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.14.0

Adding hosts from the web UI without hand-written JSON: **named
credentials** and **secret providers** are declared once on the Secrets
page and picked when adding a host (still references only: regency never
stores a secret's value), and the *Add host* dialog, now in steps, also
edits existing host definitions.

Nothing to do when upgrading: the new catalog item (`credential`) and the
new setting (`secret_providers`) are additive. regent-sdk unchanged
(0.31.1).

## scheduler

- D61: a host definition naming a credential gets that credential's
  current authentication when its tasks are built (a missing or unfitting
  credential leaves the authentication saved with the definition, logged).

## runner

- D62: secret providers declared on the Secrets page (files, env, AWS
  Secrets Manager, Google Cloud Secret Manager) for the runner's pool are
  added to its own `[secrets]` (a local provider of the same name wins)
  and followed without restart; a task uses the providers current when it
  starts. Cargo features `aws` and `gcp` (on by default). A cloud
  provider's own credentials come from the runner's environment (instance
  role, workload identity, `AWS_*`, `GOOGLE_APPLICATION_CREDENTIALS`).
- The instance status advertises the provider kinds the runner can use
  (`secret_provider_kinds`) and its local providers (`secret_providers`).

## recorder

- Stores the new catalog item `credential` (D61).

## api

- D61: catalog item `credential` (`kind` `ssh_key` / `password` /
  `token`, `username` for SSH keys, a secret reference, a description);
  host definitions may name one (`credential: <source>/<name>`) and get its
  authentication in the effective views. A definition naming a missing or
  unfitting credential is refused, and so is deleting a credential still
  named by a host.
- D62: setting `secret_providers` (name, kind, runner pools, AWS region,
  description), checked by `SetSettings`.

## agent-gateway

No change.

## sourcesync

No change.

## notifier

- Host definitions naming a credential are read like the scheduler's
  (D61); nothing else changes.

## regencyctl

No change.

## frontend

- Secrets page: *Secret providers* (D62: declared providers, kind, runner
  pools, AWS region, next to the runners' own and with a warning when a
  pool's runners cannot use a kind) and *Credentials* (D61: created,
  edited, deleted, with the hosts using each one).
- Hosts page: one label filter, next to *Add host* (the search, state and
  assignment filters are gone; a state from the masthead's counts shows
  as a removable chip).
- *Add host* dialog in steps: engine, runner pool and labels first (the
  labels field completes keys and values like the label filters), then
  the connection type (SSH, SSHOQ, regops agent), the host's fields (host
  vars included) and how runners log in: the pool's generated key or a
  credential, picked from the list or created on the spot. *Add the host*
  / *Issue a token* and *Close* at the top right. A regops host's labels
  go into its generated `[Regency]` section.
- Host page: *Edit* and *Add a definition* open the same dialog,
  prefilled; the raw JSON form below the definitions is gone. What the
  dialog does not show (a localhost connection, a stored authentication or
  host key, other host vars, the host lock) is kept as stored.

## all-in-one

- Ships the components above (its runner can use AWS and Google Cloud
  secret providers).
