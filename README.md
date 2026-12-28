<div align="center">
  <img src="frontend/regent-logo.png" alt="regency" width="140" />
  <h1>regency</h1>
  <p><strong>Desired state for servers, with a live fleet map.</strong></p>

  [![Release](https://img.shields.io/github/v/release/regent-project/regency?include_prereleases)](https://github.com/regent-project/regency/releases)
  [![CI](https://github.com/regent-project/regency/actions/workflows/ci.yml/badge.svg)](https://github.com/regent-project/regency/actions/workflows/ci.yml)
  [![Discord](https://img.shields.io/badge/Discord-Join%20our%20server-5865F2?logo=discord&logoColor=white)](https://discord.gg/2gxAW7uzsx)

  <img src="book/src/images/drift.gif" alt="1000 servers, all as declared; someone allows root login over SSH on one of them; Assess finds it and its page shows the rule that failed; Apply removes the line" width="900" />
</div>

**See which servers have drifted, why, and fix them when you decide.**

You describe what your servers should look like, in Git or in the web UI.
Regency checks them on a schedule (**Assess**), shows on a live map those that
no longer match and the rule that failed, and fixes them when you say so
(**Apply**). Every check and change is recorded.

- **Nothing to install on your servers**: it works over SSH. An
  [agent](https://github.com/regent-project/regops) exists for those it cannot
  reach.
- **It runs the Ansible roles and playbooks you have**, or its own engine
  ([regent-sdk](https://github.com/regent-project/regent-sdk)).
- **Ready-made desired states** to start from: Linux base, ANSSI-BP-028,
  container hosts, observability agents, in the
  [catalog](https://github.com/regent-project/catalog).
- **Start read-only**: an account without sudo is enough to
  [see your first drift](https://regent-project.github.io/regency/getting-started/first-drift.html).
- **Running a Slurm or PBS cluster?** See
  [HPC clusters](https://regent-project.github.io/regency/paths/hpc.html).

> **Before 1.0.** Regency is young, and a minor release may ask you to change
> something. Run it next to the tools you have, and check before you Apply.

## Inventory management through labels

You don't maintain lists of hosts, you maintain label-based selectors.

Each host carries labels, meaning each host is dynamically assigned a desired state. Label a host `role=web` and it gets the web desired states on its next
run. Remove the label and it no longer does. A host's assignments add up
by priority. If two of them set the same attribute differently, regency
reports the conflict and runs nothing on that host until it is fixed.
Hosts running the regops agent report their own labels, so they are
selected the same way.

<p align="center"><img src="book/src/images/assignment.gif" alt="assignment creation with host selection" width="900" /></p>

The same in the web UI: label filters picked from the labels in use narrow
the matching hosts as you type, and the stack of desired states shows its
final state, each attribute with the state it comes from and the ones it
overrides.

## REPL mode: directly interact with your fleet when you need to

<img src="book/src/images/demo-repl.gif" alt="REPL live interactive view - raw mode" width="900" />

Open **REPL mode** from the fleet map, select hosts and directly interact with them. It is meant for hot fixes and quick debugging. It does not interfere with regular jobs. These actions are still recorded so the question "why is it working now, who did what ?" still gets answered.

Several modes available :
- **Raw** mode: type shell commands, output streams back live, rendered in
  a real terminal emulator. Identical output can be gathered, like
  `clush -b`.
- **Ansible** mode: run one-off module calls (`apt name=htop state=present`)
  with check/run and `become`.
- **Regent** mode: assess or apply a one-off attribute.

## The AutomationEngine abstraction

Regency is built on the [AutomationEngine](https://docs.rs/regent-sdk/latest/regent_sdk/engine/trait.AutomationEngine.html) abstraction. This means we can use both regent-sdk and ansible automations from the same application. One part of the fleet can be handled with ansible and the rest with the embedded engine.

## Built for teams, not just individuals

Because managing a fleet is always a teamwork, team members always need mechanisms to sync and work together efficiently :

- **Activity stream**: see who is running what, right now — like Ansible
  Tower's activity view.
- **Notifications**: push to Slack, PagerDuty, email, or any webhook on job
  failures, hosts going non-compliant, or applies starting on watched
  assignments, with fleet-wide rules managed by admins.
- **Comments** on hosts, jobs, and assignments — the ops handover mechanism.
- **Apply approval workflow**: require a second person's approval during
  change freezes or when another apply is in progress. Authorization goes
  through Cedar policies.
- **Shareable links**: the full filter state lives in the URL — send a
  teammate exactly the view you're looking at.

## Security

regency has **four security levels**, from *open* (your homelab) to
*hardened* (meant for production), set per service for internal and external links.
Both default to hardened — a service that can't meet its configured level
refuses to start.

- **Hardened mode**: mutual TLS everywhere, TLS 1.3 only, short-lived
  credentials, SSH host key verification, no plaintext secrets, Galaxy
  signature verification for Ansible content.
- **Authentication**: local accounts, API tokens with expiry/scopes,
  OIDC/SSO, LDAP/AD, **MFA** (TOTP).
- **Authorization**: Cedar policy-as-code with resource hierarchy
  (Source ⊃ Assignment ⊃ Host), per-resource scoping, four built-in roles
  (viewer → operator → enforcer → admin).
- **Agent identity**: mTLS certificates with pending-fingerprint approval,
  revocation lists, and autosign policies.

As for authentication, we have most of the protocols a modern organization expects (OIDC/SSO, LDAP/AD with group mappings, **MFA**, password lifecycle, API tokens, **auth-event audit log**).

## Quick start

Short answer
```bash
curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh | sh
```

Long answer : [quick start](https://regent-project.github.io/regency/getting-started/quick-start.html)

## Aside the quick start, deploy it for real the way you see fit
| Form | Best for |
|---|---|
| [One-liner all-in-one](#quick-start) | Trying it in minutes |
| [Docker Compose](book/src/deployment/compose.md) (images for every component, from the all-in-one to a lone runner) | Small installs, labs |
| [deb / rpm packages](book/src/deployment/packages.md) | Bare metal, VMs |
| [Helm chart on Kubernetes](book/src/deployment/helm.md) (in the repository, not released yet) | Production |
| [Windows MSI](book/src/deployment/windows.md) (build them yourself, not released yet) | Windows servers |

See
[deployment modes](book/src/deployment/modes.md)

## Architecture

<p align="center"><img src="book/src/images/architecture.svg" alt="regency architecture" width="900" /></p>

## Documentation

Everything else (concepts, deployment, operations, reference) is in
**[the book](https://regent-project.github.io/regency/)**.

## Community and contributing

Questions, ideas and feedback: join us on
**[Discord](https://discord.gg/2gxAW7uzsx)**.

Contributions are welcome: open an
[issue](https://github.com/regent-project/regency/issues) to discuss a change,
then a pull request. [Development](book/src/project/development.md) explains
how to build, test and run the whole stack locally (`dev/run_locally`).
