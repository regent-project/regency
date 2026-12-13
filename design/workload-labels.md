# regency: workload-manager labels (D58)

2026-12-12 · **proposal, implemented as written for the user's review** · builds on D9, D11,
D19, D26, D28, D29, D48; goes with D59's drain hooks

User's decision (2026-12-11, D58): node state from **Slurm, PBS and
Kubernetes** (e.g. `slurm_state=idle|alloc|drain`, partition, node
conditions) becomes **labels** of hosts, so selectors can target idle or
drained nodes. The keys are built-in and reserved (users cannot set them,
like `source` / `group`). Who collects them and how often is designed
here.

Each choice to approve is marked **Proposed**; section 9 lists them all.

## 1. Who collects (Proposed: sourcesync, new source kinds)

D9 already planned "dynamic inventories from cloud APIs/CMDB" as sources,
and sourcesync already owns sources through shards (D11). **Three new
source kinds**, `slurm`, `pbs` and `kubernetes`, are polled (or watched)
by the shard owner, like Git sources.

- **They only add labels to existing hosts.** They never create, change or
  delete hosts: host definitions stay with Git / API / frontend sources and
  agents. A node that matches no host is listed on the source's status
  (*unmatched*), not added.
- **Alternatives not chosen:**
  - **regops on each node:** works only for agent-based hosts (most HPC
    nodes would be agentless), and means one query per node instead of one
    per cluster.
  - **The runner during tasks:** the state would be only as fresh as the
    last task, and would be useless for selecting hosts before a task.

| Kind | How it reads | Credentials (D9: references) |
|---|---|---|
| `slurm` | **slurmrestd** `GET /slurm/v0.0.4x/nodes` (JSON); or, without slurmrestd, `scontrol show nodes --json` over SSH on a login node | JWT (`X-SLURM-USER-TOKEN`) or SSH key |
| `pbs` | `pbsnodes -a -F json` over SSH on the PBS server (PBS Pro / OpenPBS have no standard REST API) | SSH key |
| `kubernetes` | API server: **watch** of `nodes` (list + `watch=true`, resumed from `resourceVersion`) | bearer token + CA file |

SSH goes through regent-sdk's transport (D19 host key verification) with
sourcesync's own `SecretProvidersPool`, as its Git credentials already
do. sourcesync needs no new RabbitMQ rights.

## 2. Matching nodes to hosts

**Proposed:** per source, `match = exact | short`:

- `exact` (default): node name = host id;
- `short`: both compared up to the first dot (`cn001` matches
  `cn001.hpc.example.org`).

A host can override the rule with the user label `wlm_node=<name>` on its
definition. Two hosts matching one node: neither gets the labels, and the
source's status shows the clash (D11's spirit: never guess).

## 3. Keys (reserved)

