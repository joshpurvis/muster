# Rail undelivered dismiss follow-ups (19 December 2026)

From independent Opus 5.5 High review of `fix/rail-dismiss-undelivered` (0 P1, 0 P2, 9 P3):

- `web/src/components/QuestionsView.tsx:618` — Toast Undo action does not route through `busyAnswers`; rare sub-9s failure race is safely serialized on the backend.
- `web/src/components/ActionRail.tsx:277`, `web/src/components/CardPanelView.tsx:356` — Keyboard focus falls back to `<body>` when the dismissed rail row or dock button unmounts.
- `web/src/components/ActionRail.tsx:277` — One-click rail Dismiss hides Undo without a tooltip noting that dismissing permanently disables Undo.
- `web/src/components/QuestionsView.tsx:745` — Rail Dismiss button uses generic accessible name `"Dismiss"` rather than naming the question number.
- `web/src/components/CardPanelView.tsx:347` — Dock `role="status"` overlaps with `aria-live="polite"` in the body and the toast announcement.
- `web/src/components/QuestionsView.tsx:786` — `<Links>` renders in the scroll body when `docked` instead of in the sticky dock or a spaced wrapper.
- `src/cards.rs:534` (pre-existing) — Answering a snoozed question does not clear `snoozed_until`, so a later delivery failure stays under "N snoozed".
- `web/src/questions_test.ts:98-108` — Unit test re-checks `notDelivered`/`questionBadgeCount` rather than extracting and testing `openItems` directly (covered by `e2e_rail.ts`).
- `web/src/components/QuestionsView.tsx:738` — `busyAnswers` relies on `rpc.call` rejecting on disconnect/timeout rather than its own timeout.
