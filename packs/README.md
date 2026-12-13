# Baseline packs

Desired states shipped with regency, written for the Regent engine. Each
folder is a Git source layout: add a Git source pointing at this
repository with path `packs/ops` or `packs/anssi`, then build assignments
from its states, stacked as you want (base first, the last wins). To change
a rule's value, override its `Name` in a state stacked after it. To leave a
rule out on some hosts, exclude it in the assignment (`Exclude:` with a
reason): it is then shown as *waived* and listed in the evidence export.

Every attribute is named with its pack and its control (`ops-sshd-…`,
`anssi-R12-…`). States that install packages exist per family (`-debian`
for Debian and Ubuntu, `-rhel` for RHEL, CentOS Stream, Rocky, Alma, Fedora
and Amazon Linux): select them with a label of yours, e.g.
`{os_family="debian"}`.

| Pack | States |
|---|---|
| `ops` | `sshd`, `sysctl`, `journald` (every family); `time-*`, `auditd-*`, `updates-*` (per family) |
| `anssi` (ANSSI-BP-028 v2.0) | `minimal` + `minimal-debian` / `minimal-rhel`; `intermediary`; `intermediary-ipv6-off`; `enhanced` |

The header of each file says what it covers, what it leaves out and why.

## Limits of this first version

- **openSUSE:** regent-sdk 0.30.0 has no zypper attribute, so only the
  states that need no package (`ops/sshd`, `ops/sysctl`, `ops/journald`,
  `anssi/minimal`, `anssi/intermediary`, `anssi/enhanced`) apply there.
- **Applied at the next boot or restart:** sysctls (`sysctl --system`) and
  journald settings; the SDK has no action to run on a change yet.
- **Not automated yet:** file modes and owners, kernel command line,
  mount options, PAM (per family).
- **Not yet tested** on each family (Assess, Apply, re-Assess compliant);
  the ANSSI mapping follows ComplianceAsCode's `controls/anssi.yml`.
- The **DevOps baseline** (Kubernetes nodes, self-hosted GitLab) is not
  written yet.
