# Antigravity sleep guard follow-ups

- **P3-4** · Capture sanitized agy 1.6.0 task and idle screens at wide and narrow widths. The current fixtures come from 1.5.13, with synthetic tests for wrapping and trailing quota indicators.
- **P3-5** · Consider sending explicit zero counts on the hook wire. A full state snapshot already clears omitted counts, and older helpers can omit them.
- **P3-7** · Check how often waiting subagents also appear in the task count. The two counts can overlap. Either keeps the session awake, so callers should avoid adding them together.