**Proposed:** the prefixes `slurm_`, `pbs_` and `k8s_` are reserved.
Users cannot set keys with them (D26's check gains prefixes), and
`wlm_node` is a normal user label. **State keys are multi-valued**, like
`source`: `=` / `=~` hold if one value matches. So `{slurm_state="drain"}`
selects drained nodes whatever their base state, and
`{slurm_state="idle"}` selects idle ones.

| Key | Values |
|---|---|
| `slurm_state` | base state (`idle`, `mixed`, `allocated`, `down`, `error`, `future`, `unknown`) + flags (`drain`, `draining`, `drained`, `maint`, `reserved`, `not_responding`, `power_down`, `powered_down`, …), lower case |
| `slurm_partition` | each partition of the node |
| `slurm_feature` | each active feature (`Features`/`ActiveFeatures`) |
| `slurm_cluster` | the cluster name |
| `pbs_state` | each state of the vnode (`free`, `job-busy`, `job-exclusive`, `offline`, `down`, `state-unknown`, …) |
| `pbs_queue` | the vnode's `queue` when set |
| `pbs_server` | the server name |
| `k8s_ready` | `true`, `false` or `unknown` (condition `Ready`) |
| `k8s_schedulable` | `false` when cordoned (`spec.unschedulable`), else `true` |
| `k8s_condition` | each other condition that is `True` (`MemoryPressure`, `DiskPressure`, `PIDPressure`, `NetworkUnavailable`) |
| `k8s_role` | each `node-role.kubernetes.io/<role>` label |
| `k8s_cluster` | the source's cluster name |
| `k8s_<name>` | node labels copied on request: `copy_labels = { zone = "topology.kubernetes.io/zone" }` gives `k8s_zone` |

Any host with labels from such a source also gets the source id in the
built-in multi-valued **`source`** label, so `{source="slurm-a"}` selects
the nodes it knows.

## 4. How often

- **Kubernetes:** watched. Changes are pushed within **10 s**
  (debounce).
- **Slurm / PBS:** polled every **`poll_interval_sec`, default 30 s**
  (minimum 10).
- **Only differences are written:** the owner keeps the last labels per
  node and publishes one **`catalog.labels`** command per poll, carrying
  the changed hosts only (routed by the existing `catalog.*` binding).
  recorder writes them with `_bulk_docs`.
- On a busy cluster `slurm_state` flips between `idle`, `mixed` and
  `allocated` with every job. Users who only need drain / down can set
  `states = "flags"` on the source, which keeps only the flags and
  `down`/`error` and cuts the writes to what operators do.

## 5. Storage and freshness

- **One catalog doc per (source, host): `labels:{source_id}:{host_id}`**
  (`{ labels, observed_at }`), written by recorder only (D8). Small docs,
  cheap updates, as D11 wanted. They are read by scheduler, api and
  notifier through the catalog feed they already follow.
- `selector::host_labels` merges a host's definition labels, agent
  labels (D28) and collected labels. Collected keys cannot clash, since
  they are reserved.
- **Stale data (Proposed):** when a source has not been read for
  `stale_after_sec` (default 5 × the interval, at least 2 min), its state
  keys (`slurm_state`, `pbs_state`, `k8s_ready`, `k8s_schedulable`) read
  **`stale`**. That value matches neither `idle` nor `drain`, so a
  selector written positively (`{slurm_state="idle"}`) stops matching
  instead of acting on old data. The book recommends positive selectors:
  `!=` selectors still match stale nodes.
- Removing a source deletes its `labels:` docs (recorder, like other
  catalog items of a source).

## 6. Limits to state plainly

- Labels are read **when a task is built** (D16: at fire time). A node
  can be allocated between that moment and the run; the runner does not
  check again. **D59's drain hooks** are the protection: drain, wait until
  `{slurm_state="drained"}`, Apply, resume. Until they exist, combine a
  `drain`-based selector with the scheduler's own draining.
- regency never changes the workload manager (no `scontrol update`, no
  cordon) in this design. That is the drain hooks' job, through actions
  (D46).

## 7. UI and API

- **Sources page:** the new kinds, with their status (last read, nodes
  seen / matched / unmatched / clashing, errors), as for Git sources.
- **Host page and map panel:** collected labels in their own group, with
  the source and their age; a mark when stale.
- Label filters (`selectorinput`) complete the new keys and values like
  the others.
- **Proto (additive):** `SourceKind` values, source fields
  (`endpoint`, `ssh_host`, `match`, `states`, `copy_labels`,
  `cluster_name`, `stale_after_sec`), and `HostSummary` collected labels
  with `observed_at`.

## 8. Security (D19)

- **Level 2:**
  - `https://` endpoints with the CA verified;
  - SSH with a pinned host key;
  - Kubernetes with an explicit CA.
- **Level 3:** no password authentication; slurmrestd JWTs and Kubernetes
  tokens are always references (D9).
- The Kubernetes role only needs `get`, `list` and `watch` on `nodes`
  (documented with a ClusterRole).

## 9. To approve

1. sourcesync collects, through new source kinds `slurm`, `pbs` and
   `kubernetes`. They label existing hosts only.
2. Reading: slurmrestd or `scontrol --json` over SSH; `pbsnodes -F json`
   over SSH; Kubernetes watch.
3. Matching `exact` / `short`, the `wlm_node` override, clashes refused.
4. Reserved prefixes `slurm_` / `pbs_` / `k8s_`; multi-valued state keys
   (base state + flags); the key table of section 3; the source id added
   to `source`.
5. Polling every 30 s (Kubernetes watched); differences only; optional
   `states = "flags"`.
6. `labels:{source}:{host}` catalog docs; stale state keys read `stale`.
7. Nothing written back to the workload manager (left to D59's drain
   hooks with D46 actions).

## 10. Order of work (once approved)

1. regencylib: source kinds and fields, `labels:` docs, reserved
   prefixes, `host_labels` merge, `catalog.labels`, stale rule; unit tests
   with recorded JSON from each tool.
2. recorder: `catalog.labels` (bulk).
3. sourcesync: the three collectors (Kubernetes watch; Slurm REST/SSH;
   PBS SSH), matching, diffs, status.
4. api / frontend: sources page, host labels, completion.
5. Tests: unit tests on fixtures; integration test with a fake slurmrestd
   and a `kind` cluster on the lab; book page `operations/hpc.md`.

## Implementation notes (2026-12-12)

Implemented as proposed, section 9 taken as written for the user's
review. Where the code differs:

- **Kubernetes is polled** (`GET /api/v1/nodes` at the source's interval),
  not watched yet.
- **SSH reads** use regent-sdk's `ManagedHost::run_raw`; its output is a
  terminal stream, so the JSON is cut from the first `{` to the last `}`.
- **Status** is a catalog doc `collector:{source}` (`read_at`, `nodes`,
  `matched`, `unmatched`, `clashes`, `error`), published with each
  `catalog.labels` command; the whole set is published again every 10
  minutes so a lost command heals.
- **Merging** happens in `regencylib::wlm::hostdefs`: collected labels are
  copied into the host definitions (multi-valued values joined by `,` and
  split again by `HostLabels::new` for reserved keys), and
  `HostDef.collected_sources` feeds `source`. scheduler, api and notifier
  run it on every catalog change and every 30 s (staleness).
- `HostSummary` has no separate collected-labels field: they are in its
  labels; the web client puts reserved keys on their own line.
- The unit tests' fixtures follow the documented output formats; none
  was recorded from a real cluster.
