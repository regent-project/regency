# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.12.0

**Sign-in and accounts.** Users of an **LDAP directory or Active
Directory** sign in with their directory password, no local account
needed; their groups, like those of OIDC providers, become regency groups
through **group mappings** (*Settings → Sign-in and accounts*). The same
card sets the rules for local accounts: **lockout** after failed sign-ins,
password **maximum age** and **history**, and **two-factor authentication
required** for everyone. An admin setting a password can ask for it to be
**changed at the next sign-in**; until a required step is done, the user
only sees their Profile page. **API tokens** get a name, a lifetime, an
optional **read-only** scope, and show when they were created and last
used. Sessions last 8 hours by default (was 12).

**Security keys and SCIM.** Users can sign in with a **security key or
passkey** (WebAuthn) as their second factor, next to authenticator apps,
once an admin sets the WebAuthn domain in Settings. Identity providers can
**provision accounts and groups through SCIM 2.0** (`/scim/v2`): a
deactivated user loses access at once, and provisioned groups count like
OIDC and LDAP groups.

**Deployment modes.** The book describes three modes (single node,
scalable, clustered), how to move from one to the next, how to use a
RabbitMQ or CouchDB you already run, and disaster recovery. A single-node
RabbitMQ or CouchDB is supported (three nodes remain the way to high
availability), and `[rabbitmq] vhost` now also names the AMQP virtual host
when `url` has none (it was only used for streams).

**Compliance.** Regency ships **baseline packs**, desired states to
assign like any other: an **OPS baseline** (SSH server, sysctls, journal,
time, auditd, automatic updates) and **ANSSI-BP-028** (minimal,
intermediary, enhanced), in the repository's `packs/` folder. Assignments
can **waive** rules (`Exclude:` with a reason), shown as *waived* on the
host. A **compliance history** per host and assignment is kept for
`compliance_history_months` (25 by default), shown as 30-day trends, and
*Administration → Evidence* exports compliance over a period, the
exceptions and who changed what, as CSV or a printable report, for admins
and the new **auditors** group.

**HPC and Kubernetes nodes.** New source kinds `slurm`, `pbs` and
`kubernetes` read node states (slurmrestd or `scontrol` over SSH,
`pbsnodes` over SSH, the Kubernetes API) and turn them into reserved
labels of the hosts you already have (`slurm_state`, `slurm_partition`,
`pbs_state`, `k8s_ready`, `k8s_schedulable`, …), so assignments and runs
can select idle, drained or cordoned nodes. A source that has not been
read for a while marks its state labels `stale`. See *HPC and Kubernetes
nodes* in the book.

**User profiles.** Everyone signed in has a *Profile* page (user menu):
preferences kept by regency, so they follow you to every browser (theme,
relative or absolute timestamps, browser time zone or UTC, start page), a
password change for local accounts, and *Sign out other sessions*.
Changing a password, yours or (as an admin) someone else's, signs out the
account's other sessions.

**Two-factor authentication and audit log.** Local users can add a second
factor from their Profile page: an authenticator app (TOTP) plus ten
single-use recovery codes. Signing in then asks for a code after the
password. Admins can reset a user's second factor. *Administration → Audit
log* lists sign-ins (refused ones too), second-factor checks, every change
accepted and every request refused by the policies: who, what, when, from
where, and for changes to the catalog, policies, settings, schedules,
configuration and notification rules, what changed. It is kept as long as
jobs, and exportable as CSV. *Administration → Secrets* lists every secret
reference in use and where (never the values).

**Teamwork.** See who does what to the fleet: *Activity* lists the last
day's runs, cancellations, schedule and catalog changes and comments, with
each run's progress; the masthead shows the runs in progress ("alice:
Apply on assignments web"). Leave **comments** on hosts, jobs and
assignments for the next shift. **Save views** of the Hosts and Jobs
pages' filters for yourself, your team or everyone. Get **notifications**
by e-mail, Slack, PagerDuty or webhook when a job fails, a host turns
non-compliant, fails or stops reporting, a certificate waits for approval,
an Apply starts or waits for approval: admins write fleet-wide
notification rules in *Administration → Notifications* (with a *Test*
button). They are sent by the new **notifier** service. An Apply on hosts
where someone else's Apply is running asks for confirmation first, and
during a **change freeze** (*Activity → Approvals*) every Apply asked from
regency waits for someone else's approval (four eyes).

