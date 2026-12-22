# Troubleshooting

| Symptom | Look at |
|---|---|
| a service exits at startup with "refusing to start" | the listed violations: its configuration is weaker than its [security levels](security.md) |
| a service is not ready | `/readyz` on its health port, or **Administration → Services** |
| jobs stay `PENDING` | runners of the job's pool (`regency.tasks.<pool>.*` queues have consumers?), the runner's logs |
| every authenticator code is refused ("wrong code"), or jobs show times in the future | the clock of the api's machine: codes are accepted 30 s either side of it, so run NTP (chrony, systemd-timesyncd) on every regency machine |
| a job ends in error "refused" | the runner's security level vs the host's connection (e.g. SSH without `HostKey` at level 2) |
| a job ends in `Failed to get secret: '<path> : No such file or directory'` although the file exists | the runner's sandbox: its `/tmp` is its own and home directories are hidden; move the file (e.g. `/etc/regency/host-secrets/`, readable by `regency`), see [Where the runner can read files](../deployment/packages.md#where-the-runner-can-read-files) |
| a job ends in error "inline credentials" | the host definition holds a password instead of a secret reference |
| "host busy" | another remediation (or regops) held the host lock longer than the timeout |
| "task built with regent-sdk X" | scheduler and runners run different regent-sdk versions: finish the upgrade |
| a host is "conflicting" | two sources define it differently: align them |
| an agent-based host gets no job, or its job ends in "host unreachable" | its agent has no open channel to an agent gateway: regops' `[Regency] accept_tasks`, its logs, the host's *Channel* line on the map |
| an agent-based host applies nothing from regency | regops' `[Regency] state_source = "Regency"`, the assignments selecting it, `/var/lib/regops/state.json` (last state kept) |
| a host shows *limit reached* | an attribute's remediation failed 3 times in a row (its `RemediationLimit`): Apply no longer touches it. Fix the cause (run log of the failed Applies), then *Reset* under *Failed remediations* on the host page |
| a host shows *needs a runner* | an attribute names a `From: Runner` runbook, but the host was applied by its agent alone (regops): run an Apply from regency (runners, or the agent's channel with `accept_tasks`), which runs the runbook on a runner |
| a regops host does not appear | the agent gateway's logs (certificate identity, pending fingerprint), regops' spool |
| a central configuration is not applied | **Administration → Services**: "config refused" shows the reason; keys set in files are pinned |
| messages in `regency.dead.parked` | messages that kept failing; the recorder logs say why |

Every log line of a job carries its `job_id`: search for it across all
services to follow the job end to end.
