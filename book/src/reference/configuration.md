# Service configuration keys

Keys marked *local* cannot come from the central configuration. Every key
can be set by `REGENCY_<SECTION>_<KEY>` (top-level keys: `REGENCY_<KEY>`).
Templates with every key: `packaging/config/<service>.toml` in the repository.

## Common to every service

| Key | Default | Meaning |
|---|---|---|
| `instance` *(local)* | hostname | instance name in logs, statuses, consumer tags |
| `[security] internal` *(local)* | 3 | level of the links to RabbitMQ and CouchDB |
| `[security] external` | 3 | level of what the service exposes or reaches |
| `[rabbitmq] url` *(local)* | `amqp://localhost:5672` | `amqp://` or `amqps://`, without credentials |
| `[rabbitmq] stream_host`, `stream_port` *(local)* | `localhost`, 5552 | stream endpoint (`regency.control`) |
| `[rabbitmq] vhost` *(local)* | `/` | the AMQP vhost when `url` has no path, and the stream vhost |
| `[rabbitmq] username`, `password` *(local)* | — | the service account (password: secret reference) |
| `[rabbitmq] heartbeat_sec` *(local)* | 10 | AMQP heartbeat |
| `[rabbitmq] ca_file`, `cert_file`, `key` *(local)* | — | TLS trust anchor, client certificate and key (level 2/3) |
| `[couchdb] url`, `username`, `password`, `ca_file`, `cert_file`, `key` *(local)* | `http://localhost:5984` | same for CouchDB |
| `[health] listen` *(local)* | `0.0.0.0:9090` | `/healthz`, `/readyz`, `/metrics` |
| `[log] format` *(local)* | `json` | `json` or `text` |
| `[log] level` *(local)* | `info,…` | `tracing` directives (`RUST_LOG` overrides) |
| `[log] file` *(local)* | stdout | append the logs to this file instead |
| `[secrets] providers`, `default` *(local)* | `files`, `env` | secret providers (`kind = "files"` or `"env"`) |
| `[central] enabled` *(local)* | true | follow the central configuration |
| `[central] restart_jitter_sec` *(local)* | 30 | random delay before restarting for a new configuration |
| `[central] status_interval_sec` *(local)* | 30 | instance status period |

## scheduler

| Key | Default | Meaning |
|---|---|---|
| `[scheduler] shards` | 256 | schedule shards (part of the lock names) |
| `[scheduler] lock_retry_sec` | 5 | shard ownership round |
| `[scheduler] watchdog_timeout_sec` | 30 | a stalled firing loop drops every lock |
| `[scheduler] command_prefetch` | 8 | `run` commands expanded concurrently |
| `[scheduler] bootstrap_admin` | `admin` | always-authorized account |
| `[scheduler] ansible_pool` | `ansible` | runner pool of hosts bound to Ansible whose definition names none ([Automation engines](../operations/automation-engines.md)) |
| `[topology] …` | | see below |

## runner

