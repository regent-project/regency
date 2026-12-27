# Compliance: baseline packs, waivers, evidence

## Baseline packs

The [Regent catalog](https://github.com/regent-project/catalog) holds
desired states you assign like any other (its README lists what they cover
and their limits):

- **OPS baseline** (`operations/linux-base`): SSH server hardening, network and kernel
  sysctls, persistent journal, time synchronisation, auditd, automatic
  security updates.
- **ANSSI-BP-028** (`security/anssi-bp-028`): levels minimal, intermediary and
  enhanced, one state per level, stacked.

Add a Git source per pack on `https://github.com/regent-project/catalog.git`,
with the pack's folder as its path (no credentials needed), then create
assignments that stack the parts you want. Here the sources are named `ops`
and `anssi`:

```yaml
# assignments/hardening.yaml in your own source
Selector: '{os_family="debian"}'
Priority: 10
DesiredStates:
  - ops/sshd
  - ops/sysctl
  - ops/time-debian
  - anssi/minimal
  - anssi/minimal-debian
  - anssi/intermediary
```

To change a rule's value, add a state of yours after the pack's in the
stack, with an attribute of the same `Name`: it replaces the pack's (the
last wins).

## Waivers

An assignment can leave rules out, each with a reason:

```yaml
Exclude:
  - Rule: ops-sshd-password-authentication
    Reason: legacy backup appliance logs in with a password, CHG-1234
```

An excluded attribute is neither assessed nor applied on the assignment's
hosts. The host page lists it as *waived* with its reason (a waiver whose
rule matches no attribute is flagged), the evidence export lists it as an
exception, and saving it goes through the audit log like any catalog
change. Waivers work on Regent states only; for Ansible content use its
own switches (tags, vars) for now.

## Compliance history and trends

For each host and each assignment, regency keeps every check of each day
in a history of its own, kept **`compliance_history_months`** (default 25,
*Settings → Audit log and compliance history*), much longer than jobs and
reports. The host page and the Assignments page show the last 30 days as a
strip: one bar per day, green when the day ended compliant.

## Evidence export

*Administration → Evidence* (Cedar action `evidence.export`: admins and
the shipped `auditors` group, which also reads the audit log): pick a
period (at most 400 days), optionally hosts (label selector) and
assignments, and download a **report** (HTML, printable to PDF from the
browser) or a **CSV**. It holds:

- per host and assignment: checks, days with a known state, days
  compliant (a day counts with the state of its last check, carried over
  to the next days), non-compliance episodes, mean time to remediate, last
  state;
- exceptions: the waivers and paused hosts in force when it is made;
- who changed what: the period's accepted commands from the audit log,
  with their [tickets](access.md#tickets) (needs `audit.read`; the audit log is kept
  `audit_retention_months`, 13 by default);
- notes on what it cannot show (retention, read limits).
