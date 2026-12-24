# Scripts from Git in runbooks (D66)

Status: written 2026-12-24 for the user's review, from the discussion of
2026-12-23/24. Every *Proposed* item (gathered in §9) was approved by the
user (2026-12-24). Done: approvals (section 6), the regent-sdk part
(section 4; 0.37.0, its `design/runbooks.md` section 15), regops and reg,
sync and storage (section 5; see section 11), versions and UI (sections 6
and 7; see section 12). The lab tests of section 8 were not run (user, 2026-12-24).

**Goal:** a team that already has scripts in a Git repository runs them
from regency **unchanged, from where they live**. The scripts stay in Git;
regency adds the inputs, the hosts, the triggers, approvals and history.

## 1. Decided

- A script is either **written in regency** or **linked** to a file of a
  declared Git source; the user chooses in the UI.
- **Only sourcesync reads Git for runbooks**, at sync, never at trigger
  time. The content is stored in regency and travels inside the task: a
  whole fleet gets the same version, Git being down at 3 a.m. changes
  nothing, and neither hosts, agents nor runners need access to the
  repository.
- A linked script has an **`Entrypoint`** and the files it needs, declared
  with **`Include` / `Exclude`** patterns, "Fluent Bit inspired" (§3). It
  runs on hosts and on runners.
- Files are limited to **256 KB** per runbook, adjustable.
- The branch is followed by default; a tag or commit can be pinned per
  runbook. No setting forcing pins.
- `Args`, `StopOnError: false` and a generic interpreter are added.
- Linking needs `runbook.edit`; the UI says that whoever can push to the
  branch changes what runs.
- An approval covers the version the approver saw; a newer one needs a new
  approval.
- Regency installs nothing: the runner image (or the host) has the
  interpreters and packages scripts need.
- One temporary directory shared by the actions of a run.
- **The name "runbook" stays, and a runbook documents itself** (§10).
- No `RunbookEngine` abstraction: `ScriptAction` is extended. Artefacts
  saved and passed between actions are kept as an idea
  (`open-decisions.md`).

Unchanged: regops following its own repository (standalone GitOps), and
Ansible content, which runners fetch at a fixed commit (D33).

## 2. What the user writes

```yaml
Name: purge-logs
From: Host
Inputs:
  days: { Type: Number, Default: 7 }
Actions:
  - Name: purge
    Detail: !Script
      Interpreter: Bash
      Source: infra-tools              # a declared Git source
      Ref: v2.3                        # optional: tag or commit
      Entrypoint: tools/purge.sh
      Include: ['tools/lib/**', 'tools/config/*.txt']
      Exclude: ['*_test.sh']
      Args: ['--days', '{{ inputs.days }}']
      StopOnError: false
```

- Exactly one of `Inline` and `Entrypoint`. *Proposed:* `Entrypoint`
  replaces today's `File` (clean break).
- *Proposed:* with `Source`, paths are relative to that source's `path`
  (as its Ansible inventory). Without it, they are relative to the
  runbook's own folder, as `File` today: this is what `reg`, regops and a
  source's `runbooks/` use.
- A source holding only scripts is valid: regency's folders are optional.

## 3. `Include` / `Exclude`

As Fluent Bit's `Path` / `Exclude_Path`: several patterns, shell wildcards
`*`, `?`, `[abc]`, regular files only. An `Exclude` pattern is matched
against the whole path and its `*` crosses folders (`*.pyc` at any depth,
`*/old.sh` for a given name). Two differences, to be documented:

- `**` in `Include` matches subfolders; `*` stays within one folder;
- an `Include` pattern matching nothing is a sync error (a typo would
  otherwise show up on a host). An `Exclude` matching nothing is fine.

The entrypoint is always included. Symbolic links and submodules are
refused with an error. The UI shows the resolved files and total size.

## 4. Running (regent-sdk)

- **Layout:** files are written below the run's temporary directory with
  their repository paths, so `$(dirname "$0")/lib` works.
