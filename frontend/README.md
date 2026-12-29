# regency frontend

Leptos, client-side rendering only (D14): static files served by any static
server, talking gRPC-Web to api. The client is generated with prost from
`../regencylib/proto/regency/v1/api.proto` (needs `protoc`).

```bash
# from regency/frontend; trunk must use a toolchain with the wasm32 std
# (rustup's stable here; the system cargo has none)
PATH=~/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH trunk build --release   # -> dist/
PATH=~/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH trunk serve              # dev server
```

- API URL: `<meta name="regency-api">` in `index.html` (empty = same
  origin); rewrite it at deployment.
- The static server must answer `index.html` for unknown paths (client-side
  routes such as `/hosts/<id>`).
- Not a default workspace member: `cargo build` at the workspace root skips it.

Look: a classic enterprise admin console (masthead, left sidebar, page
title band, white cards with thin borders, one muted navy accent, rectangular
badges — no gradients, glass effects or animations). Two themes, light and
dark, as CSS variables at the
top of `style.css` (`[data-theme]` on `<html>`: set before the first paint by
`index.html` from the saved choice or the system's, switched by the masthead
button, `main.rs::Theme`). The map canvas reads its colours from the same
variables (`canvas::Palette`, `--map-*`) and re-reads them when the theme
changes.

## UI guidelines

The same rules on every page, so that what is learnt on one works on the
others:

- **Forms are a numbered path** (`ux::Step`: 1, 2, 3), so that a beginner
  creates things straightforwardly. Not numbered: forms of a few fields,
  confirmations, editing an existing assignment.
- **Large forms have one layout**: the general part on top, then two columns
  (`.editor-grid`): what is edited on the left, what it acts on, live, on the
  right (`labelpicker::MatchingHosts`, *Used by*). One column when there is
  nothing to show there yet.
- **A choice is made the same way everywhere**, with the same component (the
  engine: `catalog::EngineSelect`; the source: `catalog::source_select`; the
  runner pool: `picker::PoolSelect`).
- **What is rarely filled in is folded** (`ux::Folded`, *More options*), and
  the folded title says what is set there. What grants rights is never
  folded.
- **Manage an item from its row**: the same buttons, in the same order, on
  every list: what runs it first (Assess, Apply, Run, Sync now), then Edit,
  the others, Enable / Disable, Delete last (`.row-buttons`).
- **Every list has** its search, a *State* column when its items can be turned
  off (`ux::enabled_badge`), a *Source* column when some come from Git, and a
  short sentence when there is nothing to show (`ux::EmptyList`).
- **An item from Git opens in the same form**, read-only: its fields in a
  disabled `<fieldset>`, *Close* instead of *Save*.
- **Forms open in `ux::Modal`**, which asks before losing what was typed.
- **Same words everywhere**: *New…*, *Save*, *Cancel*, *Enabled*, *Hosts*.
- **Dates are relative**, the full date in the tooltip (`ux::when`);
  **durations** are written `15m`, `1h30m` (`schedules::parse_duration`).
- **A bad number leads to its cause**: a *Why?* button, or a link to the
  failed jobs.
- **Pick, do not type**: hosts by label filters (`SelectorInput`),
  assignments and pools from lists; several values are chips, never text
  separated by commas (`picker.rs`).
- **Ordered lists** are vertical, numbered, and reordered by drag and drop
  with a live preview (`ordered.rs`); never small arrow buttons. The arrow
  keys work on the handle.
- **Add** with a last empty row and its **+** button (`AddRow`); no second
  control doing the same thing.
- **One button that changes** instead of two opposite ones (*Expand all* /
  *Collapse all*).
- **What people come for is the biggest and easiest control.**
- **The search sits next to its "X of Y" count** (`ux::ListFilter`).
- **No title, sentence or placeholder repeating what is already visible**;
  explanations go in tooltips.
- **Plain names**, and a link to the documentation next to jargon
  (`ux::docs_link`).

Pages:

