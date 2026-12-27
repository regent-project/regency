# Quick start

One command gives you a complete regency on one machine, in either form:

- **on a Linux machine** (virtual machine, server): the installer script
  sets up RabbitMQ, CouchDB and the all-in-one package;
- **with Docker**: the **all-in-one image** (every regency service and the
  web UI in one container) plus single-node RabbitMQ and CouchDB.

> Both are for trying regency: one node, generated secrets, HTTPS with a
> certificate from regency's own CA (see [HTTPS](#https) below). See
> [Deployment](../deployment/overview.md) for production.

## On a Linux machine: one-line install

```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh | sh
```

Requirements: x86_64, systemd, and Debian 13+, Ubuntu 24.04+, RHEL 10 (or
Rocky, Alma, CentOS Stream, Oracle Linux 10) or Fedora 40+ (best effort:
CouchDB publishes no Fedora packages, its RHEL 10 ones are used); root or
sudo; ports 8080 and 8443 free.

The script:

1. installs RabbitMQ 4 (Team RabbitMQ's repositories) with the management
   and stream plugins, listening on localhost only, and an admin account
   `regency-admin`;
2. installs CouchDB 3 (Apache's repositories), single node, on localhost
   only, with an admin account;
3. installs the `regency-all-in-one` package of the release (checked
   against the release's `SHA256SUMS`), writes the admin credentials to
   `/etc/regency/all-in-one.env` (readable by root and the `regency`
   group; only `regencyctl init` uses them);
4. starts `regency-all-in-one` and waits until it is ready, then prints the
   web UI's address, the generated password of `admin` (shown once) and
   the fingerprint of the web UI's certificate.

Options go after `sh -s --`:

```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh \
  | sh -s -- --version 0.14.0 --admin-password 'choose-a-password'
```

| Option | Environment variable | Meaning |
|---|---|---|
| `--version <x.y.z>` | `REGENCY_VERSION` | release to install (default: the latest) |
| `--package <file>` | `REGENCY_PACKAGE` | install this `regency-all-in-one` `.deb`/`.rpm` instead of downloading one |
| `--admin-password <pw>` | `REGENCY_ADMIN_PASSWORD` | initial password of `admin` (first install only) |
| `--tls-cert <file>`, `--tls-key <file>` | `REGENCY_TLS_CERT`, `REGENCY_TLS_KEY` | your own certificate for the web UI; see [Your own certificate](#your-own-certificate) |
| `--tls-names <n1,n2>` | `REGENCY_TLS_NAMES` | more names (DNS names, IP addresses) for the web UI's certificate, e.g. the DNS entry you make for this machine; see [A DNS name for your server](#a-dns-name-for-your-server) |
| `--no-start` | | install and configure only |
| `--reuse-data`, `--delete-data` | | data of an earlier installation found (see [Reinstalling over earlier data](#reinstalling-over-earlier-data)): reuse it or delete it without being asked |
| `--uninstall` [`--delete-data` [`--yes`]] | | remove regency, see [Uninstall](#uninstall) |

Running it again is safe: it keeps the generated credentials and upgrades
regency to the requested (or latest) release. A RabbitMQ or CouchDB already
installed on the machine is **reused, not reconfigured**: the script only
enables the RabbitMQ plugins and adds its own admin accounts (for CouchDB,
give an existing one with `COUCHDB_ADMIN_USER` / `COUCHDB_ADMIN_PASSWORD`
if you prefer).

Then continue with [Log in](#log-in): <https://your-machine:8080>.
Logs: `journalctl -u regency-all-in-one -f`.

To upgrade it later or remove it: [Upgrade](#upgrade), [Uninstall](#uninstall).

## With Docker

Requirements:

- Docker with the compose plugin
- ports 8080 (web UI and API) and 8443 (agent gateway for regops agents) free

Start:

```bash
git clone https://github.com/regent-project/regency.git
cd regency
REGENCY_ADMIN_PASSWORD='choose-a-password' \
  docker compose -f deploy/compose/quickstart.yaml up -d
```

`latest` is the newest release; to stay on one, set
`REGENCY_AIO_IMAGE=ghcr.io/regent-project/regency-aio:<version>`.

To use an image you built yourself instead of the published one:

```bash
docker build -f deploy/docker/Dockerfile --target aio -t regency-aio:local .
REGENCY_AIO_IMAGE=regency-aio:local REGENCY_ADMIN_PASSWORD='choose-a-password' \
  docker compose -f deploy/compose/quickstart.yaml up -d
```

On first start, the container:

1. generates every service account password, the session and enrollment
   keys, a built-in CA with a certificate for the agent gateway (naming
   `localhost`, `regency` and the machine's hostname, FQDN and IP
   addresses) and the runner's SSH key (all kept in the `regency` volume);
2. runs `regencyctl init`: RabbitMQ users, permissions and queues, CouchDB
   databases, users and security, the bootstrap admin;
3. starts every service under its own least-privilege account.

Follow it with `docker compose -f deploy/compose/quickstart.yaml logs -f regency`
(one JSON object per line). Without `REGENCY_ADMIN_PASSWORD`, a random
password is generated and printed **once** in these logs (`bootstrap-admin`).

## HTTPS

At first start, regency generates its own CA and one server certificate
signed by it, used by the web UI and API (port 8080) and by the agent
gateway (port 8443). The certificate names `localhost`, `regency`, the
machine's hostname, FQDN and IP addresses (in Docker: the container's),
plus the names in `TLS_NAMES` (comma separated: a DNS alias, the Docker
host's name).

Your browser does not know that CA, so it warns at the first visit. Either
check the certificate's SHA-256 fingerprint (printed by the installer, or
`openssl x509 -in /var/lib/regency/tls/agent-gateway.pem -noout -fingerprint -sha256`)
against the one the browser shows, or import `/var/lib/regency/tls/ca.pem`
into your browser or system trust store. A plain `http://` address on port
8080 is redirected to `https://`.

To serve the web UI with a certificate from your own CA instead, see
[Your own certificate](#your-own-certificate).

### A DNS name for your server

The usual way to keep a trial: create a VM, run the one-line install, then
add a DNS entry for it in your DNS server, e.g. `regency-srv.example.com`
pointing at the VM's address. Nothing else is needed for users to reach
regency at <https://regency-srv.example.com:8080>: regency answers on any
name, and *Hosts → Add host* gives regops agents a configuration for the
name in the browser's address bar.

The browser then warns for two reasons, both behind the same "proceed
anyway" page: it does not know regency's CA, and the certificate, generated
before the DNS entry existed, does not hold `regency-srv.example.com`.
Importing `ca.pem` alone does not silence the second one: add the name to
the certificate. Either way below, the new certificate is signed by the
same CA and keeps every name it had (enrolled regops agents keep working),
and regency restarts once.

**With the installer** (at the first install, or by running it again on an
installed machine; it also upgrades regency to the latest release unless
you give `--version`):

```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh \
  | sh -s -- --tls-names regency-srv.example.com
```

Names given in earlier runs are kept; give several at once with commas
(`--tls-names regency-srv.example.com,regency.example.com`). The summary
then shows `https://regency-srv.example.com:8080`.

**By hand** (package installed without the script, or without upgrading):

```bash
# names, comma separated (keep those already there)
sudoedit /etc/regency/all-in-one.env        # TLS_NAMES=regency-srv.example.com
sudo rm /var/lib/regency/tls/agent-gateway.pem /var/lib/regency/tls/agent-gateway.key
sudo systemctl restart regency-all-in-one
```

With Docker, set `TLS_NAMES` in the container's environment
(`TLS_NAMES=regency-srv.example.com docker compose -f deploy/compose/quickstart.yaml up -d`),
delete the same two files in the `regency` volume
(`docker compose -f deploy/compose/quickstart.yaml exec regency rm /var/lib/regency/tls/agent-gateway.pem /var/lib/regency/tls/agent-gateway.key`)
and restart the container.

Then, to get rid of the warning altogether, have your users' browsers (or
your machines' trust stores) trust `/var/lib/regency/tls/ca.pem`, or serve
[your own certificate](#your-own-certificate) for that name instead (no
`--tls-names` needed then).

### Your own certificate

With a certificate from your company's CA, or a public one (Let's
Encrypt…), browsers show no warning at all. It is used for the **web UI
and API** (port 8080). The agent gateway (port 8443) keeps the generated
certificate: browsers never see it, and regops agents are configured to
trust regency's CA (*Hosts → Add host* gives it to them).

What you need, on the regency machine:

- the certificate in PEM, the server certificate first, then its
  intermediate CA certificates (the "full chain");
- its private key in PEM, **unencrypted** (RSA or ECDSA);
- in the certificate, the names your users type (e.g.
  `regency-srv.example.com`).

regency looks for them at every start as `/etc/regency/tls/web.pem` and
`/etc/regency/tls/web.key`: when both exist they are served, when neither
does the generated certificate is (one without the other stops the start,
logged).

**At installation**, give them to the installer (paths on the machine):

```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh \
  | sh -s -- --tls-cert ./regency-srv.pem --tls-key ./regency-srv.key
```

It checks that the key matches the certificate and that the certificate has
not expired (when `openssl` is installed), copies both to `/etc/regency/tls/`
and shows your certificate's name in its summary.

**Afterwards**, either run the installer again with the same two options
(it restarts regency when the files changed; it also upgrades regency
unless you give `--version`), or copy them by hand:

```bash
sudo install -d -m 0750 -o root -g regency /etc/regency/tls
sudo install -m 0644 -o root -g regency regency-srv.pem /etc/regency/tls/web.pem
sudo install -m 0640 -o root -g regency regency-srv.key /etc/regency/tls/web.key
sudo systemctl restart regency-all-in-one
```

**Renewing** is the same: new files, then a restart. With certbot, a
deploy hook does it at each renewal:

```bash
sudo certbot certonly --standalone -d regency-srv.example.com \
  --deploy-hook 'install -m 0644 -o root -g regency "$RENEWED_LINEAGE/fullchain.pem" /etc/regency/tls/web.pem &&
                 install -m 0640 -o root -g regency "$RENEWED_LINEAGE/privkey.pem" /etc/regency/tls/web.key &&
                 systemctl restart regency-all-in-one'
```

(`--standalone` needs port 80 free on the machine for the challenge.)

**Back to the generated certificate:** delete both files and restart.

**With Docker**, mount them into the container, readable by its user
(uid 10001), and restart it:

```yaml
# compose.override.yaml, next to deploy/compose/quickstart.yaml
services:
  regency:
    volumes:
      - ./regency-srv.pem:/etc/regency/tls/web.pem:ro
      - ./regency-srv.key:/etc/regency/tls/web.key:ro
```

```bash
docker compose -f deploy/compose/quickstart.yaml -f compose.override.yaml up -d
```

`TLS_CERT_FILE` / `TLS_KEY_FILE` in the container's environment change
where it looks for them (e.g. secrets mounted under `/run/secrets`).

**Plain HTTP** only when you ask for it: `PLAIN_HTTP=true` in
`/etc/regency/all-in-one.env` (then `sudo systemctl restart
regency-all-in-one`) or in the container's environment
(`PLAIN_HTTP=true docker compose … up -d`), e.g. behind a reverse proxy
that terminates TLS. Passwords and sessions then cross the network in
clear text.

## Log in

Open <https://localhost:8080> (or your machine's name) and log in as
`admin`. The **Live view**
shows your fleet, empty for now. Regency is already able to manage hosts
both ways: **Hosts → Add host** gives the runner's public key to
authorize on hosts reached over SSH, and everything a regops agent needs
(enrollment token, CA certificate, its `[Regency]` configuration). Continue
with [First steps](first-steps.md), or try it on servers you already run,
without changing them: [Your first drift, read-only](first-drift.md).

## Upgrade

Read the release notes first (the GitHub release `v<version>`): before
1.0, a minor release (0.x.0) may ask you to do something, see
[Upgrades](../operations/upgrades.md). Downgrading is not supported: to go
back, restore a backup ([Disaster recovery](../deployment/modes.md#disaster-recovery)),
so take one first if the instance matters to you.

### On a Linux machine

Run the one-line install again. It upgrades regency to the latest release
(or to `--version <x.y.z>`), and nothing else:

```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh | sh
```

- The new package is checked against the release's `SHA256SUMS`, then
  installed over the old one; `regency-all-in-one` restarts by itself
  (services stop gracefully, at most about 30 s: runs in progress are
  cancelled between two steps, their jobs show it) and the script waits
  until it is ready again.
- Everything generated or configured is kept: data, secrets, the `admin`
  password, the CA and certificates (agents and browsers see no change),
  your own certificate, `/etc/regency/all-in-one.env`. Configuration files
  in `/etc/regency/` that you edited are kept as they are (the new
  version's are installed next to them only when you have not); the release
  notes say when an edited file needs a change.
- Options you give again (`--tls-names`, `--tls-cert`, `--tls-key`) apply as
  on a first install; options of earlier runs stay in effect.
- RabbitMQ and CouchDB are **not** upgraded by the script: they get the
  updates of their own repositories with the system's (`apt upgrade`,
  `dnf upgrade`). For a new RabbitMQ minor or major version, follow
  RabbitMQ's upgrade notes (feature flags) before upgrading.

Without the script (a machine without Internet access, for example),
download `regency-all-in-one` from the release page and install it the same
way: `sudo apt install ./regency-all-in-one_<version>-1_amd64.deb` or
`sudo dnf install ./regency-all-in-one-<version>-1.x86_64.rpm`.

The running version: *Administration → Services* in the web UI, or
`dpkg -s regency-all-in-one | grep Version` (`rpm -q regency-all-in-one`).

### With Docker

```bash
docker compose -f deploy/compose/quickstart.yaml pull
docker compose -f deploy/compose/quickstart.yaml up -d
```

With `REGENCY_AIO_IMAGE` set to a version, change it to the new one first.
The `regency` volume keeps data, secrets and certificates.

## Uninstall

### On a Linux machine

The installer removes regency too, in one of two ways.

**Keep the data** (to reinstall later, or move to another release by hand):

```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh | sh -s -- --uninstall
```

It removes the `regency-all-in-one` package (which stops the service) and
keeps everything else: `/etc/regency` (configuration, RabbitMQ and CouchDB
admin credentials, your own certificate), `/var/lib/regency` (secrets, CA,
runner SSH key, Git clones) and regency's data in RabbitMQ and CouchDB,
which keep running. Running the installer again brings it all back: same
hosts, history, accounts, admin password, CA and keys.

**Delete everything**, for good:

```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh | sh -s -- --uninstall --delete-data
```

It lists what it is about to delete and asks you to type `delete` (`--yes`
skips the question, e.g. in a script without a terminal), then removes:

- regency: its package, `/etc/regency`, `/var/lib/regency` and the
  `regency` system account;
- RabbitMQ and CouchDB **when the installer installed them**: packages,
  repositories, data, logs and accounts;
- when they **were already there** (the installer reused them): only what
  regency created in them (RabbitMQ accounts `regency-*`, queues, streams
  and exchanges `regency.*`; CouchDB databases `regency_*`, accounts
  `regency-*`, and the admin accounts the installer added). They keep
  running.

Back up first if you may come back
([Disaster recovery](../deployment/modes.md#disaster-recovery)): agents and
browsers will not trust a new installation's CA, and every regops agent
enrolls again. Neither way touches your managed hosts: they still authorize
the runner's SSH key (remove the line ending with `regency-runner-default`,
or `regency-runner-ansible`, from their `authorized_keys`). On agent-based
hosts, remove regops: `sudo apt purge regops` (or `sudo dnf remove
regops`), then `sudo rm -rf /etc/regops /var/lib/regops`.

#### Reinstalling over earlier data

Deleting `/var/lib/regency` by hand while CouchDB keeps regency's data (for
instance removing only the package and that directory) leaves the data of
the earlier installation without its secrets. The installer notices it and
asks:

- **Reuse it** (the default, and the choice without a terminal): hosts,
  assignments, history and accounts come back. What depended on the lost
  secrets does not: `admin` keeps the **earlier installation's password**
  (the one in the new `/var/lib/regency/secrets/bootstrap-admin` does not
  sign in), second factors must be reset by an admin, regops agents enroll
  again, hosts authorize the new runner SSH key, browsers trust the new CA.
- **Delete it**: regency's databases, accounts and queues are deleted and
  the installation starts from scratch.

`--reuse-data` or `--delete-data` answers without being asked.

#### By hand

What `--uninstall --delete-data` does, for a machine where the installer
cannot run. **1. What regency created in RabbitMQ and CouchDB**, when they
were already there before regency and stay (the admin credentials are in
`/etc/regency/all-in-one.env`, so do this before step 2):

```bash
# RabbitMQ: accounts regency-*, queues and streams, exchanges regency.*
for u in $(sudo rabbitmqctl -q list_users --no-table-headers | awk '$1 ~ /^regency-/ {print $1}'); do
  sudo rabbitmqctl delete_user "$u"; done
for q in $(sudo rabbitmqctl -q list_queues name --no-table-headers | grep -E '^(regency|scheduler|runner|sourcesync|notifier)\.'); do
  sudo rabbitmqctl delete_queue "$q"; done
for x in $(sudo rabbitmqctl -q list_exchanges name --no-table-headers | grep '^regency\.'); do
  curl -fsS -u "<admin>:<password>" -X DELETE "http://localhost:15672/api/exchanges/%2F/$x"; done
# CouchDB: databases regency_*, accounts regency-* (CouchDB admin account)
c="http://<admin>:<password>@localhost:5984"
for db in $(curl -fsS "$c/_all_dbs" | tr -d '[]"' | tr , '\n' | grep '^regency_'); do
  curl -fsS -X DELETE "$c/$db"; done
for id in $(curl -fsS "$c/_users/_all_docs" | grep -o '"id":"org.couchdb.user:regency-[^"]*","key":"[^"]*","value":{"rev":"[^"]*"' \
    | sed 's/"id":"\([^"]*\)".*"rev":"\([^"]*\)"/\1?rev=\2/'); do
  curl -fsS -X DELETE "$c/_users/$id"; done
# the CouchDB admin account the installer added, if it did (last: $c may use it)
if sudo test -e /opt/couchdb/etc/local.d/95-regency-admin.ini; then
  curl -fsS -X DELETE "$c/_node/_local/_config/admins/regency-admin"
  sudo rm /opt/couchdb/etc/local.d/95-regency-admin.ini
fi
```

With regency in its own RabbitMQ virtual host (`[rabbitmq] vhost`, see
[Using a RabbitMQ or CouchDB you already run](../deployment/modes.md#using-a-rabbitmq-or-couchdb-you-already-run)),
`sudo rabbitmqctl delete_vhost <vhost>` replaces the queues and exchanges
part.

**2. regency itself:**

```bash
sudo apt purge regency-all-in-one        # or: sudo dnf remove regency-all-in-one
sudo rm -rf /var/lib/regency /etc/regency
sudo userdel regency; sudo groupdel regency 2>/dev/null || true
```

**3. RabbitMQ and CouchDB**, when the installer installed them (skip step 1
then: their data goes with them):

```bash
sudo systemctl disable --now rabbitmq-server couchdb
# Debian, Ubuntu
echo PURGE | sudo debconf-communicate couchdb >/dev/null
sudo apt purge rabbitmq-server couchdb 'erlang-*'
sudo rm -f /etc/apt/sources.list.d/rabbitmq.list /etc/apt/sources.list.d/couchdb.list \
  /usr/share/keyrings/com.rabbitmq.team.gpg /usr/share/keyrings/couchdb-archive-keyring.gpg
sudo apt update
# RHEL and compatibles, Fedora
sudo dnf remove rabbitmq-server couchdb erlang
sudo rm -f /etc/yum.repos.d/rabbitmq.repo /etc/yum.repos.d/couchdb.repo
# both: their data, configuration, logs and accounts
sudo rm -rf /var/lib/rabbitmq /etc/rabbitmq /var/log/rabbitmq \
  /opt/couchdb /var/lib/couchdb /var/log/couchdb /etc/couchdb
for u in rabbitmq couchdb; do sudo userdel "$u" 2>/dev/null; sudo groupdel "$u" 2>/dev/null; done
```

Step 2 alone (without 1 or 3) leaves regency's data in CouchDB: the next
installation finds it, see [Reinstalling over earlier data](#reinstalling-over-earlier-data).

### With Docker

```bash
docker compose -f deploy/compose/quickstart.yaml down       # stop, keeps data
docker compose -f deploy/compose/quickstart.yaml down -v    # deletes everything (volumes)
docker image rm ghcr.io/regent-project/regency-aio:latest rabbitmq:4.1-management couchdb:3.5
```

## What runs inside

| Process | Health port (inside the container) |
|---|---|
| recorder | 9091 |
| scheduler | 9092 |
| runner (pool `default`) | 9093 |
| api (+ web UI, port 8080) | 9094 |
| agent gateway (port 8443) | 9095 |
| sourcesync | 9096 |
| notifier | 9097 |
| runner (pool `ansible`, when ansible-core is installed) | 9098 |

The services run at security level 1 (authenticated) inside and outside:
the web UI and agent gateway use TLS, but nothing requires it, the links to
RabbitMQ and CouchDB are in clear text (on localhost with the installer)
and SSH host keys are not checked. Raising the levels is described in
[Security levels](../operations/security.md).
