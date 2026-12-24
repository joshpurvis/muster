# Follow-ups for `feature/remote-parity`

- **Pages from before this change.** A page still running an older UI ignores `window_taken`. After
  its window is taken over it goes on showing it, and can still resize its terminals, until it is
  reloaded. The backend refuses its layouts. This lasts only until every open window has loaded the
  new UI.
- **Panel port after a conflict.** When another program has the port after Muster's, panels get a
  free port that changes with each start, and an SSH tunnel has to follow it. `MUSTER_PANEL_PORT`
  picks a fixed one. The log line "panel port … unavailable" is the only sign of the conflict.
- **`web/dev/e2e.ts` stops at step 8** and `web/dev/e2e_card_links.ts` at its first wait, on
  `origin/master` (`fe04dcf`) as well. The first drops a tab 12px from a group's right edge, and with
  the Needs you rail open the tab joins the group instead of splitting it. Its later steps, a second
  window among them, don't run until that is fixed.
- **`scripts/smoke.sh` inside a Muster session.** Two checks fail on variables inherited from the
  session's shell. "A subscription agent gets none of it" also sees `AGY_CLI_*`. "`muster reload`
  from a PID namespace" fails under `MUSTER_ISOLATION=required`, which the script keeps when it is
  already set. Until the script handles both, unset `AGY_CLI_*` and pass `MUSTER_ISOLATION=off`.
