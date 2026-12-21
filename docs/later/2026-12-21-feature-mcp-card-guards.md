# Deferred review notes for `feature/mcp-card-guards`

- **Grouped matchers.** Muster has no direct `regex` dependency. The conservative matcher
  runs a hook with a pattern such as `^(Bash|Write)$` even for unrelated MCP card tools.
  Until the matcher supports grouping, use `Bash|Write` or check the tool name in the hook.
- **Partial updates.** `update_card` sends the supplied patch to guards. A check that needs
  the entire resulting card can miss content split across the existing card and the patch.
- **Follow-through.** `update_question_follow_through` writes a progress report after an
  answer. It remains outside the four guarded card submission tools.