- **Working directory (proposed):** the root of those files, as Semaphore
  and CI tools do; optional `WorkingDirectory` for scripts expecting
  another folder.
- **Sending the files:** today the script is part of one
  `sh -c '<everything>'` argument, and Linux refuses an argument of 128 KB
  or more (checked). Files are therefore written first, in chunks, by
  several commands (as `hosts::windows::write_file` does). This also lifts
  the same limit on today's inline scripts.
- **`Args`:** one element = one argument, quoted, never split by a shell.
  Each element is rendered on its own. *Proposed:* a `Secret` input is
  refused in `Args`, since arguments are visible in `ps`; it stays
  available as an environment variable.
- **`StopOnError`** (default `true`): `false` runs `sh` / `bash` without
  `-e` / `pipefail`, and PowerShell without the lines regent-sdk adds.
  The script's exit code decides. No effect on Python, `Cmd` or `Other`.
- **Generic interpreter:** `Interpreter: !Other { Program: perl }`, a name
  on `PATH` or an absolute path; it runs `<program> <entrypoint> <args>`.
  Missing program: exit code 127, as the others.
- **Shared directory:** created once per run, removed at its end, given as
  `REGENT_RUN_DIR`. It belongs to the connection's user (mode 700): `root`
  can use it, an action running as another unprivileged user cannot.
  If the connection is lost, it may stay behind in the temporary folder.

Reports and live view: unchanged, plus the commit (§6).

## 5. Sync and storage (regency)

- The runbook document keeps the link as written. sourcesync stores the
  resolved content in its own catalog document (commit, files, size,
  error), like collected labels (D58). `Runbooks` joins both, so
  scheduler, api and agents get a complete runbook.
- sourcesync's owner of the **linked** source resolves its links at each
  sync, and at once when a link is saved (`source.refresh`).
- **A failed resolution keeps the last good version** and shows the error
  (missing file, empty pattern, too large, unknown ref). A link never
  resolved cannot run: the run is refused with that reason.
- The revision of a runbook covers its definition and its files' content:
  a commit touching none of them changes nothing.
- Pins need tags to be fetched too (only branches are today). A commit is a
  strict pin; a tag can be moved in Git, and the link follows it.
- **Limits:** setting `runbook_files_max_bytes`, default 256 KB.
  *Proposed* maximum: 1 MB, as each host's task carries a copy (500 hosts:
  up to 500 MB through RabbitMQ) and agents receive tasks over gRPC, whose
  default message limit is 4 MB.

## 6. Versions, approvals, audit

- Reports and jobs of a runbook run record the revision and commit of each
  linked script; the UI shows them, and marks a runbook changed since its
  last run.
- **Approvals:** today a request keeps the runbook's **name**, and the
  content is looked up when the approved run is dispatched, so an edit in
  between would run unseen. The request will keep the resolved runbook
  itself, shown to the approver and run as is. This also fixes runbooks
  written in regency.
- Not covered: an approved **Apply of an assignment** whose attributes name
  runbooks still uses their version at dispatch, like the desired state
  itself.
- Audit: saving a link is a catalog change (D44); a new commit appears in
  the runbook's history as made by sourcesync.

## 7. UI

- Script editor: *Write here* | *From Git*. The second has: source, ref,
  entrypoint, include / exclude, resolved files, commit, last error.
- The interpreter is suggested from the entrypoint's extension.
- Notices: who can push can change what runs; packages are not installed;
  declared files only.
- Later: browsing the repository's files (api has no Git access, so
  sourcesync would publish a list of paths).

## 8. Compatibility and order of work

An older regops does not know the new fields and refuses such a runbook
(reported as an error, never run partially): upgrade agents first.

1. **regent-sdk** (one release): script fields, patterns, chunked files,
   shared directory, `Other`; `reg` and regops load local files with it.
