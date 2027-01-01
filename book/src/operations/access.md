# Users, API tokens and policies

## Authentication

| Way | For |
|---|---|
| local accounts (password) | people, small installations |
| API tokens | programs (CI, scripts); belong to a service account |
| OIDC (one or more providers) | people through your SSO (Keycloak, Entra ID, Google, Authentik…), programs with client credentials |
| LDAP / Active Directory | people in your directory, without a local account |
| SCIM provisioning | accounts and groups pushed by your identity provider (see below); they sign in through OIDC or LDAP |
| bootstrap admin | the first login and break-glass access |

The **bootstrap admin** (`admin`) is created at first start with the
initial password you provide; it can be disabled but not deleted, and is
always authorized ([source][bootstrap]), so no policy can lock everyone out.

After login, api issues a short-lived session token. Passwords and
tokens are hashed (argon2id) before they leave api ([source][argon2]).

OIDC providers are configured in api:

```toml
[[oidc]]
issuer = "https://sso.example.com/realms/ops"
audience = "regency"
username_claim = "preferred_username"
groups_claim = "groups"
```

LDAP directories are configured in api too. A user name without a local
account is looked up in each directory in turn (with the service account
of `bind_dn`, or anonymously), then the directory checks the password by
signing in as that user. Their groups come from `memberOf` (Active
Directory, OpenLDAP's `memberof` overlay) or, without `group_attribute`,
from a search under `group_base`:

```toml
[[ldap]]
name = "corp"
url = "ldaps://ldap.example.com"         # or ldap:// with starttls = true
ca_file = "/etc/regency/tls/ldap-ca.pem" # else the system's CAs
bind_dn = "cn=regency,ou=services,dc=example,dc=com"
bind_password = { SecRef = "/etc/regency/secrets/ldap-bind" }
user_base = "ou=people,dc=example,dc=com"
user_filter = "(uid={username})"         # Active Directory: (sAMAccountName={username})
group_attribute = "memberOf"
```

From security level 2 a directory must use `ldaps://` or `starttls`; at
level 3, where only certificates and keys sign people in, LDAP is refused.
A directory session lasts `session_ttl_sec` (8 hours by default): a user
removed from the directory, or from a group, keeps that session until it
ends. A local account with the same name always wins over the directory.

### Group mappings

Groups from OIDC providers and LDAP directories are turned into regency
groups (those your policies name) by **Settings → Sign-in and accounts →
Group mappings**, one line each: `external group = regency group, …`, for
example `cn=sre,ou=groups,dc=example,dc=com = admins`. Unmapped external
groups are kept under their own name unless you untick *Keep external
groups that no mapping names*.

### Sign-in rules

Also in **Settings → Sign-in and accounts**, for local accounts:

| Setting | Default | Effect |
|---|---|---|
| Failed sign-ins before lockout | 10 (0 = never) | a name with that many failed sign-ins is refused for the lockout duration, even with the right password |
| Lockout | `15m` | |
| Password maximum age | 0 (never) | older passwords must be changed at the next sign-in |
| Previous passwords that cannot be reused | 0 | up to 24 |
| Require two-factor authentication | off | users without a second factor set one up at their next sign-in |

When an administrator sets a password with *Must change this password at
next sign-in*, when a password is too old, or when two-factor
authentication is required and missing, signing in leads to the Profile
page only: nothing else works until the password is changed or the
second factor set up. The bootstrap admin's password set at installation
never expires.

Failed sign-ins, wrong second-factor codes (5 per 5 minutes) and used
authenticator codes (never accepted twice [source][totp]) are counted across every api
replica: each one shares what it sees on the RabbitMQ stream
`regency.auth` (kept a day) and reads the others'. A replica that starts
reads the stream back `[api] auth_lookback_sec` (a day); keep it longer
than the lockout duration.

### Web sessions

The web client keeps its session in an **HttpOnly cookie**
(`regency_session`, `SameSite=Strict`, `Secure` when api is reached over
HTTPS) ([source][cookie]), out of reach of scripts in the page; every request also carries
the session's `x-regency-csrf` header ([source][csrf]), so another site cannot use the
cookie. This needs the web client served by api itself (the default); a
web client served from another origin keeps the session token in the
browser's storage as before. API tokens, `regencyctl` and other programs
use the `authorization` header and no cookie.

## API tokens

Create them on the **Users** page (*New API token*): a name (what uses
it), a lifetime in days (empty: never expires) and, optionally, **read
only**: such a token may read (hosts, jobs, activity, audit log, if the
account's policies allow it) but never sends a command ([source][read-only]). The token is shown
once. The Users page lists each account's tokens with their creation,
expiry and last use (to the hour; hover a token); expired ones stay listed
until revoked. Programs send it as `authorization: Bearer <token>`.

## Your profile

Everyone signed in has a **Profile** page (user menu → *Profile and
preferences*), whatever their role; no policy is needed for it:

- **Preferences**, kept by regency so they follow you to every browser:
  theme (light, dark or the system's; the top bar's theme button saves
  your choice too), timestamps (relative or date and time), time zone
  (the browser's or UTC) and the page regency opens on (one of the main
  pages or one of your saved views).
- **Display**: how regency looks for you, never what you may do. Most
  choices are made where you see them, and the Display card lists them
  all, each with its *Reset*:
  - **density**: comfortable, or compact with smaller rows and paddings;
  - **absolute dates** as `2026-12-12 18:03:49`, ISO 8601, or in your
    browser's language;
  - the **top bar's counters** (fleet, jobs in progress, applies to
    approve, runs in progress). A change freeze is always shown;
  - the **sidebar**: *Customize* at its bottom hides entries (their pages
    stay reachable by address), moves them within their section (drag
    them, or use the arrow keys on their handle), and
    pins the current page with its filters under *Favorites*. The *Views*
    menu of a page also pins a saved view;
  - **tables** (Hosts, Jobs): the *Columns* menu above
    each one shows, hides and orders columns (by dragging). It also adds a column per
    label key on Hosts (e.g. `env`), and sets the rows
    per page and the default sort. Exports keep every column;
  - **default views**: *Make default* on a saved view opens its page with
    it when you open the page without filters;
  - the **Live view**: *Make default* in its toolbar keeps the display
    (by assignment or by labels, with its keys). The
    Display card also chooses from which zoom
    host names appear, and which badges are drawn.
- **Password** (local accounts): give the current one and a new one of at
  least 12 characters. Every other session of the account is signed out;
  the one you use stays signed in. At security level 3, password login is
  only for the bootstrap admin, so other accounts have no password here.
- **Sessions**: every session signed in with a password (or a directory)
  is listed with its browser, address, sign-in time and last use (to the
  hour); *End* signs one out on every api replica. *Sign out other
  sessions* (local accounts) ends all of them but this one, e.g. after
  losing a laptop. *Log out* ends the session you use.

An administrator setting a new password for an account (Users page) also
ends that account's sessions. API tokens are not sessions: revoke them on
the Users page.

## Two-factor authentication

Local users can add a second factor on their **Profile** page:
*Two-factor authentication → Set up*. Scan the QR code with any
authenticator app (TOTP, RFC 6238: Google or Microsoft Authenticator,
FreeOTP, 1Password, Bitwarden…), or type its key. Then enter the code the
app shows and your password. regency then shows **ten recovery codes**,
once: keep them somewhere safe. Each one replaces a code once, for
example after losing your phone.

From then on, signing in asks for your password, then for a code from the
app (or a recovery code). Five wrong codes in a row block the account's
codes for five minutes. From the Profile page you can get new recovery
codes (the unused ones stop working) or turn the second factor off. Both
ask for your password.

### Security keys and passkeys

Next to (or instead of) an authenticator app, users can register
**security keys and passkeys** (WebAuthn: YubiKey, Windows Hello, Touch
ID, a phone): Profile, *Add a security key*, give it a name and your
password, then follow the browser. Signing in then offers *Use a security
key*; the app's codes and the recovery codes keep working. The first
second factor (app or key) comes with the recovery codes. A user can
register up to ten keys and remove them one by one.

Security keys need two settings, made once by an administrator in
**Settings → Sign-in and accounts**:

- **WebAuthn domain**: the domain users reach the web client at
  (`regency.example.com`). Keys are bound to it: changing it later makes
  every registered key unusable.
- **WebAuthn origins**: the web client's addresses within that domain
  (`https://regency.example.com`; `http://` only for `localhost`).
  *Use this address* fills both from the page you are on.

Browsers need the WebAuthn JSON methods (Chrome and Edge 129, Firefox
119, Safari 18.4 or later). `regencyctl login` cannot use a security key:
use a recovery code there, or an API token.

An administrator can remove the second factor of a user who lost both
their app and their recovery codes: Users page, *Reset 2FA* (needs
`user.upsert`). The 2FA column shows who has one.

API tokens and OIDC sign-ins are not affected: an identity provider
applies its own second factor.

The secrets of the authenticator apps are stored encrypted ([source][seal]) with their
own key, api's `mfa_seal_key` (not `session_key`: rotating the session
key keeps every second factor). To rotate `mfa_seal_key`, give the new
key with a new `mfa_seal_key_id` and keep the old one under
`mfa_seal_previous_keys`: each secret is sealed again with the new key
the next time its user enters a code, and the old key can be removed
once everyone has signed in.

