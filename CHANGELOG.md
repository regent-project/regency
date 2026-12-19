# Changelog

One version for the whole of regency: every service, `regencyctl`, the web
client and the all-in-one package share it. This file holds **only the
release being prepared** (`# Unreleased`, renamed `# Release v<version>` when
it is released), with one `##` subsection per component (write "No change."
for a component that did not change); it becomes the GitHub release notes.
Each new release starts this file fresh: the notes of earlier releases are
the GitHub releases (and this file's git history). See RELEASING.md.

# Release v0.16.1

**regent-sdk 0.31.2**: `Become: !Sudo` fixes in the Regent engine's
attributes, and how to keep secret files where the runner can read them.

Upgrading: scheduler and runners must run the same version (a runner
refuses tasks built with another regent-sdk and records why), so upgrade
them together; the all-in-one does.

## scheduler

- Built with regent-sdk 0.31.2 (its tasks carry that version).

## runner

Built with regent-sdk 0.31.2, which fixes the Regent engine's attributes
with `Become`:

- `Apt` `SystemUpToDate`: an Assess lists the packages an Apply would
  upgrade (`packages` in the host page's pending remediations, and in an
  Apply's run log), so an Assess alone tells what is pending.
- `Become: !Sudo` on hosts reached over SSH or SSHOQ **with a password**:
  every privileged command failed (sudo was not given the password). It
  works now; hosts reached with an SSH key still need passwordless sudo
  for their login user.
- When sudo refuses to run a command, the job shows sudo's own message
  (e.g. "sudo: interactive authentication is required") instead of a
  missing command ("Service management commands (systemctl) are not
  available").
- `Apt` `SystemUpToDate` checks for updates with the attribute's `Become`:
  its assessment failed with "Permission denied" unless the login user was
  root.
- Attributes that read the host without `Become` while their remediation
  wrote with it are fixed: `LineInFile` on a file only root can read (never
  compliant, the line appended again at every Apply), `Cron` (the crontab
  of the wrong user read: rewritten at every Apply), `AptRepo` / `DnfRepo`
  with a repository file only root can read, `Ollama`, `Onnx`.
- `AptRepo` writes `/etc/apt/sources.list.d/<Filename>.list` or
  `.sources` as documented (it wrote a file named `Filename` in the login
  user's home directory, never read by apt). Switching a repository's
  format removes the other file; `Absent` removes both. `CacheUpToDate:
  true` no longer keeps it non-compliant. A `Filename` with the extension,
  or `Present` without `Format`, now fails the job with the reason. Hosts
  where it already ran keep the stray file in the login user's home
  directory: remove it.

## recorder

No change.

## api

No change.

## agent-gateway

No change.

## sourcesync

No change.

## notifier

No change.

## regencyctl

No change.

## frontend

No change.

## all-in-one

- Every change above (regent-sdk 0.31.2).
- Book: *Where the runner can read files* (Deployment → Packages): the
  services' `/tmp` is their own and home directories are hidden, so a
  `files` secret (a credential's SSH key or password) under `/tmp` or
  `/home` fails with "No such file or directory" although it exists; keep
  them under `/etc/regency/host-secrets/`, readable by `regency`. Also in
  *First steps* and *Troubleshooting*.
- Book: the Regent engine's attribute categories link to the attribute
  reference (regent-sdk's API documentation, every attribute with its
  parameters and a YAML example).