- **Live view** (`/`, main page; "the map" in the code): live infrastructure graph.
  *By assignment* (D31): one card per assignment, and the hosts selected by
  the same assignments drawn as one cluster of dots, linked to their cards;
  a host is drawn once, with the worst colour of its assignments (D30,
  `pages::host_state`). *By labels* (D35): hosts in nested boxes, one per
  value of the label keys picked, assignments on request;
  a host with a job
  in progress (pending, running or cancellation requested) is drawn in the job
  colour instead, without animation.
  Cards have Assess/Apply buttons (a plain confirmation; that
  assignment only, D30; the run then opens in the right panel, followed
  live through `WatchJobs` on its command id, `src/runs.rs`; kept in localStorage until its jobs end, `KeptRun`, so a reload or another page does not lose it); Edit opens the assignment above the map.
  The REPL runs one attribute by hand. Like Grafana's query editor, attributes have two modes: **Builder**
  (`src/builder.rs`: forms generated from regent-sdk's attribute JSON Schema,
  api `GetAttributeSchema`; pickers for `oneOf`/`enum`, optional fields
  on demand, flattened enums, lists, maps, raw JSON as a fallback; checked
  live through `ConvertAttributes`) and **Code** (the YAML); switching
  converts through api. The attribute's `Detail` is shown as **Nature**, its picker
  grouped by category like regent-sdk's modules (`builder::CATEGORIES`; a
  test fails if a nature of the schema fixture has none). It starts empty
  (user's request): a blank
  attribute, choices not made ("choose…"), blank fields
  (`Schema::blank_for`). Builder tests use `src/testdata/attribute.schema.json`
  (regent-sdk 0.23.0's schema, as api serves it; regenerate it when the
  SDK pin moves). Zoom (wheel, around
  the cursor), pan (drag), hover a host for a glance. The legend is a
  layer, folded by default, at the bottom left of the map. Jobs in
  progress and their cancellation are on the Jobs page;
  on every page, the masthead shows the fleet counts (hosts per state) and
  the jobs-in-progress chart (`src/jobchart.rs`, compact form: pending /
  running now, the curve over the chosen range, hover for a time slot's
  values), from app-wide live feeds (`src/feeds.rs`: every host and the
  last hour's jobs, restarted 5 s after they end, finished jobs pruned
  after an hour) that the Live view and the Hosts page reuse. Clicking a host opens it
  above the map; `/?host=<id>` rings and centres it. The right panel (a run,
  a cluster's labels, the REPL) is resized by dragging its edge.
  Hosts are in name order (they never move when a state changes), and their
  names zoom with them, in full, once readable. Dragging a card or a cluster
  moves it (`map::Arrangement`, in local storage; Auto-arrange forgets it);
  Ctrl / Cmd + click or Shift + drag picks several.
  Rendering (`src/map.rs`, `src/canvas.rs`), for thousands of hosts:
  assignment cards are SVG; hosts and links are drawn on a canvas below them,
  redrawn only on change and only what is in view; the slow flow along the
  links is on a second canvas. Live streams are applied in
  batches (`pages::next_batch`, 150 ms). Measured with 3000 hosts: what costs
  is pixels, not canvas calls: keep lines ≥ 1 px and tiny dots as squares.
- **Hosts** (`/hosts`): one page for hosts, observed or defined: live
  table of the host docs plus the defined hosts that never ran
  (`src/hostdefs.rs`: state *never run*, labels and assignments computed
  from the catalog; *Address* and *Defined by* columns) (filter by id, state, `label=value`,
  assignment); `/hosts?state=<state>` shows only the hosts in that
  state (exactly, removable chip), the target of the masthead's fleet counts; host detail (state, assignments, remediations, certificate
  approval, its definitions: view, edit, add, delete (`hostdefs::HostDefinitions`;
  Git-sourced ones read-only), effective desired state with Assess/Apply
  now, report history, deletion).
- **Jobs** (`/jobs`): live jobs of the last 24 h (cancel).
- **Configuration** (`/config/...`):
  - *Desired states*, *Assignments* (`src/catalog.rs`): the same for the
    other catalog items (D11, D23, D29); desired states as YAML checked
    live through `ConvertAttributes`; an assignment's hosts are a label
    selector (D26/D29) evaluated in the browser by the same code as the
    services (`regencylib/src/labels.rs`, compiled in as `crate::labels`),
    edited with a Grafana-like filter builder (`src/labelpicker.rs`:
    label / operator / value comboboxes fed by the labels in use) or as
    text, above the matching hosts (count, searchable list of the
    hosts with their labels, and for a searched host that does not match,
    the filter excluding it); its priority orders it among a host's
    assignments;
    Assess / Apply on its hosts (`/inventories` now opens this page);
  - *Sources*: Git sources (repository, branch, path, poll interval,
    credentials reference), sync now;
  - *Services*: every instance (version, regent-sdk version, readiness,
    levels, last seen), its effective configuration with the origin of each
    key, and the TOML editor of each service's central configuration (D21);
  - *Security*: levels of every service, warnings, central external level;
  - *Settings*: retention.
