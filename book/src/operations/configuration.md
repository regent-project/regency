# Configuration

Every service reads its settings from four layers, lowest first:

1. built-in **defaults**;
2. the **central configuration** — edited in the web UI (**Administration →
   Services**), stored in CouchDB, shared by every instance of the service;
3. the local **file** — `/etc/regency/<service>.toml`
   (`%ProgramData%\regency\<service>.toml` on Windows; `--config` to change);
4. **environment variables** `REGENCY_<SECTION>_<KEY>`, e.g.
   `REGENCY_RABBITMQ_URL` sets `[rabbitmq] url`, `REGENCY_INSTANCE` sets the
   top-level `instance`.

A key set in the file or the environment is **pinned**: the central
configuration cannot change it ([source][layers]), and the UI shows it as such. This keeps the
last word with whoever deploys the service (Helm values, Ansible, …).

## Local-only keys

What a service needs before it can read the central configuration, or what
identifies it, is never taken from it:

`[rabbitmq]`, `[couchdb]`, `[secrets]`, `[health]`, `[log]`, `[central]`,
`instance`, `security.internal`, and the runner's `runner.pool`
([source][local-keys]).

## Editing the central configuration

**Administration → Services → Central configuration**: pick a service (for
runners, optionally a pool), write TOML with the same sections as the file,
**Save**:

```toml
[scheduler]
command_prefetch = 16

[security]
external = 2
```

- api validates the document against every live instance's own file
  and environment, and refuses it if any instance would end up invalid.
- Each instance checks it again locally (TLS files, secrets…). If valid, it
  waits a random delay (`[central] restart_jitter_sec`, default 30 s), stops
  gracefully and exits with status 3; systemd, Kubernetes, Windows or the
  all-in-one supervisor start it again with the new configuration. Replicas
  restart one after the other, not all at once.
- If invalid, the instance keeps running with its current configuration and
  shows the error in **Administration → Services**.
- An empty document removes the central configuration.

`[central] enabled = false` in a service's file makes it ignore the central
configuration (and need no CouchDB access for it).

## Instances

Every instance reports its status every 30 seconds: version, regent-sdk
version, readiness, security levels, and its **effective configuration**
with the origin of every key (default, central, file, env). **Configuration
→ Services** lists them; an instance silent for 2 minutes is shown as gone,
and forgotten after 7 days.

## Secrets

Secret values never appear in configuration: only references, resolved by
the service's `[secrets]` providers.

```toml
[rabbitmq]
password = { SecRef = "/etc/regency/secrets/runner.rabbitmq" }        # a file
key = { SecRef = "RUNNER_TLS_KEY", Provider = "env" }                  # an environment variable
```

The default providers are `files` (the default) and `env`.

Runners can also get providers **declared centrally**, on
*Administration → Secrets → Secret providers* (setting
`secret_providers`): a name, a kind (`files`, `env`, `aws` for AWS
Secrets Manager, `gcp` for Google Cloud Secret Manager), the runner pools
that get it (empty = every pool) and, for AWS, a region. Each runner adds
the providers of its pool to those of its own `[secrets]` (a local
provider of the same name wins) and follows changes without a restart.
Regency stores no credential of the provider itself: AWS and Google Cloud
are reached with the runner's own environment (instance role, workload
identity, `AWS_*` variables, `GOOGLE_APPLICATION_CREDENTIALS`).
References are then an ARN or secret name (AWS) or a secret version
(`projects/…/secrets/…/versions/latest`, Google Cloud). The page warns
when the runners of a pool are built without a kind (runner features
`aws` and `gcp`, on by default). A service's own `[secrets]` (what it
needs to reach RabbitMQ and CouchDB) always stays in its local file.

*Administration → Secrets* also holds the **credentials**: named
secret references (an SSH key with its user, a password, an SSHOQ bearer
token) that host definitions pick instead of carrying their own
authentication; editing one reaches every host using it (see
[Hosts](hosts.md#credentials)). Below, it lists every secret reference regency knows,
each with where it is used: host definitions and sources of the catalog,
and the configuration of every running service. Use it to see what a
credential rotation touches. Values are never shown: they stay with their
providers.

See [Service configuration keys](../reference/configuration.md) for every key.

[layers]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/central.rs#L213-L225
[local-keys]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/central.rs#L43-L55
