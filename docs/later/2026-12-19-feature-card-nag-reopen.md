# Action-card reminders and reopen follow-ups (19 December 2026)

From independent Opus 5.5 High review of `feature/card-nag-reopen` (0 P1, 7 P2 fixed, 5 P3 fixed, 2 P3 deferred):

- `web/m/sw.js:60-83` — Prune stale `push-latest/*` cache entries older than 30 days on service worker `activate` (pre-existing for sessions, now also stores card keys).
- `web/m/sw.js:126-157`, `web/src/m/alerts.ts` — Add mobile action-card view / notification actions (Snooze 1h / Done) and clear `c<id>` notifications on mobile once resolved on desktop.
