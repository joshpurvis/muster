# Left for later: cold-results-fresh (17 Dec 2026)

From the one review of this branch (gpt-6.3-astra, high). Rare or low impact; not fixed here.

- `src/cards.rs` `notify`: an action-card outcome (or a rejected question or pull request card) has
  no saved delivery. If the backend stops between forgetting a cold agent's conversation and
  launching its new run, the agent's next start is an empty conversation with neither the outcome
  nor the old conversation's file. Needs a crash or reload in that moment. A small saved rollback
  record for the agent would cover it.
- `src/prs.rs` `retire_old_results`: a result that started the poster in a new conversation can be
  superseded by a newer result before the new run takes its first prompt (an unknown merge result,
  then the confirmed one). The newer message has no new-conversation line, so the agent isn't told
  its conversation was replaced or where the old one is kept. Needs a slow start plus a second
  click or read in that window.
- `src/questions.rs` `asker_now`: with automated messages to Antigravity off, the Questions tab
  can still say the answer will start a cold Antigravity asker in a new conversation; the delivery
  is refused instead. Wrong line only, while that switch is off.
- Antigravity agents that are running (not asleep) keep their conversation however cold and large:
  Muster can't see a command they started. Agents with no sleep timer never get a fresh start from
  an answer or a card result.
