# Parked from the usage history review (1 Dec 2026, Sol high, correctness + reliability)

- 2026-12-01 · Two Antigravity reports in the same millisecond: the second's changed figure is not stored (history keeps the first until the next report) · src/usage_history.rs `worth_storing` · needs two tab reports in one ms; the next report corrects it.
- 2026-12-01 · "Last reading" and freshness use the last stored point; a coalesced identical report (within the 10-min heartbeat) is not counted, so the age can read up to 10 min older than the sidebar's · web/src/components/UsageHistory.tsx `HistoryTable` · at most 10 min off, figure itself right.
- 2026-12-01 · Codex windows other than 5 hours and weekly get a chart line but no table column · web/src/components/UsageHistory.tsx · Codex reports 5-hour and weekly today.
