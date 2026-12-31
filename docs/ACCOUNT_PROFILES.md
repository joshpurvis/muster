# Claude account profiles and machine placement

Status: local profiles implemented, 2026-10-18. Usage display and placement suggestions
(manual choice plus a recommendation) implemented, 2026-10-26. Moving a named agent to another
account by hand (Phase A below) implemented, 2026-11-13. Automatic placement and the handoff of
an ordinary task remain deferred. This expands the account and
quota-aware scheduling ideas in [PLAN.md](../PLAN.md). The existing terminal backend remains
the starting point.

Muster should let one person use two Claude accounts through one interface, initially on one
machine and eventually across multiple backend machines. Each Claude process uses a selected
account profile. Muster can report observed usage, suggest where to start a task, and later
offer a deliberate handoff when an account reaches a limit.

Keep machine selection separate from account selection. A second machine is useful for
execution capacity and environment differences, but is not required to use a second account.
Neither an inference proxy nor an Agent SDK migration is required for this plan.

Implementation constraint: run the official Claude Code normally. Muster manages only its
own profile labels and directory references, and selects a directory through the child
process environment. It never opens authentication files, invokes login or logout, or
creates, copies, edits, deletes, refreshes, or inspects provider credentials. The human signs
in and verifies the active account inside Claude Code. A profile identifies a configuration
directory, not a verified account identity.

## Local implementation

- Register an **existing** configuration directory through `muster profile add NAME DIR` or
  **Settings and more → Claude profiles**. Muster stores its canonical path, label, enabled
  state and ID in its own database. Directory contents are never opened. Duplicate paths
  (including symlink aliases) are refused. Renaming changes only the label; changing the path
  requires registering a new profile. Disable retains historical references and never stops
  a running process. There is no profile-directory deletion operation. The one exception
  to "never opened": `muster skills install` writes Muster's own skills into every profile's
  `skills/` folder (and only there), so profile sessions find them; see
  [CLI.md](CLI.md#agent-skills). The other: at each Claude launch Muster reads the `statusLine`
  key of the settings files that session would use, its profile's `settings.json` included, to
  keep showing the user's own status line beside its usage reporter, never through a link (see
  "Usage display and suggestions" below). Nothing else in those files is kept.
