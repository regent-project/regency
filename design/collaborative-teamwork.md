# regency: collaborative teamwork — what is left

2026-12-06 · agreed by the user (2026-12-06) · scope: making the
multi-user tool collaborative in the UI

Done and recorded in `CLAUDE.md` (D38, D39): activity stream and presence,
the notifier and fleet-wide notification rules (with a test message),
comments, saved views of the Hosts and Jobs pages, concurrent-Apply
confirmation and change-freeze approvals. **Live co-presence** (seeing
another user's cursor) was rejected by the user (2026-12-06): do not build
it.

## Left to do

1. **Saved views of the map** (live view): its display, label keys, find
   box and selection live in the browser (localStorage), not in the URL,
   so a view cannot be saved or shared yet. The saved-view types already
   allow the `map` page.
2. **A lab run** of the teamwork features at fleet scale (notifier with
   real SMTP / Slack, approvals with several users).

## Constraints (agreed)

- **Authorization first**: comments, presence, notifications and approvals
  are scoped by the same Cedar policies as everything else.
- **Presence is observability only, never an action**: Apply stays an
  explicit, confirmed, single-user action; the lock/approval workflow warns
  about concurrent Applies, it never triggers or blocks one silently.
