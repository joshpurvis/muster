# Question option media follow-ups (19 December 2026)

From independent Codex gpt-6.2-sol xhigh review of `feature/question-option-media` (0 P1, 3 P2 fixed, 4 P3 fixed, 3 P3 deferred):

- `src/image_size.rs:131-156`, `src/panel_apps.rs:910-917` — Decode XML numeric entities in SVG dimension checks, add a decoded raster pixel-area cap, and reject malformed raster headers beyond magic-byte checks.
- `src/store.rs:1386-1405` — Sweep orphaned staging/uncommitted question media directories on daemon startup under store write exclusion.
- `web/src/components/QuestionMedia.tsx:61` — Isolate background controls with `inert` (or reuse `QuestionsView`'s question-level lightbox state) when the slide lightbox is open.
