# Antigravity slash menu follow-up from 5 Dec 2026

## Fixed in PR #96

When the box shows a slash command, Muster compares it with the queued text, ignoring whitespace
for wrapping. It checks the human input sequence both at that screen check and under the terminal
queue lock before each Enter. The delivery test replaces `/exit` with `/clear` after the first
check and verifies that Muster neither presses Enter nor clears the edit.

The working state and composer now use the same menu boundary. The navigation hint needs a
visible slash draft or command result. Partial redraws and a nine-row menu with a wrapped hint
are covered by synthetic screens. The delivery test matches the `antigravity` filter.

## Still open

- We have no capture of a live turn with the command menu open. If the menu's own cancel
  line were the only working indicator, the screen alone would miss the turn. A Working
  callback still blocks typing and Enter.
- When the box shows an ordinary message, a human edit during the submit delay can still
  go with Enter. Before tightening this check, capture how agy displays a long paste so a
  wrapped message can still be delivered.
