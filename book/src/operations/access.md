# Users, API tokens and policies

## Authentication

| Way | For |
|---|---|
| local accounts (password) | people, small installations |
| API tokens | programs (CI, scripts); belong to a service account |
| OIDC (one or more providers) | people through your SSO (Keycloak, Entra ID, Google, Authentik…), programs with client credentials |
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

The secrets of the authenticator apps are stored encrypted with a key
derived from api's `session_key`. **Changing `session_key` means every
user sets up their second factor again** (an administrator resets it
first).

## Audit log

*Administration → Audit log* lists, newest first:

- every sign-in, refused sign-in and second-factor check, with the
  client's address (and `X-Forwarded-For` behind a proxy);
- every change accepted by api (runs, schedules, catalog, settings,
  configuration, users, API tokens, policies, second factors, your own
  preferences and password), with who made it and what it targets;
- every request refused by the policies, and every wrong current
  password given to confirm a change.

Filter by who, action (`login`, `user.`, `policy.`…), outcome and text,
and export what is loaded as CSV. Reading it needs the Cedar action
`audit.read` (the `admins` group). The log is kept as long as jobs and
reports (`retention_months`, Settings). Every entry is also a JSON log line
of api (target `regency::audit`), for your log database.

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
| `enforcers` | read, Assess, Apply, cancel |
| `admins` | everything, including settings, configuration, users and policies |

Your own policies narrow or widen this, for example:

```cedar
permit(
  principal in Group::"web-team",
  action in [Action::"assess", Action::"apply"],
  resource in Assignment::"infra/web"
);
```

Policies are managed through the API (`UpsertPolicy`, `DeletePolicy`),
validated before they are accepted, and applied by every api at once.