| Key | Default | Meaning |
|---|---|---|
| `[runner] pool` *(local)* | `default` | pool served by this runner |
| `[runner] assess_concurrency` | 16 | parallel assessments |
| `[runner] apply_prefetch` | 4 | Apply tasks taken ahead, per owned partition |
| `[runner] apply_concurrency` | 16 | Apply runs run at once by the runner, all partitions together (one connection to its host each); the others wait, still pending |
| `[runner] repl_concurrency` | 16 | REPL commands run at once by the runner, apart from regular tasks (they never take their slots) |
| `[runner] control_lookback_sec` | 86400 | how far back cancels are read at start |
| `[runner] shutdown_grace_sec` | 60 | time left to running tasks on stop |
| `[runner] ssh_key` | unset | the runner's SSH key file (OpenSSH, public key in `<file>.pub`), generated (ed25519) when missing; its public key is shown by **Hosts → Add host** |
| `[ansible] …` | | the Ansible engine of an Ansible runner: `program_dir`, `content_cache`, `cache_revisions`, `galaxy_servers`, `keyring`, `cancel_grace_sec`, `diff_max_bytes`, `vault_password` (a secret reference) ([Automation engines](../operations/automation-engines.md#runners)) |
| `[runner] lock_retry_sec` | 5 | partition ownership round |
| `[runner] agent_concurrency` | 256 | tasks of agent-based hosts waiting for their agent at once (apart from `concurrency` / `apply_concurrency`: the work happens on the hosts) |
| `[runner] agent_wait_sec` | 1800 | longest wait for an agent's answers before its task is handed back (keep it below the task queues' `consumer_timeout`) |

## recorder

| Key | Default | Meaning |
|---|---|---|
| `[recorder] prefetch` | 32 | messages in flight per queue |
| `[recorder] cleanup_interval_hours` | 24 | retention period |
| `[recorder] first_cleanup_delay_sec` | 60 | first retention run after start |

## api

| Key | Default | Meaning |
|---|---|---|
| `[api] listen` | `0.0.0.0:8080` | gRPC, gRPC-Web, web client |
| `[api] tls_cert`, `tls_key` | — | terminate TLS (TLS 1.3 only at level 3) |
| `[api] tls_offloaded` | false | TLS terminated by a proxy in front |
| `[api] plain_http` | false | serve plain HTTP even with `tls_cert` / `tls_key` set (the all-in-one's `PLAIN_HTTP=true`); refused from level 2 unless `tls_offloaded` |
| `[api] session_key` | required | signing key of sessions (≥ 32 bytes), shared by replicas |
| `[api] mfa_seal_key` | required | key sealing the second factors' secrets (≥ 32 bytes), shared by replicas |
| `[api] mfa_seal_key_id`, `mfa_seal_previous_keys` | `k1`, — | id of that key; earlier keys by id, still opening what they sealed |
| `[api] session_ttl_sec` | 28800 | session lifetime (≤ 3600 at level 3) |
| `[api] bootstrap_admin`, `bootstrap_password` | `admin`, — | bootstrap admin and its initial password |
| `[api] enrollment_key` | — | key of enrollment tokens (shared with the agent gateway) |
| `[api] cors_origins` | `["*"]` | browsers allowed when the web client is served elsewhere |
| `[api] frontend_dir` | — | serve the web client's files from this directory |
| `[api] publish_wait_sec` | 5 | wait for RabbitMQ before answering UNAVAILABLE |
| `[api] auth_lookback_sec` | 86400 | on start, read `regency.auth` (sign-in failures and used codes seen by the other replicas) back this far |
| `[[oidc]] issuer`, `audience`, `username_claim`, `groups_claim` | | OIDC providers |
| `[[ldap]] name`, `url`, `starttls`, `ca_file` | —, required, false, — | LDAP directories, tried in order; `ldaps://` or `starttls` from level 2, refused at level 3 |
| `[[ldap]] bind_dn`, `bind_password` | — | service account searching for users (anonymous search without it) |
| `[[ldap]] user_base`, `user_filter` | required, `(uid={username})` | where and how users are found |
| `[[ldap]] group_attribute` | `memberOf` | groups read from the user's entry (their `cn`); empty = search them |
| `[[ldap]] group_base`, `group_filter`, `group_name_attribute` | —, `(member={dn})`, `cn` | group search when `group_attribute` is empty |
| `[[ldap]] timeout_sec` | 10 | per directory operation |

## agent-gateway

| Key | Default | Meaning |
|---|---|---|
| `[agent_gateway] listen` | `0.0.0.0:8443` | gRPC over TLS |
| `[agent_gateway] cert`, `key` | required | server certificate and key |
| `[agent_gateway] external_ca_bundle` | — | external CA mode |
| `[agent_gateway] handshake_timeout_sec`, `publish_wait_sec` | 10, 5 | |
| `[ca] cert`, `key`, `enrollment_key`, `cert_lifetime_days` | —, —, —, 30 | built-in CA mode |
| `[pinning] enabled`, `trust_on_first_use` | false, false | self-signed mode |

## sourcesync

| Key | Default | Meaning |
|---|---|---|
| `[sourcesync] shards` | 64 | source shards |
| `[sourcesync] lock_retry_sec` | 5 | |
| `[sourcesync] workdir` | `/var/lib/regency/sourcesync` | bare clones |
| `[sourcesync] default_branch` | `main` | |

## Topology (scheduler, runner, recorder, regencyctl)

| Key | Default | Meaning |
|---|---|---|
| `[topology] apply_partitions` | 256 | Apply partitions per pool (part of queue names) |
| `[topology] delivery_limit` | 5 | deliveries before dead-lettering |
| `[topology] auth_max_age_sec` | 86400 | retention of the `regency.auth` stream (sign-in limits shared by api replicas) |
| `[topology] task_consumer_timeout_ms` | 14400000 | longest realistic task |
| `[topology] control_max_age_sec` | 172800 | retention of the cancellation stream |

Changing `shards` or `apply_partitions` is a rolling restart: the count is
part of the lock and queue names, and the same value must be used by every
instance (and by `regencyctl init` for the partitions).
