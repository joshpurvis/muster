# Terminal-host tests inside a PID namespace

The terminal-host survival fixtures launch owned children with a fresh environment.
Those children lose the isolated test runner’s `MUSTER_ISOLATION=off`. If the host
user bus is visible across a PID namespace, systemd can reject a scope request with
`UnixProcessIdUnknown`. The target exits before writing its expected output.
The archive test can then wait indefinitely for the missing final output.

Seven cases failed and the archive case stalled during this change’s workspace run.
All eight passed individually with the host user bus hidden inside a private mount
namespace. A follow-up should preserve test isolation in the fixture children and
surface an early target exit in the archive test.

- 2026-11-29 · A queued final note can be shown after the agent is saved to switch to Antigravity with messaging off · `src/quiet.rs` · The running tab is still Claude, so nothing reaches Antigravity. This transition is rare.
- 2026-11-29 · The depth regression test marks the question delivered by hand · `src/hub/tests/reply_loss.rs` · No live failure. Deferred in this internal repo's single fix round.
- 2026-11-29 · The recovery test reuses the same hub without restarting · `src/hub/tests/reply_loss.rs` · No live failure. Deferred in this internal repo's single fix round.
- 2026-11-29 · The dialog still says “kept” after a plain-session note is dropped · `web/src/components/Agents.tsx`, `src/store.rs` · Delivery works. Deferred in this internal repo's single fix round.
- 2026-11-29 · “Full answer” can refer to a final message truncated at 64 KiB · `src/quiet.rs`, `docs/MCP.md` · Delivery works. Deferred in this internal repo's single fix round.
