# Packages (deb, rpm)

Every GitHub release (`v<version>`) has a `.deb` and an `.rpm` (amd64) of:

- each service: `regency-scheduler`, `regency-runner`, `regency-recorder`,
  `regency-api`, `regency-agent-gateway`, `regency-sourcesync`;
- `regencyctl` and `regency-frontend` (the web client's files);
- `regency-all-in-one`: all of them on one host (see below).

They install on Debian 13, Ubuntu 24.04, RHEL 10, Fedora 40 and newer (glibc
2.39 or newer). RabbitMQ and CouchDB are not packaged: install them
first ([RabbitMQ and CouchDB](infrastructure.md)).

## All-in-one: regency on one host

The [one-line installer](../getting-started/quick-start.md#on-a-linux-machine-one-line-install)
does all of this, RabbitMQ and CouchDB included. By hand:

```bash
v=0.14.0   # the release you downloaded
sudo apt install ./regency-all-in-one_${v}-1_amd64.deb    # or:
sudo dnf install ./regency-all-in-one-${v}-1.x86_64.rpm
```

It installs every binary, the web client and a ready configuration, run by
one systemd unit, `regency-all-in-one` (not highly available). Tell it
where RabbitMQ and CouchDB are, with admin credentials (used once, by
`regencyctl init`, to create regency's own accounts), in
`/etc/regency/all-in-one.env`, then:

```bash
sudo systemctl enable --now regency-all-in-one
journalctl -u regency-all-in-one -f
```

At first start it generates the services' passwords, keys, a built-in CA and
a server certificate in `/var/lib/regency`, runs `regencyctl init`
and starts every service. The web UI is on `https://<machine>:8080`, with
that certificate ([HTTPS](../getting-started/quick-start.md#https); plain
HTTP only with `PLAIN_HTTP=true` in the env file; a DNS name made for it
later: [A DNS name for your server](../getting-started/quick-start.md#a-dns-name-for-your-server);
your own certificate: [Your own certificate](../getting-started/quick-start.md#your-own-certificate))
(user `admin`; the
initial password is `REGENCY_ADMIN_PASSWORD` from the env file, or generated
and logged once). Agent-based hosts reach the agent gateway on port 8443. It runs at
security level 1; the configuration of each service is in
`/etc/regency/<service>.toml`.

`regency-all-in-one` conflicts with the per-service packages (same files).

## One package per service

```bash
v=0.14.0   # the release you downloaded
sudo apt install ./regency-api_${v}-1_amd64.deb ./regency-frontend_${v}-1_all.deb
sudo dnf install ./regency-runner-${v}-1.x86_64.rpm
```

A package installs:

| File | Purpose |
|---|---|
| `/usr/bin/regency-<service>` | the binary |
| `/lib/systemd/system/regency-<service>.service` | systemd unit (user `regency`, hardened) |
| `/etc/regency/<service>.toml` | configuration template (kept on upgrade) |

Services are **not started** at installation: their template is at security
level 3 and lists every key to fill (broker and database URLs, credentials,
TLS material). Edit it, then:

```bash
sudo systemctl enable --now regency-api
journalctl -u regency-api -f
```

A service refuses to start, listing what is missing, when its configuration
is weaker than its security levels; systemd does not restart it in a loop
for that (exit status 2). It **is** restarted after any other exit,
including the planned exit that applies a new central configuration.

### Secrets and TLS files

Keep secrets in files readable by the `regency` user only, for example:

```bash
sudo install -d -o regency -g regency -m 0700 /etc/regency/secrets /etc/regency/tls
```

and reference them in the configuration:
`password = { SecRef = "/etc/regency/secrets/api.rabbitmq" }`.

### Where the runner can read files

Every unit, `regency-all-in-one` included, runs as the `regency` user in
a systemd sandbox (`PrivateTmp=yes`, `ProtectHome=yes`,
`ProtectSystem=strict`). A file only counts if the service itself can
see and read it:

- **`/tmp` and `/var/tmp` are the service's own**, empty: a file you put
  in `/tmp` is not there for the runner.
- **`/home`, `/root` and `/run/user` are hidden.**
- The file must be readable by the `regency` user.

Otherwise a job ends in `Failed to get secret: '<path> : No such file or
directory (os error 2)'`, although `ls <path>` finds the file. This holds
for every `files` secret the runner reads: SSH keys and passwords of
[credentials](../operations/hosts.md#credentials) and host definitions,
an Ansible vault password, `known_hosts` files. Keep host secrets in a
directory of their own, for example:

```bash
sudo install -d -o root -g regency -m 0750 /etc/regency/host-secrets
sudo install -o root -g regency -m 0640 ops_ed25519 /etc/regency/host-secrets/
sudo -u regency cat /etc/regency/host-secrets/ops_ed25519 >/dev/null && echo readable
```

and reference `/etc/regency/host-secrets/ops_ed25519`. Runners read
secrets when a task starts: a moved file needs no restart, only its
reference updated (editing the credential is enough). In containers the
same goes for the container's file system: mount the files
(`/etc/regency/host-secrets` in the [Helm chart](helm.md)).

### Initial setup

On one machine, with `regencyctl` installed and
`/etc/regency/regencyctl.toml` filled with **admin** credentials (RabbitMQ
and CouchDB) and the service accounts' passwords:

```bash
sudo regencyctl init
```

Services never get admin credentials; they use the accounts `init` creates.

### Web client

`regency-frontend` installs the web client in `/usr/share/regency/web`.
With `frontend_dir = "/usr/share/regency/web"` in `[api]`, api
serves it on its own port (no extra web server, no CORS).
