# DevOps guide

You want the fleet described in Git, changes reviewed in merge requests,
and commits reaching hosts without someone clicking a button.

1. **A Git source:** [Sources (Git)](../operations/sources.md). Hosts,
   desired states and assignments live in your repository; regency reads
   it and shows its items read-only.
2. **Layering:** [Assignments](../operations/assignments.md): a base state
   for every host, role states on top, overrides by attribute name, like
   Helm values files.
3. **Ansible content:** your roles and playbooks run as they are,
   see [Automation engines (Ansible)](../operations/automation-engines.md).
4. **Apply on each commit:** a schedule with *On each change*
   ([Running jobs and schedules](../operations/jobs-schedules.md#on-each-change)),
   like Argo CD's auto-sync. Large fleets: run it in waves.
5. **Schedules and policies in Git too:**
   [Schedules and policies in Git](../operations/sources.md#schedules-and-policies-in-git).
6. **From CI:** an API token (read-only or not, with an expiry) and
   `regencyctl` (contexts, `--output json`, exit codes for scripts):
   [Users, API tokens and policies](../operations/access.md).
7. **Review before it runs:** approvals and change freezes,
   [Teamwork](../operations/teamwork.md#concurrent-applies-approvals-and-change-freezes).

Then: [AI agents and safety](ai-agents.md) if a coding agent or a bot will
open merge requests or call regency.