## Provisioning with SCIM

Identity providers that provision accounts (Entra ID, Okta, OneLogin,
Keycloak or authentik with their SCIM plugins…) can create, update,
deactivate and delete regency accounts and groups through **SCIM 2.0** at
`https://<api address>/scim/v2`:

1. Create a service account (Users page), in a group whose policy permits
   the action `scim.provision` (admins have it), and give it an API token.
2. In the identity provider, set the SCIM base URL to
   `https://<api address>/scim/v2` and the token as the bearer token.

What it gives:

- A provisioned user is an account **without a password**: they sign in
  through OIDC or LDAP as before, and the account makes the identity
  provider's decisions take effect at once: `active: false` (or deleting
  the user) refuses their sign-ins and API calls, even with a session
  already open.
- Provisioned **groups** count like OIDC and LDAP groups: their names go
  through the group mappings, and their members get the mapped regency
  groups, on top of the groups an administrator set on the account.
- SCIM never takes over an account it did not create: a user name already
  used by a local account is refused (`409`). A user name cannot change
  (delete and create the user again).

Supported: users and groups (create, read, `PUT`, `PATCH`, delete),
filters `attribute eq "value"` on `userName`, `externalId`, `id`,
`displayName`, and paging. Not supported: bulk operations, sorting,
ETags, password changes. Every change goes through the audit log, with
the [ticket](#tickets) `scim`.

## Audit log

*Administration → Audit log* lists, newest first:

- every sign-in, refused sign-in and second-factor check, with the
  client's address (and `X-Forwarded-For` behind a proxy);
- every change accepted by api (runs, schedules, catalog, settings,
  configuration, users, API tokens, policies, second factors, your own
  preferences and password), with who made it and what it targets;
- every request refused by the policies, and every wrong current
  password given to confirm a change.

Changes to the catalog, policies, settings, schedules, service
configuration and notification rules keep what the item was before and
after (up to 32 KiB each): unfold *Change* on the entry to see the
difference.

Filter by who, action (`login`, `user.`, `policy.`…), outcome and text
([ticket](#tickets) included), and export what is loaded as CSV. Reading it needs the
Cedar action `audit.read` (the `admins` group).

**No change without its entry.** A change is carried out only once its
audit entry is safely queued for storage (RabbitMQ publisher confirm): if
that fails, api answers *audit log unavailable, nothing done* and the
change is not made (retry with the same command id) ([source][audit-first]). Sign-ins and
refusals are recorded on a best-effort basis: they are always in api's
logs.

**Retention.** The audit log has its own setting,
`audit_retention_months` (Settings → *Audit*, default 13), apart
from the jobs and reports' `retention_months`; the current and previous
months are always kept.

### Tickets

A **ticket** ties what is done in regency to your change management: the
number of a ServiceNow change, a Jira issue, a GitLab issue… Regency records
it as text and does not check it against that tool.

In the web client, click **+ Ticket** in the top bar and type it
(`CHG-1234`). Every change made from that browser tab carries it until you
clear it (×) or close the tab. Confirmation dialogs of sensitive actions
show it too, and it can be changed there.

| From | How |
|---|---|
| Web client | *+ Ticket*, or the *Ticket* field of a confirmation |
| `regencyctl` | `--ticket CHG-1234`, or the `REGENCY_TICKET` variable |
| gRPC API | request metadata `regency-ticket` |
| Webhooks | set by regency: `hook:<id>` |
| SCIM | set by regency: `scim` |

At most 200 characters, ASCII only.

**Finding it again.** The *Ticket* column of the audit log; type the number
in the log's text filter to list everything done under it. It is also in
the compliance report and in the log lines sent to a SIEM. An Apply
that waited for an approval keeps its requester's ticket.

**Making it mandatory.** Tick *Every change needs a ticket* in Settings →
*Audit* (setting `require_ticket`, off by default). Then:

| Refused without a ticket | Never needs one |
|---|---|
| Applies and runbook runs, approval requests | Assess runs |
| desired states, assignments, runbooks, hosts, sources, credentials | REPL commands |
| schedules, webhooks | comments and saved views |
| host deletion, certificate approval, pause and resume | your own profile and password |
| users, policies, settings, service configuration | |

The API answers `FAILED_PRECONDITION` "ticket required".

**Ticket or comment?** The *Comment* of a runbook run says why, for that run
only. The ticket says under which change, for everything done from the tab.

### Exporting to a SIEM

Every entry is also one JSON line of api's log, target `regency::audit`
([source][audit-line]),
with the fields `principal`, `kind`, `via`, `action`, `audit_target`,
`outcome` (`ok`, `denied`, `failed`), `detail`, `address`, `command_id`
and `ticket`, next to the usual `timestamp`, `service` and `instance`.
Your log shipper already collects api's output: keep the lines whose
`target` is `regency::audit` and route them to the SIEM. For instance,
Grafana Loki: `{service="api"} | json | target="regency::audit"`;
Elasticsearch: `target:"regency::audit"`; Vector or Fluent Bit: a filter
on the `target` field before a syslog or HTTP sink. These lines do not
depend on RabbitMQ or CouchDB, so the SIEM also sees what could not be
stored.

## Authorization (Cedar)

Every read and every command is checked with [Cedar](https://www.cedarpolicy.com)
policies. Resources form a hierarchy — `Source` ⊃ `Assignment` ⊃ `Host` —
plus desired states, schedules, settings and policies. A host is in an
`Assignment` while its labels match the assignment's selector, so a policy
on an assignment follows the hosts' labels. The whole vocabulary is in the
[Cedar schema][schema].

Built-in roles, by group membership ([source][roles]):

| Group | May |
|---|---|
| `viewers` | read everything |
| `operators` | read, Assess, cancel |
| `enforcers` | read, Assess, Apply (`apply.unattended`), cancel |
| `agents` | read, Assess, comment, Apply only as a request (`apply.request`): for AI agents |
| `admins` | everything, including settings, configuration, users and policies, except `freeze.bypass` |

Apply has two actions, `apply.unattended` (runs at once) and
`apply.request` (becomes an approval request): see
[approvals](teamwork.md#concurrent-applies-approvals-and-change-freezes).

**Kinds of principals.** A service account says what uses it: an
*integration* (the default), *CI* or an *AI agent* (Users page, *Used by*;
only admins set it, a token never declares its own). The kind is shown
in the audit log and on the Users page, and policies can use it as
`principal.kind` (`"human"` for users, `"ci"`, `"agent"`,
`"integration"`). For instance, never let an agent Apply without
approval, whatever its groups:

```cedar
forbid(principal, action in [Action::"apply.unattended", Action::"freeze.bypass"], resource)
  when { principal.kind == "agent" };
```

Your own policies narrow or widen this, for example:

```cedar
permit(
  principal in Group::"web-team",
  action in [Action::"assess", Action::"apply.unattended"],
  resource in Assignment::"infra/web"
);
```

Policies are managed through the API (`UpsertPolicy`, `DeletePolicy`),
validated before they are accepted, and applied by every api at once.

[bootstrap]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/policy.rs#L224-L232
[argon2]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/passwords.rs#L1-L24
[totp]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/authlimits.rs#L141-L144
[cookie]: https://github.com/regent-project/regency/blob/v0.29.0/api/src/auth.rs#L1173-L1180
[csrf]: https://github.com/regent-project/regency/blob/v0.29.0/api/src/auth.rs#L902-L918
[read-only]: https://github.com/regent-project/regency/blob/v0.29.0/api/src/api.rs#L391-L395
[seal]: https://github.com/regent-project/regency/blob/v0.29.0/api/src/mfa.rs#L71-L96
[audit-first]: https://github.com/regent-project/regency/blob/v0.29.0/api/src/api.rs#L428-L454
[audit-line]: https://github.com/regent-project/regency/blob/v0.29.0/api/src/audit.rs#L128-L141
[schema]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/policy.cedarschema
[roles]: https://github.com/regent-project/regency/blob/v0.29.0/regencylib/src/policy.rs#L56-L82
