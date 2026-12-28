# Development stack

`dev/run_locally` runs everything on this machine: single-node RabbitMQ (streams enabled) and CouchDB, then every
service under its own least-privilege account (D4, D8).

All at once: `dev/run_locally` starts RabbitMQ and CouchDB, builds the
services and the web client, runs `regencyctl init`, then every service, with
prefixed logs in the terminal and in `dev/logs/<instance>.log`; a service
exiting with status 3 (central configuration changed, D21) is restarted;
Ctrl-C stops them all. The web client is rebuilt when its files change: reload
the page once `frontend` logs success (`--no-frontend` turns it off). It runs a fleet-sized setup:

- **12 runners** (`runner-01` = `dev/runner.toml`, the others with their own
  instance name and health port 9121…; the last two in the `edge` pool,
  declared in `dev/regencyctl.toml`) and **3 recorders** (recorder-1 first:
  it declares `regency.status.recorder`);
- a **representative dataset** once api is ready
  (`api/examples/dataset.rs`, also runnable alone: `cargo run -p api
  --example dataset -- --hosts N`): API source `dataset`, 3000 hosts of 12
  kinds, labels `kind`, `env`, `region`, `role`, `team` (`platform`,
  `storage` on some), desired states `baseline`, `web`, `db`, `edge`,
  `cache`, `ssh-managed` and their assignments (D29, adding up: `baseline` at priority
  0 on every host but `bastion`, whose hosts stay unassigned; `ssh-managed`
  at 5 on the agentless hosts only, `{kind!="bastion", source!="regops"}`, so
  never on regops agents; `web` (web + api), `db` (`storage="db"`), `edge` and
  `cache` at 10 on top; `cache`'s only attribute is remediated by the runbook
  `restart-cache`, on the `kind="cache"` hosts whose cache is
  "hung"),
  5 schedules on those assignments (one disabled), then a first
  Assess of every host against its effective state. Every host is this machine
  (Localhost) with its own files under `/tmp/regency-dev/hosts/<host>/` and
  its own host lock (`/tmp/regency-dev/locks/`); each load rewrites the files
  with a fixed mix (about 73 % compliant, 24 % drifting; on about 4 %,
  `etc/nginx` is read-only, so an Apply cannot fix "hide nginx version" on
  the web hosts among them); the 90 `legacy`
  hosts are unreachable SSH hosts (error reports); `edge` hosts are served
  by the `edge` runners only. The catalog is only rewritten when it changed.

Options: `--runners N`, `--recorders N`, `--hosts N`, `--no-dataset`,
`--release` (services and web client in release: slower to build, much
faster under this load; debug by default), `--no-frontend`, `--no-agent-gateway`
(the agent gateway only starts when `dev/tls/` exists), `--down` (stop the
containers on exit, data kept), `--reset` (remove the containers and their
data first); `--help`. Note that `docker compose -f dev/compose.yaml down`
also loses the data (no named volumes); use `stop`.
