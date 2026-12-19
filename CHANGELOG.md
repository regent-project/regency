# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.15.0

**The all-in-one serves its web UI over HTTPS by default**, with the
certificate it already generates for the agent gateway (built-in CA). Plain
HTTP is now an explicit choice: `PLAIN_HTTP=true`.

## scheduler

No change.

## runner

No change.

## recorder

No change.

## api

- `[api] plain_http`: serve plain HTTP even though `tls_cert` / `tls_key`
  are set (refused from security level 2 unless `tls_offloaded`).
- When api terminates TLS, a plain HTTP/1.1 request on its port is
  redirected (308) to the same URL over `https://`.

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

- **Web UI and API on `https://<machine>:8080`** (package, installer and
  image), with the server certificate generated at first start (the agent
  gateway's, signed by the built-in CA `/var/lib/regency/tls/ca.pem`).
  Browsers warn at the first visit: the installer prints the certificate's
  SHA-256 fingerprint to check, or import `ca.pem`. Upgrading an existing
  all-in-one switches it to HTTPS too, unless `/etc/regency/api.toml` was
  edited (the package then keeps it).
- `PLAIN_HTTP=true` (`/etc/regency/all-in-one.env` or the container's
  environment) keeps plain HTTP, e.g. behind a TLS proxy.
- `TLS_NAMES`: more names for the generated certificate (comma separated:
  a DNS alias, the Docker host's name).
- Installer option `--tls-names <n1,n2>` (`REGENCY_TLS_NAMES`): adds names
  to the certificate, at the first install or on an installed machine (a
  DNS entry made after the install); earlier names are kept, a new name
  renews the certificate with the same CA. The book's quick start shows it
  and the manual way.
- **Your own certificate for the web UI:** `/etc/regency/tls/web.pem`
  (chain) and `web.key`, picked at every start when both exist (else the
  generated one); `TLS_CERT_FILE` / `TLS_KEY_FILE` move them (containers).
  Installer options `--tls-cert <file> --tls-key <file>` check the pair
  (matching key, not expired) and install it, at the first install or
  later. The agent gateway keeps the built-in CA's certificate.
- api now reads its certificate from `/var/lib/regency/tls/web.{pem,key}`,
  written by regency-aio at every start: if you edited
  `/etc/regency/aio.toml`, add its new `[prepare.web_tls]` section, or api
  will not start.
- Book: upgrading and uninstalling the one-line install (regency alone, or
  with the RabbitMQ and CouchDB it installed, or only regency's part of a
  shared RabbitMQ / CouchDB) and the Docker quick start.
- Deleting `/var/lib/regency/tls/agent-gateway.{pem,key}` regenerates the
  certificate with the existing CA (it used to fail).
