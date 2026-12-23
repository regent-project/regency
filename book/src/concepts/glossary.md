# Glossary

| Term | Meaning |
|---|---|
| **Assess** | read-only compliance check of a host against a desired state |
| **Apply** | assess, then remediate what differs |
| **Attribute** | one building block of a desired state (a package, a file line, a service…) |
| **Action** | a step of a runbook (script, service or IIS pool operation, HTTP call): no check, success = exit code |
| **Desired state** | the desired configuration of a host: a list of attributes, each assessable |
| **Runbook** | actions run on a host (or on the runner) to remediate an attribute (`Remediate: !Runbook`) or on demand; catalog item, unique name fleet-wide |
| **Remediation limit** | after that many failed remediations of an attribute in a row (default 3), Apply leaves it non-compliant without touching it, until reset |
| **Host definition** | one host of the catalog: id, endpoint, connection, labels, runner pool, variables |
| **Label** | a `key=value` pair on a host; built in: `host`, `source`, `engine` and `group` (Ansible groups). Hosts are selected by labels, like Loki streams or Kubernetes pods |
| **Label selector** | which hosts something applies to: `{env="prod", role=~"web\|api"}`; `{}` = every host |
| **Catalog** | every source, host definition, desired state and assignment known to regency |
| **Source** | where catalog items come from: a Git repository, the API, or the web UI |
| **Assignment** | a label selector + a priority + a stack of desired states (base first, the last wins): what the hosts it selects should look like |
| **Effective desired state** | a host's desired state: the final states of every assignment selecting it, added up by priority (an attribute two of them set differently is a conflict) |
| **Task / job** | one host + its effective desired state (or an ad hoc attribute) + a mode; its id is the idempotency key |
| **Report** | the result of a task: compliance status, remediations, runbooks run, error |
| **Schedule** | a recurring rule: at a given interval or cron time, Assess or Apply the hosts of an assignment |
| **Run** | an immediate, one-off order (from the UI or the API) |
| **Host selector** | host ids, assignments, `label=value` matches and a label selector, resolved when a run fires (schedules run an assignment's hosts) |
| **Runner pool** | a group of runners serving some hosts (e.g. a network zone) |
| **Agentless host** | reached by runners over SSH/SSHOQ |
| **Agent-based host** | runs regops and reports to the agent gateway; may take its desired state and jobs from regency through it |
| **Security level** | 0 open, 1 authenticated, 2 encrypted, 3 hardened |
| **Central configuration** | service settings stored in CouchDB and edited from the web UI |
| **Instance** | one running process of a service (one replica) |
| **Distribution** | a tested combination of component versions (Helm chart, compose bundle) |
| **Ticket** | your change or ticket number (`CHG-1234`), recorded in the audit log with every change made under it |
