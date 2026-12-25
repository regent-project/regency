# regency: a personalizable web client (D57)

2026-12-12 · **proposal, for the user's approval** · builds on D36
(profiles and preferences), D38/D43 (saved views)

User's decision (2026-12-11, D57): **no specific display per role** (no
sysadmin / DevOps / SRE presets). Instead, each user can **personalize the
UI** in their profile preferences. Personalization changes the display
only, never permissions. What can be personalized is proposed here, before
implementation.

## 1. Principles

- **Kept by regency, per principal** (D36): the `Preferences` of
  `profile:{principal}`. They follow the user across browsers, like the
  theme today. Per-browser layout (map arrangement, panel sizes) stays in
  localStorage, as D43 says.
- **Changed where it is seen, and listed on the Profile.** Each choice is
  made in place: a column picker in a table header, *Customize* on the
  sidebar, *Make this my default* in the map's toolbar. The Profile page
  gains a **Display** card that lists them all, with *Reset* per item and
  for everything.
- **Display only:** hiding a sidebar entry does not remove access (its URL
  still works), and a hidden column is still in exports. Nothing that the
  user may not do is ever shown because of a preference.
- **Every field is optional:** empty means today's display, and unknown
  values are ignored (D36: unknown keys tolerated), so a newer or older web
  client never breaks a profile.

## 2. What is personalizable (Proposed, first version)

| # | What | Where it is changed | Stored as |
|---|---|---|---|
| 1 | **Density**: comfortable (today) or compact (smaller rows and paddings in tables, lists and panels) | Profile, Display | `density` |
| 2 | **Sidebar**: hide entries, reorder them within their section, and **pin** pages or saved views at the top (*Favorites*) | *Customize* at the bottom of the sidebar (drag, eye icon, pin) | `sidebar { hidden, order, pinned }` |
| 3 | **Table columns** of Hosts, Jobs and Needs attention: show / hide / reorder, and on Hosts add **one column per label key** (e.g. `env`, `role`, `engine`), as sysadmins are used to in inventories | a *Columns* menu in each table's header | `columns { hosts, jobs, attention }` |
| 4 | **Rows per page** and **default sort** of those tables | the same menu | `tables { <table>: { page_size, sort } }` |
| 5 | **Default view per page**: a saved view (D38/D43) opened when the page is opened without a query | *Make this my default* in the saved-views menu | `default_views { <page>: view_id }` |
| 6 | **Map defaults**: display (by assignment / by labels, D35), label keys, links (grouped / per host), flow animation on or off (also off with `prefers-reduced-motion`), host names from which zoom, which badges are drawn (engine, comments, pause) | *Make this my default* in the map's toolbar; badges and animation in Display | `map { display, label_keys, links, flow, names_zoom, badges }` |
| 7 | **Masthead counters**: which of Fleet, Needs attention, Approvals and Jobs in progress are shown | Display | `masthead` |
| 8 | **Date format**: relative / absolute (today), plus absolute as ISO 8601 or the browser's locale | Display (with today's time settings) | `date_format` |

The current settings stay where they are: theme, timestamps, timezone and
start page (D36). The start page may also be a pinned saved view (#2/#5).

## 3. Not proposed

- **Role presets or organization-wide defaults set by admins**: D57
  rejects presets. Admin defaults could come later as one more layer
  (organization < user) if users ask for them.
- **Hiding pages from other users** or anything that looks like an access
  control: that is Cedar's job.
- **Free layout of pages** (dashboards with movable widgets): too much
  for what it brings. Saved views and the map already cover "my
  screen".
- **Language**: the web client has no translations yet.

## 4. Storage and checks

```rust
pub struct Preferences {
    // D36 (unchanged)
    pub theme: String,
    pub timestamps: String,
    pub timezone: String,
    pub start_page: String,
    // D57 (all optional, serde default, skipped when empty)
    pub density: String,                       // "", comfortable, compact
    pub date_format: String,                   // "", iso, locale
    pub sidebar: SidebarPrefs,                 // hidden / order / pinned: Vec<String>
    pub columns: BTreeMap<String, Vec<String>>,// table → column ids ("label:env" for a label column)
    pub tables: BTreeMap<String, TablePrefs>,  // page_size, sort
    pub default_views: BTreeMap<String, String>,
    pub map: MapPrefs,
    pub masthead: Vec<String>,
}
```

- `Preferences::validate` (api, before publishing `user.profile`): known
  enum values; at most 50 columns per table and 100 pinned entries; label
  column keys follow D26's key syntax; the serialized size is at most
  16 KiB. Unknown column ids and page names are kept (a newer client may
  know them) but ignored when displayed.
- `start_page` accepts `view:<id>` in addition to the current four values.
- **API:** `SetPreferences` is unchanged (the whole `Preferences`
  message, with new fields added). The proto gains the new fields
  additively.
- A deleted saved view leaves a dangling id, which is ignored (and
  dropped at the next save).

## 5. Order of work (once approved)

1. regencylib `Preferences` fields + `validate`; proto; api; unit tests.
2. Frontend: Display card on the Profile; density (CSS variables on the
   `<body>` class); table column menus (Hosts, Jobs, Needs attention) and
   label columns; sidebar *Customize* and favorites; default views; map
   *Make this my default*; masthead and date format.
3. Book: the Profile page section; CHANGELOG.

## 6. To approve

1. The eight items of section 2 as the first version.
2. Changed in place with a Display card on the Profile listing and
   resetting them.
3. Nothing from section 3 (no admin defaults, no dashboards).
4. `start_page` may be a saved view.

## Implementation notes (2026-12-12)

Implemented as proposed (section 6 taken as written, for the user's
review), with these differences:

- **Hidden lists instead of shown lists** for the top bar and the map's
  badges (`masthead_hidden`, `map.hidden_badges`): empty keeps meaning
  "as shipped", and hiding every item stays possible.
- **The Needs attention page was removed** (user, 2026-12-24), with its
  table and start-page choice.
- **Top bar counters** are those it has: fleet, jobs in progress, applies
  to approve, runs in progress by the team (there is no Needs attention
  counter in the top bar; that page's count is in the sidebar). The
  change freeze is always shown.
- **Map host names** are `names: near | default | far` (name font from
  10 / 7 / 4.5 screen pixels) rather than a zoom number.
- **Sidebar order** is changed with ↑ / ↓ in *Customize* mode, not by
  dragging. Pins: *Pin this page* (current URL with its query) and *Pin*
  in a page's *Views* menu, named through the browser's prompt.
- **Columns**: the first column of each table (host, created) is fixed;
  label columns on Hosts (every label, built-ins included) and Needs
  attention (the host's own labels). The Jobs table has two extra columns
  (updated, job id), hidden by default.
- **Proto:** maps are repeated messages (`TableColumns`, `TablePrefs`,
  `DefaultView`), as elsewhere in `api.proto`.
- Code: `regencylib::model::{Preferences, SidebarPrefs, Pinned,
  TablePrefs, MapPrefs}`; api `preferences_message` / `preferences_of`;
  frontend `columns.rs`, `sidebar.rs`, `prefs::{DisplayCard,
  StartPageChoice, change, map_drawing, masthead_shows}`.
- Verified: unit tests (regencylib, api, frontend), clippy (wasm). Not
  run in a browser.
