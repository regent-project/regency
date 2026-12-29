# Compliance: baseline packs, exceptions, report

## Baseline packs

The [Regent catalog](https://github.com/regent-project/catalog) holds packs
of desired states you assign like any other, among them:

- **Linux base** (`operations/linux-base`): SSH, kernel, journal, time,
  audit, automatic updates.
- **ANSSI-BP-028** (`security/anssi-bp-028`): levels minimal, intermediary
  and enhanced. [On 16 servers, checked by OpenSCAP](../use-cases/anssi.md).

Its README lists the other packs, what each state does, which states to stack
for common kinds of servers, and the limits. The packs have not been tested
on every distribution yet: start with Assess, and try Apply on a test
machine first.

Add a Git source per pack on `https://github.com/regent-project/catalog.git`,
branch `main`, with the pack's folder as its path (no credentials needed).
The runbooks its states need come with it. Then create assignments that stack
the states you want. Here the sources are named after the packs:

```yaml
# assignments/hardening.yaml in your own source
Selector: '{os_family="debian"}'
Priority: 10
DesiredStates:
  - linux-base/sshd-hardening
  - linux-base/sshd-keys-only
  - linux-base/sysctl-network
  - linux-base/time-debian
  - anssi-bp-028/minimal-debian
  - anssi-bp-028/minimal
```

`os_family` is a label you set on your hosts, not a built-in one. The rules
use `sudo`: the account regency logs in with needs it without a password, for
Assess too.

To change a rule's value, add a state of yours after the pack's in the
stack, with an attribute of the same `Name`: it replaces the pack's (the
last wins).

## Exceptions

An assignment can leave rules out on its hosts, each with a reason. In the
web UI, the **Exceptions** field of the assignment takes
one per line, the rule's `Name` then the reason:

```yaml
ops-sshd-password-authentication: legacy backup appliance logs in with a password, CHG-1234
```

In a Git source:

```yaml
Exclude:
  - Rule: ops-sshd-password-authentication
    Reason: legacy backup appliance logs in with a password, CHG-1234
```

An excluded attribute is neither assessed nor applied on the assignment's
hosts. The host page lists it under *Exceptions* with its reason (one whose
rule matches no attribute is flagged), the compliance report lists it too (kind
`rule`), and saving it goes through the audit log like any
catalog change. Exceptions work on Regent states only; for Ansible content use its
own switches (tags, vars) for now.

## Compliance history and trends

For each host and each assignment, regency keeps every check of each day
in a history of its own, kept **`compliance_history_months`** (default 25,
*Settings → Audit log and compliance history*), much longer than jobs and
reports. The host page and the Assignments page show the last 30 days as a
strip: one bar per day, green when the day ended compliant.

**Why?** next to the strip, or a click on a day, lists what ended that day
not compliant: each host (each assignment, on a host's page) with the check
that says so, the attributes that failed and the job's log. Attributes and
logs come from the job's report, so older days than `retention_months` only
show the result. Only hosts you may read are listed, at most 500.

## Compliance report

*Administration → Compliance report* (Cedar action `evidence.export`: admins and
the shipped `auditors` group, which also reads the audit log): pick a
period (at most 400 days), optionally hosts (label selector) and
assignments, and download it as a **page** (HTML, printable to PDF from the
browser) or a **CSV**. It holds:

- per host and assignment: checks, days with a known state, days
  compliant (a day counts with the state of its last check, carried over
  to the next days), non-compliance episodes, mean time to remediate, last
  state;
- exceptions: the rules left out and paused hosts in force when it is made;
- who changed what: the period's accepted commands from the audit log,
  with their [tickets](access.md#tickets) (needs `audit.read`; the audit log is kept
  `audit_retention_months`, 13 by default);
- notes on what it cannot show (retention, read limits).
