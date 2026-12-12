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

Moved to `open-decisions.md` (TODO-28 saved views of the map; the lab
run is under "Decided, not done").

## Constraints (agreed)

- **Authorization first**: comments, presence, notifications and approvals
  are scoped by the same Cedar policies as everything else.
- **Presence is observability only, never an action**: Apply stays an
  explicit, confirmed, single-user action; the lock/approval workflow warns
  about concurrent Applies, it never triggers or blocks one silently.