2. **regency:** resolution in sourcesync, storage, setting, revision and
   commit on reports, approvals keeping the runbook.
3. **Frontend, regencyctl, book** (a page "Bring your existing scripts",
   custom runner image included).

Tests: patterns; Linux files above 128 KB; the lab with Bash and Python
scripts using a `lib/` folder, on a host, on a runner and through regops;
Git unreachable during a run; an approval followed by a new commit. The
Windows part stays unverified until a Windows host is available (as D63).

## 9. Approved (user, 2026-12-24)

1. `Entrypoint` replaces `File` (clean break).
2. Paths relative to the source's `path` when `Source` is given.
3. Working directory = root of the files, `WorkingDirectory` to change it.
4. `Secret` inputs refused in `Args`.
5. Maximum of 1 MB for the size setting.
6. Approvals keep the whole runbook, including those written in regency.

## 10. Documentation in runbooks (user, 2026-12-24)

For SREs a runbook is first a documented procedure read by a person. The
name is kept (not "script" nor "workflow") and the human part is added:

- `Description` (one line), `RunbookUrl` (the procedure in an external
  documentation, as Prometheus' `runbook_url`) and `Guide` (Markdown) on
  the runbook; `Guide` on each action. All optional (regent-sdk 0.37.0).
- The text belongs to an action: no separate text entry.
- It never runs, inputs are not substituted in it, and it is shown as
  safe Markdown (no raw HTML, `http` / `https` links only).
- Editing it changes nothing on hosts: it is left out of the revision of
  assignments (no host *outdated*, no on-change schedule fired) and is not
  sent with tasks nor to agents (`Runbook::without_documentation`).
- At least one action stays required, and a run never waits for a person
  between two actions.
- Shown on the runbook's page, in the run dialog, to the approver, and
  next to the step that failed.

## 11. Implementation notes (sync and storage, 2026-12-24)

- Resolved files are the catalog item `runbook_files:{linked source}:
  {runbook source}:{name}` (`model::RunbookFiles`): per link (`Ref`,
  `Entrypoint`, `Include`, `Exclude`), its files, the commit that brought
  them and the last error. `Runbooks` uses files only for the exact link they
  were read for: an edited link never runs the former files.
- No `source.refresh` on saving: sourcesync watches the catalog's links and
  synchronizes a source when they change (within about 2 s).
- The item's revision covers links and files, not the commit nor the error:
  a commit touching none of them, or a failed read, outdates no host.
- `runbook_files_max_bytes` covers the files of one runbook taken from one
  source (a runbook linked to two sources can reach twice the limit).
- An unreachable repository writes an error only for links never read.
- recorder keeps a runbook's revision when only its documentation changes.
- sourcesync reads `regency_settings` (new reader role), and waits for the
  whole catalog before its first synchronization.
- `ListCatalog` returns `runbook_files:` items only when asked by type.

## 12. Implementation notes (versions and UI, 2026-12-24)

- `runbooks::RunbookVersion { name, revision, scripts }`: the revision hashes
  what runs (files included, documentation and commits left out); each linked
  script names its source, ref, entrypoint and commit. Carried by the task
  header, lifecycle events, the report envelope (field 17), job and report docs,
  for every Apply that may run runbooks, remediations included. An Assess
  names none.
- The commit is the one a script's files were first read at, so a commit
  touching none of them does not show.
- `RunCommand.runbook_versions`: an approved run records the version its
  approver saw.
- api `DescribeRunbook`; the last run comes from the view `by_runbook` of
  the jobs databases (runs on their own only, hosts the caller may read).
  Jobs from before this version never count as changed.
- Web client: `guide.rs` (Markdown by `pulldown-cmark`: raw HTML shown as
  text, no image, `http` / `https` links only), `scripts.rs`. Arguments and
  patterns are one per line; a script whose arguments hold a line break stays
  edited as YAML.
- The guide of a failed action is the catalog's current one, shown only if the
  action still has the same name, else the runbook's.