**Daily use.** A *Needs attention* page lists the hosts to act on; the
live view finds a host by name and draws defined hosts that never ran;
tables sort, page and export; the Hosts page acts on a selection of hosts;
schedules can *Run now*; confirmations, toasts, relative times, keyboard
shortcuts and links to the documentation throughout. Agent-based hosts
whose id matches an **autosign** pattern get their self-signed certificate
approved at first contact (security levels 0 and 1, like Puppet's
autosign).

Built on regent-sdk 0.30.0.

**Who may Apply without asking is a policy.** Cedar's `apply` action is
replaced by `apply.unattended` (the Apply runs at once: enforcers and
admins) and `apply.request` (the Apply waits for someone's approval, with
*Request Apply* buttons), and `freeze.bypass` lets chosen identities, CI
for instance, Apply during a change freeze. Raw REPL output needs its own
permission, `repl.read_raw`, and can be **searched** across every host
and session.

Every change is now written to the **audit log before it is made**
(no entry, no change), can carry a **change reference** (ticket), which
can be required, and the audit log is **kept 13 months** by default,
apart from jobs and reports.

**Apply on each new commit, schedules and policies in Git** (like Argo
CD's auto-sync): a schedule can run *on each change* of its assignment (a
new commit of its states, or an edit in regency), once per revision. A Git
source can also hold `schedules/` and Cedar `policies/`, read-only in
regency, when an administrator turns them on for it; its schedules run as
that administrator.

**Pause Apply on a host**, like `puppet agent --disable`: from the host
page, with a reason and an optional end, so an emergency fix is not undone
by the next scheduled Apply. While paused, Applies are skipped and
recorded as skipped (cancelled, with who paused it and why), Assess keeps
running so the drift stays visible; an Apply started by hand asks first.
Paused hosts carry a mark on the map, in the Hosts table and in host
panels; notification rules can tell when a host is paused and when a
pause ends.

**Sessions you can see and end.** The web client keeps its session in an
HttpOnly cookie, out of reach of scripts in the page, with a CSRF check on
every request. The Profile lists your sessions (browser, address, sign-in
time, last use) and ends any of them; *Log out* ends the session at the
server too. Sign-in lockout, the limit on wrong second-factor codes and
"a code is never accepted twice" now hold across every api replica, not
per replica.

**Apply in waves.** An Apply of an assignment, or an Apply schedule, can
run in waves (opt-in; all at once stays the default): a few hosts first
(canaries chosen by labels), then more, with an optional pause or a
*Continue* between waves; the rollout stops by itself when a wave fails on
more hosts than allowed. *Activity → Rollouts* follows them and stops,
continues or resumes them; the notifier can tell when one stops, waits or
completes.

**Make regency yours.** The Profile's new *Display* card and choices made
in place: compact density, ISO or localized dates, which top-bar counters
show, a sidebar with hidden, reordered and pinned entries (*Customize*),
the columns of the Hosts, Jobs and Needs attention tables (a column per
label key, too), rows per page and default sort, a default saved view per
page, a saved view as start page, and how the Live view opens and what it
draws. Kept in your profile, so it follows you; display only.

**`regencyctl` is regency's command line**, like `kubectl`: `regencyctl
login https://regency.example.com` (password and second factor, or an API
token), then `get` / `describe` hosts, jobs, assignments and more, `run
assess|apply` (with `--wait` and exit codes for CI, `--waves`), `cancel`,
`logs -f`, `host pause|resume`, approvals and rollouts, with several
instances as contexts. **`regencyctl mcp`** lets an AI agent read the fleet,
assess, and request Applies with its own token, under the same policies and
audit log.

