# HPC and Kubernetes nodes: workload-manager labels

Regency can read the state of nodes from **Slurm**, **PBS** (PBS Pro,
OpenPBS) and **Kubernetes** and turn it into **labels** of your hosts. Your
assignments, runs and schedules then select nodes by their state, for
example *Apply only on drained nodes*:

```
{slurm_state="drained"}
{pbs_state="offline", pbs_queue="gpu"}
{k8s_schedulable="false"}
```

A workload-manager source **only labels hosts you already have** (from Git,
the web client or agents). It never adds, changes or removes a host, and
regency never writes to the workload manager (no `scontrol update`, no
cordon).

What regency brings to a cluster, and its limits: [HPC clusters](../paths/hpc.md).

## Add a source

*Administration → Sources → New source*, then pick the kind:

| Kind | How regency reads it | Credentials |
|---|---|---|
| `slurm` | slurmrestd `GET {endpoint}/slurm/{api_version}/nodes`, or without an endpoint `scontrol show nodes --json` over SSH on a login node | slurmrestd JWT (sent as `X-SLURM-USER-TOKEN`, with `X-SLURM-USER-NAME` = *user*), or the SSH host's own credentials |
| `pbs` | `pbsnodes -a -F json` over SSH on the PBS server | the SSH host's credentials |
| `kubernetes` | the API server's `GET /api/v1/nodes` | a bearer token and the cluster's CA file |

Tokens are secret references, resolved by sourcesync's own secret
providers (like Git credentials). The SSH host is a regent-sdk host
written in YAML, the same form as a host definition:

```yaml
Id: login01
Endpoint: login01.hpc.example.org
Connection: !Ssh2
  AuthMethod: !Key
    Username: regency
    Key:
      SecRef: login01_key
      Provider: files
  HostKey: !Fingerprints
    - SHA256:…
```

Each source is read at its interval (default `30s`, at least `10s`) by the
sourcesync replica that owns it; *Read now* reads it at once. Only what
changed is written.

The Sources table shows, for each workload-manager source, when it was
last read, how many nodes it saw and matched, the nodes no host matches
(*unmatched*), the nodes several hosts claim (*clashes*) and the last
error.

### Kubernetes permissions

The token only needs to read nodes:

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: regency-node-reader
rules:
  - apiGroups: [""]
    resources: ["nodes"]
    verbs: ["get", "list", "watch"]
---
apiVersion: v1
kind: ServiceAccount
metadata:
  name: regency
  namespace: kube-system
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata:
  name: regency-node-reader
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: ClusterRole
  name: regency-node-reader
subjects:
  - kind: ServiceAccount
    name: regency
    namespace: kube-system
```

Create a token for it (`kubectl -n kube-system create token regency
--duration=8760h`, or a `kubernetes.io/service-account-token` Secret) and
store it where sourcesync's secret providers find it.

## Matching nodes to hosts

- **Node names:** *Equal to the host id* (default), or *Up to the first
  dot*, where `cn001` matches the host `cn001.hpc.example.org`.
- A host whose id differs from its node name gets the label
  `wlm_node=<node name>` on its definition.
- When two hosts match one node, neither gets its labels and the node is
  listed under *clashes*: regency never guesses.

## Labels

The prefixes `slurm_`, `pbs_` and `k8s_` are reserved: you cannot set
such labels yourself. Several keys hold **several values**; `=` and `=~`
hold when one of them matches, so `{slurm_state="drain"}` selects drained
nodes whatever their base state.

| Key | Values |
|---|---|
| `slurm_state` | base state (`idle`, `mixed`, `allocated`, `down`, …) and flags (`drain`, `drained`, `maint`, `reserved`, `not_responding`, …), lower case |
| `slurm_partition` | each partition of the node |
| `slurm_feature` | each active feature |
| `slurm_cluster` | the cluster name |
| `pbs_state` | each state of the vnode (`free`, `job-busy`, `offline`, `down`, …) |
| `pbs_queue` | the vnode's queue, when set |
| `pbs_server` | the server name |
| `k8s_ready` | `true`, `false` or `unknown` |
| `k8s_schedulable` | `false` when cordoned, else `true` |
| `k8s_condition` | each other condition that is `True` (`DiskPressure`, …) |
| `k8s_role` | each `node-role.kubernetes.io/<role>` |
| `k8s_cluster` | the cluster name |
| `k8s_<name>` | node labels copied on request (*Node labels copied*: `zone=topology.kubernetes.io/zone` gives `k8s_zone`) |

The source's id is added to the built-in `source` label of every host it
labels: `{source="slurm-a"}` selects the nodes it knows.

On a busy cluster, `slurm_state` changes with every job. If you only need
drains and failures, set *States* to *Only flags and down / error*.

The host page and the map's host panel show these labels on their own
line, *Workload manager*.

## Stale data: write selectors positively

When a source has not been read for *stale after* seconds (default 5 ×
the interval, at least 2 minutes), its state keys (`slurm_state`,
`pbs_state`, `k8s_ready`, `k8s_schedulable`) read **`stale`**, marked on
the host. A positive selector such as `{slurm_state="idle"}` then stops
matching instead of acting on old data. A negative one such as
`{slurm_state!="allocated"}` **still matches** stale nodes: prefer
positive selectors.

## Limits

Labels are read when a task is built. A node can be allocated between
that moment and the run, and the runner does not check again. To Apply on
compute nodes safely, drain them in the workload manager first, select
`{slurm_state="drained"}` (or `{k8s_schedulable="false"}`), then resume
them.
