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

1. **WebAuthn** second factor (security keys, passkeys): needs a
   relying-party id / origin setting and a WebAuthn library in api.
2. **SAML** sign-in (next to OIDC and LDAP).
3. **SCIM** provisioning of accounts and groups from the identity provider.
4. **Session hardening:** an HttpOnly cookie option instead of the token in
   the browser's localStorage; a list of one's own sessions (today only
   *Sign out other sessions*).

## Notes

- The Cedar core (groups, forbid, per-resource scoping) is ahead of most
  competitors; build the identity layer around it, do not replace it.
- Lockout and wrong second-factor counts are per api replica (in memory):
  with N replicas an attacker gets up to N times the limit.
