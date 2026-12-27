# Your first drift, read-only

Point regency at a few servers you already run, let it check them on a
schedule, change one by hand and see it turn red. Nothing here can modify
your servers:

- regency logs in with an account that has **no sudo**;
- the rules below are **checks only**: they have nothing to fix, so even
  **Apply** changes nothing;
- the schedule runs **Assess**, which only reads.

![1000 servers, all as declared; someone allows root login over SSH on one of them; Assess finds it and its page shows the rule that failed; Apply removes the line](../images/drift.gif)

*The recording goes one step further than this guide: its rules can be fixed
with Apply.*

## What you need

- **One machine for regency**, separate from the servers you check: see the
  [quick start](quick-start.md) for the supported systems. On another one
  (Rocky 9, for example), use its Docker form.
- **A direct SSH route** from that machine to your servers. Jump hosts are
  not supported: on a cluster, put regency on the management network.
- **On each server**: Linux with `flock` (util-linux) and a writable
  `/dev/shm`, which nearly every distribution has. No agent.

## 1. Create an account without sudo

Install regency and log in, then open **Hosts → Add host** and pick *SSH*:
step 3 shows the public key of regency's runner. On two or three servers,
as root:

```bash
useradd --create-home regency
install -d -m 700 -o regency -g regency ~regency/.ssh
echo 'ssh-ed25519 AAAA… regency-runner-default' > ~regency/.ssh/authorized_keys   # the key shown
chown regency:regency ~regency/.ssh/authorized_keys
chmod 600 ~regency/.ssh/authorized_keys
```

If your `sshd_config` has `AllowUsers` or `AllowGroups`, add this account.
On nodes that boot from an image, the account is lost at the next reboot
unless it is in the image or its overlay.

## 2. Add the servers

In the same dialog, for each server: its host id (`cn001`), its address, the
label `role = compute`, and `regency` as the user. For more than a few, see
[Many servers at once](#many-servers-at-once).

## 3. Say what they should look like

**Desired states → New desired state**, named `node-basics`:

```yaml
Attributes:
  - Name: kernel
    Become: !None
    Detail: !CommandCheck { Cmd: 'v=$(uname -r); echo "$v"; test "$v" = "5.14.0-503.el9.x86_64"' }
  - Name: swappiness
    Become: !None
    Detail: !CommandCheck { Cmd: 'v=$(sysctl -n vm.swappiness); echo "$v"; test "$v" = 60' }
  - Name: clock synchronized
    Become: !None
    Detail: !CommandCheck { Cmd: 'timedatectl show -p NTPSynchronized --value | grep -qx yes' }
```

Put your own values: `uname -r` and `sysctl -n vm.swappiness` on a server you
trust give them.

A `CommandCheck` passes when its command exits with 0, like the check scripts
you may already have. Printing the value first (`echo "$v"`) puts it in the
report: `exit 1: 5.14.0-427.el9.x86_64`.

Then **Assignments → New assignment**, named `compute`: the hosts are
`role = compute`, the desired state is `node-basics`.

## 4. Check them on a schedule

Click **Assess** on the assignment: a few seconds later the **Live view**
shows your servers, green when every rule holds. A red one already differs:
click it to see the rule and the value found.

Then **Schedules → New schedule**: the assignment `compute`, *Assess*, every
`5m`.

## 5. Make one drift

On one server, as root:

```bash
sysctl -w vm.swappiness=61
```

Leave regency alone. At the next check that server turns red; click it: the
rule `swappiness` failed, with what it found, `exit 1: 61`. Put it back (`sysctl -w vm.swappiness=60`)
and it is green again after the following check.

Regency sees a change at the next check, not when it happens, and only for
what your rules describe. It does not say who made the change, but between
which two checks it appeared.

## Many servers at once

Keep them in a Git repository regency reads. With one name per line in
`nodes.txt`, at the root of that repository:

```bash
mkdir -p hosts
{
  echo 'Labels: { role: compute }'
  echo 'DefaultConnection: !Ssh2'
  echo '  AuthMethod: !Key'
  echo '    Username: regency'
  echo '    Key: { SecRef: /var/lib/regency/secrets/runner-ssh-key, Provider: files }'
  echo 'Hosts:'
  while read -r node; do
    printf '  - { Id: %s, Endpoint: "%s:22" }\n' "$node" "$node"
  done < nodes.txt
} > hosts/compute.yaml
```

Commit, push, then **Administration → Sources → New source** with the
repository's address. Desired states, assignments and schedules can live
there too: see [Sources](../operations/sources.md). The *Last sync* column
says when it was read, or why it could not be.

## Next

- **Let it fix things**, when you trust it: an account with passwordless
  sudo, and rules that can repair ([First steps](first-steps.md)). Start with
  one server.
- **Be told**: Slack, e-mail, PagerDuty or a webhook when a host stops
  matching ([Teamwork](../operations/teamwork.md)).
- **On a cluster**: [HPC clusters](../paths/hpc.md).
- **Remove it all**: [Uninstall](quick-start.md#uninstall), then
  `userdel -r regency` on the servers.
