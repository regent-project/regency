# HPC clusters

*The job fails on node 12, but not on node 5.* Regency is for finding the
node that differs before a job does: you describe what your nodes should look
like, it checks every one of them over SSH on a schedule, and shows on one map
those that no longer match, with the rule that failed.

Try it first on a few nodes, with an account that cannot change anything:
[Your first drift, read-only](../getting-started/first-drift.md).

## Is it for your cluster?

| Your nodes | Regency |
|---|---|
| Up for weeks or months between reboots | made for this: that is when they drift |
| Login, head and storage nodes, edited by several people | made for this |
| Stateless, reimaged often | adds little: reimaging already resets them |

It provisions nothing and replaces neither Slurm nor Warewulf, xCAT or
whatever installs your nodes. It is young (before 1.0): run it next to the
tools you have.

## Rules for compute nodes

Your check scripts become rules. These only read, and need no sudo:

```yaml
Attributes:
  - Name: scratch is mounted
    Become: !None
    Detail: !CommandCheck { Cmd: 'findmnt -n /scratch' }
  - Name: munge is running
    Become: !None
    Detail: !CommandCheck { Cmd: 'systemctl is-active munge' }
  - Name: NVIDIA driver
    Become: !None
    Detail: !CommandCheck { Cmd: 'v=$(cat /sys/module/nvidia/version); echo "$v"; test "$v" = "580.95.05"' }
```

Labels say which nodes get which rules: `role`, `gpu`, `rack`, whatever you
set. Where you want regency to install or repair too, there are rules for
packages, files, services, NVIDIA drivers, Apptainer and Enroot, and it runs
the [Ansible roles and playbooks](../operations/automation-engines.md) you
have.

Two things to leave out: the munge **key** (a secret, never in Git), and
`slurm.conf` (Slurm itself reports nodes whose copy differs).

## Next to what you use

- **NHC** answers "can this node take jobs right now?" and can take it
  offline. Keep it. Regency answers "does this node still match what we
  declared, and since when?", login and storage nodes included. It never
  drains a node.
- **clush / pdsh:** [REPL mode](../operations/repl.md) runs a command on the
  nodes you select by label, and can gather identical output like `clush -b`.
- **Slurm and PBS:** node state, partitions and queues become labels, so you
  can select `{slurm_partition="gpu"}` or only drained nodes
  ([how to set it up](../operations/hpc.md)). Tried with a Slurm 24.11
  controller read over SSH, on a small test setup; slurmrestd and PBS are
  written from their documentation and **not confirmed yet**: tell us what
  you see.

## Running jobs

**Assess** changes nothing, but opens an SSH session on each node and runs
your checks there. Start with a long interval, such as an hour, and measure.

**Apply** can break a running job (a driver update does). Regency does not
drain nodes, and does not check again that a node is idle just before it
acts:

1. drain the nodes in Slurm;
2. run Apply on `{slurm_state="drained"}` only;
3. check the result, then resume them.

On a stateless node, what Apply fixed is lost at the next reboot: the lasting
fix belongs in the image.

## Access

The machine running regency holds an SSH key to your nodes, and must reach
them directly (no jump host): put it on the management network and look
after it like your head node. The key stays there; it is stored neither in
Git nor in regency's database. An account without sudo is enough as long as
the rules only read.

## Tell us how it goes

We are looking for clusters to learn from: what drifts on yours, and what do
you check it with today? [Open an issue](https://github.com/regent-project/regency/issues)
or join us on [Discord](https://discord.gg/2gxAW7uzsx).
