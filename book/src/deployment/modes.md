# Deployment modes

regency runs in three modes. They use the same binaries and configuration
keys, so you can start small and move to the next mode without reinstalling
hosts or losing history.

| Mode | Fleet size | Topology | Single point of failure |
|---|---|---|---|
| **Single node** | up to ~2,000 hosts | the all-in-one (package or image) with single-node RabbitMQ and CouchDB, on one machine or next to it | the machine, RabbitMQ, CouchDB |
| **Scalable** | ~2,000 to ~20,000 hosts | services on several machines (packages, compose, Helm), several runners; RabbitMQ and CouchDB still single node, or one of them clustered | RabbitMQ and/or CouchDB while they are single node |
| **Clustered** | any size, production with no downtime | every service in 2+ replicas, RabbitMQ and CouchDB in 3-node clusters | none ([High availability](../architecture/high-availability.md)) |

The sizes are rough: they depend on how often hosts are checked and how
long their runs last. What limits a single node first is usually the
runners' concurrency (one SSH connection per run), then CouchDB's write rate.

## Single node

For a lab, a small fleet, or a team that accepts some downtime.

- Quick start: the [one-line installer](../getting-started/quick-start.md)
  or the [all-in-one package](packages.md#all-in-one-regency-on-one-host).
- Every service runs once, under the `regency-all-in-one` unit (or the
  all-in-one container); it restarts crashed services by itself.
- **When not to use it:** when an outage of a few minutes to hours (the
  machine fails, an upgrade goes wrong) is not acceptable, or when runs
  pile up in the queues (see the queue depths in
  [Observability](../operations/observability.md)).

If the control plane is down, hosts keep their last applied state:
agentless hosts are simply not checked meanwhile, and agent-based hosts
(regops) keep applying their own repository and spool their reports until
the agent gateway answers again.

## Scalable

The services run apart, so each one can be given more machines:

- runners first (more runners = more hosts checked at once), then
  recorder (report rate) and api (users and API clients);
- one service per package or container, all pointing at the same RabbitMQ
  and CouchDB ([Packages](packages.md#one-package-per-service),
  [Docker Compose](compose.md), [Helm](helm.md)).

RabbitMQ and CouchDB do not have to be clustered together: a clustered
CouchDB with a single-node RabbitMQ, or the reverse, is supported. What
remains a single point of failure is the single-node one:

| | RabbitMQ down | CouchDB down |
|---|---|---|
| effect | no new job is queued, runners stop their runs (they cannot report), commands from the UI fail; nothing is lost that was already confirmed | nothing is recorded (reports wait in their queues), the UI shows its last data and refuses commands that need CouchDB |
| after it comes back | services reconnect by themselves; schedules fire again from their current slot (missed slots are not replayed) | recorder empties the queues |

## Clustered

Every service with two replicas or more, RabbitMQ and CouchDB with three
nodes (see [RabbitMQ and CouchDB](infrastructure.md)). This is the mode of
the Helm chart's defaults.

## From one mode to the next

### All-in-one to separate services

1. Install the per-service packages (or images) on the new machines, with
   the configuration of the all-in-one (`/etc/regency/<service>.toml`) and
   its generated secrets (`/var/lib/regency/secrets`: services' passwords,
   `session-key`, `mfa-seal-key`, `enrollment-key`, the runner's SSH key)
   and TLS material (`/var/lib/regency/tls`, the built-in CA key
   included). Keep the same values: a new `session-key` signs out every
   user, a new `mfa-seal-key` loses every second factor, a new CA or runner
   key means enrolling agent-based hosts and authorizing SSH keys again.
2. Start the new services, then stop the all-in-one
   (`systemctl disable --now regency-all-in-one`). Both can run at the
   same time for a while: services share work through RabbitMQ.

### RabbitMQ: single node to cluster

1. Join two new nodes to the existing one (`rabbitmqctl join_cluster`), set
   `cluster_partition_handling = pause_minority` on every node.
2. Give every quorum queue and stream members on the new nodes:

   ```bash
   rabbitmq-queues grow rabbit@node2 all --vhost-pattern '^regency$'
   rabbitmq-queues grow rabbit@node3 all --vhost-pattern '^regency$'
   # streams (regency.control, regency.live):
   rabbitmq-streams add_replica --vhost regency regency.control rabbit@node2
   rabbitmq-streams add_replica --vhost regency regency.control rabbit@node3
   rabbitmq-streams add_replica --vhost regency regency.live rabbit@node2
   rabbitmq-streams add_replica --vhost regency regency.live rabbit@node3
   ```

3. Point services at a load balancer or list the nodes; restart them one at
   a time.

### CouchDB: single node to cluster

A database's shard layout cannot be changed in place, so the data is
replicated into a new cluster:

1. Build the 3-node cluster (`n = 3`) and run `regencyctl init` against it
   (databases, `_security`, accounts).
2. Start a continuous replication of every `regency_*` database from the
   old node to the new cluster (`_replicator` documents; the monthly
   `regency_jobs_YYYYMM`, `regency_reports_YYYYMM` and
   `regency_audit_YYYYMM` databases included).
3. When they have caught up, stop recorder (reports wait in RabbitMQ), let
   the replications finish, point every service at the cluster, start
   recorder again.

## Using a RabbitMQ or CouchDB you already run

regency only needs its own virtual host in RabbitMQ and its own databases in
CouchDB; it touches no global policy or parameter.

### RabbitMQ: its own virtual host

Set the vhost in every service and in `regencyctl` (leave the path out of
`url`, or make it the same vhost):

```toml
[rabbitmq]
url = "amqps://mq.example.com:5671"
vhost = "regency"
```

If `regencyctl init` may use a broker administrator (user tagged
`administrator`), it creates the vhost, the service users and their
permissions as usual. Otherwise, the broker's administrator does it:

1. Create the vhost (`rabbitmqctl add_vhost regency --default-queue-type
   quorum`) and one user per service (`regency-scheduler`,
   `regency-runner`, …), with the passwords in your `regencyctl.toml`.
2. Run `regencyctl rabbitmq-permissions` and hand its output to them: one
   `rabbitmqctl set_permissions` line per service, limited to regency's
   exchanges and queues in that vhost.
3. Give `regencyctl` a user with full permissions **in that vhost only**
   (`set_permissions -p regency regency-admin '.*' '.*' '.*'`, no tag), and
   run `regencyctl init --skip-rabbitmq-accounts`: it declares the
   exchanges, queues and streams.

The stream plugin (`rabbitmq_stream`) must be enabled and its port
reachable by runners and api.

### CouchDB

CouchDB has no right "may create databases" short of server admin, so:

- `regencyctl init` needs a CouchDB server admin (databases, `_security`,
  service users in `_users`);
- **recorder is a server admin**: it creates next month's databases and
  drops expired ones. Every database it writes starts with `regency_`;
- the names are fixed, so one CouchDB holds one regency instance.

If that is not acceptable on a shared CouchDB, run a CouchDB of its own for
regency.

## Disaster recovery

What to keep, and how to restore it:

| Item | Where | Restore |
|---|---|---|
| CouchDB databases `regency_*` | CouchDB | from your backup (replication to a backup cluster, or file snapshots of every node: CouchDB stopped, its whole data directory) |
| built-in CA key and certificate | `/var/lib/regency/tls` (all-in-one) or your secret store | put back before starting the agent gateway and api; else every agent-based host enrolls again and browsers see a new certificate (all-in-one web UI) |
| your own web UI certificate (all-in-one) | `/etc/regency/tls/web.pem`, `web.key` | put back, or install it again (`install.sh --tls-cert … --tls-key …`); else the generated certificate is served |
| runner SSH key(s) | `[runner] ssh_key` | put back; else authorize the new public key on every host |
| `api.session_key`, `api.mfa_seal_key` | secret references | put back; else every user signs in again / enrolls their second factor again |
| enrollment key, bootstrap admin password, services' passwords | secret references | put back, or set new ones and run `regencyctl init` |
| RabbitMQ | — | nothing to back up: `regencyctl init` declares the topology again; queued work is lost and is redone by the next schedule slots |

CouchDB's deb and rpm packages keep their data in `/var/lib/couchdb`, with
`/opt/couchdb/data` a symbolic link to it: copy the directory it points to
(`readlink -f /opt/couchdb/data`), not the link, and check that the copy has
the size you expect.

Restore order:

1. CouchDB: restore the databases. Monthly ones older than
   `retention_months` (and `audit_retention_months` for audit) may be left
   out: recorder would drop them.
2. Secrets and TLS material at their paths.
3. `regencyctl init` (idempotent: recreates what is missing, keeps what is
   there).
4. Start recorder first, then the other services.
5. Check: the Services page lists every instance; a schedule's next slot
   produces jobs; an agent-based host's next pass is recorded.

Practise the restore on a test machine before you need it.
