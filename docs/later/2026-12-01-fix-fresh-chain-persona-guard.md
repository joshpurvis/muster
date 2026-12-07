# Parked review findings: fix/fresh-chain-persona-guard (1 Dec 2026)

- 2026-12-01 | Startup upgrades (Links section etc.) re-add a generated section someone deleted by hand. Behaviour predates this branch; additive, no hand text lost. | src/agents.rs:778 | pre-existing, not a loss
- 2026-12-01 | Hop reset on a fresh start lets two agents ping-pong again from hop 0 after each 30-minute fresh start; bounded to one restart per 30 min per promoted agent, never seen. A finite reset budget per original chain would close it. | src/self_handoff.rs:367 | bounded rate, theoretical
- 2026-12-01 | Revoking a right on a generated (not hand-edited) persona rewrites the file without that section. Intended: byte-identical applies only to hand-edited files. | src/agents.rs:2677 | not a bug (matches the decision)
- 2026-12-01 | A kind switch treats an existing empty destination file as generated and replaces it without the override; its bytes survive in the kind-switch backup. | src/agents.rs:2481 | rare, no loss
- 2026-12-01 | The Antigravity hook's dedupe cache can hold back the first context reading of a new run restarted within a minute with identical figures; `agent context` shows null until the figures change. | src/hookcmd.rs:109 | rare, self-heals
