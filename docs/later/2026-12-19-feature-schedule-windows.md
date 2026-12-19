# Schedule windows and run limits follow-ups (19 December 2026)

From independent Opus 5.5 High review of `feature/schedule-windows` (0 P1, 1 P2 fixed, 5 P3 fixed, 3 P3 deferred):

- `src/schedules/run.rs:688-692` — Also count a run idempotently on the late-reply path (or re-read `msg_status.delivered_at`/`reply`) in case a prompt is submitted during the `drop_message` race at timeout.
- `src/schedules/mod.rs:376-377` — Note that downgrading to a daemon older than this release drops unknown JSON fields (`starts_at`, `ends_at`, `max_runs`) on save.
- `web/src/schedules.ts` — Clarify exclusive midnight `ends_at` in compact row labels (e.g. `Until 7 Jan` or include time), and add DST-gap/fold and trigger-crossing unit tests plus waiting for layout settle before real click in `web/dev/e2e_schedules.ts:56-58`.
