# Users, API tokens and policies

## Authentication

| Way | For |
|---|---|
| local accounts (password) | people, small installations |
| API tokens | programs (CI, scripts); belong to a service account |
| OIDC (one or more providers) | people through your SSO (Keycloak, Entra ID, Google, Authentik…), programs with client credentials |
| LDAP / Active Directory | people in your directory, without a local account |
| bootstrap admin | the first login and break-glass access |

The **bootstrap admin** (`admin`) is created at first start with the
initial password you provide; it can be disabled but not deleted, and is
always authorized, so no policy can lock everyone out.

After login, api issues a short-lived session token. Passwords and
tokens are hashed (argon2id) before they leave api.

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
| Failed sign-ins before lockout | 10 (0 = never) | a name with that many failed sign-ins is refused for the lockout duration, even with the right password (counted by each api replica) |
| Lockout duration | 15 min | |
| Password maximum age | 0 (never) | older passwords must be changed at the next sign-in |
| Previous passwords that cannot be reused | 0 | up to 24 |
| Require two-factor authentication | off | users without a second factor set one up at their next sign-in |

When an administrator sets a password with *Must change this password at
next sign-in*, when a password is too old, or when two-factor
authentication is required and missing, signing in leads to the Profile
page only: nothing else works until the password is changed or the
second factor set up. The bootstrap admin's password set at installation
never expires.

## API tokens

Create them on the **Users** page (*New API token*): a name (what uses
it), a lifetime in days (empty: never expires) and, optionally, **read
only**: such a token may read (hosts, jobs, activity, audit log, if the
account's policies allow it) but never sends a command. The token is shown
once. The Users page lists each account's tokens with their creation,
expiry and last use (to the hour; hover a token); expired ones stay listed
until revoked. Programs send it as `authorization: Bearer <token>`.

## Your profile

Everyone signed in has a **Profile** page (user menu → *Profile and
preferences*), whatever their role; no policy is needed for it:

- **Preferences**, kept by regency so they follow you to every browser:
  theme (light, dark or the system's; the top bar's theme button saves
  your choice too), timestamps (relative or date and time), time zone
  (the browser's or UTC) and the page regency opens on.
- **Password** (local accounts): give the current one and a new one of at
  least 12 characters. Every other session of the account is signed out;
  the one you use stays signed in. At security level 3, password login is
  only for the bootstrap admin, so other accounts have no password here.
- **Sign out other sessions** (local accounts): ends every session of the
  account but this one, e.g. after losing a laptop.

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

An administrator can remove the second factor of a user who lost both
their app and their recovery codes: Users page, *Reset 2FA* (needs
`user.upsert`). The 2FA column shows who has one.

API tokens and OIDC sign-ins are not affected: an identity provider
applies its own second factor.

The secrets of the authenticator apps are stored encrypted with their
own key, api's `mfa_seal_key` (not `session_key`: rotating the session
key keeps every second factor). To rotate `mfa_seal_key`, give the new
key with a new `mfa_seal_key_id` and keep the old one under
`mfa_seal_previous_keys`: each secret is sealed again with the new key
the next time its user enters a code, and the old key can be removed
once everyone has signed in. Secrets stored before regency 0.12.0 were
sealed with a key derived from `session_key`: keep `session_key`
unchanged until their users have signed in once.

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
(ticket included), and export what is loaded as CSV. Reading it needs the
Cedar action `audit.read` (the `admins` group).

**No change without its entry.** A change is carried out only once its
audit entry is safely queued for storage (RabbitMQ publisher confirm): if
that fails, api answers *audit log unavailable, nothing done* and the
change is not made (retry with the same command id). Sign-ins and
refusals are recorded on a best-effort basis: they are always in api's
logs.

**Retention.** The audit log has its own setting,
`audit_retention_months` (Settings → *Audit log*, default 13), apart
from the jobs and reports' `retention_months`; the current and previous
months are always kept.

**Change references (tickets).** A change can carry a reference, such as
a change number: *+ Change ref* at the top of the web client (kept for
the tab, sent with every change made from it, also asked in
confirmations), `regency-ticket` request metadata for API clients. It is
stored with the audit entry (column *Ticket*) and with the command
itself, and an approved Apply keeps its requester's reference. With
*Every change needs a change reference* (setting `require_ticket`), api
refuses Applies, catalog, schedule, policy, settings, configuration,
host and account changes without one (`FAILED_PRECONDITION` "ticket
required"); Assess runs, REPL commands, comments, views and your own
profile never need one.

### Exporting to a SIEM

Every entry is also one JSON line of api's log, target `regency::audit`,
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
on an assignment follows the hosts' labels.

Built-in roles, by group membership:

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
