# SRE guide

You run regency as a service for others, and you want it reliable,
observable and safe to change.

1. **Pick a deployment mode** and know its limits:
   [Deployment modes](../deployment/modes.md) (single node, scalable,
   clustered), then [High availability](../architecture/high-availability.md)
   and [RabbitMQ and CouchDB](../deployment/infrastructure.md).
2. **Security levels**, inside and outside:
   [Security levels](../operations/security.md). Production runs at 3.
3. **Observability:** JSON logs with shared field names, `/metrics`,
   health probes: [Observability](../operations/observability.md). The
   audit log goes to your SIEM as log lines
   ([Exporting to a SIEM](../operations/access.md#exporting-to-a-siem)).
4. **Safe rollouts:** waves with a failure threshold, change freezes,
   approvals, pauses per host:
   [Running jobs and schedules](../operations/jobs-schedules.md),
   [Teamwork](../operations/teamwork.md).
5. **Alerting:** notification rules (e-mail, Slack, PagerDuty, webhooks):
   [Teamwork](../operations/teamwork.md#notifications).
6. **Backups, recovery, upgrades:**
   [Retention and backups](../operations/retention-backups.md),
   [Disaster recovery](../deployment/modes.md#disaster-recovery),
   [Upgrades](../operations/upgrades.md),
   [Troubleshooting](../operations/troubleshooting.md).

Then: [AI agents and safety](ai-agents.md) before letting an automated
agent near production.
