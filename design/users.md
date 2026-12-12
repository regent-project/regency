# regency: users, authentication and authorization — what is left

2026-12-06 · agreed by the user (2026-12-06) · companion to
`collaborative-teamwork.md` · scope: the auth / user-management side of
regency, compared to Ansible Tower/AWX/AAP, Rudder, Terraform Cloud, Puppet
Enterprise and Chef Automate.

Done and recorded in `CLAUDE.md`: D36 (profiles, self-service password,
sign out other sessions), D37 (TOTP second factor, audit log), D39 (LDAP /
AD sign-in, group mappings for OIDC and LDAP, lockout, password expiry and
history, forced password change, enforced second factor, API token name /
expiry / read-only scope / last use, 8 h default sessions, audit
before/after, secrets inventory page, agent certificate autosign).

## Left to do

Moved to `open-decisions.md` (TODO-13 sessions, TODO-23 WebAuthn,
TODO-24 SAML, TODO-25 SCIM).

## Notes

- The Cedar core (groups, forbid, per-resource scoping) is ahead of most
  competitors; build the identity layer around it, do not replace it.
- Lockout and wrong second-factor counts are per api replica (in memory):
  with N replicas an attacker gets up to N times the limit.
