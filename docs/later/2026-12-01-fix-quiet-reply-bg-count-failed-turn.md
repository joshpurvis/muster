# Parked review findings: fix/quiet-reply-bg-count-failed-turn (1 Dec 2026)

- 2026-12-01 | A move after a failed turn can drop a draft that starts with `Try "`: Claude's composer parser takes it for the empty-box placeholder. Same parser limit already applies to idle moves today; rare text. | src/sleep.rs:888, src/adapters/claude.rs:576 | not live-broken by this change; rare
- 2026-12-01 | An in-flight `reply` paused across a session restart could confirm the replacement run's offer of the same quiet message (MCP auth keeps the session id, reply reads the generation later). | src/mcp/protocol.rs:166, src/agent_reply.rs:259 | restart race
- 2026-12-01 | A StopFailure Error saved by the old adapter (detail without the "Turn failed: " prefix) stays blocked for Move Now after a reload until its state changes. | src/adapters/claude.rs:38, src/hub.rs:5685 | one-time leftover after reload