- Select a profile with `muster new --profile NAME`, the New Tab dialog, or
  `muster agent new NAME --profile PROFILE`. A named agent keeps its profile for replacement
  sessions and `--fresh`; moving it to another profile (Edit agent, or `muster agent edit NAME
  --profile PROFILE`) starts a new conversation there with a handoff note (see "Moving a named
  agent to another account" below).
  The New Tab dialog starts with explicit **Default** (or the profile Default is, see "Default"
  below); choose the profile for each new
  session. Profile settings do not show the backend's saved workspace history. Workspace
  defaults remain available through the CLI for launches that omit an explicit choice.
- New Claude sessions resolve selection in this order: explicit choice, calling/parent
  Claude session, workspace default, Default. Named agents always supply their own pinned
  choice. `"default"` explicitly chooses Default; an omitted/null API field inherits.
  Non-Claude sessions reject a profile choice and do not apply workspace profile defaults.
- The resolved profile ID is persisted on the session. Restart, backend recovery and moving
  a session to another workspace do not re-resolve it. A disabled, missing or redirected
  directory blocks a launch; restart checks before interrupting the previous run. An
  already running named agent remains usable after its profile is disabled.
- Known inherited authentication/endpoint overrides are refused for named-profile launches,
  with errors containing variable names only. Muster never unsets them silently or reads
  settings files to determine effective authentication. Default (while no profile is
  registered at `~/.claude`) keeps them as they are. Profile/project/managed settings and external login changes still belong to
  Claude Code: the human verifies the active account with `/status`.

A named agent can also run on OpenRouter (docs/PROTOCOL.md "OpenRouter"): that is the owner's
own OpenRouter key from the backend's environment, not a Claude credential, and goes only into
that agent's sessions as `ANTHROPIC_AUTH_TOKEN`. The inherited-override check above runs on the
inherited environment before those variables are added, so a pinned profile still supplies
`CLAUDE_CONFIG_DIR` (settings, history) while the requests go to OpenRouter.

The supported isolation target is a Claude subscription login in each directory. Claude's
documentation notes that **keyless Console sign-ins are not isolated by `CLAUDE_CONFIG_DIR`**.
Muster does not claim to verify which authentication method or account a directory uses.

Implementation: `src/account_profiles.rs`, store migration v13, the shared hub launch path,
CLI/RPC and desktop controls. The terminal-host protocol is unchanged. Tests use only empty
or synthetic profile directories and fake Claude processes. Run
`bash scripts/isolated.sh python3 scripts/account-profiles-smoke.py --browser` after building
the workspace binaries and web assets; it creates its own backend, data, home and port.

## Usage display and suggestions (implemented)

Steps 2 and 3 of the implementation sequence below: `src/usage.rs` (observations, freshness,
ranking, status-line composition), `src/statusline.rs` (the reporter), store migration v22.

**Source.** Claude Code's documented status-line JSON, read on 2026-10-26 at
<https://code.claude.com/docs/en/statusline>: `rate_limits.five_hour` and
`rate_limits.seven_day`, each `used_percentage` (0 to 100) and `resets_at` (Unix epoch
seconds). The page says `rate_limits` "appears only for claude.ai Pro and Max subscribers ... and
only after the first API response in the session", that each window "may be independently
absent", and that Claude Code "drops a window once its `resets_at` time passes". The status line
runs at session start and resume, after each assistant message, on `/compact`, permission-mode
and vim-mode changes, on an optional `refreshInterval` timer and when a window's reset passes;
updates are debounced (300 ms) and a new update cancels a run still in flight. The command runs
through `/bin/sh` (checked against `claude` 2.1.306 in a throwaway run: temporary HOME and
configuration folder, a fake API key, no network namespace, no prompt sent) and its output is
shown only after it exits 0. The same runs showed that a `statusLine` passed with `--settings`
replaces the one in the user's and the project's settings, so Muster must run the user's own,
and that it does not run before the folder is trusted (the trust dialog showed, the command never
ran), the same rule Claude Code applies to a project's own status line. The composed command
described below ran there too: the user's line showed with its input intact, both with a working
reporter and with one that fails.

**Reporter.** Every Claude session Muster starts gets a status line in its own `--settings`
file. Muster finds your own status line the way Claude Code would without Muster (docs:
<https://code.claude.com/docs/en/settings>, "Settings precedence" and "Where Claude Code keeps the
local file in a git repository", read 2026-10-26), the first file with a `statusLine`:

1. project local settings, `.claude/settings.local.json` at the repository root (for a linked
   worktree, the main checkout's root), but in the session's folder outside a git repository,
   when the root is the home folder, or when the root, its `.git` or its `.claude` is not owned
   by you;
2. a `.claude/settings.local.json` an older Claude Code left in the session's folder;
3. shared project settings, `.claude/settings.json` in the session's folder;
4. user settings, `settings.json` in the session's configuration folder (`CLAUDE_CONFIG_DIR`,
   else `~/.claude`).

A `CLAUDE_CONFIG_DIR` that is relative or empty, or (without one) a relative `HOME`, is one
Muster can't place: Claude Code would resolve it against the session's own working directory,
not the backend's, and an empty value's meaning isn't documented. Such a session's status line is
left to Claude Code (even when a project file decides it), its reports are filed nowhere, and
Default shows unknown while the backend itself runs with a relative HOME. Profiles always launch with an
absolute folder.

The repository root is found by reading `.git` entries, never by running git (a repository's own
git config can run commands). Every file is opened beneath its (canonical) folder without
following a link at any step, must be a plain file with one link and at most 1 MiB, and a name
that looks like a credentials file is refused outright; so a repository whose
`.claude/settings.json` links to `~/.claude/.credentials.json` is never read through. Only the
`statusLine` key is kept; the rest of each file is parsed past, never stored, logged or sent.
This is the one read of a profile folder's contents, and only of `settings.json`. When a file
exists but can't be read that way, or isn't valid JSON, or the status line is not a command, or
a worktree belongs to a bare repository, or the configuration folder can't be placed (above),
Muster is unsure what Claude Code will show and leaves the session's status line to Claude Code
entirely: no usage from that session. Every other option
of your status line (`padding`, `refreshInterval`, `hideVimModeIndicator`, ...) is copied
unchanged. Managed settings outrank `--settings`, so a managed status line keeps running and
Muster gets no usage from it.

The composed command is a small shell script that runs your command itself, as its last step
(`exec`, with the same input through a here-document), so its output and exit code are exactly
Claude Code's. In the background it hands a copy of the input to `muster statusline claude`,
with that process's output discarded. Whatever happens to the reporter (an older Muster build
that has no `statusline` after a reload back, a missing binary, a crash, a slow backend), your
line is unaffected. The reporter POSTs only the two windows and `cost.total_api_duration_ms`
(before the run's first response, when there are no windows yet, the API time alone) to
`POST /usage/claude` with the run's session token, connects only to a loopback address (the
same check as hook callbacks: a `MUSTER_URL` naming another host is refused before it is looked
up), gives up after 600 ms, and is never in the hook path, the event log or agent state. Without
a status line of your own only the reporter runs: Claude Code then shows an empty status row,
and (per its docs) a configured status line hides most footer keyboard hints.
`MUSTER_USAGE_REPORTER=off` in the backend's environment disables the reporter for sessions
started afterwards. A session started before this version has no reporter until it restarts.

Known limit: your status line is looked up when the session starts. Editing or removing
`statusLine` during a session keeps showing the command it started with, and adding one leaves
the line empty, where Claude Code alone would pick the change up; restart the session to pick up
a changed status line. (Looking it up again on every run would make your line wait on a Muster
process each time, which the composition above is built to avoid.)

**Attribution and freshness.** The daemon maps the token to its session and current run
(generation). At launch Muster records the configuration folder that run really uses (its
profile's, or Default's `~/.claude`), and observations are
filed per folder: one folder, one login. Nothing in the payload is trusted to name an account or
a folder (a session can still misreport its own folder's numbers); a run without a launch record
reports nothing. Claude Code redraws the status line with its cached numbers for many reasons
(a timer, a mode change, `/rename`, which also writes the transcript), and a callback can be lost
(during a backend reload) so its numbers first arrive in a redraw much later. Neither the arrival
time nor the transcript time says when the numbers were fetched. The one piece of evidence tied
to an API response is the run's API time: a report whose `cost.total_api_duration_ms` is higher
than the run's previous report's came with a response received after that previous report, so it
is newly fetched data, dated by that previous report (the earliest it can be from; refreshed by
redraws at most every 30 seconds). A report delivered late is therefore never younger than it
can be: a lost callback followed by a redraw an hour later is dated before the hour and reads as
stale. The reporter's API-time-only report at a run's start is the baseline that lets the run's
first response count. Without an earlier report to compare with (a session started before this
version, a first report whose start report was lost) a report is "not confirmed fresh". A fresh
report can replace a confirmed observation only if it is at least as recent and passes the
window checks below. Rejected readings still update the run's API time baseline. Anything else (a redraw, changed numbers
without more API time, API time that went down, which becomes the new baseline) never replaces or
renews a confirmed observation or another run's; it is kept, as "not confirmed fresh", only where
nothing was stored or over the run's own unconfirmed numbers. The price of dating by the previous
report: the first answer after a long pause reads as old as the pause until the next response (a
`refreshInterval` narrows that). Each window keeps its own time, so partial reports never age the
other. Display states: **current** (fetched within
30 minutes, reset not passed), **stale** (older), **not confirmed fresh**, **reset** (its reset
time passed: unknown, not zero) and **unknown** (nothing reported). The window re-judges its last
snapshot by its own timestamps every 30 seconds, so a window that can't reach Muster turns
figures stale or reset on time and drops a suggestion older than 2.5 minutes. Accounts nobody used
in Muster stay unknown: Muster never probes.

Claude can lower the percentage after a subscription change while keeping the same reset
time. Muster accepts a lower reading in that window only when the run's API time grew
and the new observation is more than 30 minutes after the previous confirmed observation.
The gap uses the two observation times, even if the callback arrived much later. This keeps
concurrent responses from moving current usage backwards. Each window is checked separately.
The same rule applies when combining folders and drawing history. A callback whose reset has
already passed is ignored.

**One account, several rows.** A profile on Default's folder is Default (one row, see
"Default"). The human
can declare two profiles one account ("Signs in to: the same account as …",
`muster profile same-account`); their observations are combined per window using the same checks as concurrent sessions.
"Login changed" (`muster profile login-changed`, for a profile or `default`) forgets the folder's
observations and the same-account declaration of every profile on that folder.

