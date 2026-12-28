# Ansible demo source (development only)

A Git source for the `dataset` example (`--ansible-source ansible-demo
--ansible-repo <a repository holding this folder>`). Its roles act on the
dataset's simulated hosts: each host's files live under
`/tmp/regency-dev/hosts/<host>/` (host var `host`), so the roles never need
`become`.

- `roles/hardening`: login banner, no root login over SSH, swappiness.
- `roles/webapp`: the application's configuration, and a health check
  (`command`) on some hosts, which check mode cannot run: their Assess is
  *partially assessed*.
- `desired_states/`: the two roles as regency desired states (`!Ansible`).
- `runbooks/`: a runbook (`demo-hello`), run by `api/examples/runbooks.rs`.
