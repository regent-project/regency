# regency: open decisions

2026-12-10 · the single list of decisions still to take. Gathered from
`CLAUDE.md` ("Open architectural decisions", D15, D20, D23, D33, D39),
`users.md`, `collaborative-teamwork.md` and `stakeholder-review.md`
(Part 2, Part 4, TODO section, Other target audiences). Those files now
point here; the reasoning behind each item stays in the review.

Rules:
- Everything below is a **proposal**: nothing is accepted until the user
  decides it and it is recorded as a decision (D40 onwards) in `CLAUDE.md`.
  Then the item leaves this file.
- IDs are stable. TODO-1 to TODO-19 are the review's numbers (it refers to
  them); TODO-20 onwards were added here.
- Settled items leave this file; their tasks go to `TODO.md` (regent-project
  root), which also holds work that needs no decision.

## Summary

| ID | Decision | Priority | Size |
|---|---|---|---|
| TODO-32 | SAML: which XML signature implementation | 3 | M |
| TODO-33 | Raw secrets stored by regency (amends D9) | 2 | L |
| TODO-34 | Runbook triggers (D63) | 2 | M |

Priority 1 = the review's first gaps to close; 5 = only if an audience
asks for it. New features keep being added meanwhile (no feature freeze,
user, 2026-12-10).

---

## G. Identity

### TODO-34 — Runbook triggers (D63)
- **Origin:** D63 (user, 2026-12-20): runbooks are a new catalog category;
  an attribute's remediation can trigger one (decided). Other triggers
  "can be another property of regency to add", left open here. Design:
  `regent-sdk/design/runbooks.md`.
- **Decided (D64, 2026-12-21):** **ad hoc** runs on a host selection (UI,
  `regencyctl`, MCP), with `runbook.run` + D47 (`apply.unattended`, or an
  approval request). The rest below stays open.
- **Question:** what else may start a runbook, and with which rights?
- **Proposal:**
  - **schedules** (D16 recurrence, D50 on-change), like Assess / Apply
    schedules, author re-checked at fire time (D12);
  - **wave hooks** (D59): pre / post runbooks per host (the undecided
    drain hooks, GPU / HPC with D58 labels);
  - **incoming webhooks** from monitoring (Alertmanager, Grafana,
    PagerDuty): an api endpoint with its own token per hook, mapping the
    alert's labels to a host selection and inputs; rate-limited;
  - **notifier events** (D38) as triggers (e.g. `host_failed`) — or kept
    out, to avoid loops between remediation and notification.
  Each trigger keys its job `rb:{trigger}:{runbook}:{host}` (once per
  trigger, D4/D8 dedup).

### TODO-32 — SAML: which XML signature implementation
D53 decided SAML sign-in; it is not implemented because checking a SAML
response's signature (XML-DSig, exclusive canonicalization, protection
against signature wrapping) needs a library, and none is a clear choice
(2026-12-13):
- **`samael`** (the established Rust SAML crate) checks signatures through
  the C libraries libxml2 + xmlsec1; its 0.0.22 does not build against
  xmlsec 1.3 (current Arch, Ubuntu 26.04), and it adds C build
  dependencies (clang for bindgen) to every api build.
- **Pure-Rust crates** (`saml-rs` and its re-exports `samlify` /
  `opensaml` / `samlet`, `xml-sec`, `bergshamra-*`, `gamlastan`): young,
  few users, several published under look-alike names; signature checks
  are where SAML implementations usually fail.
- **No SAML in regency:** document putting a SAML-to-OIDC bridge in front
  (Keycloak, authentik, Dex), which most SAML identity providers allow.

Proposal: the third option now (documented), the first once a `samael`
release builds against xmlsec 1.3, behind an api Cargo feature `saml` so
default builds stay free of C XML libraries.

## H. Architecture and audiences

### TODO-33 — Raw secrets stored by regency (amends D9)
Part 1 (named credentials holding secret *references*) is D61. Part 2,
asked by the user (2026-12-17) like Semaphore UI's key store: a secret's
value typed in the UI and kept by regency. Proposal, to be discussed:
- write-only values (never shown again), sealed by api with their own key
  (key ids for rotation, as D52) and stored through recorder;
