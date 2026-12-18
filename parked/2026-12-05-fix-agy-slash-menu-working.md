# Parked from fix/agy-slash-menu-working (5 Dec 2026, one Sol high review: P1 0, P2 1, P3 1)

Fixed in the PR: Enter on agy's command menu could run a slash command the human typed over Muster's (P2): Enter
now needs the box to hold exactly Muster's text with no human key since, when the box holds a slash command. The
test name now matches the `antigravity` filter (P3).

Parked:
- Not covered by a capture: a live turn with the command menu open. If agy drew its working footer only as the menu's
  `esc to cancel` line, the screen would read idle; the state callback (`Working`) still blocks typing and Enter.
- Same race for ordinary messages (pre-existing, not changed here): a human edit of the box during the submit delay is
  sent with Enter. A strict text match on every Antigravity Enter was left out to keep long or wrapped deliveries from
  being held; it could follow with a capture of agy's box for a long paste.
