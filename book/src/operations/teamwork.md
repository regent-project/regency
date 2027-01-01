# Teamwork: activity, comments, notifications, approvals

regency is shared by a team: everyone sees the same live map. On top of it:

## Activity

*Activity → Activity* lists what people did to the fleet in the last 24
hours: runs (Assess, Apply, ad hoc, REPL), cancellations, schedule and
catalog changes, comments, approvals and the change freeze, with each run's
progress. The masthead shows the runs in progress and who started them.
Sign-ins and administration (accounts, policies, configuration) are in the
audit log only. Reading the activity needs the Cedar action
`activity.read` (every shipped role).

## Comments

Hosts (host page), jobs (*Jobs* page, *Comment*) and assignments (the
assignment editor) take comments: "draining until Friday — alice". Whoever
may read the host or assignment reads its comments; writing needs
`comment.write` (operators, enforcers); authors edit and delete their own,
`comment.moderate` (admins) deletes anyone's.

## Links

Whatever a page names is a link to it: from an assignment to its source, its
desired states and its hosts, from a job to its schedule or its runbook, from
the audit log to what was changed. The item opens above the page you are on,
which stays as it is; closing it leaves you there.

An open item has its own address, for example
`/assignments?open=infra/web`: copy it from the browser to send it to a
colleague. `?q=infra/` lists one source's desired states, assignments or
runbooks.

## Saved views

The Hosts, Jobs and map pages' *Views* save the current filters under a
name, for you, for a group (a team) or for everyone; sharing needs
`view.share`. The filters are in the page's address too, so a filtered page
can also be sent as a link.

On the map, a view holds the display (by assignment or by labels, with
its label keys and the *Assignments* tick box), the
assignment cards clicked open, the find box and the selected host. Where
you moved cards and hosts, and the panels' sizes, stay in your browser.

## Notifications

The **notifier** service sends notifications. Configure it in
`/etc/regency/notifier.toml`:

```toml
[notifier]
link = "https://regency.example.com"   # links in messages

[notifier.smtp]
server = "smtp.example.com"
security = "starttls"                  # or "tls"; "none" only at levels 0-1
username = "regency"
password = { SecRef = "/etc/regency/secrets/notifier.smtp" }
from = "regency <regency@example.com>"

[[notifier.channels]]
name = "ops-slack"
kind = "slack"                         # slack | pagerduty | webhook
url = { SecRef = "/etc/regency/secrets/ops-slack.url" }
```

Channel URLs (and PagerDuty routing keys) are secret references; from
security level 2 they must be `https://`. Admins (`notification.manage`)
then write the fleet's notification rules in *Administration →
Notifications*: events (job failed, host non-compliant, host failed, agent
not reporting, certificate pending, Apply started, Apply awaiting
approval, host remediated, remediation limit reached, misconfigured
remediation), hosts (label selector, assignments; empty = every host), e-mail
addresses and channels. *Host remediated* can be narrowed to attribute
names (e.g. only `app-pool-alive`): an Apply that fixed other attributes
then sends nothing. Rules belong to the fleet, not to anyone's
account: they keep working whoever wrote them. Events of a rule are
grouped over `batch_sec` (30 s): a failed Apply on 500 hosts is one
message.

A rule's **Test** button sends a test message to its addresses and
channels at once, to check the notifier's settings.

Several notifier replicas send each event once (shard locks on RabbitMQ);
delivery is best effort (three tries, then logged and counted in
`regency_notifier_batches_total`).

## Concurrent Applies, approvals and change freezes

An Apply on hosts where someone else's Apply (or a schedule's) is running
asks for confirmation first.

**Who needs an approval is a policy.** Two Cedar actions cover Apply:

| Action | The Apply… | Shipped roles |
|---|---|---|
| `apply.unattended` | runs at once | enforcers, admins |
| `apply.request` | becomes an approval request (buttons say *Request Apply*) | admins (through "everything"); give it to whoever must ask first, e.g. AI agents |

A request waits for someone else's approval: a person with `apply.approve`
on every host it selects (admins in the shipped roles); never its
requester ([source][four-eyes]). Approving runs it at once; requests expire after 24 hours. A
request keeps the runbook it asks for: editing the runbook afterwards does
not change what an approval runs, the new version needs its own request. When
`apply.unattended` covers only some of a run's hosts, the whole run becomes
a request. A principal with neither action cannot Apply.

*Activity → Approvals* starts a **change freeze** (a reason, an optional
end). During it, every Apply asked from regency becomes a request, even
with `apply.unattended`, unless its principal also has **`freeze.bypass`**
(on `Settings::"global"`): no shipped role has it, not even admins; give
it with a policy ([source][gate]) to the identities that must deploy during a freeze (CI
service accounts, for instance). REPL Applies are refused during a freeze
(unless `freeze.bypass`); schedules keep running (pause them if the
freeze must stop them too). An Apply schedule's author needs
`apply.unattended` (checked when it is saved and at every run).

The audit log says which way an Apply went: run at once, request (and
why), or freeze bypassed.

[four-eyes]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/collab.rs#L563-L579
[gate]: https://github.com/regent-project/regency/blob/v0.29.0/api/src/teamwork.rs#L222-L247
