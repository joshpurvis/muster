# Parked findings: fix/refusals-name-the-fix (one Opus 5.5 high review, 3 Dec 2026)

- 2026-12-03 | P3: `reply` before arrival says "Watch for [muster msg N …]" even when that quiet message expired or was handed over, so it never arrives (no expired_at check) | src/agent_reply.rs:370 | wording only, rare case
- 2026-12-03 | P3: when card-writer's daily cap is full, the agent-facing "Retry after …, or use note_append …" text becomes the card's fallback reason, which no agent acts on | src/card_writer.rs:826, src/mcp/guard.rs:443 | wording only
