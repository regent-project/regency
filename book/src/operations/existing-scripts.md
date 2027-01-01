# Bringing your existing scripts

You have scripts in a Git repository, run by hand, by cron or by another tool.
Regency runs them as they are: nothing to rewrite, nothing to move.

## 1. Declare the repository

*Administration → Sources*, kind Git ([Sources](sources.md)). It needs none
of regency's folders. A read-only access token is enough.

## 2. Create a runbook that runs the script

*Runbooks → New runbook*, then in the action pick **From Git**:

- **Entrypoint**: the script's file. The interpreter is suggested from its
  extension; for another language pick *Other* and name the program (`perl`,
  `ruby`…).
- **Include**: the other files it needs, for instance `lib/**`. Files you do not
  list are not sent.
- **Arguments**: one per line, for instance `--days` then `{{ inputs.days }}`.
- **Tag or commit**: empty follows the branch.

Save, and open the runbook again: it lists the files read, with their commit.

| Your script… | In the runbook |
|---|---|
| reads files next to it | list them in *Include*; the script starts in the folder holding them |
| expects to start in another folder | *Working directory* |
| goes on after a failing command, on purpose | tick *Do not stop at a failing line* |
| takes parameters | declare *Inputs*, then use them as arguments or as `REGENT_INPUT_<NAME>` |
| needs a password | a `Secret` input, read from its environment variable (refused in arguments, which `ps` shows [source][secret-args]) |
| leaves a file for the next action | write it in `$REGENT_RUN_DIR`, shared by the actions of a run and deleted at its end |

## 3. Choose where it runs

- `From: Host`: on each target, as a sysadmin would over SSH. The interpreter
  and the packages must be on the hosts.
- `From: Runner`: on the runner, for scripts that call an API or a database
  from one place. They must be on the runner.

Regency installs no package. For scripts running on a containerized runner,
build an image with what they need and give it its own
[pool](hosts.md):

```dockerfile
FROM ghcr.io/regent-project/regency-runner:<version>
USER root
RUN apt-get update \
 && apt-get install -y --no-install-recommends python3 python3-requests jq \
 && rm -rf /var/lib/apt/lists/*
USER regency
```

## 4. Try it, then automate it

Run it on one host first. Then have it run by a
[schedule](jobs-schedules.md), by a [webhook](jobs-schedules.md#webhooks), or as
the remediation of an attribute ([Writing runbooks](runbooks.md)).

## Who decides what runs

Following a branch means that **whoever can push to it changes what runs on your
hosts**. Protect the branch, or give a commit: it cannot move. The runbook
says when what it runs changed since its last run, each job names the commit
of the scripts it ran, and an approved run uses the version its approver saw.

[secret-args]: https://github.com/regent-project/regent-sdk/blob/v0.38.0/src/runbook/mod.rs#L442-L463
