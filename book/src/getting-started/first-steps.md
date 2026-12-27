# First steps in the web UI

Everything below can also come from Git (see
[Sources](../operations/sources.md)); here it is done in the web UI. Items
created in the UI belong to an API/frontend source (`ui`, created when
needed).

## 1. Add a host

On the **Hosts** page, **Add host** opens a dialog in steps. Its top row
holds what every host has: the **engine** (Regent or Ansible), the
**runner pool** and the **labels** (`role="web"`: they decide which
assignments the host gets; the field suggests the keys and values other
hosts already have). Then pick the **connection type**; the fields below
follow it. The dialog's main button and **Close** stay at its top right.

### SSH, from the runners (nothing to install on the host)

At its first start the runner generated its own SSH key. Fill in step 2,
*Host*: host id (`web-01`), address (`10.0.0.5`, port 22 unless
`host:port`) and optionally the host key fingerprints (required from
security level 2: `ssh-keyscan 10.0.0.5 | ssh-keygen -lf -`). Step 3,
*Authentication*, picks how the runners log in. By default it is the
**runners' key**: give the user the runner logs in as, and run the
command shown (the pool's public key) on the host as that user:

```bash
mkdir -p ~/.ssh && chmod 700 ~/.ssh && cat >> ~/.ssh/authorized_keys <<'EOF'
ssh-ed25519 AAAA… regency-runner-default
EOF
chmod 600 ~/.ssh/authorized_keys
```

The other method is a **credential**: a named secret reference created
once, on **Administration → Secrets** or with *+ New credential…* right
in the dialog, then picked for any number of hosts. A credential is a
**SSH key** (an OpenSSH key file on the runners, or a variable with
provider `env`) with the user it logs in as, a **password** (the secret
holds `{"Username": "ops", "Password": "…"}`; refused at security
level 3) or, for SSHOQ, a **bearer token**. The runners read the secret
with their own providers: regency keeps only the reference. A `files`
secret must be a file the runner can see: not in `/tmp` or a home
directory, and readable by the `regency` user (e.g. under
`/etc/regency/host-secrets/`, see
[Where the runner can read files](../deployment/packages.md#where-the-runner-can-read-files)). Editing a
credential (a rotated key path, say) reaches every host using it, and a
credential still used cannot be deleted. A runner without
`[runner] ssh_key` set publishes no key, so only credentials are offered.

**Add the host** creates its definition (in source `ui`).

The host's page (**Hosts →** the host, *Definition*) edits it later, or
gives it other credentials (regent-sdk JSON, secrets as references only).

### SSHOQ (SSH over QUIC/HTTP3)

Same as SSH, for a host running an SSHOQ server (not available for the
Ansible engine, which connects over SSH): the address defaults to port
443; the URL path is the server's (regent-sdk's default when empty); the
server certificate is checked against the system CAs, a known_hosts file
on the runners, or not at all (refused by runners from security level 2).
Authorize the same runner key.

### Regops agent

Install [regops](https://github.com/regent-project/regops) on the host,
give the host id (regops' `host_id`, by default its hostname) and the
token's validity, and click **Issue a token**. Engine and runner pool do
not apply (regops follows its repository's state file and is not reached
by runners); the labels go into the generated configuration. The dialog
shows the commands writing the agent gateway's CA certificate and the
token on the host, and the lines to put in `/etc/regops/config.toml`;
restart regops. The host appears after its first pass. Its desired state
still comes from its own Git repository (see
[Agent-based hosts](../operations/agent-based-hosts.md)).

The agent gateway address given to agents is the web UI's host with the
agent gateway's port (8443); set another one in **Settings → Agent gateway URL** (for
example behind a proxy or a DNS name).

## 2. Add a desired state and assign it

1. **States → New desired state**: a name
   (`base`) and its attributes in regent-sdk YAML, checked as you type:

   ```yaml
   - Name: motd
     Become: !Sudo
     Detail: !LineInFile
       FilePath: /etc/motd
       State: !Present
         Create: true
       Line: !Raw "Managed by regency"
   ```

   `/etc/motd` belongs to root, hence `Become: !Sudo`: the user the runner
   logs in as needs `sudo` without a password. For a user without `sudo`,
   `Become: !None` still lets you Assess (the file is readable by everyone),
   but Apply fails.

2. **Assignments → New assignment**: a name (`base`), the hosts as a label
   selector (`{role="web"}`, or `{}` for every host; the form shows the
   hosts it selects as you type) and the desired state `ui/base`, picked
   from the catalog (so it is created first). More states can be stacked on
   it, each overriding the previous ones; the **Final desired state** next
   to the form shows the result.

A host gets every assignment whose selector matches its labels: label a
host `role=web` and it gets the assignments selecting `role="web"`. A host
no assignment selects is *unassigned*: nothing runs on it.

## 3. Assess

On the assignment's row, or on the host's page (**Hosts →** `web-01`), click
**Assess**. The job appears in **Jobs** (`PENDING` → `RUNNING` →
`COMPLETED`), the host appears on the **Live view** with its colour, and its
page shows the remediations that would be needed and the report history.

**Apply** applies them. Both are recorded; nothing is lost if a service
restarts meanwhile.

## 4. Look inside

- **Administration → Services**: every running instance, its version, health
  and effective configuration (where each value comes from).
- **Administration → Security**: the security level of every service.
- RabbitMQ's management UI and CouchDB's Fauxton are not exposed by the
  quick start; add their ports to the compose file to explore the queues
  and documents.
