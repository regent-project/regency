# Recording the documentation's GIFs

`book/src/images/demo.gif` and `demo-ansible.gif` are recorded with
Playwright against the lab stack (`dev/run_managed`, thousands of hosts),
dark theme, 1600 px wide, with a cursor drawn in the page and moved like a
hand. Takes and videos go to `target/rec/` (never `/tmp`). The browser uses
the server's clock (`lib.mjs`), so "x min ago" is right even when this
machine's clock is not.

```bash
cd dev/rec && npm install                # playwright-core; Chromium from ~/.cache/ms-playwright
dev/run_managed --hosts 3500             # from regency/: fresh stack and dataset (also the reset between takes)
node setup.mjs                           # host comments (note badges) → target/rec/notes.json
node schedules.mjs disable               # the dataset's schedules would run jobs during takes
node apply.mjs https://10.23.6.40:8080 ../secrets/homelab-admin dataset/web dataset/db dataset/edge dataset/ssh-managed

node demo.mjs                            # Apply of dataset/baseline; target/rec/demo/: video + marks.json
node gif.mjs ../../target/rec/demo demo start:1.3 find:2.5 zoomed:2 apply:6 done:4 host:1.6 end

# reset (run_managed --no-build --no-deploy), schedules.mjs disable, apply.mjs … dataset/baseline, then:
node demo-ansible.mjs https://10.23.6.40:8080 ../secrets/homelab-admin <new name>
node gif.mjs ../../target/rec/ansible demo-ansible start:2.4 stack:1.8 saved:3 assess:1 live-host:4.5 assessed:1.6 apply:6 applied:2 host:1.7 end

node schedules.mjs enable                # afterwards
```

- Defaults: the all-in-one at `https://10.23.6.40:8080`, the admin password
  in `dev/secrets/homelab-admin`.
- `gif.mjs` takes the marks a script printed, each with a speed up to the
  next mark (`mark:speed`).
- An Ansible take needs a new assignment name of at most 12 characters
  (cards show 20, `dataset/` included): an old name keeps its reports. A
  failed take's assignment: `node delete-assignment.mjs dataset/<name>`.
- `node shot.mjs <path> <png>`: a screenshot of a page, to check the lab
  before a take.
