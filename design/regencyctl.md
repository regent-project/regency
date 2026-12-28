# regency: `regencyctl`, the remote CLI (D42)

2026-12-12 · **proposal, for the user's approval** · builds on D10, D12,
D15, D17, D19, D37, D39, D44, D45, D47, D54; D55 (`regencyctl mcp`) and
D59 (rollouts) build on it

User's decision (2026-12-10, D42): like `kubectl`, the `aws` CLI or the
`argocd` CLI, `regencyctl` **authenticates to a regency instance** (api,
gRPC) and is run from wherever the user is (laptop, CI, bastion), with
per-instance contexts. `init` stays as the setup command.

Each choice to approve is marked **Proposed**; section 10 lists them all.

## 1. Principles

- **A plain gRPC client of api** (D17), like the web client: the same
  RPCs, Cedar decisions, audit entries (D44) and confirmations. It never
  talks to RabbitMQ or CouchDB, except in `init`.
- **Habits from kubectl:** verbs then kinds (`get hosts`, `describe job …`),
  `-l` label selectors, `-o json|yaml`, `apply -f`, `logs -f`, contexts.
  The selector syntax is regency's own (D26: `{env="prod"}`, or `env=prod`
  pairs).
- **CI first-class:** everything works without a terminal, from
  environment variables, with stable exit codes and machine-readable
  output.

## 2. Contexts

**Proposed:** a kubeconfig-like file, `~/.config/regency/config.yaml`
(`%APPDATA%\regency\config.yaml` on Windows; `REGENCY_CONFIG` overrides
the path):

```yaml
current: prod
contexts:
  - name: prod
    server: https://regency.example.com      # api (gRPC, not gRPC-Web)
    ca_file: ~/.config/regency/prod-ca.pem    # optional: system roots otherwise
    server_name: regency.internal             # optional: TLS name if it differs
  - name: lab
    server: http://lab.example.com:8080
    plaintext: true                           # required for http:// (warned)
```

- **Credentials are in a separate file**, `credentials.yaml`, mode 0600,
  keyed by context name: session tokens with their expiry, OIDC refresh
  tokens and API tokens. The config file can then be shared or committed.
  The OS keyring is left for later.
- **`http://` is refused** unless the context says `plaintext: true`, or
  the server is `localhost` / `127.0.0.1`. This follows D19's spirit for a
  client that carries credentials.
- **Without a file (CI):** `REGENCY_SERVER`, `REGENCY_TOKEN` (or
  `REGENCY_TOKEN_FILE`), `REGENCY_CA_FILE`, `REGENCY_CONTEXT`,
  `REGENCY_TICKET`. Flags `--context`, `--server`, `--token-file`.
  Environment variables win over the file, and flags win over both.
- `regencyctl context list|use|add|delete|rename`.

## 3. Login

`regencyctl login [--context name] [server]`, which also creates the
context if it is new:

| Method | How |
|---|---|
| **Password** (local accounts, and LDAP/AD, D39: the same `Login` RPC) | prompts for user and password (or `--username` + `--password-stdin`); if the answer is `mfa_required`, prompts for the TOTP or a recovery code (`LoginMfa`, D37) |
| **API token** | `--token-stdin` / `--token-file`: stored as is, never expires on the client side (D39 expiry and scope are api's) |
| **OIDC, device flow** (RFC 8628) | `--oidc [provider]`: prints a URL and a code, polls the provider, stores the access and refresh tokens, renews silently |

- A **pending step** (D39: a password to change, a second factor to
  enrol) is shown with what to do. `regencyctl passwd` and `regencyctl mfa
  enroll` (QR code in the terminal, then a code) cover both. Every other
  command answers "pending step: …" with exit code 3.
- **OIDC needs one api addition.** A CLI cannot know the providers:
  - new unauthenticated RPC **`GetLoginMethods`** → password login allowed
    (D19 level), LDAP present, and per OIDC provider its `issuer` and a
    **`cli_client_id`**;
  - `cli_client_id` is a new optional key of `[[api.oidc]]`: a public
    client with the device grant, registered by the admin at the provider;
  - the token's `aud` must still match `audience`.
- `regencyctl logout` forgets the context's credentials and, for a
  session, ends it (D60's session list, once it exists).
- `regencyctl whoami`: principal, kind (D54), groups, Apply mode (D47),
  session expiry.

## 4. Commands

**Proposed grammar** (`regencyctl <verb> <kind> [name] [flags]`):

| Verb | Kinds / what |
|---|---|
| `get` | `hosts`, `jobs`, `assignments`, `states`, `schedules`, `sources`, `pauses`, `approvals`, `rollouts`, `users`, `tokens`, `policies`, `instances`, `subscriptions`, `audit`, `repl-sessions`; `-l` selector, `--assignment`, `--state`, `--since`, `-w` (watch: stream updates, `WatchHosts` / `WatchJobs`) |
| `describe` | one host (summary, labels, assignments and their states, pause, agent, comments), job (lifecycle, report, run log summary), assignment (selector, stack, hosts, blame and warnings), schedule, rollout, user |
| `apply -f <file or dir>` | catalog items, schedules, policies, subscriptions in **the Git source layout** (`hosts/`, `desired_states/`, `assignments/`, `schedules/`, `policies/`; the same files sourcesync reads, D26/D29/D50), written to an API source (`--source`, default `api`); `--dry-run` prints what would change; Git-sourced items are refused (D11) |
| `diff -f` | the same as `apply --dry-run`, as a unified diff |
| `delete` | the kinds `apply` writes, and `host` (D8 manual deletion, with confirmation) |
| `run assess\|apply` | `--assignment`, `--host`, `-l`, `--selector`; `--ad-hoc -f attr.yaml`; `--pool`; `--waves 1,5,25%` (D59); `--wait` (follow until every job ends) |
| `cancel` | a job, or every job of a run (`--run <command id>`) |
| `logs` | a job's run log (`GetRunLog`); `-f` follows the live view (`WatchLive`) |
| `host pause\|resume` | D45: `--reason`, `--for 4h` / `--until` |
| `approve\|reject\|withdraw` | approvals (D38/D47) |
| `rollout continue\|stop\|resume` | D59 |
| `repl` | interactive (rustyline, like regshell): `-l` targets, raw / Regent / Ansible modes, the D34 built-ins, outputs grouped by identical result; `--command '…'` for one command without prompt |
| `search-output` | D41 fleet-wide search in raw REPL output |
| `settings get\|set`, `config get\|set <service>` | D8/D21 |
| `user`, `token create\|revoke`, `policy`, `enroll <host>` (token, D13), `cert approve`, `source refresh` | administration |
| `init` | unchanged (section 7) |
| `mcp` | D55, built on this client |
| `completion bash\|zsh\|fish\|powershell` | clap_complete |

- **Confirmations are api's** (`FAILED_PRECONDITION` "concurrent apply",
  "host paused", D38/D45). In a terminal they become a prompt and a retry
  with the confirm flag. In CI they fail with exit code 5, unless
  `--confirm-concurrent` / `--confirm-paused` is given.
- **Ticket (D44):** `--ticket` or `REGENCY_TICKET` sends `regency-ticket`
  on every command RPC. When the instance requires one and none is given,
  the command fails before sending.
- **Destructive commands** (`delete`, `run apply` on more than one host in
  a terminal) ask for confirmation unless `--yes`.
- **Pending approval:** `run apply` answered `pending_approval` prints the
  approval id. With `--wait`, it waits for the decision (exit code 12 if
  rejected or expired).

## 5. Output

- **`-o table`** (default in a terminal), **`wide`**, **`json`**,
  **`yaml`**, **`name`** (ids only, for `xargs`). Without a terminal the
  default is still `table`, as kubectl does. Scripts ask for `json`.
- `json` / `yaml` follow **protobuf's canonical JSON mapping** of the API
  messages, so field names are stable and documented by `api.proto`.
- Colours only in a terminal and without `NO_COLOR`.

## 6. Exit codes

| Code | Meaning |
|---|---|
| 0 | success (`run --wait`: every job ended compliant or remediated) |
| 1 | error (connection, server, unexpected) |
| 2 | usage (clap) |
| 3 | not authenticated, not authorized, or pending step |
| 4 | not found |
| 5 | precondition: confirmation needed, change freeze, paused, conflict |
| 10 | `run --wait`: some hosts still non-compliant |
| 11 | `run --wait`: some jobs failed (error, failed, expired) |
| 12 | `run --wait`: approval rejected, withdrawn or expired |
| 124 | `--timeout` reached (as `timeout(1)`) |

## 7. `init` and the two halves

`init` keeps its TOML file (`--config`, default
`/etc/regency/regencyctl.toml`), which holds broker and database admin
credentials. Every other command uses contexts and never reads that file.
**Proposed:** `--config` stays a global flag, documented as "used by
`init` only", so no existing script breaks.

## 8. Implementation

- **Proposed: prost for the client** (the D14 exception, as in the web
  client). JSON output needs the canonical mapping, which the `protobuf`
  v4 crate does not offer. The CLI, like the browser, has no need to keep
  unknown fields.
  - New crate **`regency-client`**: the prost code generated from
    `api.proto` (moved out of `frontend/build.rs`), `pbjson` serde for the
    JSON mapping, and a native tonic transport behind a feature
    (`rustls`, the context's CA).
  - The frontend uses it without the transport feature (gRPC-Web stays
    `tonic-web-wasm-client`). `regencyctl` and later `mcp` use it with the
    feature.
  - Shared pure logic that the frontend already has (`selectorinput`'s
    pair parsing, `pause::DURATIONS`, wave text forms) moves there or
    stays in regencylib where it already is.
- Layout: `regencyctl/src/{context.rs, login.rs, output.rs, cmd/*.rs}`;
  `init.rs` unchanged.
- **Tests:** unit tests (context resolution, output, exit codes);
  `regencyctl/tests/remote.rs` against the api integration harness
  (login with password + TOTP, API token, `get` / `apply -f` /
  `run --wait`, confirmations, ticket); OIDC device flow against a mock
  provider.
- Packaging is unchanged (deb/rpm/MSI). A plain archive for laptops waits
  for TODO-7.

## 9. Order of work (once approved)

1. `regency-client` crate; the frontend moves to it (no behaviour
   change).
2. Contexts, credentials, `login` (password + TOTP, token), `whoami`,
   `logout`, `context`.
3. `get` / `describe` / `-o`; `run` / `cancel` / `logs`; `host
   pause|resume`; approvals.
4. `apply -f` / `diff` / `delete` from the Git layout (sourcesync's
   parsers, shared).
5. api `GetLoginMethods` + `cli_client_id`; OIDC device flow.
6. `repl`, `search-output`, administration commands, completion.
7. Book page `operations/regencyctl.md`, CHANGELOG, integration tests.

## 10. To approve

1. Contexts in `~/.config/regency/config.yaml`, credentials apart in
   `credentials.yaml` (0600); environment variables for CI; `http://` only
   with `plaintext: true` or on localhost.
2. Login: password (+ TOTP, LDAP through the same RPC), API token, OIDC
   device flow with the new `GetLoginMethods` RPC and `cli_client_id`.
3. The kubectl-style grammar and command list of section 4, including
   `apply -f` reading the Git source layout into an API source.
4. Output formats, with JSON = protobuf's canonical mapping.
5. Exit codes of section 6.
6. `init` and `--config` kept as they are.
7. prost through a new shared `regency-client` crate (frontend included).
