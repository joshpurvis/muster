# Mobile usability follow-ups (18 December 2026)

- `web/src/m/term.ts` — Pinching in Follow mode while the grid is scaled down can still feel
  delayed. Local zoom changes the text size first. Reflow waits for the debounced resize and
  the agent's redraw.
- `web/src/m/term.ts` — Live output can cause one jump when a drag starts at the bottom.
  xterm can follow new output before the first whole row of scrollback has moved.
- `web/src/m/Composer.tsx` — Stop and the 1, 2 and 3 keys are behind Keys. Hide composer is
  there too. The compact default saves space, but first-time users may miss these controls.
- `src/adapters/tui.rs` — `full_hint` can match a manually typed copy of an entire hint with
  line breaks at wrap points. Plain-text snapshots lack the styling needed to distinguish
  that exact draft from the placeholder.
