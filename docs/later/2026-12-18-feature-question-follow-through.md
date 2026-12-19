# Left for later: question-follow-through (18 Dec 2026)

From the one review of this branch (claude-opus-5-5, high; P1: 0, P2: 0, P3: 3). Low impact; not fixed here.

- `src/questions.rs:1663-1673`: `blocked_by` is accepted for any stage, so an agent could report `done` together with `blocked_by: 12` and show both "Done" and "Waiting for Q12". Could refuse `blocked_by` unless `stage == blocked`.
- `src/questions.rs:727, 846`: an open question posted before this release and answered after it starts follow-through tracking because a missing `track_follow_through` defaults to `true`. The answer message tells the agent how to mark `not_applicable`, which mitigates it; storing `Some(on)` on every new post would leave pre-existing open rows untracked.
- `src/cards.rs:115`: every stalled watchdog card uses the title `"Stalled after approval"`, even when the question was a plain pick or `own_words` paste rather than an approval. Could reword to `"No update since your answer · Q<id>"`.
