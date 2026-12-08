# Parked from fix/agy-rules-all-models (5 Dec 2026, one Sol high review: P1 0, P2 2, P3 2)

Fixed in the PR: the docs overpromised the error text (P3) and called autostart log-only.

Parked (internal tooling row: only P1 or customer-visible findings are fixed):
- P2: a fresh start (schedule asking for a new conversation) clears the saved conversation and stops the running
  agent before the adapter validates the rules file, so a rules file that just became invalid (oversize, symlink)
  leaves a healthy agent stopped. Was already so for claude-* models; now for every Antigravity model. Fix: read and
  validate the rules before clearing state or stopping the old process and pass the snapshot to the launch
  (src/agents.rs:3066, src/hub.rs:4329).
- P2: with MUSTER_ANTIGRAVITY_MCP=0 the rules-only workspace has no tools note, but the budget still reserves room
  for it, so a file between 23,175 and 24,000 bytes is refused although it would fit. MCP is on in normal use. Fix:
  pass `mcp` to claude_rules and use 24,000 when it is off (src/adapters/antigravity.rs:165, :221).
- P3: if the file grows between metadata() and the bounded read, the size printed is a lower bound
  (MAX_RULES + 1). Fix: say "at least N bytes" when the read hit the bound and metadata was smaller.
