# ANSSI compliance, checked by another tool

Regency says a server is compliant because it matches the rules you gave it.
Here a second tool that knows nothing about regency, the
[OpenSCAP](https://www.open-scap.org/) scanner, judges the same servers
before and after.

![Regency's map on the left, the terminal of an OpenSCAP scanner on the right, on the same 16 servers. The scanner finds 18 of 39 ANSSI-BP-028 rules passed on each, all red; regency's Assess turns the 16 servers red too; Apply turns them green; the scanner runs again and finds 35 of 39 rules passed on each, all green](../images/anssi.gif)

*Real runs, with the waiting sped up.*

| 16 servers, on each | As installed | After Apply |
|---|---|---|
| regency | not compliant | remediated |
| OpenSCAP: rules passed | 18 of 39 | 35 of 39 |
| OpenSCAP: score | 80.3 | 93.8 |

- **The servers:** Rocky Linux 9 containers, up to date, not hardened.
  OpenSCAP was made to judge them as full servers: it skips rules in
  containers.
- **The scanner** runs on its own machine with its own SSH key, and uses its
  own profile, *ANSSI-BP-028 (minimal)*.
- **The scanner's colours** are the recording's: green from 85 % of the rules
  passed. OpenSCAP itself gives the counts and the score.

## Do it on your servers

Start with Assess, and try Apply on a test machine first, with a root session
open: these rules change PAM (password strength, lockout).

1. **Scan first**, from a machine with `openscap-utils`. The account needs
   `sudo` without a password, and the server `openscap-scanner` and
   `scap-security-guide`:

   ```bash
   oscap-ssh --sudo ops@web-01 22 xccdf eval --profile anssi_bp28_minimal \
     --results web-01.xml --report web-01.html \
     /usr/share/xml/scap/ssg/content/ssg-rl9-ds.xml
   ```

   `ssg-rl9-ds.xml` is Rocky Linux 9's; use your distribution's file.

2. **Add the pack**: a [Git source](../operations/sources.md) named
   `anssi-bp-028` on `https://github.com/regent-project/catalog.git`, branch
   `main`, path `security/anssi-bp-028`.

3. **Assign it** to the servers labelled `compliance = anssi`:

   ```yaml
   # assignments/anssi-minimal.yaml in your own source
   Selector: '{compliance="anssi"}'
   DesiredStates:
     - anssi-bp-028/minimal-rhel
     - anssi-bp-028/minimal
     - openscap-extras
   ```

   On Debian and Ubuntu, `minimal-debian` replaces `minimal-rhel`. On the RHEL
   family, an `authselect` profile must be selected first.

4. **Assess**, look at what fails, then **Apply** and scan again.

### What the scanner asks on top of the pack

`openscap-extras` is a desired state of our own, in the same source as the
assignment. It holds six settings the pack does not set and OpenSCAP checks:

| File | Setting |
|---|---|
| `/etc/security/pwquality.conf` | `minclass = 4` |
| `/etc/security/pwquality.conf` | `retry = 3` |
| `/etc/login.defs` | `PASS_MIN_LEN 15` |
| `/etc/dnf/automatic.conf` | `upgrade_type = security` |
| `/etc/dnf/automatic.conf` | `apply_updates = yes` |
| systemd | `dnf-automatic.timer` enabled and started |

Each setting is a check, fixed by a runbook of the pack:

```yaml
# desired_states/openscap-extras.yaml
Attributes:
  - Name: site-R31-minclass
    Become: !Sudo
    Detail: !CommandCheck
      Cmd: grep -Eqx 'minclass *= *4' /etc/security/pwquality.conf
    Remediate: !Runbook
      Name: anssi-set-key
      Inputs:
        file: /etc/security/pwquality.conf
        key: minclass
        value: '4'
        separator: ' = '
```

## What still fails

Four rules, left out on purpose:

- **yearly expiry of root's password**: once it has expired, root's cron jobs
  stop;
- **signatures of local packages**: it refuses unsigned packages installed
  from a file;
- **password hashing rounds in PAM** (two rules): they need an `authselect`
  profile of your own.

Neither result means compliant with the whole guide: some recommendations
need a person. The
[pack's README](https://github.com/regent-project/catalog/blob/main/security/anssi-bp-028/README.md)
says which ones are fixed, only checked, or left to you.

## Next

- Keep them that way: a [schedule](../operations/jobs-schedules.md) that runs
  Assess and shows what drifts.
- Leave a rule out with a reason, and export the history for an auditor:
  [Compliance](../operations/compliance.md).
