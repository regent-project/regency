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