**Upgrading:** no data migration. Run `regencyctl init` again (it
creates the notifier's accounts and the `regency.auth` stream, and gives
api its rights on it; the recorder creates the new
`regency_collab` database by itself), then restart the recorder (new
CouchDB views, `_security` of every database for the notifier, and of
`regency_settings` for the scheduler). Upgrade
recorder with api: an older recorder parks the new `user.*`, `audit.*`,
`comment.*`, `view.*`, `subscription.*`, `approval.*` and `rollout.*`
commands instead
of applying them (audit entries are then only api's log lines).
api needs a new secret, `[api] mfa_seal_key` (≥ 32 random bytes, e.g.
`/etc/regency/secrets/mfa-seal-key`; the all-in-one generates it):
second-factor secrets are sealed with it, so `session_key` can be rotated
alone. **Clean break of the Cedar action `apply`:** stored policies naming
`Action::"apply"` no longer validate; rewrite them with
`Action::"apply.unattended"` (or `"apply.request"`) before upgrading. New
Cedar actions `repl.read_raw` (operators, enforcers, admins: reading raw
REPL output), `apply.request` and `freeze.bypass` (granted by no shipped
role, admins included); new shipped group `agents`. New Cedar action
`host.pause` (operators, enforcers, admins). Upgrade the scheduler,
runners and api together for pauses (an older runner ignores the pause
notices; an older recorder parks `host.pause`). Cedar's `User` and
`ServiceAccount` gain the attribute `kind`. New Cedar
actions: `audit.read`, `comment.moderate`, `apply.approve` and
`notification.manage` (admins), `activity.read` (every shipped role),
`comment.write` and `view.share` (operators, enforcers); custom policies
may need them. Sessions now last 8 hours unless `session_ttl_sec` says
otherwise. The notifier is a new package (`regency-notifier`) and image
target (`notifier`); the all-in-one runs it. Restart the recorder before the
scheduler and sourcesync: it gives them read access to the jobs databases
(scheduler, on-change schedules) and to `regency_schedules` /
`regency_policies` (sourcesync, Git schedules and policies).

## scheduler

- D58: hosts carry the labels of workload-manager sources (state keys
  `stale` when a source has not been read for `stale_after_sec`).
- D59: rollouts in waves: a `run` command or an Apply schedule with a
  wave plan records a rollout (`RolloutEvent`s on `regency.lifecycle`,
  routing key `rollout`); the leader of the shard of its origin drives it
  every 5 s from its jobs (wave ends, failure threshold, pauses, change
  freeze for runs, hosts re-checked before each wave), and a former
  leader's wave is published again (same keys). A schedule's fire time is
  skipped while its previous rollout is active. Reads `regency_settings`
  (change freeze).
- D50: schedules *on each change* (`Recurrence::OnChange`): fired once per
  revision of their assignment after it settled
  (`[scheduler] on_change_settle_sec`, 30 s), keys
  `chg:{schedule}:{revision}:{host}`, no TTL; a revision whose jobs exist
  in the jobs databases (this month or the previous one) is not fired
  again, so the scheduler now reads the jobs databases.
- D45: follows host pauses (`pause:` documents of `regency_schedules`);
  an Apply for a paused host is not published but recorded as
  `CANCELLED` ("skipped: host paused by …"), unless the run was confirmed
  on paused hosts (`ignore_pause`); metric result `paused`.

## runner

- D45: follows pause notices on `regency.control` and skips the Applies
  already queued for a paused host (recorded as `CANCELLED`, metric
  `skipped_paused`); REPL commands and confirmed runs are not affected.

## recorder

- D53: `user.mfa` changes for security keys; SCIM accounts and groups
  (`user.scim_group`); SCIM never takes over a local account.
- D49: daily compliance history (`regency_compliance_YYYYMM`, `day:`
  documents per host and assignment), dropped after
  `compliance_history_months`.
- D58: `catalog.labels` (from sourcesync only): `labels:{source}:{host}`
  and `collector:{source}` catalog documents, written in bulk.
- D59: `rollout:{id}` documents in the monthly jobs databases, merged from
  the scheduler's `RolloutEvent`s (forward-only) and from `rollout.control`
  commands (binding `rollout.*`).
- D60: commands `user.session`, `user.session_used`,
  `user.session_revoke` (`session:{principal}:{id}` documents in
  `regency_users`, written for their own principal only); the daily
  cleanup forgets sessions expired for a day.
- D50: schedules and policies with a `source` (from Git) are written and
  deleted by sourcesync only, and sourcesync writes no other; the
  scheduler's and sourcesync's new read rights are set on the databases'
  `_security` at start.
- D45: commands `host.pause` (the `pause:{host}` document in
  `regency_schedules`) and `host.resume` (deletes it); deleting a host
  deletes its pause. The notifier role now reads `regency_schedules`.
- D44: audit databases are dropped by `audit_retention_months` (default
  13), no longer by `retention_months`; `settings.set` checks it and
  `require_ticket`.

- Teamwork: commands `comment.upsert` / `comment.delete`, `view.upsert` /
  `view.delete`, `subscription.upsert` / `subscription.delete`,
  `approval.request` / `approval.decide` (new bindings) written to the new
  `regency_collab` database, which it creates at start. Comments are
  edited by their author only; an approval is decided once, never by its
  requester.
- Commands `user.profile` (a principal's preferences, `profile:` documents
  in `regency_users`) and `user.credentials` (a user's own new password
  and sessions cut-off); deleting a user deletes its profile.
- Command `user.mfa` (a local user's second factor: enable, use a recovery
  code, new recovery codes, remove); `user.upsert` keeps the stored factor.
- Audit log: `audit.record` commands (new binding `audit.*` on its command
  queue) written to monthly `regency_audit_YYYYMM` databases, created and
  dropped with the jobs and reports ones.
- Sign-in rules: keeps each local account's password change time and
  previous password hashes (`password_history`), clears
  `must_change_password` when the user sets a new password; command
  `user.token_used` (an API token's last use, to the hour).
- Command `subscription.test`: a test message request for the notifier.

## api

- Job lists (Jobs page, `regencyctl get jobs`, live views by origin or
  hosts) kept the **oldest** 5,000 jobs of their period and missed the
  newest on a busy fleet; they now keep the newest (new view `by_created`
  in the jobs databases).
- D53: WebAuthn second factor (`BeginKeyEnrollment`,
  `ConfirmKeyEnrollment`, `RemoveSecurityKey`, `LoginMfa.webauthn`,
  settings `webauthn_rp_id` / `webauthn_origins`); SCIM 2.0 endpoint
  `/scim/v2` (Cedar action `scim.provision`); SCIM accounts gate OIDC and
  LDAP sign-ins and add their groups.
- D49: `ExportEvidence` (CSV / HTML) and `GetComplianceHistory`; Cedar
  action `evidence.export`, shipped group `auditors`; waivers in
  `GetEffectiveState` (`waived`), refused on Ansible stacks; setting
  `compliance_history_months`.
- D58: collected labels in host summaries, selectors and Cedar; clients
  cannot write `labels:` / `collector:` items; labels `slurm_*`, `pbs_*`,
  `k8s_*` refused on host definitions.
- D57: `Preferences` gains `density`, `date_format`, `sidebar`,
  `columns`, `tables`, `default_views`, `map`, `masthead_hidden` (fields
  5–12), checked by `SetPreferences` (known values, label keys, at most
  50 columns per table, 100 pins, 16 KiB); `start_page` accepts
  `view:<saved view id>`.
- D59: `RunNowRequest.waves` (Apply of assignments only),
  `Schedule.waves` (Apply schedules only), `Accepted.rollout_id`; RPCs
  `ListRollouts`, `GetRollout` (live counts of the wave in progress) and
  `ControlRollout` (stop, stop and cancel, continue, resume; Stop for its
  author or `cancel`, Continue / Resume need `apply.unattended` on the
  hosts left).
- D60: `Login` / `LoginMfa` (and `ChangePassword`,
  `SignOutOtherSessions`) with metadata `regency-session-cookie: 1` answer
  the session in an HttpOnly `regency_session` cookie
  (`SameSite=Strict`, `Secure` when api terminates TLS or
  `tls_offloaded`) and `LoginResponse.csrf`, the value every cookie
  request carries in `x-regency-csrf`; sessions get an id; new RPCs
  `ListSessions`, `RevokeSession`, `Logout` (clears the cookie); a session
  ended on any replica is refused by all (session docs in
  `regency_users`). Lockout, wrong second-factor codes and used TOTP steps
  are shared through the stream `regency.auth` (`[api] auth_lookback_sec`,
  a day).
- D50: `Schedule.on_change`, `Schedule.source` and `Policy.source`;
  Git-owned schedules and policies are refused for edit and delete
  (`FAILED_PRECONDITION`); saving a Git source with `sync.schedules` needs
  `schedule.upsert` and stamps the caller as `run_as`, `sync.policies`
  needs `policy.upsert`.
- D45: `PauseHost` / `ResumeHost` (action `host.pause`; the command, then
  a notice on `regency.control` for the runners), `ListPauses`,
  `HostSummary.pause`; `RunNow` Apply on paused hosts answers
  `FAILED_PRECONDITION` "host paused: …" unless `confirm_paused` (which
  needs `host.pause` on them); audit entries show the reason and end.
- Teamwork: `WatchActivity` (the last day's runs, cancellations, schedule,
  catalog, comment and approval commands from the audit log, with each
  run's job counts; action `activity.read`); `ListComments`,
  `UpsertComment`, `DeleteComment` (actions `comment.write`,
  `comment.moderate`); `ListViews`, `UpsertView`, `DeleteView` (shared ones:
  `view.share`); `ListSubscriptions`, `UpsertSubscription`,
  `DeleteSubscription` (fleet-wide rules, `notification.manage`; channels
  and e-mail from the notifiers' status); `ListApprovals`, `DecideApproval`
  (`apply.approve` on every host, never the requester).
- D44: a command that changes something is published only after its
  audit entry (publisher confirm); otherwise `UNAVAILABLE` "audit log
  unavailable, nothing done". Change references: request metadata
  `regency-ticket` (≤ 200 characters), kept on the command envelope
  (`ticket`), in the audit entry (`AuditEvent.ticket`, searched by the
  text filter) and on approvals; setting `require_ticket` refuses changes
  without one (`FAILED_PRECONDITION` "ticket required"). Setting
  `audit_retention_months` (default 13) bounds the audit months read.
- D54: service accounts have a `kind` (`ci`, `agent`, `integration`;
  `UpsertUserRequest.kind`, `User.kind`), set by admins only; users are
  `human`. Cedar sees it as `principal.kind`; audit entries carry it
  (`AuditEvent.kind`). New shipped role `agents` (read, Assess, comment,
  `apply.request`).
- D47: `RunNow` Apply runs at once with `apply.unattended` on every host,
  else becomes an approval request when `apply.request` covers the rest
  (the whole run), else is refused; during a change freeze, only
  principals with `freeze.bypass` Apply at once (REPL Applies likewise);
  `UpsertSchedule` of an Apply schedule needs `apply.unattended` on its
  current hosts; the audit entry says which way it went.
  `WhoAmIResponse.apply` (`unattended`, `request` or empty) tells clients
  how to label Apply buttons.
- `RunNow` with mode Apply: refused with `concurrent apply: …` while
  another principal's Apply (or a schedule's) runs on one of its hosts,
  unless `confirm_concurrent`; during a change freeze (setting
  `change_freeze`, checked by `SetSettings`) it becomes an approval request
  (`Accepted.pending_approval`); approving it publishes the run under the
  requester with the same command id. REPL Applies are refused during a
  freeze.
- Two-factor authentication: RPCs `LoginMfa` (`Login` answers
  `mfa_required` and a ticket for accounts with a second factor),
  `BeginMfaEnrollment`, `ConfirmMfaEnrollment`, `RegenerateRecoveryCodes`,
  `DisableMfa` (these three ask for the current password), `ResetUserMfa`
  (action `user.upsert`); TOTP RFC 6238, 5 wrong codes per 5 minutes,
  codes not reusable; `Profile` and `User` say whether a factor is set up.
  The authenticator secrets are sealed with their own key, **`[api]
  mfa_seal_key` (required)**, with `mfa_seal_key_id` and
  `mfa_seal_previous_keys` for rotation (a secret sealed with an older key
  is sealed again at its user's next code); rotating `session_key` keeps
  every second factor. The all-in-one generates the key at its next start;
  other installations create `/etc/regency/secrets/mfa-seal-key` (≥ 32
  random bytes) before upgrading.
- Audit log: sign-ins, second-factor checks, accepted commands, Cedar
  refusals and wrong confirmation passwords are recorded (and logged with
  target `regency::audit`); `ListAuditEvents` (Cedar action `audit.read`).
- Profiles: new RPCs `GetProfile`, `SetPreferences`, `ChangePassword`
  (checks the current password) and `SignOutOtherSessions`, open to every
  signed-in principal for itself (no Cedar action). Session tokens issued
  before an account's password change or sign-out are refused; `UpsertUser`
  with a new password ends the account's sessions too.
- LDAP / Active Directory sign-in (`[[ldap]]`: service or anonymous
  search, user bind, groups from `memberOf` or a group search; `ldaps://`
  or `starttls` from security level 2, refused at level 3), for names
  without a local account.
- Settings `login_lockout_failures`, `login_lockout_minutes`,
  `password_max_age_days`, `password_history`, `mfa_required`,
  `group_mappings` (OIDC and LDAP groups), `keep_unmapped_groups`,
  `autosign_hosts`, checked by `SetSettings`.
- Pending steps: a session that must change its password or set up a
  second factor may only use `WhoAmI`, `GetProfile`, `ChangePassword` and
  the enrolment RPCs (`pending_step` in `LoginResponse`, `WhoAmIResponse`,
  `Profile`, `User`); `UpsertUser.must_change_password`.
- API tokens: `CreateApiToken` takes a name, a lifetime in days and
  `read_only` (reads only, never a command); `User.tokens` lists them with
  creation, expiry and last use; expired tokens are refused.
- Audit entries of changes carry `before` / `after`.
- Raw REPL output needs the new Cedar action **`repl.read_raw`** (shipped
  for operators, enforcers and admins; read-only API tokens may use it):
  `GetReplOutput` refuses it, `ListReplHistory` hides it
  (`output_hidden`), `WatchLive` leaves it out. New RPC
  `SearchReplOutput`: text search over every raw command's output within
  retention (terminal escapes left out, bounded per search).
- `TestSubscription` (`notification.manage`).
- Default `session_ttl_sec`: 8 hours (was 12).

## agent-gateway

- Autosign: a self-signed certificate whose host id matches the
  `autosign_hosts` setting is pinned at first contact, at external level 0
  or 1 only.

## sourcesync

- D49: assignments' `Exclude: [{Rule, Reason}]`.
- D58: source kinds `slurm`, `pbs`, `kubernetes` (`collector` settings):
  nodes read every `poll_interval_sec` (default 30 s), matched to hosts
  (`match`, `wlm_node`), published as `catalog.labels` commands (changes
  only, everything again every 10 minutes) with the source's status.
- D59: `Waves` in `schedules/*.yaml` (Apply schedules only).
- D50: `schedules/<name>.yaml` and `policies/<name>.cedar` of sources whose
  `sync` turns them on (ids `<source>.<name>`; schedules run as the
  source's `run_as`); follows `regency_schedules` and `regency_policies` to
  apply only differences; a file error deletes nothing.

## notifier

- D58: label filters see workload-manager labels.
- D59: events `rollout_stopped`, `rollout_waiting`, `rollout_completed`
  (from `rollout:` documents of the jobs databases).
New service (`regency-notifier`, deb / rpm / MSI, image target `notifier`):
follows the CouchDB feeds like api and sends each event once (shard
ownership, `notifier.lock.<count>.shard-N`), grouped per subscription over
`batch_sec` (30 s). Events: job failed, host non-compliant, host failed,
agent offline (`offline_after_sec`, 1 h), certificate pending, Apply started
(once per run or schedule slot), Apply awaiting approval. Delivery:
`[notifier.smtp]` (STARTTLS / TLS; credentials from level 1, encryption
from level 2) and `[[notifier.channels]]` of kind `slack`, `pagerduty`
(Events API v2) or `webhook` (JSON), their URLs or keys as secret
references (`https://` from level 2). A rule receives events about every
host its selector and assignments select. Health port 9097.
Test messages of a rule (*Test* button) are sent at once.
D45: events `host_paused` and `pause_expired` (told within 5 minutes of
the end; reads the pauses in `regency_schedules`).

## regencyctl

- D53: `login` asks for a recovery code when the account has only
  security keys.
- D42: remote CLI of an instance (gRPC client of api): `login` (password
  + second factor, LDAP, or `--token-stdin`), `logout`, `whoami`,
  `context list|use|rename|delete` (`~/.config/regency/config.yaml` +
  `credentials.yaml` 0600; `REGENCY_SERVER`, `REGENCY_TOKEN`,
  `REGENCY_TOKEN_FILE`, `REGENCY_CA_FILE`, `REGENCY_CONTEXT`,
  `REGENCY_TICKET` for CI), `get`, `describe`, `run assess|apply`
  (`--wait`, `--timeout`, `--waves`, `--ad-hoc`, confirmations), `cancel`,
  `logs [-f]`, `host pause|resume`, `approve|reject|withdraw`,
  `rollout continue|stop|stop-and-cancel|resume`, `completion`; `-o
  table|wide|json|yaml|name`; exit codes for CI. `--config` now only
  concerns `init` and `rabbitmq-permissions`.
- D55: `regencyctl mcp`, an MCP server on stdio (tools `whoami`,
  `list_hosts`, `describe_host`, `list_assignments`, `list_jobs`,
  `get_run_log`, `run_assess`, `run_apply`).
- D60: `init` declares the stream `regency.auth` (`[topology]
  auth_max_age_sec`, a day) and gives api publish and read on it.
- D40: `init --skip-rabbitmq-accounts` for a RabbitMQ shared with others
  (its administrator creates the vhost and the service users; init only
  declares the topology, with a user of that vhost) and
  `regencyctl rabbitmq-permissions`, printing the `rabbitmqctl
  set_permissions` line of each service.
- `[accounts.notifier]`: its RabbitMQ user (shard locks only) and CouchDB
  role `regency_notifier` (reads collab, state, catalog, config,
  settings, jobs).

## frontend

- Live view: a schedule firing now shows on its assignment's card (a
  clock badge on its corner, a running outline, blue for Assess, orange for Apply, and the
  schedule's progress bar under it, as in a run's panel, the card's own statistics greyed out meanwhile); the
  ribbons and links to its hosts turn the job colour, as for a run from
  the map, and their flow speeds up while a job is in progress.
- Live view: hovering a ribbon between an assignment and a group of hosts
  shows its statistics (hosts per state, as hovering the assignment does
  for all its ribbons); its hosts' own links show when it is clicked.
- REPL, Raw mode: the results' output column splits into boxes of tabs,
  like an editor: drag a host from the results onto it (middle: a tab;
  an edge: a new box beside or below), move tabs between boxes, close,
  resize.
- D53: *Use a security key* at sign-in; security keys on the Profile;
  WebAuthn domain and origins in Settings.
- D49: *Administration → Evidence*; 30-day compliance strip on the host
  page and the assignment details; *Excluded rules* in the assignment
  form, *Waived rules* in the host's state; compliance history retention
  in Settings; group `auditors` on the Users page.
- D58: Sources page: kinds `slurm`, `pbs`, `kubernetes` with their
  settings, last read status and *Read now*; host page and map panel show
  workload-manager labels on their own line, marked when stale.
- D57: personalization (Profile → Display; *Customize* in the sidebar;
  *Columns* menus on Hosts, Jobs and Needs attention; *Make default* on
  saved views and in the map's toolbar; start page = a saved view).
- Generated API types moved to the new `regency-client` crate (shared with
  `regencyctl`); no visible change.
- D59: *In waves* in the map's Apply dialog and on Apply schedules
  (sizes, failures allowed, pause, canaries); *Activity → Rollouts* page
  with Stop / Stop and cancel / Continue / Resume; rollout events in the
  notification rules.
- D60: the session lives in an HttpOnly cookie when the web client is
  served by api (the browser keeps only its CSRF value); *Log out* ends it
  at api; Profile → *Sessions* lists every session with *End*.
- D50: *On each change* recurrence on the Schedules page; schedules and
  policies from Git shown read-only with their source; the Git source form
  gains *Schedules from schedules/* and *Policies from policies/*.
- D43: the map's view is in its address (display, label keys, links,
  assignment cards clicked open, find box, selected host), so it follows
  back / forward, can be sent as a link and saved with *Views* in the map's
  toolbar, like the Hosts and Jobs pages. Moved cards and hosts and panel
  sizes stay in the browser.
- D45: *Pause Apply…* on the host page (reason, 1 hour to 1 week or until
  resumed) and the pause banner with *Resume Apply*; *Apply paused* tag in
  the Hosts table, line in the map's host panel and hover tip, amber pause
  badge on the map; Apply on paused hosts asks for confirmation; the
  notification rules offer the two pause events.
- Change reference (D44): *+ Change ref* in the masthead (kept for the
  tab, sent with every request), also asked in confirmations; Audit log
  *Ticket* column (and CSV); Settings → *Audit log*: months kept and
  *Every change needs a change reference*.
- Users page: a service account's *Used by* (integration, CI, AI agent),
  shown in the accounts table; the audit log marks machine principals
  (and its CSV export has a `kind` column).
- Apply buttons say *Request Apply* (*Request* on assignment cards) when
  your Applies wait for an approval (D47).
- *Activity → REPL sessions*: search box over every raw command's output
  (D41); raw commands whose output you may not read show *Output hidden*.
- *Activity* page (the last day, live, filter by person or in progress)
  and, in the masthead, the runs in progress with who started them, the
  change freeze and the approvals waiting for you.
- *Approvals* page: start or lift a change freeze, approve, reject or
  withdraw Applies.
- Comments on the host page, on jobs (Jobs page) and in the assignment
  editor.
- Hosts page: *Views* — save the current filters, for you, a team or
  everyone, and open saved ones.
- *Administration → Notifications*: fleet-wide notification rules (events,
  hosts by labels or assignments, e-mail, channels).
- Every Assess / Apply asks before running beside someone else's Apply, and
  says when it waits for approval.
- Two-factor authentication: a second sign-in step for the code, a card on
  the Profile page (QR code, recovery codes to copy or download, new codes,
  turn off), a 2FA column and *Reset 2FA* on the Users page.
- *Administration → Audit log* (`/config/audit`): filters (who, action,
  outcome, text), older entries on demand, CSV export.
- *Profile* page (`/profile`, user menu): account, preferences, password,
  sessions. Times follow the timestamps and time zone preferences; the
  theme button keeps its choice in the profile; regency opens on the
  chosen start page.
- Live view: defined hosts that never ran are drawn (grey, *never run*)
  instead of missing until their first report; the map reloads the
  catalog every 30 s.
- *Needs attention* page (menu, with a count): hosts to act on, worst
  first, every reason on one row (failed, not compliant, assignments in
  conflict, conflicting definitions, certificate pending, drift, repository
  behind, cancelled, outdated, partially assessed, never run), with links to
  the host, the map and its assignments' hosts. The masthead's counts of
  those states open it.
- Live view: *Find a host* box (centres and selects it); the legend is open
  on a first visit and remembers its state, and starts with what the cards'
  Assess / Apply / Run do; the right panel opens below the toolbar, which no
  longer moves; REPL mode says it is a temporary overlay on a paused map.
- Hosts page: sortable columns, 200 rows at a time with "Showing N of M",
  row selection with bulk Assess / Apply, CSV / JSON export of the filtered
  list, and every filter (search, state, assignment, labels) in the URL
  (*Copy link*).
- Jobs page: search and state filters, sortable columns, "Showing N of M"
  instead of a silent cut at 500 rows, CSV / JSON export.
- Schedules: *Run now* (one extra run; its jobs' origin says "run now").
- Apply buttons are red; *cancelled* is grey with an amber outline.
- Every confirmation (deletes, Apply, revocations…) is a styled dialog;
  results of actions show as toasts; Copy buttons say "Copied".
- Times read "5 min ago" (exact time on hover).
- Host page: *Delete host data* moved to a *Danger zone* section.
- Editing a desired state shows what the edit changes (diff).
- Help in the sidebar and user menu (the book), *About* (web client and api
  versions), keyboard shortcuts (`/` search, `?` list, `g` then `h` / `a` /
  `j` / `l` to go to a page).
- The masthead keeps the states' names on 1280 px screens.
- *Activity → REPL*: how to start REPL mode, then its past sessions.
- Settings: *Sign-in and accounts* (lockout, password age and history,
  required second factor, group mappings, autosign patterns).
- Users page: API tokens with name, lifetime and read-only scope, their
  creation, expiry and last use; *Must change this password at next
  sign-in* when setting a password.
- A sign-in that must change its password or set up a second factor
  shows only the Profile page until it is done; the Profile page shows
  when the password was changed and when it expires.
- Audit log: unfold *Change* to see what a change did.
- *Administration → Secrets*: every secret reference in use and where.
- Jobs page: *Views*, and its filters in the URL.
- Notifications: *Test* button per rule.
- Masthead: with a run in progress or many states shown, the run's text
  is shortened instead of covering the jobs chart and the user menu.

## all-in-one

- Every change above; runs the notifier too (configure e-mail and channels
  in `/etc/regency/notifier.toml`).
- The Ansible runner's health port is now 9098: it shared 9097 with the
  notifier, so one of them could not start.
