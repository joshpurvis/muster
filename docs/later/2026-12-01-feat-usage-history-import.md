# Parked from the usage history import review (1 Dec 2026, Sol high, correctness + reliability)

- 2026-12-01 · Login changed clicked before the new login's first status-line report: the next import can file the old login's unread tap lines under that folder again · src/usage_history.rs `read_tap_logs` · needs a login switch and a click inside the minutes before the new login reports.
- 2026-12-01 · A huge tap log suffix without a newline is read whole on every tick · src/usage_history.rs `read_new_lines` · needs a corrupt multi-GB file in the state folder.
- 2026-12-01 · Two registered folders with the same last path segment (`/a/.claude`, `/b/.claude`) map to one tap log name, so one login's lines can be filed under the other · src/usage_history.rs `tap_file_name` · the tap's own naming collides there too; not a setup in use.
- 2026-12-01 · A profile added in another window while the history window is open can take an existing account's position key until the next history response (a minute) · web/src/usage_history.ts `withLiveAccounts` · corrects itself on the next refresh.
