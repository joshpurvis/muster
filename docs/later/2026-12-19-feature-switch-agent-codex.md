# Deferred review notes — `feature/switch-agent-codex` (2026-12-19)

1. **`src/agents.rs` (`hand_over_quiet` crash window)**: If the daemon stops mid-loop between expiring an admitted quiet message and enqueuing its successor for Antigravity/Codex, the row is not recovered on restart. Pre-existing shared handover architecture; permission-width scaling, cap-refusal preservation, and destination labels were fixed in this branch.
2. **`src/rpc.rs` (`by_owner` / `Via::Outside`)**: Authenticated local clients outside Muster sessions pass the existing `by_owner` check (subject to the separate window-only unattended guard). Tightening outside-session clients to require interactive proof is a broader policy decision across owner-only RPCs.
3. **`src/agents.rs` (`self_handoff` / `tools_up_front` during switch to Claude)**: Validated fail-closed against the current agent (`&cur`), so enabling them when switching onto Claude takes a second edit.
4. **`web/src/components/Agents.tsx` (`setKind` preview round-trip)**: Clicking another CLI to preview a switch and clicking back to the current CLI resets unsaved model/effort/permission edits in the open dialog to the saved agent values.
