# Sysadmin guide

You know your servers and SSH; you want them in a known state, to see at a
glance what drifted, and to fix it without writing a pipeline first.

1. **Install it on one machine:** [Quick start](../getting-started/quick-start.md),
   then [First steps in the web UI](../getting-started/first-steps.md): add a
   host over SSH, give it a desired state, Assess it.
2. **Describe your hosts with labels** (`role=web`, `env=prod`):
   [Hosts and labels](../operations/hosts.md). Labels decide which desired
   states a host gets.
3. **Write desired states and assign them:**
   [Assignments and effective desired states](../operations/assignments.md).
   An assignment is "these hosts get this state", like an Ansible group or
   a Puppet node group.
4. **Check and fix on a schedule:** [Running jobs and schedules](../operations/jobs-schedules.md):
   an hourly Assess shows drift, a nightly Apply fixes it.
5. **Look at one host closely**: the host page shows its state per
   assignment, its last runs line by line, and its comments. For quick
   one-off commands on many hosts, [REPL mode](../operations/repl.md) is
   the `ansible-console` of regency.
6. **Firefighting:** [pause Apply on a host](../operations/hosts.md#pausing-apply-on-a-host)
   while you fix it by hand, so the next scheduled Apply does not undo your
   fix.
7. **Hosts that you cannot reach over SSH** (outbound only): install the
   regops agent, see [Agent-based hosts](../operations/agent-based-hosts.md).

Then: [Users, API tokens and policies](../operations/access.md) for your
colleagues, and [AI agents and safety](ai-agents.md) before giving an
automated agent any access.