- only references on RabbitMQ: `{SecRef: "<name>", Provider: "regency"}`,
  each runner unsealing with its copy of the key;
- regent-sdk: a pluggable custom provider in `SecretProvidersPool` (its
  providers are a closed set today): an SDK change.
Open questions: one sealing key for every runner (any runner could read
every secret, unlike today's per-pool providers, D9) or one per pool;
encrypted secrets in CouchDB backups (the key is then part of DR); which
security levels allow it (all with the key required, or refused at 3).

### Ideas not yet worth a decision
- A shared cache (Redis / Valkey) for api: not needed today (2026-12-11):
  counters go through `regency.auth` (D60), live data through streams,
  views in each replica's memory; it would add a third stateful service to
  run highly available. Reconsider only if measurements show CouchDB read
  pressure (report history, audit search) or slow replica start-up.
- Ansible-content baseline packs (D49 ships Regent-engine packs only):
  ComplianceAsCode/content (BSD-3: CIS, STIG, ANSSI, PCI-DSS, HIPAA,
  OSPP, Essential Eight profiles) and Ansible Lockdown (MIT: CIS / STIG
  roles per OS) as documented Git sources, waivers mapped to their per-rule
  vars / `--skip-tags`. Also DISA STIG (public domain), Microsoft security
  baselines (Windows), BSI IT-Grundschutz. CIS: its Benchmark text is under
  CIS's non-commercial licence and the name is a trademark; check before
  shipping anything named CIS.
- ServiceNow / Jira integration (change managers).
- Per-team fleet view, self-service onboarding, quotas (platform teams).
- Network devices (would be a new D33 engine); Windows endpoints (needs
  D51 and offline tolerance).

## Deferred or rejected

Answered "not now" (kept for later) or "no" (kept with the reason), not in
the summary.

### TODO-7 — Packaging: signing, repositories, OCI/Helm release, SBOM
- **Deferred (user, 2026-12-10):** not yet; current packaging (deb/rpm per
  component + all-in-one, `install.sh`, `SHA256SUMS`) stays.
- **Origin:** D20 (OCI images and Helm "handled afterwards"), review
  TODO-7.
- **Today:** one deb + rpm per component, `install.sh`, `SHA256SUMS`; no
  signing, no apt/yum repository, no published images or chart, no SBOM.
- **Questions:**
  1. Custody of the deb/rpm/MSI signing key: GitHub secret or hardware key?
     (keyless signing does not cover deb/rpm repositories)
  2. Host an apt/yum repository? Where?
  3. Publish images and the chart to the org's registry now?
- **Proposal:** cosign keyless + SLSA provenance for images; a project key
  for packages; SBOMs attached to releases; `install.sh` verifies
  signatures; per-mode package matrix in `book/src/deployment/overview.md`.


### TODO-18 — Compatibility policy
- **Deferred (user, 2026-12-10):** clean breaks are still allowed while so
  many decisions remain open; revisit before 1.0.
- **Question:** what is promised after 1.0?
- **Proposal:** no more clean breaks (0.9.0 was one); deprecations last at
  least one release; a tested mixed-version window in CI; an LTS line.

### TODO-22 — Drift check of agent-based Ansible hosts
- **Rejected (user, 2026-12-11):** agents with state source `Regency`
  (D51) cannot drift; Ansible agents on state source `Git` get no drift
  warning (D28 stays Regent-engine only).

### TODO-31 — PostgreSQL instead of CouchDB
- **Deferred (user, 2026-12-11):** CouchDB stays while document shapes
  still change a lot; a relational database is worth considering once
  they are stable. Revisit with TODO-18, before 1.0 (a switch is a clean
  break). Meanwhile, keep CouchDB-specific code inside `regencylib`
  (`couch`, `model`, `databases`) so a later `Store` stays possible.
- **Origin:** review 2.7. CouchDB is a non-negotiable requirement today and
  underlies D1, D3, D8, D13, D21, D24.
- **Pros and cons:** `couchdb_or_postgresql.md` (2026-12-10).
- **Question:** stay on CouchDB, switch, or support both behind a `Store`
  trait?

---

## Decided, not done

Work that needs no decision is listed in `TODO.md` (regent-project root).
