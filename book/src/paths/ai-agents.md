# AI agents and safety

An AI agent (a coding assistant, a chat bot, an autonomous operator) talks
to regency like any other client: with its own account and token, through
the same API, under the same policies, in the same audit log. Nothing in
regency trusts it more because it is an agent; a few things are there to
trust it less.

## Give it its own account

- Create a **service account** for the agent and set *Used by* to
  **AI agent** (Users page). The kind is set by an admin, never by the
  token; it appears on every audit entry and in the activity feed, and
  Cedar policies can test it (`principal.kind == "agent"`).
- Put it in the shipped **`agents`** group: it may read the fleet, Assess,
  comment, and **request** an Apply, never Apply on its own (`apply.request`
  without `apply.unattended`). Every Apply it asks for waits for a person's
  approval ([source][roles], [approvals](../operations/teamwork.md#concurrent-applies-approvals-and-change-freezes)).
- Give its token an **expiry**, and make it **read-only** when it only
  needs to look.

## Connect it

`regencyctl mcp` is a Model Context Protocol server over stdio, run on the
agent's machine with the agent's own token (`regencyctl login --token-stdin`,
see [the command line](../operations/regencyctl.md#for-ai-agents-regencyctl-mcp)). It
exposes the fleet state, reports and Assess as tools; Apply only through
an approval request. It is a plain client of the API: the policies and the
audit log apply unchanged.

## What keeps it in check

| Concern | What to use |
|---|---|
| it changes hosts | no `apply.unattended`: Applies become approval requests |
| it acts during an incident or a release | a change freeze stops every Apply without `freeze.bypass`, which agents never get |
| it touches one fragile host | pause Apply on that host |
| it runs shell commands | do not give it `repl.raw` (admin template only) |
| it reads secrets | it cannot: regency stores secret references only, never values |
| you need to know what it did | the audit log (who, kind, what, ticket) and the activity feed |

## Per path

- **Sysadmins:** keep agents read-only at first (questions like "which web
  hosts drifted since Monday?"), then let them Assess.
- **DevOps:** let agents open merge requests on your Git source instead of
  calling regency at all: the review stays in your usual tool, and
  *On each change* schedules take the merged commit to the hosts.
- **SREs:** alert on audit entries of kind `agent` with outcome `denied`,
  and require a [ticket](../operations/access.md#tickets)
  (`require_ticket`) with every request.

[roles]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/policy.rs#L56-L82
