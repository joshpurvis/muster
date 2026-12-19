# Card resume-schedule follow-ups (19 December 2026)

From independent Opus 5.5 High review of `feature/card-resume-schedule` (0 P1, 1 P2 fixed, 4 P3 fixed, 2 P3 deferred):

- `src/cards.rs:326-331` — Record who paused a schedule (`paused_by`) so the card dock can show whether the human or an agent paused it (or optionally restrict non-lead links to agent-paused schedules).
- `src/rpc.rs:275-276` — Preserve the specific `from_window` refusal reason in the RPC error response instead of only in the warn log.