**Suggestion policy.** Among rows that can start a task now (enabled, folder present, no
conflicting inherited authentication), one per account, only accounts whose 5-hour and weekly
windows are both current are compared. The one whose fuller window is lowest is suggested, unless
it is at 90% or more. The reason names its numbers, the other compared accounts' numbers, and the
accounts with no current usage ("not compared"). Unknown, stale, unconfirmed or reset usage never
counts as room. The new-session flow shows the table and the suggestion with a **Use NAME**
button; the selection never changes by itself, and there is no automatic choice or rollover. No
workspace restrictions on eligible profiles exist yet, so none are applied.

Shown in **Settings and more → Claude profiles** (Usage table, including Default unless a
profile is Default) and under the
profile picker of New Tab and the named-agent dialog (when at least one profile is registered).
CLI: `muster profile usage [--json]`. RPC and endpoint details: [PROTOCOL.md](PROTOCOL.md#claude-account-profiles).
`scripts/account-profiles-smoke.py --browser` drives the reporter through a fake Claude that runs
its status-line command like Claude Code does.

### Usage history

`src/usage_history.rs`, store migration v37 (`usage_history`): every reading of every window,
for the sidebar Usage card's Details window (docs/UI.md, "Channels sidebar"). Claude readings are
taken only once confirmed fresh (`observed_at` set; an unconfirmed figure has no time it was true),
filed per configuration folder in the same transaction as the observation, and grouped into the
snapshot's accounts when read. Codex's come from every `token_count` event in the tails of its six
newest session logs that hold plan limits (logs of runs Codex refused hold none; a refusal at
the usage limit is stored as a 100% reading of the window that ran out, docs/PROTOCOL.md `CodexUsage`), read every 5 minutes and on each `usage_history.get`, each dated by its event.
Antigravity keeps the quota agy fetched last, whether its figures rose or fell: agy corrects
the weekly figure downwards within a window, and a plan change can lower them all. Every tab
draws its own cached copy without a fetch time, so `merge` in `src/antigravity_usage.rs`
works out the order. A report replaces a bucket's reading, higher or lower, or confirms the
same one with a new observation time, only if one of these shows it was fetched later:

- The tab still showed a different figure after that reading arrived. A callback can take up
  to 3 seconds to arrive, so when the reading is another tab's, the old figure must have
  come at least that much later. Two callbacks from one tab less than 3 seconds apart can be
  in either order. Muster then keeps both quotas until a later callback shows which one the
  tab holds.
- A running window in the report began after that reading arrived (its reset time minus its
  length).
- The bucket itself moved on: a higher 5-hour figure or a later window. agy fetches all
  buckets at once, so this also dates the stored readings that arrived in the same report as
  the one it replaces, unless another bucket moved back. It counts only the first time a tab
  shows the figure. A weekly figure can't show the order within its window, whether it is
  higher or lower.

A report is ignored if a bucket in it moved back (a lower 5-hour figure, an earlier window
or one that is over) with nothing to show that is new and no bucket that moved on. Its other
figures would otherwise pass for fetched now. A bucket missing from a report, or back after
being left out, says nothing about a fetch. If the clock is set back more than 3 seconds,
reports are ignored until it catches up, and count when they are sent again.

Muster keeps the quota each of the 64 tabs heard last holds (numbers, times, session and run
numbers) with the readings in `runtime_state`, and with each reading the session that sent
it. An older version ignores both. A new run, or a tab not heard since an upgrade, starts
without that memory.

For each account and window length, reset times within ten minutes count as one window.
Codex usage can rise within it or start lower in a later window. Claude also allows the confirmed
decrease after a stale interval described above, and Antigravity the ones just described. For all
three, a reading already expired when reported is ignored. Codex and Claude also ignore a report
from an earlier window or a null reset during a running window.
A null reset after expiry can mark an unused Antigravity pool. Codex and Antigravity store
repeats at most once per window every ten minutes. Claude keeps each accepted observation,
including repeats, because its time and reset determine whether the next reading qualifies.
Muster reconciles confirmed readings across the account's folders before selecting the
chart's entry point or thinning unchanged readings to ten-minute intervals. A change in
reset time remains visible even when the percentage stays flat.

Migration v40 discards pre-upgrade Antigravity repeats because
idle tabs could have sent them. It repairs existing series in time order and reconciles
Antigravity's saved quota with the surviving history. The hourly retention pass deletes
readings older than 35 days.
**Login changed** forgets that folder's history with its observations.

**Earlier readings another tool logged.** Muster also reads status-line reading logs kept on this
machine by another tool (`usage_history::TapLogs`): any folder directly under `$XDG_STATE_HOME`
(default `~/.local/state`, folders named `*.bak*` skipped) holding `claude-bar.jsonl` (the
`~/.claude` folder's status line) or `claude-bar-<profile>.jsonl` (another folder's: its last path
segment without leading dots, other bytes than `[A-Za-z0-9._-]` as `_`), one JSON line per change
`{at (Unix s), rate_limits: {five_hour, seven_day: {used_percentage, resets_at}}, account}`, and
optionally `cache/codex-readings.jsonl` rows `[at (Unix s), "5h" | "7d", used, resets_at, plan]`.
Because a folder's login can change, a line goes to the folder whose own log's newest line has the
same `account` (a login id, used only to match lines, never stored or shown); a login no folder
holds now is skipped. These logs cover sessions Muster didn't start too. Muster reads them on the
5-minute sampler and on each `usage_history.get`, from where the last read stopped (`runtime_state`
`usage-import`). Within the last 35 days it keeps advances and ten-minute repeats, dropping
earlier windows and figures below the imported peak for a window.

Claude tap logs lack the API time needed to distinguish a fresh response from an idle redraw.
They can fill in earlier history consistent with the first confirmed reading of a window.
Once live coverage begins, Muster ignores taps for that running window, including higher
figures from sessions still showing the previous plan. Live readings win ties and can displace
conflicting taps already imported. After expiry, taps can cover a new window. When combining
folders, only confirmations accepted for the shared account determine where taps can fill gaps.

Migration v45 moves the confirmations marked by v44 to `claude_confirmations` and seeds
each folder's latest confirmed observations. Older rows of unknown origin remain backfill.
Older backends cannot display the separate table during rollback. Their tap replay leaves
its contents intact, and **Login changed** still clears the folder's confirmations.

The window's pace is the window's average since it started (reset time minus its length), carried
from now to the reset; it is not shown in the first 5% of a window. Nothing here sends a request
anywhere.

### Default

Default is Claude Code's default folder, `~/.claude` (`$HOME/.claude` with `CLAUDE_CONFIG_DIR`
unset), whoever started or reloaded Muster:

- The backend drops `CLAUDE_CONFIG_DIR` from its own environment when it starts, whatever started
  it (`muster`, `muster reload`, the window's restart, a command that autostarts it). It always
  drops `MUSTER_PARENT_SESSION_ID` too. A backend started from inside a Muster tab (`muster reload`
  typed in an agent's session) also drops that tab's own variables (`MUSTER_SESSION_ID`,
  `MUSTER_TOKEN`, `MUSTER_URL`, `MUSTER_CHANNEL_ID`, `MUSTER_HOOK_DB`, `MUSTER_RUN`, `MUSTER_BIN`,
  `MUSTER_PORT_BASE`, `MUSTER`, and `PORT` when it is the tab's port). `CODEX_HOME` and other
  tools' variables stay: Muster never sets them per session. The OpenRouter key keeps its own rule (see OPENROUTER.md). Default launches remove
  `CLAUDE_CONFIG_DIR` as well. Before 27 Nov 2026 Default inherited the variable, so a reload
  typed in a tab on another profile moved every later Default launch to that profile's folder,
  and the next restart from a plain terminal moved them back, losing their conversations.
- **A profile at `~/.claude` is Default.** When an enabled profile points at Claude Code's default
  folder, Default and that profile are one choice: sessions, named agents and workspace defaults
  saved as Default take that profile (at backend start and when the profile is registered or
  enabled), new choices of Default resolve to it, the pickers show only its name, and Usage has
  no separate Default row. A session whose run is live keeps the profile of the folder that run
  really uses (from its launch record). Choosing Default for an agent already on that profile
  moves nothing. Without such a profile, Default stays its own choice, shown as "Default".
- **Every launch records its account.** A Claude session's record names the profile its run
  started with, never Default once that is a profile.
- **A resumed conversation runs where it is saved.** When a Claude launch reopens a conversation
  (`--resume <id>` in its arguments, or a named agent's saved conversation) and that
  conversation is saved only under another enabled profile's folder (or Default's, while no
  profile is Default), the launch runs on that profile, the session and its agent record it, and
  the owner is told once (a notice and a line in the tab's timeline). Saved in its own folder,
  in both, or nowhere: nothing changes (nowhere: Claude Code says "No conversation found" as
  before). A conversation is found by its file name only: Claude Code (checked with 2.1.331)
  keeps it as `<folder>/projects/<project>/<id>.jsonl`, and any project folder counts.

The rest of this document describes the full roadmap, including deferred features.

## Account profiles

Claude Code documents concurrent account logins through separate `CLAUDE_CONFIG_DIR`
directories. Each directory has its own settings, session history, and Claude account login.
The user signs in through the official CLI for each profile. See [Log in with multiple
accounts](https://code.claude.com/docs/en/iam#log-in-with-multiple-accounts).

For example, these are manual setup commands, not commands for Muster to run automatically:

```sh
CLAUDE_CONFIG_DIR="$HOME/.claude-account-a" claude auth login
CLAUDE_CONFIG_DIR="$HOME/.claude-account-b" claude auth login
```

Muster stores a profile's name and configuration directory, then sets `CLAUDE_CONFIG_DIR`
on the child process when starting a session. It does not change the daemon's environment
or switch the machine's global Claude login. Two sessions can therefore use different
accounts at the same time.

A profile whose folder is Claude Code's default, `$HOME/.claude` (compared as canonical paths,
so a symlink or trailing slash still matches), is the exception: its sessions start with
`CLAUDE_CONFIG_DIR` removed, including any value the daemon inherited, so Claude Code uses
`~/.claude` and `~/.claude.json`. Setting it, even to `~/.claude`, makes Claude Code keep a
separate state file at `~/.claude/.claude.json` instead. Sign in to that folder with plain
`claude` (or `env -u CLAUDE_CONFIG_DIR claude`), not `CLAUDE_CONFIG_DIR=~/.claude claude`. HOME is
the session's own (else the daemon user's home); an empty or relative HOME never counts, and
the profile then keeps its explicit `CLAUDE_CONFIG_DIR`. A `CLAUDE_CONFIG_DIR` in the daemon's
own environment does not make its folder "the default" (the backend drops that variable at
start anyway): a profile there gets the same value set.

Preserve the credential boundary in PLAN.md: Muster never reads, copies, stores, refreshes,
or proxies Claude credentials or tokens. Claude Code owns authentication. Profile setup
must detect or explain conflicting API-key and gateway environment settings so an inherited
configuration cannot silently select different billing or an unintended endpoint.

Profiles also separate user settings, plugins, and history. Offer explicit settings setup
where needed; do not copy whole profile directories to share configuration, since they can
contain credentials. Project configuration and Muster's per-session hooks and MCP settings
continue to work through the existing launch path.

## Machine and session model

| Object | Responsibility | Suggested metadata |
| --- | --- | --- |
| Machine | Own processes, files, worktrees, and locally configured profiles | ID, name, connection state, workspace availability |
| Claude profile | Select a login and configuration on one machine | ID, machine ID, label, local config directory, enabled state |
| Account group | Associate profiles known by the user to use the same account | Opaque ID and label; no credentials |
| Session | Own one running Claude conversation | Existing session fields plus machine ID and profile ID |
| Usage observation | Record capacity last reported by Claude Code | Profile ID, session ID, observation time, available windows and reset times |

An account group is optional initially. It becomes useful if the same account is configured
on multiple machines: those profiles share account limits and must not appear as independent
capacity. Associate them explicitly rather than inspecting credential files.
Add this association before capacity recommendations: two profiles on the same machine can
also use the same account. A user-reported login change must invalidate its usage observations
and account-group membership; a directory binding is not proof of account identity.

Persist the selected profile on the session so restarting it does not silently change
accounts. A disabled or missing profile requires a visible selection or setup action. Existing
sessions without a profile run on Claude Code's default folder (see "Default").

Workspace preferences can restrict eligible profiles and machines. An automatic suggestion
must respect these preferences, including tasks that should stay on a particular account.

## Usage observations from Claude Code

Use Claude Code's documented status-line JSON as the first source. It exposes
`rate_limits.five_hour` and `rate_limits.seven_day`, each with `used_percentage` and
`resets_at`. These are subscription usage windows, separate from conversation context usage.
See [Available status-line data](https://code.claude.com/docs/en/statusline#available-data).

A small local reporter receives this JSON and forwards the relevant fields to Muster using
the session's existing authenticated callback mechanism. Attribute reports using the daemon's
session-to-profile mapping, not an account label supplied in the payload. Integrate with an
existing user status-line command without silently replacing its visible output.

Muster displays the available windows, reset times, and when capacity was last observed.
The fields can be independently absent and appear only after the session's first API
response. Re-running a status-line script does not guarantee newly fetched account usage.
Consequently:

- Missing data means unknown, not zero usage or unlimited capacity.
- Old observations remain visibly stale and lose recommendation priority.
- An elapsed reset invalidates the old window; it does not establish fresh zero usage.
- Reports from sessions using the same account are not added together. Use the newest
  applicable observation, preserving each window's timestamp when reports are partial.
  Store callback receipt time separately from evidence of fresh provider data. A cached
  redraw from an idle session must not replace a newer observation or renew its freshness.
  If the source cannot establish freshness, retain that uncertainty instead of labeling it
  as newly fetched data. Attribute callbacks to the specific run as well as its session.
- Percentages express headroom within a plan, not interchangeable token balances across
  plans. Model-specific limits and activity outside Muster can affect availability.

An unused profile may have no current observation. Accept that limitation in the first
version instead of extracting OAuth tokens or making background inference calls to probe it.

Before adding the reporter, prototype composition with existing status-line commands and
settings precedence. Preserve their stdin and visible output, bound reporting time, handle
cancellation, and keep reporter failure from breaking the user's status line. Coalesce
duplicate telemetry and keep it out of agent activity-state detection.

## Choosing where a new task runs

Start with manual selection and a recommendation. The new-session flow shows the chosen
machine and profile, with defaults from the workspace. A capacity comparison might look like
this; these numbers are illustrative:

| Destination | Profile | Five-hour usage | Weekly usage | Last observed |
| --- | --- | --- | --- | --- |
| Desktop | Account A | 92% | 70% | 1 minute ago |
| Backend | Account B | 25% | 40% | 4 minutes ago |

Recommend a destination only after checking that it is online, the workspace and required
environment are available, and the profile is allowed for the task. Explain the suggestion
with the observed limits and freshness. Unknown or stale usage cannot establish that a
profile has more available capacity.

An optional `Auto` selection can later choose among explicitly allowed destinations for a
new task. Define and test the ranking policy before enabling it; consider both usage windows,
freshness, machine readiness, and account preferences. Show the selected destination and
record the reason. Automatic placement must not turn an explicit profile choice into a
fallback pool.

Once started, the session stays pinned to its machine and profile. Restart and resume use
that selection unless the human requests a handoff.

## Handling a limit during a task

When a session reports a usage limit, show the affected profile and the reset time when
available. Keep its work and terminal accessible, and explain whether Claude is still waiting
or the process has exited. Do not kill the process, replay prompts, or replace credentials
merely because a report suggests that a limit was reached.

Offer a human-selected continuation on another eligible profile. Treat it as a new process
and an explicit handoff:

1. Stop or interrupt the original task and confirm it is no longer modifying the worktree.
2. Preserve the working files and collect available task context: the original request,
   progress, changed files, verification results, and remaining work. Do not require another
   model response from the exhausted account to create this context.
3. Launch Claude Code under the selected profile in the same worktree and provide the
   handoff context. Link the old and new sessions and record the account change.

Implement these as durable, retryable states: context prepared, original run stopped and
verified, replacement launch pending, replacement confirmed. An interrupted turn is not
proof that background processes have exited. Reuse the existing process-cleanup checks and
retain an uncertain launch for reconciliation instead of retrying it as a second process.
A failed replacement leaves the files and handoff context available for deliberate retry.

Separate profiles have separate conversation histories. Do not assume `--resume` can move a
conversation between accounts, or copy profile directories to make it work. Full transcript
continuation is a separate compatibility investigation; files plus an explicit handoff are
the initial approach.

Automatic quota rollover is deferred. Documented multiple-account support does not by itself
establish permission for automatic quota pooling, and moving accounts onto separate machines
does not resolve that question. Revisit the current [authentication and credential
rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use)
before expanding this behavior.

## Moving a named agent to another account (plan 2026-11-13; Phase A built 2026-11-13)

Before Phase A, a named agent's profile was fixed when it was created: Fresh start reused it and
Edit agent greyed the picker out. An agent's notes already live outside every profile
(`<data>/agents/<name>/memory/`, checked 2026-11-13: all agents' notes are there, none in a
profile's `projects/*/memory/`). What stays behind is its conversation, which lives in the old
profile's folder and can't be resumed from another. Moving an agent therefore means: same name,
home and notes, a new conversation on the new account, and a handoff note so it picks up where
it left off.

### Phase A: switch account by hand (built 2026-11-13)

What the owner sees:

- **Edit agent:** the account picker becomes active for Claude agents. When the owner picks
  another account, the dialog says: "Moving to Work starts a new conversation. Its memory/ notes
  come along. The current conversation stays on Personal." Below it are two choices, **At its
  next start** (the default) and **Now**. *Now* first checks that the new account, provider and
  working folder can start (if not, nothing is stopped and the move waits), then restarts the
  agent only if it is idle: running, nothing queued or being typed, no unsent draft, nobody typed
  into it in the last 15 seconds. Otherwise the message says why and the switch waits for the
  next start.
- **Save notes first** (checkbox; off by default since 21 Nov 2026, now worded "Wake it first to
  save notes", and offered when the agent is running, idle and its current
  account still has room): before switching, Muster sends one message, "You are moving to
  account Work. Write anything you would need to continue into memory/ now." With Now, Muster
  restarts it on the new account once the reply arrives, or after 10 minutes, if it is idle then
  (a turn still running on the notes prompt is never cut off: it then moves at its next start);
  without Now it still moves at its next start. It is skipped when the old account is at its
  limit. Only the human asks for it (it types a prompt as the human's): the window, or the CLI
  in a terminal outside Muster; it is refused inside any Muster tab and from agents.
- **An agent's row menu in the sidebar / tab menu:** "Switch account…" opens the same choice.
- **CLI:** `muster agent edit NAME --profile PROFILE [--now] [--save-notes]` (until 21 Nov 2026
  notes were asked by default and `--no-save-notes` turned it off; that flag is still accepted).
  Without `--now` a running agent keeps its current account until its next start;
  `muster agent edit NAME --now` alone applies a move already waiting.

How it works:

1. `AgentUpdate` gains `account_profile`. Changing it always sets `reset_on_next_start = true`,
   because a conversation can't follow it to the new account (there is no "keep" option, unlike a
   location change). It also records `handoff_from` (the old profile ID, new column, store
   migration). `set_config` and `update_agent_config` write `account_profile_id`.
2. The agent's own tab keeps its profile on its session record, and `restart_session_at` reuses
   that record, so `run_agent` sets the session's profile to the agent's before restarting it.
3. Same checks as at creation: Claude agents only, the target profile must be enabled and
   present (`check_account_profile`), and picking the current profile again is not a change.
   Moving an agent that takes scheduled or webhook work, or is named in a schedule, changes which
   account pays for unattended runs. Until 21 Nov 2026 that took a click in Muster's window; the
   owner asked for it from the CLI and agents too ("allow you to edit accounts in the future"), so
   it now works from anywhere. A provider change of such an agent still takes the click.
4. Handoff, from Muster's own records only (the old profile folder is never opened): before the
   first start after a switch, Muster writes `<home>/HANDOFF.md`, which it owns and overwrites on
   each switch. It holds the old and new account names and the time, the agent's last 5 requests
   and replies from `agent_messages` (each cut to about 2,000 characters), any message still
   waiting for a reply, and an optional reason typed in the dialog. That run gets
   `--append-system-prompt` "Muster moved you from Personal to Work; your previous conversation
   is not available. Read HANDOFF.md and memory/ before your first task." This costs no extra
   turn. `handoff_from` is cleared once that run has started.
5. The old conversation stays in the old profile untouched. Switching back later starts a new
   conversation again. Resuming the old one would bring back a stale context.

Tests: switching a profile forces a reset and moves the tab's profile; the first start writes
HANDOFF.md and passes the prompt, and the second start does neither; a Codex agent, a disabled
profile are refused (a scheduled agent switched from outside the window was too, until 21 Nov
2026); Save notes waits for the reply and gives up after its timeout. The smoke test (`scripts/account-profiles-smoke.py`)
switches a fake-Claude agent between two synthetic profiles and checks each run's
`CLAUDE_CONFIG_DIR`. `docs/PROTOCOL.md` and `docs/CLI.md` document the new field and flags.

Review after building (owner, 2026-11-13): no Claude reviews; one Codex Terra review, and Astra
only if Terra or the change itself gives a real reason.

As built (2026-11-13), where it adds to the plan above:

- The pending move is the `handoff_from` column (store migration v28), a JSON record
  (`agents::Handoff`: the old profile, the time, the reason), because the old profile can be
  Default (no ID). A second move before any start keeps the first move's old profile, where the
  conversation still is. Choosing "keep the conversation" for a location change can't undo a
  move's reset; a move together with a location change needs no keep-or-reset choice.
- HANDOFF.md quotes the last 5 messages Muster delivered (refused ones left out), each text and
  reply cut to 2,000 bytes, oldest first, marking one still waiting for a reply with how to answer
  it (MCP `reply` with its `msg_id`); up to 10 older unanswered ones follow. Texts sit in fences
  no line of them can close; messages still queued are left out (they reach the new
  conversation themselves). While a move is pending, every start or tab restart begins a new
  conversation, whatever conversation id was saved meanwhile (an old run's hook, an older
  backend's run on the old profile), and a restart onto a profile that can't start changes
  nothing. HANDOFF.md's first line says Muster wrote it; an agent's own HANDOFF.md is renamed
  to `HANDOFF.agent.md` first, never overwritten.
- An agent working in a repository has HANDOFF.md outside its folders, so the note's text goes
  into its appended system prompt with the persona, instead of a file to read. An agent working
  in its home reads the file.
- Save notes first is skipped when the agent isn't running or isn't idle (an errored run is not
  idle; the same test as Now), or the account its run is on is at its limit (a current 5-hour or weekly figure at 100%; unknown,
  stale or reset usage never counts). The wait runs in the backend: a backend reload during it
  drops the pending Now restart, and the move then applies at the next start. A turn stopped on
  a permission prompt keeps the wait going. A refused or failed message switches at once. Now
  checks, under the start lock, that the move is still the newest (`replaced` otherwise). Known
  gaps, noted from the review and not handled: a restart by the owner during the wait moves the
  agent at once (the notes request is abandoned); a second move saved while a start of the first
  is launching gives that run the second move's prompt (its next start then hands off again);
  a run that exits at once still counts as the handoff's start.
- The Now restart and its outcome after Save notes are notices, since the dialog has closed:
  "finished its turn on the request to save notes and moved to Work", or that it can't restart now
  and why (it moves at its next start).
- `agent.update` replies with `switch` (docs/PROTOCOL.md). The CLI also takes `--reason TEXT`.
- Also from a Claude agent's tab menu ("Switch account…"), not only its row in the sidebar.

Changes on 21 Nov 2026 (the owner: "allow you to edit accounts in the future. i hate all these
random rules i didnt ask for blocking us", and "its waking up idle agents to tell them to prepare
being moved, let's make a way to avoid that in the future"):

- A move works from the CLI and an agent's session for every Claude agent, also one that takes
  scheduled or triggered work.
- Save notes first is off by default (window, CLI and `agent.update`): HANDOFF.md and memory/
  carry the agent over, and asking started a turn on every idle agent moved. `--save-notes` (CLI)
  and "Wake it first to save notes" (the dialog, unticked) keep it as an opt-in. A busy agent is
  never asked either way, as before.
- A move without Now waits for the agent's next start, and the window now says so wherever the
  agent shows: "Moves to Work at its next start" in its card in the sidebar, at the top of
  its row and tab menus with **Restart now on Work** (enabled only while it is running, idle and
  has nothing queued, the same check as Now), and as a panel in Edit agent with a **Restart now**
  button. `agent.update` with `now` alone (`muster agent edit NAME --now`) applies the move that
  waits; the CLI says "moved to Work now" or "moves to Work at its next start".
- Review fixes (same day): Now and Restart now restart through a sleep under the start lock (the
  sleep's own claim refuses while a prompt is being typed or waits, a message is on its way or keys
  were just typed), then a start; a run that stopped or fell asleep meanwhile isn't woken. Restart
  now sends the move it showed (`handoff_at`) and a replaced one is refused. Edit agent's picker
  follows the agent's account until changed, so Save never undoes a move made elsewhere. An agent's
  session can't ask for notes (it would type a prompt as the human).

### Phase B: an agent that can use either account

- The account setting becomes **Fixed: Personal** (as today) or **Either: Personal, Work** (an
  ordered list of allowed accounts, first is preferred).
- A restart that resumes a conversation always stays on the account that conversation lives on
  (a new `conversation_profile_id`). Only a **new** conversation picks an account: a fresh
  start, a reset, the owner's context resets (`muster agent start --fresh`), or a wake that
  resets. That choice uses the existing suggestion rule (`src/usage.rs`: current figures only,
  lowest fuller window, never at 90% or more). With no current figures it uses the first
  preference. Then Phase A's handoff runs.
- When the conversation's account is at its limit and a message arrives, Muster shows "Personal
  is at its limit until 3:40. Move to Work?" with a button. It does not move by itself.
- **Gate before any automatic move:** moving a running agent to another account without a click
  is the "automatic quota rollover" this document defers above. Before building it, do a dated
  check of Anthropic's current
  [authentication and credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use)
  and record the answer here. Picking an account at the start of a new conversation from the
  owner's own allowed list is the same as the manual suggestion that already exists.

Also worth a small follow-up: a **setup check** in Settings → Claude profiles that lists the
skills, plugins and MCP servers one profile has and another lacks (names only, from the files
Muster may read), so a moved agent doesn't silently lose a tool.

## Multiple backend machines

Keep one logical Muster coordinator and one client view. Each backend runs a local worker
that owns its PTYs, worktrees, profile paths, and Claude processes. The coordinator routes
session operations and aggregates status and usage observations. The local machine is the
first worker; transport and worker supervision are future implementation work.

Credentials remain on the machine where the user logged in. The coordinator needs profile
identifiers and availability metadata, not credentials. One profile per machine is a valid
initial setup, but the model should also allow multiple profiles on a worker.

Persist machine ownership with each session. A disconnected worker is unavailable, not proof
that its processes stopped. Do not automatically start a replacement that might duplicate
work still running on that worker. Reconnection should reconcile existing sessions.

Starting a new task remotely requires the repository and environment to be present there.
Moving an existing task additionally requires transferring changed and untracked files,
re-establishing dependencies and relevant local state, and ensuring the original process
has stopped. Cross-machine handoff is deferred until these mechanics are implemented.

## Implementation sequence

1. **Local profiles.** Add profile records, manual selection, workspace defaults, and
   per-session `CLAUDE_CONFIG_DIR`. Preserve selection across restarts. Keep the existing
   terminal backend and official login flow.
2. **Usage display.** Add the authenticated status-line reporter, stored observations,
   reset times, and freshness indicators. Show unknown data honestly. *Done 2026-10-26.*
3. **Placement suggestions.** Suggest among eligible local profiles. Add optional selection
   for new tasks only after defining its ranking policy and checking current provider rules.
   *Suggestions done 2026-10-26 (manual choice plus a recommendation); the optional automatic
   selection is not built.*
4. **Local handoff.** Add a human-selected continuation under another profile, using the
   existing worktree and recorded task context. Ensure there is only one active writer.
   *Named agents done 2026-11-13 ("Moving a named agent to another account", Phase A); ordinary
   tasks are not.*
5. **Remote workers.** Add machine ownership, authenticated transport, reconciliation, and
   worker-local profiles. Extend the same placement model to remote machines.
6. **Remote handoff.** Add explicit transfer of working files and task context after remote
   workspace management is reliable.

Likely integration points are `src/model.rs` and `src/store.rs` for profile and observation
records, `src/hub.rs` and `src/adapters/claude.rs` for launch selection and reporting, and
`src/rpc.rs` plus the client protocol for selection and status. These are proposed changes,
not additions to the current API contract.

## Validation criteria

- One daemon can run two Claude sessions using different profile directories without
  changing the daemon environment or the global login. Each CLI reports the intended account.
- Restarting a session preserves its profile, and existing default-login sessions still work.
- Reporter callbacks cannot attribute usage to a different session or profile. Missing,
  stale, partial, and reset observations produce the intended display and ranking behavior.
- Profiles sharing an account are not counted as separate capacity. Workspace restrictions
  and explicit selections take precedence over suggestions.
- A handoff preserves changed files and task context without two agents writing to the same
  worktree. A disconnected remote worker cannot trigger duplicate execution.
- Muster never handles provider credentials. Automated checks use fake processes and sample
  usage payloads. Every Muster CLI call in tests sets temporary `MUSTER_RUNTIME_DIR`,
  `MUSTER_DATA_DIR`, and `MUSTER_PORT`; tests never contact the real daemon.
