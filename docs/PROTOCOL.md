# Muster client protocol (v1)

Local metrics: `hello.metrics_enabled` advertises collection. Client-token callers may use
`metrics.status`, `metrics.export` (`since`: Unix ms, `period`: 60 or 3600 seconds),
`metrics.enable`, `metrics.disable` and `metrics.clear`. Paired devices cannot access these
methods. Desktop `metrics.report` accepts `{build, renderer, samples:[{name,value}]}` with a
16-character hexadecimal UI build, fixed browser-family/metric names and at most 256 finite,
nonnegative numeric observations. It returns `{enabled}`. No arbitrary labels or text fields
are accepted. See [metrics definitions and storage](METRICS.md).

The daemon serves its UI and API on one localhost port (default 7433, else a free port).
Panels use a second `127.0.0.1` listener serving only `GET /proxy` and `GET /preview`, on the next
port (`port` + 1, so 7434 by default), else a free one when that is taken. `MUSTER_PANEL_PORT` picks
it: a port that is busy, or the daemon's own, then stops the start with an error. `muster reload`
checks `MUSTER_PORT` and `MUSTER_PANEL_PORT` first, and leaves the backend running if they can't be used.
Discovery file: `$XDG_RUNTIME_DIR/muster/daemon.json` (fallback `~/.local/state/muster/daemon.json`),
mode 0600: `{"pid": 123, "port": 7433, "panel_port": 7434, "token": "<client token>", "version": "0.1.0"}`.

| Route | Auth | Purpose |
|---|---|---|
| `GET /` and static assets | none | Frontend (embedded `web/dist`). |
| `GET /ws?token=<client token>` | client token | Client protocol below. |
| `GET /ws` | device cookie | The same protocol for a paired phone (see "Remote devices"). |
| `POST /api/device/pair` | pairing code | `{code, name?}` → `{device}` plus the device cookie. |
| `GET /api/device/me` | device cookie | `{device}` or `401`. |
| `POST /api/device/logout` | device cookie | Revokes the calling device, clears the cookie. |
| `GET /m/…` | none | The phone UI (`web/dist/m`), with a strict CSP. `/m` redirects to `/m/`. |
| `POST /hook/<event>` | `Authorization: Bearer <session token>` | Agent hook callbacks (body: JSON payload). |
| `POST /hook/guard_denied` | `Authorization: Bearer <session token>` | What Muster's own guard process in an Antigravity or Codex session refused: `{tool, target?, cwd, said}`, with Claude Code's tool name (`Stop` for the end of a turn) and in `said` what each guard said. At most 64 KiB, and only from those two kinds of session. The folder kept is the session's or its channel's, whatever `cwd` says. Kept in the ledger of blocked work (see [MCP](MCP.md), "Blocked work"). Sent after the agent has its answer, for at most 250 ms; without a backend the refusal still stands and only the report is lost. |
| `POST /hook/guard_passed` | `Authorization: Bearer <session token>` | `{tool}`: the first call of that tool the guards let through after a refusal. Settles it, also when an earlier session of the same named agent was refused. Not sent for Muster's own tools, whose calls the backend sees itself. |
| `POST /quiet/take` | `Authorization: Bearer <session token>` | Body `{"msg": <id> \| null, "permission_mode": <string> \| null}`: the message id of the envelope the prompt starts with (null: a prompt Muster didn't type in, the human's turn), and the `permission_mode` of Claude Code's `UserPromptSubmit` payload, the mode the process runs in now (`plan`, `default`, `acceptEdits`, `auto`, or `bypassPermissions`). An unknown mode or null uses the tab's configured width. The quiet messages waiting for the turn this session's `UserPromptSubmit` hook is starting (docs/MCP.md "Quiet messages"), marked offered: `{context: string \| null, quiet: {agent: number[], session: number[]}, left: number}`. Only that session's own, and only while the token's run is its current one; `context` is null when none wait for this turn or the session isn't Claude. Not reachable through a funnel or proxy. |
| `POST /usage/claude` | `Authorization: Bearer <session token>` | A Claude session's status-line usage report (`muster statusline`): `{rate_limits: {five_hour?, seven_day?: {used_percentage, resets_at}}, api_duration_ms?, context?: {conversation, tokens, context_window_size?}}` (`api_duration_ms`: the run's `cost.total_api_duration_ms`; more than the run's previous report is the evidence that the numbers are newly fetched; a report may carry it alone, as the baseline before the run's first response; `context`: the conversation's id, Claude Code's `session_id`, and its size, `context_window.current_usage`'s input, cache-write and cache-read tokens, kept per named agent with that conversation for the cold-answer rule (only from a report that carries `api_duration_ms`, which orders them), docs/MCP.md "Questions for the human"; other fields are ignored), at most 16 KiB. Attributed by the token to its session and run, and filed under the configuration folder recorded at that run's launch; a run without one is ignored. See "Claude account profiles". |
| `POST /usage/antigravity` | `Authorization: Bearer <session token>` | An Antigravity tab's plan quota, sent by its title callback (`muster hook antigravity state`) along with its current context: `{context?: {tokens, context_window_size, conversation?}, quota?: {<bucket>: {used_percentage, resets_at}}}` for the buckets `gemini-5h`, `gemini-weekly` (the Gemini models' pool), `3p-5h` and `3p-weekly` (the Claude and GPT models' pool, shown as Gemini Opus), from agy's `quota` (`used_percentage` is 100 × (1 − `remaining_fraction`), one decimal; `resets_at` Unix s from `reset_time`, null while no window is running; a bucket whose `reset_time` can't be read is not sent, so the last good reading stays). `conversation` is the id of the conversation the size is for (agy's `conversation_id`, left out before the first turn); a named agent's size counts only while it resumes that conversation, and one without it only for the run that sent it. Its two unsigned integers are checked before either reading is recorded. Other buckets and fields are ignored. The callback skips identical payloads after a successful POST until the run restarts. The token must belong to an Antigravity session. Tabs share one login. The daemon keeps the quota agy fetched last, higher or lower, and the quota each tab holds, in `runtime_state` across restarts. A tab repeating its quota with a new context, or leaving out some of its buckets, does not count as a new fetch. See `antigravity_usage.get`. |
| `POST /mcp` | `Authorization: Bearer <session token>` | MCP Streamable HTTP. Clients accepting SSE can stream tool-call progress, receive a pending legacy tool-list notice on a call, or open a modern `subscriptions/listen` stream. Ordinary tool results use JSON. See [MCP](MCP.md#progress-during-long-waits). |
| `GET /api/health` | none | `{"ok":true,"version":"..."}` |
| `POST /api/trigger/<name>` | `Authorization: Bearer <the trigger's secret>` | Fire a URL trigger (body: up to 16 KiB of data, handed to its agent as quoted untrusted text). This machine only; see "Schedules", Phase 2. |
| `POST /api/rpc` | `Authorization: Bearer <client token>` | Same JSON methods as the WebSocket (body `{id?, method, params}`, reply `{id, result}` / `{id, error}`), except `session.attach`/`session.detach`. Used by the CLI. |
| `GET /api/events` | `Authorization: Bearer <client token>` | The event stream as NDJSON (below). Used by `muster events`. Like `/ws`, a request with a foreign `Origin` gets `403`. |
| `POST /api/launch-code` | `Authorization: Bearer <client token>` | `{"code": "<64 hex>"}`: a single-use launch code, valid 60 s. Used by the CLI to open the UI. |
| `POST /api/exchange` | the launch code | Body `{"code": "..."}` → `200 {"token": "<client token>"}` and the code is consumed. Unknown, used or expired code, or a bad body: `403 {"error": {"message": "invalid or expired launch code"}}`. Also `403` (code not consumed) when the request has no `Origin` or a foreign one, or when the connecting TCP socket isn't owned by the daemon's own uid (looked up in `/proc/net/tcp` / `tcp6`): a code on a browser command line is readable by other local users, who must not be able to redeem it. |

### Event stream (`GET /api/events`)

`200`, `Content-Type: application/x-ndjson`, chunked, never ends while the daemon runs. Each
line is one event exactly as the WebSocket sends it (`{"event": "...", "data": {...}}`), for
`session_upserted`, `session_removed`, `channel_upserted`, `channel_removed`,
`window_upserted`, `window_removed`, `agent_upserted`, `agent_removed` and `agent_message`
only: no event-log entries (`event`), notices,
workspace events, method results or terminal output (nothing needs attaching). The daemon
subscribes before it sends the response headers, so a client that reads the headers and then
calls `hello` misses nothing in between. A reader that falls more than the bus's buffer behind
gets `{"event":"lagged","data":{"missed":N}}` and the stream goes on; call `hello` to re-sync.
The stream ends when the daemon stops. `401` without a valid client token.

### Opening the UI

Terminal clicks in the main native frame can use `window.ipc.postMessage` with JSON
`{open: target, secret}` when `__musterNative.ipc >= 4`. Only the main frame on the UI
origin receives the per-window secret. The native process validates the target and runs
`xdg-open` (macOS `open`) with one argument. On Linux it requests a fresh GTK activation
token on the GTK thread and passes it to a background thread for validation and launch.
The opener receives `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID` when available. The UI
normalizes HTTP(S) targets, including international hostnames, before IPC or RPC. New-window
requests, including those from panel frames, still accept HTTP(S) only. Browser windows
use `window.open` for HTTP(S). Older native windows and browser clicks that need the desktop
use `link.open`. Muster addresses stay in the UI.

With the native window (`gui` feature, the default UI when built with it), `muster` and
`muster open` hand the client token to the window in-process: an initialization script puts it
in `sessionStorage["muster.token"]` (only on the daemon's origin) before the page loads, and the
window loads the plain URL. No token or code ever goes into a URL. Otherwise (or with
`MUSTER_BROWSER` set), `muster` and `muster open` get a launch code from `POST /api/launch-code`
and open `http://127.0.0.1:<port>/#code=<code>` in a browser. The client token itself never goes on the browser's
command line (`/proc/<pid>/cmdline` is readable by every user). The frontend:

1. If `location.hash` has `code=<code>`: `POST /api/exchange` with
   `Content-Type: application/json` and body `{"code": "<code>"}` (same origin). On `200`, store
   `token` from the reply like a `#token=` token. On `403`, the code was already used or has
   expired (60 s): fall back to a token already in `sessionStorage`, else tell the user to run
   `muster` again (or `muster url`). The `code` is removed from the URL only after the daemon
   answered (`200` or `403`); after a network error it stays, so a reload retries.
2. Else if `location.hash` has `token=<client token>` (printed by `muster url`, and still accepted
   for compatibility): use it directly.
3. Else use the token in `sessionStorage` (put there by 1, 2 or the native window).
4. Strip `token=` from the URL (`history.replaceState`) and keep the token in `sessionStorage`,
   so a reload doesn't need the (already consumed) code.

`muster url` prints the `#token=` URL, because the user asked for it explicitly.

The daemon rejects `/ws` upgrades, `POST /api/exchange` and `POST /api/launch-code` whose
`Origin` is present and not `http://127.0.0.1:<port>` or `http://localhost:<port>` (or a
`tauri://`/`wry://` origin); those get `403`.

## WebSocket framing

Text frames carry JSON. Binary frames carry terminal bytes.

### JSON: requests / responses / events

```jsonc
// client -> daemon
{"id": 7, "method": "session.spawn", "params": {...}}
// daemon -> client
{"id": 7, "result": {...}}
{"id": 7, "error": {"message": "..."}}
// daemon -> client, unsolicited (see ServerEvent in src/hub.rs)
{"event": "session_upserted", "data": {...SessionInfo}}
```

### Binary frames

`[u8 type][u32 session_id, big endian][payload...]`

| type | direction | meaning |
|---|---|---|
| `0x01` | daemon → client | Live output bytes. |
| `0x02` | client → daemon | Keyboard input bytes (from xterm `onData`, UTF-8). Queued to the terminal in order without waiting for it. If any input for a run is lost, refused or dropped, that run's input is paused: later frames for it are discarded (never delivered after the gap) and the session gets `input_interrupted: true` until `session.continue_input`. |
| `0x03` | daemon → client | Replay: scrollback bytes. Client must `reset()` the terminal, then write. Always precedes live `0x01` frames for that attach. Exception: a replay announced by `attach_info` with `kind: "delta"` is appended without a reset ("Remote devices", "Replay kinds"). |

Terminal queries: the daemon is the **only** responder for DA1 (`CSI c` → `CSI ? 1 ; 2 c`),
DA2 (`CSI > c` → `CSI > 0 ; 276 ; 0 c`), DSR status (`CSI 5 n` → `CSI 0 n`) and cursor position
requests (`CSI 6 n` → `CSI <row> ; <col> R`, `CSI ? 6 n` → `CSI ? <row> ; <col> R`) that programs
print, whether or not clients are attached. Clients must not answer these (the web UI registers
xterm.js parser handlers that swallow them), so a program gets exactly one answer however many
clients watch, and input frames are always written to the PTY as they are (keys such as
Shift+F3, `ESC [ 1 ; 2 R`, are never mistaken for replies). Queries only a client can answer
(colors via OSC 4/10/11/12, DECRQM, DECRQSS) are answered live by the client, but not while it
parses replayed scrollback (the web UI brackets each replay with private in-band OSC markers).

Replay: the ring buffer holds the last 2 MiB of output, so the sequences that turned on terminal
modes may have scrolled out of it. Every replay therefore starts with the current input modes
(application cursor/keypad, bracketed paste, mouse reporting and encoding, from the daemon's
terminal emulator) and, if the replayed bytes begin inside the alternate screen, a switch to it
(`CSI ? 1049 h`). When the ring still holds everything, later bytes set the same modes again,
which is harmless. Replays of an exited session from an earlier daemon run (served from
output.log) get the same prefix, computed from the log (off the async workers, and cached per
session while the log is unchanged). output.log holds the ring's bytes exactly; readers skip a
partial first line once it has wrapped.

## Methods

All ids are numbers. Types (`Workspace`, `Channel`, `SessionInfo`, `Event`) are in `src/model.rs`.

| Method | Params | Result |
|---|---|---|
| `hello` | `{}` | `{version, workspaces[], channels[], sessions[], agent_sessions[], agent_names, panels[], panel_origin, notes[] (summaries, see "Notes"), ended_sessions, blocked_open_count, windows[], account_profiles[], account_usage, home, default_shell, login_shell, updates, prefs, channel_folders, capabilities, pid, build, openrouter: {key_present}}` (`agent_sessions`: the ids of named agents' sessions, and `agent_names`: `{"<session id>": "<agent name>"}` for the same sessions, which `session.remove` hides instead of stopping, so a paired phone, which has no `agent.list`, can say so before closing one; `updates`, `prefs`: see "Updates and window preferences"; `build`: the running backend build's content id, the first 12 hex digits of its SHA-256 as `updates.backend` names a waiting one, so a restart can tell which build answers; `ended_sessions`: how many closed tabs `session.ended_list` has (absent from older backends and from paired devices' hello); `blocked_open_count`: how much blocked work is open, absent in the same cases (see "Blocked work"); `pid`: the backend's own, so a CLI that can't see its process (a sandboxed command in its own PID namespace) can still tell that the discovery file names this backend; `openrouter`: see "OpenRouter", never the key itself) |
| `workspace.add` | `{path, name?}` | `Workspace` (path may start with `~`). Idempotent: an existing, non-removed workspace with the same canonical path is returned as is. |
| `workspace.remove` | `{id}` | `{}` (archives its channels, kills their sessions, keeps worktrees) |
| `channel.create` | `CreateChannel` (src/hub.rs): `{workspace_id, name? , worktree? = false, base?, agent?, prompt?, extra_args?: string[], permissions?: Permissions, window_id?, cols? = 120, rows? = 32, from_session?, account_profile?}` | `Channel` (plus sessions arrive via `session_upserted`). No `name` (or blank) = auto-named (see Windows, tabs and naming). `extra_args` (alias `args`) go to the first agent's CLI after the permission flags, as `session.spawn`'s `extra_args` do, and are kept for that session's restarts; they need `agent` (else an error). `window_id` must name an existing window (else an error); without it, see "Where new channels go". `cols`/`rows` size the first agent's terminal. `from_session` (`muster new` passes `$MUSTER_SESSION_ID`): the first session starts with that session's provenance one hop on (docs/MCP.md "Agents"), and a Claude agent is refused while it is on a non-human chain. `permissions` uses [Muster's channel permission defaults](#channel-permissions) when omitted. The first session is shown in the channel's window. |
| `channel.rename` | `{id, name}` | `Channel` (sets `auto_named: false`; renames a muster-owned worktree branch without upstream to `muster/<slug>`) |
| `channel.archive` | `{id, remove_worktree: bool}` | `{}` (kills sessions; emits `channel_removed`). With `remove_worktree`, refused (error, nothing closed) while a running or starting session in another channel has its cwd inside this worktree (it was moved out, see `session.move`); if one moves out while the close runs, the worktree is kept and a notice says why. From that re-check until the delete finishes, the directory is reserved: starting or restarting a session whose cwd is inside it fails. |
| `channel.close_if_empty` | `{id, failed_launch? = false}` | `{closed: bool}`. Archives the channel (keeping any worktree) only if it has no sessions, checked and marked in one step. Set `failed_launch` only when cleaning up a channel created for a failed first launch. This also keeps the channel open if it has panels, notes or a saved channel layout. |
| `channel.set_permissions` | `{id, permissions: {codex_sandbox, claude_mode, antigravity_mode?}}` (first two required) | `Channel` (emits `channel_upserted`). Human only: the MCP server has no way to call it. Applies to sessions started or restarted afterwards; running sessions keep the permissions they started with. |
| `channel.set_layout` | `{id, layout}` | `{}` (opaque JSON; no event echo to avoid fights) |
| `channel.mark_read` | `{id, at?}` | `{}` (`last_read_at` = max(current, `at` or now); `at` is capped at now) |
| `channel.reorder` | `{ids: []}` | `{}` |
| `channel.set_folders` | `{folders: [{id, name, collapsed?, members: []}], revision?}` | `{folders, revision}`: the sidebar's channel folders, shared by every window (see "Channel folders") |
| `channel.post` | `{id, text}` | `Event` (a `note`) |
| `channel.timeline` | `{id, before?, limit?}` | `Event[]` (oldest first) |
| `channel.diff` | `{id}` | `{diff: string}` |
| `session.spawn` | `SpawnSession` (src/hub.rs): `{channel_id, kind, name?, cwd?, prompt?, extra_args?, cols?, rows?, parent_id?, window_id?, from_session?, account_profile?}` | `SessionInfo`. `from_session` (as for `channel.create`): the new session starts with that session's provenance; a Claude session from a non-human chain is refused. `window_id` must name an existing window (else an error); without it, see "Groups layout (v2)". |
| `session.attach` | `{id, replay_bytes?, replay?}` | `{}` then a `0x03` replay frame, then live `0x01` frames. `replay_bytes` (at least 4096) replays only the last that many bytes of output, from a line start; the replays that follow a restart or a lagging client use the same limit. `replay` (`"full"`, `"screen"` or `{since}`, for phones) adds an `attach_info` message before every replay frame and can make the replay a `delta`: see "Remote devices", "Replay kinds". |
| `ping` | `{}` | `{}`. A liveness check (the phone calls it every 25 s while visible). |
| `session.detach` | `{id}` | `{}` |
| `link.resolve` | `{id, paths: string[]}` | Local client only, no `from_session`. Up to 64 paths for session `id`. Returns an array in input order, each entry `{resolved, is_dir, refusal?}` or `null` for a miss. A `refusal` string explains why a target may be copied but cannot be opened directly. Only regular files and directories qualify. Relative paths try live cwd, starting cwd, channel cwd, then the enclosing Git root. Accepts absolute paths, `~/` and local `file://` URIs (empty host, localhost or local hostname, optional `cci:N://` wrapper). The UI removes line suffixes from plain paths. URI queries and fragments are removed before percent decoding. |
| `link.open` | `{target}` | `{}` after spawning the desktop opener. Requires the owner's claimed UI WebSocket and the window checks used for approvals. Accepts existing absolute paths, local file URIs, HTTP(S) without user info, one simple `mailto:` address, and `://file/` absolute paths for `vscode`, `vscode-insiders`, `cursor`, `windsurf` and `zed`. Editors may name a new file. Both IPC and RPC reject control and bidi characters and recheck targets at launch, including Unix execute bits on regular files and launcher or bundle extensions on files and directories. |
| `session.resize` | `{id, cols, rows}` | `{}` (last resizer wins). Sets `SessionInfo.size_owner` to `"local"` (client token) or `"device:<id>"`; a change of owner alone also emits `session_upserted`. `size_owner` is runtime only (null after a daemon restart). |
| `session.kill` | `{id}` | `{}` |
| `session.restart` | `{id, expect?}` | `SessionInfo` (new process, same id and name, saved CLI and working location for named agents, replay cleared). `expect: {pid, handoff_at?, kind?, reset_on_next_start?, idle?, since?}`: what the window showed (the run's `pid`, the named agent's waiting move's `handoff.at` or null for none, its saved CLI and fresh conversation flag, `idle: true` when no turn would be lost, and the run's `state_since`, so a turn that ended and another that began is a change); refused with "it changed since this was shown: look again" when any differs, checked under the start lock for a named agent's tab, and again after its folder is prepared, right before its conversation is reset. The window's tab and terminal menus send it (also for an idle run, which asks before applying a pending CLI switch) and ask again on that refusal. |
| `session.remove` | `{id}` | `{}` (kills if alive, deletes; emits `session_removed`; keeps a short record of it for `session.ended_list`). Removing a channel's last session leaves the empty channel available (see "Groups layout (v2)"). A named agent's session is never removed this way: it is hidden instead, as `session.hide`, and the reply is `{hidden: true, session: SessionInfo}` (so no client can stop an agent by closing its tab, whatever it knows about agents); `agent.remove` removes it. |
| `session.ended_list` | `{limit? = 500}` (1 to 1000) | `EndedSession[]` (src/model.rs), newest first (`ended_at`, then id): the closed tabs behind the UI's "Archived sessions" (docs/UI.md). Each: `{id, channel_id, channel_name, channel_archived, kind, name, title, cwd, account_profile_id, agent, conversation, model, effort, exit_code, created_at, ended_at}`. Written in the same transaction as the removal (`session.remove`, `channel.archive`), from what the session was then (names, titles, channel names, models and efforts cut to 300 characters, folders to 4096); `agent.remove` deletes every row of that agent (by name, any case), the tab it closes included; `channel_name` is the channel's name now (its name at close when the channel row is gone, which also counts as `channel_archived`); `conversation` is the CLI's own id (Claude's session id, Codex's thread) when the closing run's hooks named one (a hook record from an earlier run of the tab never counts), else a named agent's resume id; `kind`, `model` and `effort` are those of the tab's last start that worked: a later restart that failed, or a switch to another CLI that never started, changes none of them (after such a switch `account_profile_id` is that start's too), and a start whose answer was lost counts once it is confirmed; `model` and `effort` are what that start passed to the CLI, as the CLI reads it (`--model`, `--effort`; Codex's `-m`, else `-c model=`, and `-c model_reasoning_effort=`, whose values are TOML strings or plain text), so an Antigravity slug that names a level is all `model`; the last of a repeated flag or `-c` key counts, except that Codex refuses to start with more than one `-m`/`--model`, so `model` is then null; when no start ever worked, they come from the tab's arguments, and a named agent's own settings fill in what those leave out if none was tried; null for a shell, for the CLI's own default and for tabs closed before Muster kept them (a switch inside the CLI, like `/model`, isn't seen); `exit_code` null means the run was still going when the tab closed. Never the session's output. The newest 1000 are kept. A failed start's session isn't listed. No device scope. |
| `session.close` | `{id, from_session}` | `muster close` inside a session. From a shell tab the human opened (`kind: shell`, no `parent_id`): `session.remove`'s close and reply, or `{closed: id}`. From any other session: the MCP `close_session` tool as that session (docs/MCP.md), with its guards and audit; its reply or refusal. No device scope. |
| `session.hide` | `{id}` | `SessionInfo`. Closes a named agent's tab without stopping it: the session keeps its process, scrollback and channel and gets `hidden: true`, `window_id: null` (see "Groups layout (v2)", hidden agent tabs). Hiding a hidden one is a no-op; a session that isn't a named agent's is refused (`session N is not a named agent's`), so ordinary tabs close only with `session.remove`. `session.set_window` shows it again. No device scope. |
| `session.rename` | `{id, name}` | `SessionInfo` |
| `session.move` | `{id, channel_id, from_channel_id?, close_empty_source? = false, move_panels? = false}` | `SessionInfo`. Moves the session (live or exited) to another channel: emits `session_upserted` with the new `channel_id` and re-derives both channels' auto names (`channel_upserted` on change). Moving into the session's own channel is a no-op; an unknown or archived channel, or a session whose process is being started or restarted right now (the start reads its channel), is an error; a session merely reporting the `starting` state (its process already launched) can move. With `from_channel_id`, the move is refused unless the session is still in that channel, so a client acting on a stale view can't move a session another client already moved. The process is not touched: it keeps its cwd, the permission flags it started with and its environment, so `MUSTER_CHANNEL_ID`, `PORT` and `MUSTER_PORT_BASE` still name the old channel until it restarts. **A restart applies the new channel's permission profile**, which may be more or less permissive than the one it ran with. MCP calls and hooks resolve the caller's channel from the session's current info (its token), never from the environment. The UI uses it to move tabs between channels (docs/UI.md); the emptied channel stays open until explicitly archived. With `move_panels: true`, the session and its owned panels change channel in one database transaction and emit `panel_upserted` events, preserving panel IDs and delivery state. Named agent sessions refuse this bundled move; the destination's open-panel limit is enforced. Refused while the source channel is being closed (archived), so a session can't slip out of an archive in progress. With `close_empty_source`, the source channel is then closed if this move emptied it (as `channel.close_if_empty`): desktop channel moves leave this false. The process keeps the port block it started with; that block stays reserved (not handed to a new channel) while the process runs. |
| `session.set_window` | `{id, window_id, from_window_id?}` | `SessionInfo`. Shows the session (tab) in another window, or a hidden agent tab again; see "Groups layout (v2)". |
| `session.send` | `{id, text, mode?: "queue"\|"interrupt", from_session?}` | `{delivered, queued}`. `from_session` (`muster send` passes `$MUSTER_SESSION_ID`): an agent session's send runs MCP `send_message` as that session (guards, provenance; the reply then also has `sent_at_ms`); a shell session's carries that shell's provenance (docs/MCP.md "Agents"). For shells the text is preceded by Ctrl-E Ctrl-U, which clears the input line (bash, zsh and fish in emacs mode; bash and zsh keep the cleared text in the kill ring, Ctrl-Y). A half-typed command is discarded rather than prepended to the delivered one. |
| `session.approve` | `{id, decision: "approve"\|"approve_always"\|"deny", state_seq?, state_since?}` | `{}`. With `state_seq` and/or `state_since` (from the `SessionInfo` the caller rendered), refused with an error starting `stale:` when they no longer match. `state_seq` changes on every state or detail change and whenever a prompt is answered with it, so an approval never answers a prompt the caller didn't see, and a delayed duplicate never answers the next one. The `approval` event records `from` (`"human"` or `"device:<id>"`). |
| `session.interrupt` | `{id}` | `{}` |
| `session.queue` | `{id}` | `{queued: string[], uncertain: string\|null, stage: "selected"\|"typing"\|"submitting"\|null, paused: boolean, waiting: string\|null}`. Waiting prompts survive backend replacement. A crash during typing/submission pauses delivery for human review; uncertain input is never automatically replayed. A delivery paused after it was typed and before Enter (stage `typing`) says which prompt it was (`message 3872`, never its text) and that it may still sit in the input box: clear it or send it, then resume; `typing` is recorded only from the paste of that prompt until Enter (clearing an earlier leftover leaves it `selected`, and the cleanup after two Enters leaves it `submitting`). Antigravity: when its turn goes on between typing and Enter (an idle while a background task runs ends by itself when the task does; only agy's `esc to cancel` footer below the box counts, never text in the box), Enter is not pressed and nothing is paused: Muster deletes the text it typed (Ctrl-U per line; only while the box shows exactly that text and no key reached the terminal since) and queues the prompt again. Each take-back counts as an attempt: at the third the text stays and the delivery stops for review. The same holds for Muster's own leftover before the next prompt (after a backend restart such text counts as a draft). Muster checks again after its clearing keys went out: if a key of the human's reached the terminal meanwhile (it may have been deleted with Muster's text), a take-back stops for review and a leftover clear types nothing, and the human is told. The box is read at any terminal width and while agy works; a prompt still in a narrow, wrapped box is not taken for delivered. `waiting`: why the queued prompts are not typed now, in plain words (a delivery to review, unsent text in the input box, a dialog, a subagent's view on screen, typing paused after lost input, the agent still working, ...), null when nothing waits or the next is about to be typed. An idle session whose prompts have waited over 2 minutes gets one notice with that reason when only the human can end the wait; otherwise its queue is tried again. A delivery that takes over 2 minutes is stopped and settled like a failed one. Terminal focus and mouse reports (`ESC [ I`, `ESC [ O`) don't count as the human typing, so Claude's dim suggestion in an idle box is never taken for a draft after a focus change. **Held queues**: every 10 s the backend looks at each session with prompts waiting (src/held.rs). When the oldest has not moved and, for 15 minutes, something other than the agent's own turn was in the way (any `waiting` reason but "it is typed once the agent is idle (now working)" or "… (its screen shows it working)", or none), or the agent has worked for 60 minutes without a pause with it still waiting (a stuck turn), `SessionInfo.queue_held` is set: `{since, reason, senders: string[], prompts}` (`since`: Unix ms the oldest prompt has waited at the head; `reason`: `waiting`'s words, or that the turn may be stuck; `senders`: from the `[muster msg <id> from <sender> …]` header of each prompt recorded as message `<id>`, each once, "you" for the human's own, at most 6, never any message text; `prompts` leaves out Muster's own startup step). Becoming held emits one `notice` (warn) and one desktop notification per hold (a wait until the agent works again, a stuck turn until it stops working); the field is cleared (absent) once the queue moves. Runtime only: a backend restart starts the count again. |
| `session.clear_queue` | `{id}` | `{}`. Discards waiting and paused delivery records. Does not undo input already sent, or cancel delivery currently in progress. |
| `session.continue_input` | `{id}` | `{}`. After an input interruption (`SessionInfo.input_interrupted`), accepts typing into the session again and lets waiting prompts be delivered. Nothing that may have been lost is resent. |
| `session.resume_queue` | `{id}` | `{}`. Forgets the paused (uncertain) delivery record and resumes the prompts waiting behind it. The uncertain prompt is not resent. Error when no delivery is paused. |
| `session.screen` | `{id}` | `{lines: string[]}` current visible screen as text (inbox previews) |
| `fs.complete` | `{prefix}` | `{entries: string[]}` directory completions for the "add workspace" path box |
| `channel.move` | `{id, window_id, index?}` | `Channel` (moves the task and all its sessions to another window, at `index` among the window's `channel_ids` or the end; emits `channel_upserted`, `session_upserted` for each session that changed window, and `window_upserted` for both windows, or `window_removed` for a window left unheld without tabs or tasks) |
| `window.claim` | `{id?, page?, force? = false}` | `Window`. WebSocket only. Declares which window this connection shows. `page`: the page's own id, random per page load (up to 128 characters). With `id`: that window (created if missing, so a stale id still works). Without: the lowest-id window with sessions, open panels or non-archived channels and no connection holding it, else a new window. A connection holds at most one window; claiming again releases the previous one. `page` counts only on a connection with the UI's `Origin`. A window a page holds (its claim counted a `page`) is taken over only by a claim with the same `page` (the same page reconnecting before its old connection closed); any other claim for it (another page, or no `page`) is answered as if it named no `id`, so an old window that reconnects after a restart, or a copied browser tab, gets a window of its own instead of taking it from the page showing it. `force: true` with an `id` takes the window from that page: for a click that names the window, never for a reconnect. It counts only with a `page` that counts, so a script can't put a page out of its window. The connection that held it, and no other, gets `window_taken`. A backend that heeds `force` says `capabilities.window_takeover: true` in `hello`. A window held without a `page` (a script, an older UI) goes to the next claim. Also adopts orphaned channels and sessions (below). |
| `window.create` | `{name?}` | `Window` (a new window, not held; used by `muster open` to put a tab in it before the UI claims it). New windows get the lowest free id (1, 2, 3...). |
| `window.set_layout` | `{id, layout}` | `{}`. Stores the window's split layout (opaque JSON; `null` clears it). No event echo (like `channel.set_layout`). Unknown window: error. Over a WebSocket, refused while another connection holds the window: a page that was put out of it can have sent its layout just before. |
| `window.focused` | `{id}` | `{}` (records `last_focused_at`; clients call it on window focus) |
| `window.rename` | `{id, name}` | `Window` |
| `window.reorder_tabs` | `{id, channel_ids: []}` | `Window` (ids not in the window are ignored; tabs left out keep their relative order after the listed ones) |
| `window.show` | `{id}` | `{shown: "raised" \| "open" \| "launching" \| "launched"}`. Puts window `id` on screen. When a connection holds it: raises it (`"raised"`, or `"open"` when no WM helper could), never a second client. Otherwise the daemon launches `<muster binary> open --window <id>` detached (a native window can't open another one itself); Whether a client holds it and whether a launch is already on its way are decided under one lock, so concurrent calls can't both launch; repeated calls within 15 s, before a client claims the window, return `"launching"`. A launcher that exits non-zero within 3 s is an error (the UI then falls back); a later failure drops the launch record (so the next call retries) and sends a `notice`. |
| `window.raise` | `{id}` | `{raised: bool}`. Asks the window manager to focus the OS window titled `muster · <name>`: `hyprctl dispatch focuswindow title:^(...)$` when `HYPRLAND_INSTANCE_SIGNATURE` is set, `swaymsg '[title="^...$"] focus'` when `SWAYSOCK` is set, else `wmctrl -F -a <title>` or `xdotool search --name ^...$ windowactivate` on X11 (`DISPLAY`). `false` when no helper worked or no connection holds the window; clients then pull the tab instead. |
| `session.wait` | `{id, until?: string[], timeout_ms? = 600000, after_ms?}` | `{session: SessionInfo, matched: bool, timed_out: bool}`. Returns as soon as the state is in `until` (default `["idle","needs_approval","asking_question","error","stuck","exited"]`). `until` may also contain `needs_human` (any `needs_human()` state) and `done` (= `idle`); unknown names are an error. Returns immediately when already matching. If the session exits while waiting for other states: `matched: false, timed_out: false`. Max timeout 1 h. `after_ms` (unix ms, e.g. taken just before a `session.send`) applies MCP `wait_for_state`'s staleness rules (docs/MCP.md): a state entered before it doesn't count, and an `idle` from before it only counts once no state change showed up for 15 s. |
| `session.input` | `{id, data, keys? = false, from_session?}` | `{}` raw bytes (UTF-8 string, escapes already applied) written to the PTY, like a keyboard `0x02` frame. Without `from_session` (and from a shell with no provenance) it counts as the human's input for provenance; from an agent session (`muster keys` passes `$MUSTER_SESSION_ID`) it doesn't, and is refused for Claude or any Lead agent on a non-human chain (including `lead`). For keys to a Lead the connection must belong to the named sender’s process tree. Local calls without a sender require owner proof. With `keys: true`, unmodified cursor keys (`CSI A`–`D`, `CSI H`, `CSI F`) are sent as `SS3` while the terminal is in application cursor mode, as a keyboard would. Refused while the session's input is interrupted (see `0x02`). |
| `agent.create` | `{name, kind? = "claude", provider? = "subscription", model?, effort?, persona?, accepts?: ("human"\|"schedule"\|"webhook")[], permissions?: Permissions, autostart? = false, sleep_after_min?}` | `Agent` (below). Names: 1-40 letters, digits, `-`, `_`, unique case-insensitively. Creates `<data>/agents/<lowercase name>/` (0700) with `memory/` and `CLAUDE.md` / `AGENTS.md` from the persona; a symbolic link at any of those paths is refused and the persona file is opened with `O_NOFOLLOW`. `model`/`effort` must be one plain word (no leading `-`) and go through the agent-argument allowlist. Default `accepts`: `["human"]` for claude and antigravity, all three for codex. `permissions` (see Channel permissions): the profile its tab gets (default: the defaults). `provider: "openrouter"` runs it on OpenRouter (see "OpenRouter"): available for Claude and Codex with a backend key, and Codex requires a `model`. Emits `agent_upserted`. |
| `agent.update` | `{name, kind?, provider?, model?, effort?, persona?, accepts?, autostart?, permissions?, sleep_after_min?, overwrite_hand_edits?, account_profile?, now?, save_notes?, handoff_reason?, self_handoff?, tools_up_front?, lead?, merge_pr?, spawn_workspaces?, from_session?}` | `Agent`, plus `switch` after a move to another account (see "Moving a named agent to another account" under Claude profiles), and `kind_switch` after a kind switch (`{from, to, now, running, kept_aside, outcome: next_start\|restarted\|busy\|replaced\|failed, why?, error?}`; see "Switching an agent's kind" below). `sleep_after_min`: sleep after this many idle minutes, 5 to 10080; `0` turns sleeping off (see "Sleep and wake"). `self_handoff`: let a Claude or Antigravity agent start itself fresh from a handoff file (see "Self handoff"); `true` only from the human: a click in Muster's window, or `/api/rpc` with the client token, no `from_session` (`muster agent edit --self-handoff` passes `$MUSTER_SESSION_ID`), on a connection whose program descends from no session's process and runs in no session's own control group (`rpc::owner_terminal`; the check `schedule.approve` makes of a window, which now also looks at control groups); refused for Codex agents. `false` works from anywhere. `tools_up_front`: a Claude or Antigravity agent's sessions get Muster's seven message tools in the prompt from the start instead of looking each one up, and an Antigravity lead's also the tools that run its workers (docs/MCP.md "Message tools up front"); from its next start. `true` only from the human, as for `self_handoff` (`muster agent edit --tools-up-front` passes `$MUSTER_SESSION_ID`), and refused for Codex agents; `false` works from anywhere. `lead` (off by default) makes a Claude, Codex or Antigravity agent a lead agent, whose messages and spawns in a turn a reminder or schedule started go as origin `lead`, taken like the human's (docs/MCP.md "Lead agents"); at once. `true` only from the human, as for `self_handoff` (`muster agent edit --lead` passes `$MUSTER_SESSION_ID`). If the resulting `accepts` includes `schedule` or `webhook`, turning it on requires a click in Muster's window. `false` works from anywhere. `merge_pr` separately grants direct GitHub merges without a click on active human-origin turns. It requires `lead` and the same owner and window checks to enable. It defaults to false for new and existing agents. Disabling the role or switching to an unsupported kind clears the grant. Persona rewrites compare the recorded `## Persona` text and preserve unrecognised headings or extra instructions. Muster regenerates its own Memory, Links, Messages, Schedules, Starting fresh, Lead agent and Merge plumbing PRs sections from the current template. A hand edit produces a short diff. `overwrite_hand_edits: true` preserves the old file as `<file>.before-edit-<ms>` before rewriting it. Revocation alone preserves a hand-edited file. The optional `persona_note` reports the saved copy or skipped rewrite. `spawn_workspaces`: the whole list of workspace ids, besides its own, the agent may start sessions in (docs/MCP.md "Starting sessions in another workspace"); adding an id only from a click in Muster's window (the CLI is refused, even from the owner's terminal), and it must exist; the same list or a shorter one works from anywhere; at once. `kind`: switch among `claude`, `antigravity` and `codex`, only from the human, as for `self_handoff` (`muster agent edit --kind` passes `$MUSTER_SESSION_ID`); see "Switching an agent's kind". Absent fields stay; an empty `model`/`effort` clears it; unknown fields are refused, and `name` can't change. A new persona rewrites the persona file (memory/ untouched); a new profile is also set on the agent's tab. Provider, model, effort and permissions apply from its next start. Switching to `openrouter` needs the key (editing an agent already there doesn't); a Codex agent there keeps needing a model. From outside Muster's window, widening its unattended work is refused ("Held" under Schedules). Emits `agent_upserted`. |
| `agent.templates` | `{}` | `Template[]` (below): Blank, Orchestrator, Researcher, Reviewer, PR reviewer, Background worker, for the New agent dialog. |
| `agent.models` | `{}` | `{claude: KindModels, codex: KindModels, antigravity: KindModels}` (below): the models and effort levels the agent dialog offers per CLI. A curated list in `src/agents.rs` (`model_catalog`), not read from the CLIs; any other one-word value is still accepted by `agent.create` / `agent.update`. |
| `openrouter.models` | `{}` | `{key_present, models: OpenRouterModel[], fetched_at, stale, error}`: OpenRouter's models a coding agent can use, for the agent dialog (see "OpenRouter"). No device scope. |
| `agent.messages` | `{agent?, before?, limit? = 50 (max 200)}` | `{messages: AgentMessage[], more: bool}`, newest first: messages to `agent` (else every agent) with id below `before`. |
| `agent.memory.list` | `{name}` | `{dir, files: [{path, size, modified}]}`: files under the agent's `memory/` (at most 500; links skipped), `/`-separated relative paths. |
| `agent.memory.read` | `{name, path}` | `{path, text, size}`. `path` is relative to `memory/`, used exactly as given (never trimmed: `notes.md ` is its own file): no absolute path, no `..`, `.` or empty parts. Every component is opened from the one before it (`openat` with `O_NOFOLLOW`, from the home folder's fd), so a link anywhere, also one swapped in during the call, is refused. At most 256 KB, UTF-8 only. |
| `agent.memory.write` | `{name, path, text}` | `{path, size}`. Same path rules and walk. Saving a file that exists keeps its name; a new file (and its new folders) must have parts without control characters, Unicode default-ignorable code points or spaces before or after them. Creates missing folders (`mkdirat`); refuses a link at the path; writes a temporary file of its own (random name, `O_EXCL`) and renames it into place (`renameat`). At most 256 KB. |
| `agent.memory.add` | `{name, file_name, text}` | `{path, size, renamed}`. Adds a new file at the top of `memory/` (the UI's Add files… and drop) and never replaces anything: a taken name (file, folder or link) gets `-2` … `-99` before its extension (`notes.md` → `notes-2.md`; `renamed` says so). `file_name` is one plain name, exactly as given (refused, never trimmed, when it starts or ends with a space): at most 200 bytes, no `/` or `\`, not starting with `.` (no `.`, `..` or hidden files), no control characters and no Unicode default-ignorable code points (soft hyphen, combining grapheme joiner, zero-width, bidi marks, embeddings, overrides, isolates, variation selectors, fillers, BOM, tags). `text`: at most 256 KB, no NUL characters (binary); valid UTF-8 by being a JSON string (a lone surrogate escape fails to parse). Written to a temporary file (`O_EXCL`, 0600) in `memory/` (opened as for a read) and linked into place with `linkat`, which fails on any existing entry, so nothing is overwritten or written through. |
| `agent.memory.delete` | `{name, path}` | `{path}`. Removes one regular file under `memory/` (same path rules and walk as a read); a folder or a link is refused. |
| `agent.context` | `{names?: string[]}` | Read-only array of context and activity rows. An empty list selects all named agents. Fields and timestamp sources are documented under `muster agent context` in docs/CLI.md. |
| `agent.list` | `{}` | `Agent[]`; an agent with prompts waiting also has `queued` (how many) and `queue_waits` (why, as `session.queue`'s `waiting`). |
| `agent.remove` | `{name}` | `{removed: Agent}`. Removes its session and withdraws its open questions (`agent <name> was removed`); the home dir stays. Emits `agent_removed` and `question_upserted` for any withdrawn cards. |
| `agent.start` | `{name, fresh? = false, window_id?}` | `{agent: Agent, session: SessionInfo, started, woke, new_conversation, provider_pending, queued_prompts}` (`woke`: the agent was asleep and this start woke it; `new_conversation`: this start launched a new conversation (`fresh`, a pending account move, or no saved conversation to resume), so no old one is re-read; `queued_prompts`: prompts waiting to be typed into it now; `provider_pending`: the running process keeps the provider it started with, not the agent's saved one; see "OpenRouter"). The live session, else its exited one restarted with fresh agent args (`--resume <id>` for Claude, `--conversation <id>` for Antigravity), else a new session (cwd = home dir) in the agent's own channel (created once, named after the agent, in the "agents" workspace `<data>/agents`, and stored as the agent's `channel_id`; never an existing channel found by name). `fresh` forgets the conversation id and restarts the process (also a live one) without `--resume`; the human's prompts that waited to be typed into a live one (messages, question answers) are kept and typed into the new conversation once it is ready, after its own first prompt, also across a failed launch or a backend restart (a prompt being typed at that moment isn't resent; panel events go back to their panels; messages from other agents or schedules go back to their senders as refused, since the restart may change the agent's permissions, and one sent while the old run is stopping is refused: "the agent is being started fresh; send it again once it runs"). A run started later without them (a retried start after a failed launch) takes them on its first queue check. `window_id` (must exist): where a new tab goes (an agent's sidebar row passes its window). A hidden agent tab stays hidden (also when it is restarted): the client shows it with `session.set_window`. Starts are serialized. Emits `agent_upserted`. |
| `agent.sleep` | `{name}` | `Agent`. Puts an idle agent to sleep now (see "Sleep and wake"): refused, with the reason, while it isn't running, is working, waiting for approval or a question, in a turn, has prompts waiting (the refusal says why they wait, as `session.queue`'s `waiting`) or a message on its way, has text in its input box, or before its conversation id is known. Already asleep: returns it unchanged. Client token only. Emits `agent_upserted`. |
| `agent.ask` | `{agent, text, timeout_ms? = 600000 (1000..1800000), from_session?}` | The MCP `ask_agent` result (docs/MCP.md). `from_session` (`muster ask` passes `$MUSTER_SESSION_ID`): an agent session's ask runs MCP `ask_agent` as that session (its provenance, permission check, rate limit, audit); a shell session's carries that shell's provenance; without it the caller is the human (`human`, hop 0). No parameter sets the origin: schedule runs go through the same daemon-internal path with origin `schedule` (see "Schedules"). Refused (error) by the origin rule, hop limit or daily cap; a refused message is recorded with the reason (`agent_message`). |
| `session.output` | `{id, lines? = 200}` | `{lines: string[]}` the last `lines` lines of scrollback plus screen as plain text (ANSI stripped), oldest first, without trailing blank lines. Max 10000. Exited sessions are read from output.log. |

```ts
type Origin = "human" | "lead" /* scheduled work a lead agent passed on (docs/MCP.md "Lead agents"); never in accepts_origins */ | "schedule" | "webhook" | `addon:${string}`;
type Agent = { id: number; name: string; kind: "claude" | "codex" | "antigravity"; provider: "subscription" | "openrouter";
             model: string | null; effort: string | null;
             persona: string; permissions: Permissions /* its tab's, when muster creates it */;
             accepts_origins: Origin[]; autostart: boolean; home_dir: string; session_id: number | null;
             channel_id: number | null /* its own tab */; state: AgentState | null /* its session's */; detail: string | null;
             resumable: boolean; created_at: number;
             sleep_after_min: number | null /* sleeps after this many idle minutes; null: never */;
             asleep: boolean; asleep_at: number | null /* unix ms */;
             self_handoff: boolean /* may start itself fresh ("Self handoff") */;
             self_handoff_at: number | null /* unix ms: when it last did (the rate limit) */;
             self_handoff_kinds: ("claude" | "antigravity")[] /* the kinds this backend lets do it. If absent: Claude only */;
             tools_up_front: boolean /* message tools in the prompt from the start; Claude and Antigravity (docs/MCP.md) */,
             tools_up_front_kinds: ("claude" | "antigravity")[] /* the kinds tools_up_front works with. If absent, Claude alone. */,
             can_lead: boolean /* this backend supports lead for this kind. If absent, Codex cannot lead. */,
             switch_kinds: ("claude" | "antigravity" | "codex")[] /* all three for every named agent */,
             lead: boolean /* sends scheduled work as origin lead (docs/MCP.md "Lead agents") */,
             merge_pr: boolean /* separate owner grant for direct merges on active human-origin turns */,
             spawn_workspaces: number[] /* workspaces besides its own it may start sessions in (docs/MCP.md) */ };
type AgentMessage = { id: number; from: string /* agent name, "session:<id>", "human" */; from_session: number | null;
             to: string /* recipient name, "#<id>" once removed */; to_agent: number; to_session: number | null;
             origin: Origin; hop: number; reply_to: number | null; created_at: number;
             text: string | null /* null: sent before text was kept */; reply: string | null; replied_at: number | null;
             final_delivery: null | "pending" | "returned" | {agent: {msg: number}} | {session: {quiet_id: number}} | {log: {reason: string}};
             refused: string | null /* why the policy refused it: never delivered */;
             cold_idle_ms: number | null;
             answer: LateAnswer | null /* the agent's later `reply`, docs/MCP.md "Late replies" */;
             quiet: boolean /* sent with wake=false: waits for a later turn of the agent that can take it (docs/MCP.md "Quiet messages") */;
             shown_at: number | null /* unix ms: a turn's start showed it (quiet only; also sets delivery) */;
             expired_at: number | null /* unix ms: never shown within 7 days (quiet only) */ };
type LateAnswer = { text: string; at: number; from_session: number; origin: Origin; hop: number /* question hop + 1 */;
             origins?: Origin[] /* every non-human origin it is rooted in: the question's chain and the replier's work */;
             status: "pending" | "delivering" | "returned" | "delivered" | "shown" | "refused" | "undelivered";
             note?: string /* how it went, in words */; msg?: number /* the message that carried it to an agent */;
             session?: number /* the session it was typed into (or, quiet, waits for) */;
             quiet?: boolean /* sent with wake=false or delivered past the hop limit as an end-of-chain note */;
             terminal?: boolean /* an end-of-chain note: it was past the hop limit when it was given */;
             wake_lost?: boolean /* a terminal one that was sent to wake the asker */;
             quiet_state?: QuietState /* sent quietly and kept for the asker (status "delivered"): where the
                                         carrying message stands now, whatever page of the log holds it */ };
type QuietState = { state: "waiting" | "shown" | "expired" | "dropped";
             at?: number /* unix ms: "shown" (when a turn showed it); "expired" for an agent's carrier */;
             reason?: string /* "dropped" only: why it was never shown, e.g. the session ended before its next turn */;
             msg?: number /* the carrying agent message (a named agent asked) */; to?: string /* that agent's name */;
             session?: number /* the session it waits for (a plain session asked; no agent message) */ };
type Template = { id: string; label: string; about: string; name: string; kind: "claude" | "codex" | "antigravity";
             model: string | null; effort: string | null; persona: string; permissions: Permissions;
             accepts: Origin[]; autostart: boolean };
type KindModels = { models: { id: string /* passed to --model / -m */; note: string | null;
             efforts: string[] | null /* this model's levels where they differ; null: the CLI's */ }[];
             efforts: string[] /* passed to --effort / -c model_reasoning_effort= */ };
// Antigravity lists base model names (`claude-opus-5-5`, `gemini-4-neon`), each with its own
// levels (`[]` for an Orchestrator, which takes none), and no CLI-wide list: agy gets
// `--model claude-opus-5-5 --effort high` and resolves it to its `claude-opus-5-5-high` slug.
type OpenRouterModel = { id: string /* --model / -m, e.g. "anthropic/claude-sonnet-5.5" */; name: string;
             vendor: string /* the id's prefix, for grouping */; context_length: number | null;
             prompt_per_m: number | null; completion_per_m: number | null /* USD per million tokens */;
             created: number | null /* unix s */; alias_of: string | null /* for "~vendor/…-latest" aliases */ };
```

### Switching an agent's kind

The human owner can switch a named agent among Claude, Antigravity and Codex through
Edit agent > Runs on or `muster agent edit <name> --kind claude|antigravity|codex [--model M] [--now]`.
The RPC server derives `by_owner` from a window click or a verified terminal outside every
Muster session, with no `from_session`. A switch onto or off a Claude subscription requires
a window click if the resulting agent accepts Schedule or Webhook, or if any schedule names it
(including a “Then…” step). This covers changes to billing, expiry and quiet hours even when
both CLIs use `provider: "subscription"`. Changing a Claude agent's provider retains the same guard.

- The agent keeps its id, name, tab, home with memory/, accepted origins and lead flag.
  Schedules, reminders and triggers still target the same agent id. On restart into a different
  CLI, eligible queued human prompts carry over on the same session id. Muster returns non-human
  prompts to their senders because the CLI or permissions may have changed.
- At the first Antigravity or Codex start, Muster rechecks messages waiting for a Claude turn
  (`wake=false`) and sends eligible ones as ordinary prompts. Messages wait if a temporary cap
  applies, the destination has wider permissions or the agent no longer accepts their origin.
  Claude Auto and legacy width 3 never grant Codex network access. When automated Antigravity
  messaging is off, Muster refuses the handover to Antigravity. Final-message carriers and
  end-of-chain notes always stay quiet.
- Until its next start, a message to it is checked against both kinds' modes (the saved kind and
  the kind its tab still runs), and a schedule keeps a Claude subscription's rules while its
  Claude run lasts. The switch applies at a restart even when its old Claude profile is disabled,
  and `muster agent edit <name> --kind <saved-kind> --now` retries a pending switch if idle.
- The next start begins a fresh conversation. The switch clears the agent's resume ID and
  pending account move. When the stopped tab changes CLI, it drops the previous launch arguments
  and Codex thread. Model and effort use the new CLI's defaults and the provider resets to
  `subscription` unless supplied in the edit. Codex on OpenRouter requires a model. Leaving
  Claude clears the account profile. Self handoff and tools up front stay on a switch between
  Claude and Antigravity; a switch to Codex clears both. Choose the destination Claude account and
  grant options the old CLI doesn't have in a separate edit.
- The agent and its tab each map their own source permissions. For an archived tab or changed
  location requiring a new tab, delivery checks use the saved agent permissions for that new tab.
  The edit can override individual fields after mapping. Claude and Antigravity keep Plan,
  Accept edits and Auto between them.
  Claude's Default becomes Antigravity Auto. Bypass and Full access are equivalent.

| Source | Claude | Antigravity | Codex |
| --- | --- | --- | --- |
| Plan or Read only | Plan | Plan | Read only |
| Claude Default | Unchanged | Auto | Read only |
| Accept edits or Auto | Same mode | Same mode | Workspace write without network |
| Either Codex workspace mode | Accept edits | Accept edits | Unchanged |
| Bypass or Full access | Bypass | Full access | Full access |

- Persona: the old kind's file (`CLAUDE.md` or `AGENTS.md`) is moved aside to
  `<file>.before-<old kind>` (`.<ms>` added when that name is taken). Muster regenerates the header and sections from the record even when Codex and Antigravity share `AGENTS.md`.
  A hand edit or an existing destination with its own text requires `overwrite_hand_edits`;
  each such file is kept as `<file>.before-edit-<ms>`. The reply lists the backup names, and neither CLI reads a stale copy (agy 1.5.13 reads `AGENTS.md`
  and `GEMINI.md`, not `CLAUDE.md`; Claude Code reads `AGENTS.md` when a folder has no
  `CLAUDE.md`, or beside it when set to).
- A running agent keeps its current CLI until its next start (`kind_switch.outcome` is
  `next_start`). With `now`, a running, idle agent is stopped the way a move applied now stops it
  and started in the new CLI (`restarted`); a busy one switches at its next start (`busy`, with
  `why` when Muster can say). At that start its tab's session becomes the new kind's
  (`agents::follow_kind`). If a competing edit changes the destination during the stop, the
  outcome is `replaced`. Manual and idle sleep preserve the switch for the next wake.

Agent events (also on `GET /api/events`; never sent to paired devices):
`{"event":"agent_upserted","data":Agent}` when an agent is created or its record changes (edit,
start, its tab, its conversation id), `{"event":"agent_removed","data":{"id","name"}}`, and
`{"event":"agent_message","data":AgentMessage}` when a message is recorded, refused, gets its
reply, or gets or delivers a late reply (the same id again). An agent's state changes arrive as its session's `session_upserted`.
A named agent's session always restarts (`session.restart`, the UI's Restart, `agent.start`)
with arguments rebuilt from the agent's record: model, effort, and `--resume` only with its
current conversation id.

### Self handoff

A named Claude or Antigravity agent the human promoted (`self_handoff: true`, off by default) may ask for its own
fresh start from a handoff file it wrote: MCP `start_fresh` (docs/MCP.md "Self handoff"), or
`muster start-fresh FILE` in its session, which calls that tool with the session's own token.
`start_fresh` is refused unless the `/mcp` request comes from the caller session's own
processes (one that descends from its process or runs in its own control group): a session's
token, readable in its files by other programs of the same user, can't reset it from elsewhere.
The handoff file's path must have no control characters. Muster waits until the turn that asked
has ended (idle, nothing queued, no draft in its input box, for 2 s), queues `/clear` and the
prompt together, the prompt held at the head of the queue so nothing queued meanwhile goes
before it, types `/clear`
into the agent's tab (the CLI's own new conversation: the process and its background tasks
keep running), waits up to 5 minutes for the CLI to say the new conversation started (else both are
taken back), then lets go of the prompt that names the file and says the agent asked for it, when, and on what work
(`[muster self-handoff origin=<o> hop=0] …`). Both prompts start a new chain at hop 0 and keep the asking turn's origin. Each request, refusal, cancellation, failure and finished handoff is a `system` event in the
agent's tab (`data.self_handoff.stage`: `requested`, `refused`, `cancelled`, `failed`, `done`); a
finished or failed one is also a `notice`. Rate limit: one per agent per 30 minutes, counted from
when `/clear` is queued (`MIN_GAP_MS` in `src/self_handoff.rs`; `self_handoff_at` on the record). One that is
taken back before the CLI took `/clear` doesn't count: `self_handoff_at` goes back to what it was. A `/clear` that
may have worked counts.
Codex agents: not supported yet.

- **Every Enter is checked.** Before Enter on either prompt, and again before each repeat of it
  (Muster presses Enter again when the text still sits in the box after 3 s), the injector checks that the agent
  still has the right (for `/clear`), that the held prompt still waits behind it, and that
  `antigravity-messaging` is still on. When one of these is gone, it takes the text back out of the
  box and the handoff is cancelled. The same checks guard every other automated prompt's repeated Enter.
- **Nothing goes before the handoff prompt** once `/clear` was entered, also after the prompt is released and
  until it is submitted: a prompt sent with `interrupt` still ends the running turn, and is typed after it.
- **Backend restarts.** A request whose turn hasn't ended yet is only in the backend's memory: a restart
  forgets it. From the moment `/clear` is queued, the queue keeps a record: the run, the time and,
  once `/clear` is entered, the conversation it was entered in. The next backend goes on from it. `/clear` not
  entered: both are dropped, and the handoff is cancelled and not counted. `/clear` entered: the prompt
  stays held until the CLI confirms the new conversation as below (what it said while no backend ran
  counts), for the rest of the 5 minutes and at least 30 s. Without that it is taken back and the human gets a notice.
  A held prompt with no record (queued by an older backend) is taken back with a notice too.

How the CLI says the new conversation started:

- Claude: its `SessionStart` hook with `source: "clear"`.
- Antigravity: its state callback names a conversation id other than the one it was in right before
  Enter on `/clear` (every callback that came before that Enter is read first, so an earlier change
  of conversation never counts). agy opens a new id on every `/clear` (agy 1.6.4: about 0.3 s after Enter, also
  from an unused conversation). The screen is never used. If Muster doesn't know the id agy is in
  when the agent comes to rest, the request is cancelled before anything is typed.

Antigravity also needs the `antigravity-messaging` setting on, since Muster types both prompts. Off,
`start_fresh` is refused with how to turn it on; turned off while a request waits, the request is
cancelled and doesn't count toward the rate limit unless the CLI took `/clear`.

### Sleep and wake

An asleep agent's CLI process was stopped while it sat idle; its record, tab, scrollback and
conversation stay (`src/sleep.rs`). Its session is `exited` with detail `asleep`, and its record
says `asleep: true` with `asleep_at`; both are saved, so it stays asleep across a backend reload
and a full restart (recovery keeps the `asleep` detail, and autostart leaves it asleep). A
per-agent setting, off by default: `sleep_after_min` (5 to 10080) puts it to sleep once it has
been idle that long, measured from the latest of: when it came to rest, its last model request
(`last_turn_at`), and the human's last keystroke in its tab (never within 2 minutes of one). The
check runs every 30 s. `agent.sleep` (`muster agent sleep`, Sleep in its row menu) does it
now. Never while it is working, starting, waiting for approval or a question, shows an error or
looks stuck, has running sub-agents, has background work running (`SessionInfo.background`: a
sub-agent or command started with `run_in_background`, or moved to the background while it ran
(a command past its timeout, Ctrl+B: its tool result has a `backgroundTaskId`), that hasn't
reported back). A conversation clear or compaction can leave this work running. Muster checks
the launch transcript, subsequent conversations in the same run and the owning sub-agent's
transcripts for completion, failure or a confirmed stop. It opens these files beneath the
launch profile’s `projects` directory. A completion notice needs Claude’s task-notification
metadata. After further sub-agent activity, its completion must also have a creation time
later than that activity. Typed prompts and ordinary queue entries can quote the same notice.
A main Claude `Stop` hook that lists a task in `background_tasks` counts as activity. An
omitted task stays counted because the snapshot may predate a concurrent launch. Older
saved records use the current transcript's `derived-from` clear history to find earlier
conversations and their sub-agents. The same check applies to a profile move or kind switch
with `--now`. Sleep also waits while the agent has prompts queued or being typed, has a
message on its way (`agents::deliver`, the human's `session.send` from before the start lock until the prompt
is queued, and a panel batch until it is queued; a batch is never queued for an agent asleep or
being put to sleep, its events wait for its wake), is waking, is in a turn (an agent message was
typed in since it last came to rest), has text in its input box, or lacks the conversation id
it would need to resume. The check and the stop run under the agent start lock, which
every wake, `session.send` to an agent's session, `session.restart` of one and autostart take
too. The last check and the switch to asleep are one step against raw input (keys admitted
since the check, or still on their way to the terminal host, refuse it: a write counts as on its
way until the host has answered it, not only until it is queued; from then on the human's keys
are held), and
the stop is fenced to the run that was checked (a restart's new run is never stopped). The sleep
waits for the process to exit before releasing the lock; if it doesn't exit, the agent is awake
and keys held meanwhile go to it. Keys from an agent or a shell (`session.input` with
`from_session`) to an asleep or waking agent are refused: a message wakes it, keys don't.

The saved record keeps an older backend from undoing a sleep: while asleep, the `agents.autostart`
column reads 0 (the setting is kept in `asleep_autostart`, migration v24), so a backend from
before sleep never starts it at its own start. `asleep_generation` is the run the sleep was
stopping: a backend that starts while that very run still runs (a reload cut the stop off)
finishes the stop; another run means it was woken meanwhile, so it is awake.

What wakes it, through `agent.start` (so two messages arriving together wake it once, and each
keeps its one durable path through the prompt queue): `agent.ask` / MCP `ask_agent` (its result
has `woke: true` and a `woke_note`), a schedule run (after every schedule guard rail and the
delivery checks: a skipped or refused run never wakes it), the human's `session.send`
(`muster send`), `agent.start` (Start / Wake in the panel), `session.restart`, a real action in
one of its panels (not a notice: a panel closing never wakes it; see docs/AGENT_PANELS.md), and
the human typing into its tab: keys from a client or phone (`FRAME_INPUT`, `session.input`
without `from_session`) for an asleep agent's session are held by the daemon (at most 64 KB) and
typed once into the resumed run when it is ready and no prompt is being typed (given up after 10
minutes, with a notice). Typing held for it is the human's input (the turn it starts is the
human's, whatever woke the agent). Over 64 KB none of it is kept, with a notice (a paste cut
short is worse than none). While the resumed CLI shows a question or an approval of its own (a
startup dialog), keys go straight to it. A backend that stops while typing is held says in the
tab's timeline how much was lost (the size only, never the text). The terminal's own reports
(focus, mouse, cursor position, OSC answers), cursor and function keys never wake it and are
dropped; bracketed-paste markers are kept. Nothing else wakes it: `hello`, `agent.list`,
`session.output`, list and read tools, `wait_for_state`, showing its tab. A paired phone with
`interact` scope sends a message to an asleep agent like any other (`session.send`), which wakes
it; its key buttons stay off until it is awake.

A wake that fails (its account profile is disabled, the CLI can't start, or the woken CLI stops
before it is ready) leaves it asleep, not stopped: its record has `wake_error` (why) until it
wakes or sleeps again, the asleep bar says so, keys held for it are dropped (with a notice), and
a message sent with wake on, Wake, or typing into its tab tries again at once (a panel click at most once a
minute). A launch whose answer from the terminal host was lost is not a failure (the CLI may be
running): the agent stays awake, keys stay held, and the wake goes on until recovery adopts the
launch (it is ready: the keys are typed) or retires it (a failed wake, as above).

The wake re-reads the whole conversation; once its prompt cache has likely expired
(`cache_cold_at`, which an exited session keeps), uncached at full cost. A wake into a new
conversation (`agent.start` with `fresh`, a pending account move, or no saved conversation to
resume) re-reads none of the old one. The tab's asleep bar says so before a wake, a wake is logged on the agent's
timeline (`system` event with `woke: {agent, asleep_ms, cold_idle_ms, cause, new_conversation}`;
its text names the cost only for a wake into the same conversation), and a message Muster types into the woken agent gets the
cold-start mark (`cold_idle_ms`) as any message to a cold agent does. A sleep is logged too
(`asleep: {agent, idle_ms, manual}`).
Agent writes (`agent.create`, `agent.update`, `agent.remove`, `agent.memory.write`,
`agent.memory.add`, `agent.memory.delete`) need the client token; no `agent.*` method has a
device scope.

Exited sessions keep their scrollback (persisted under `$XDG_DATA_HOME/muster/sessions/<id>/output.log`)
so they can be attached (replay only) and restarted after a daemon restart. The file is
append-only: every 3 s new output is appended (no fsync). It is rewritten from the in-memory
ring (last 2 MiB) when it grows past 4 MiB, when more output arrived than the ring holds, and
for a new process; it is fsynced when the process exits and on daemon shutdown. Replays read
from it return at most the last 2 MiB.

Session processes: `session.kill`, `session.remove`, `session.restart` and daemon shutdown
signal the whole session (the process muster started is a session leader), also after that
process exited, so background jobs it left behind (`sleep 1000 &` then `exit`) are killed:
SIGHUP, then SIGKILL after 3 s. Once the process muster started has been reaped, its pid (the
session id) could be reused, so from then on only processes of that session that carry the run's
markers (`MUSTER_RUN` and `MUSTER_SESSION_ID` in their environment), or that hold this PTY's
slave open while the daemon still has its master, are signalled. `session.restart` waits until
the old process and its leftovers are gone (SIGKILL after the grace period) before starting the
new process, so e.g. a dev server can't keep the port. The process session id and the run's
markers are stored; `session.remove` keeps them (in a pending-reap record) until the kill is
confirmed. At the next daemon start, leftovers of earlier runs are killed (only processes in
that session whose environment carries every marker), and the start waits until they are gone
(up to about 4 s); records of processes that survive are kept for the next start.

## Agent panels

These methods require the desktop client token; device clients cannot call them and receive
neither panel records nor panel events. The proxy listener has no daemon routes or credentials.

| Method | Params | Result |
|---|---|---|
| `panel.open/update/close/list/wait/fetch_event` | `{from_session, arguments}` | Corresponding MCP tool result (`fetch_event` is `panel_event`); same task scope and guards |
| `panel.resource` | `{id}` | `{panel, html, data}` |
| `panel.navigate` | `{id, url}` | `{url, changed}`; the user's address for a `web_preview` panel: completed (`3000`, `localhost:3000`) and checked like `panel_update`, stored as a data update, and queued to the agent as a `navigated` event `{url, previous}`; the same address returns `changed: false` and stores nothing. Refusals are worded for the user |
| `panel.preview_check` | `{id}` | A `web_preview` panel's dev server, checked by the backend at its stored URL only: `{reachable, answered?, status?, refused?, leaves_to?}` (below) |
| `panel.event` | `{panel_id, kind, payload}` | `{}`; 16 KiB payload limit, 30 events/minute/panel |
| `panel.context` | `{panel_id, context}` | `{}`; latest context, 16 KiB limit |
| `panel.dismiss` | `{id}` | `{}`; close with a human `closed` event |
| `panel.move` | `{id, window_id}` | `{}` |
| `panel.tool` | `{panel_id, name: "get_diff", arguments: {max_bytes?}}` | MCP tool result for the panel's task |

WebSocket pushes: `panel_upserted` carries a full panel, `panel_removed` carries `{id}`.
`hello.panels` contains open panels and `panel_origin` is `http://127.0.0.1:<panel_port>`.
Records contain `id`, `channel_id`, `session_id` (opener), `window_id`, `title`, `app`, `csp`,
`revision`, `data_revision` (the revision of the last update that carried data), `html_revision`, timestamps, `closed`, latest `context`, and `dropped_events`.
Schema v14 stores records in `panels` and queued events in `panel_events`; v15 adds `parked`
(events a prompt showed as a placeholder, kept for `panel_event`). Immutable revision files
under `<data>/panels/<id>/` are written, mode 0600, under temporary names outside the panel
lock and renamed into place as the row commits. A closed panel's files are deleted; the
startup sweep removes files no record names and closed panels with nothing left to deliver.

Events admitted to an idle prompt move, in the same transaction, from `panel_events` into that
prompt's entry in the `prompt-queues` runtime record (as an optional `panel` field, with the
existing human-origin `Chain` source, so a backend without panels still loads the queue). They
return to `panel_events` with their ids if the entry is dropped before typing starts.

The UI embeds `/proxy?csp=<JSON>` on the separate origin, with sandbox permissions
`allow-scripts allow-same-origin`. The proxy creates an opaque `srcdoc` app with only
`allow-scripts`, validating exact parent origin and frame source in both directions. Its HTTP
CSP and the app's prepended meta CSP block connections, forms, objects and nested app frames.
Asset sources extend only script/style/image/font/media directives. `connectDomains` are
stored for future per-panel approval and grant no access. No token enters either frame.

A `web_preview` panel skips the proxy: the UI draws its bar and embeds
`/preview?url=<url>` on the panel origin, sandboxed with `allow-scripts allow-same-origin
allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox allow-downloads` (no top
navigation). The listener checks the URL again (loopback http(s), not the UI's or its own port)
and answers a page with no script whose iframe loads the URL with the same sandbox, under the
CSP `default-src 'none'; style-src 'unsafe-inline'; frame-src <the URL's origin>; ...;
frame-ancestors <UI origins>`, so the dev page may navigate and redirect only within its own
origin. IPv6 literals are refused, since a CSP source cannot name an IPv6 host.
`panel.preview_check` connects to the stored URL (localhost tries 127.0.0.1, then ::1);
for http it sends one `GET` and reads the response head: `refused` names an `X-Frame-Options`
or `frame-ancestors` that would block the panel's frame, `leaves_to` a redirect to another
origin; `answered: false` means no head within 3 s; https is only connected to
(`answered: null`). Muster's own HTML pages send `X-Frame-Options: DENY` and
`frame-ancestors 'none'`, so they cannot be framed by a preview or any site.

The bridge speaks MCP Apps 2026-01-26 JSON-RPC: sandbox-ready/resource-ready handshake,
initialize/initialized, tool-input/result, host-context-changed, size-changed, open-link,
message, update-model-context, request-display-mode, resource-teardown and ping. Each data
revision sends fresh tool-input/result in the existing frame; changed HTML creates a frame.
Fullscreen zooms the group; pip keeps the current mode. Unknown methods/tools are refused.
Events use `ui/message` with user text; `_meta.muster.kind` optionally names a custom action.
The host checks transient user activation synchronously, plus a visible, focused panel frame,
before accepting a message or opening an HTTP(S) link. Context updates alone do not inject.
Native IPC also requires a random per-window secret injected only into the main UI frame.

## Notes

Plain-text notes the human and every agent share (`src/notes.rs`). The daemon holds each note's
text; `rev` counts changes to the text (a rename or a move doesn't change it). Desktop client
token only: devices have no `note.*` methods and get neither `hello.notes` nor note events.

```ts
type Note = { id: number; title: string; body: string; rev: number; version: number /* raised by every change */;
              created_at: number; updated_at: number;
              updated_by: { kind: "human" | "agent"; name?: string; session_id?: number };
              window_id: number | null /* its tab's window; null: closed */; beside: number | null;
              channel_id: number | null /* channel home, including while closed */;
              triggers: boolean /* "Allow triggers": note triggers may fire on it (default false) */ };
type NoteSummary = Omit<Note, "body"> & { open: boolean; bytes: number; lines: number; preview: string /* first non-blank line, ≤120 chars */ };
```

`hello.notes` and `note.list` carry `NoteSummary[]`, never text, so they stay small however many
notes there are (the summary is worked out by SQLite; only the first 240 characters of a text
leave the database). A client fetches a note's text with `note.get` when it shows it, and gets
every later change with its text from `note_upserted`. `version` orders records whatever changed
(text, title or window): a client keeps the record with the higher `version`.

| Method | Params | Result |
|---|---|---|
| `note.list` | `{}` | `NoteSummary[]` |
| `note.search` | `{query}` | `{id, line}[]`: at most 20 notes whose text holds `query` (2–200 bytes, ASCII case-insensitive), newest first, with the line holding it (shortened around the match). Jump and the notes list use it. |
| `note.get` | `{id}` | `Note` |
| `note.create` | `{title?, body? = "", window_id?, from_session?, channel_id?}` | `Note` (rev 1). No title: `Note <id>`. With `window_id` its tab opens there. Channel defaults to the creating session's channel, if any. |
| `note.write` | `{id, body, base_rev, title?, from_session?}` | `Note`. Replaces the text. Refused unless `base_rev` is the current `rev`: `note N changed since revision B: it is at revision R (last edited by …)`. The same text again changes nothing. |
| `note.append` | `{id, text, from_session?}` | `Note`. Adds `text` at the end, after a newline unless the note is empty or already ends with one. Needs no revision. |
| `note.rename` | `{id, name}` | `Note` |
| `note.open` | `{id, window_id?, beside?, from_session?}` | `Note`. Shows its tab in `window_id` (moving it from another window). Without `window_id`: in `from_session`'s window, beside that session. |
| `note.set_channel` | `{id, channel_id, version?}` | `Note`. Moves its channel home without changing text revision, window or trigger permission. Refused for missing/archived channels or a stale `version`. |
| `note.close` | `{id}` | `Note` with `window_id: null`. The note stays. |
| `note.delete` | `{id, from_session?}` | `{}`. Refused when `from_session` is an agent's session (a guard against an agent's mistake, not a security boundary). |
| `note.set_triggers` | `{id, on, from_session?}` | `Note`. "Allow triggers" (see "Schedules", Phase 2): the only way `triggers` changes. Refused from an agent's session or a shell an agent drives; no MCP tool. `on: true` only from a click in Muster's window (see "Schedules", Phase 3, "Held"); `off` from anywhere. |

`from_session` (the CLI passes `$MUSTER_SESSION_ID`) says who wrote: a shell tab, or no
`from_session`, is the human. An agent's session (Claude, Codex or Antigravity) makes `updated_by` that agent
(a named agent's name, else `Claude (task name)` / `Codex (task name)`), and its `note.create`,
`note.write` and `note.append` run as its MCP `note_write` / `note_append`: the same rate limit
(shared with posts and panel updates) and the same audit event. Text is plain: CRLF and CR become
LF, NUL, ESC and other control characters except tab and newline are dropped. Limits: 1 MiB of
UTF-8 per note, titles 1–200 bytes on one line, 1000 notes. `POST /api/rpc` and `POST /mcp` take
bodies up to 8 MiB, so a full note fits even when every character arrives JSON-escaped.

Every change emits `note_upserted` with the full note (text included); `note.delete` emits
`note_removed {id}`. Notes never keep a window alive and `window.claim` doesn't adopt them: when a
window is deleted (no tabs left when its client closed, or at startup) its notes close in the same
transaction (`window_id` and `beside` cleared, with `note_upserted`), so a later window that gets
the same id doesn't inherit them; startup also clears any id that names no window. Store
migration v17 adds the `notes` table. In saved layouts a note's tab is `-(2^40 + id)`, below
every panel tab.

**Concurrent edits.** Writes are optimistic: every full write names the revision it was made
from, so nothing overwrites text its writer hasn't seen. The UI keeps the text on screen and the
revision it is based on, and saves typing 0.5 s after it stops. When a newer revision arrives (an
agent's append or write) while typing is unsaved, or a save is refused because one arrived first,
the UI merges its typing onto the new text (`web/src/note_merge.ts`): each side's change is one
span (common prefix and suffix cut off, never between the halves of a surrogate pair); spans that
don't overlap are both applied (the human's first at the same point), and overlapping ones keep
the human's version followed by the other one between two marker lines (`──── <who> changed this
part at the same time; their version: ────` … `──── end of their version ────`). Then it saves
again from the new revision. An update that is exactly the UI's own last write (its echo, after
the write's answer was lost) is taken as its own, not merged. No typed text is lost on either side.

**Unsaved typing survives the page.** Until the daemon has acknowledged it, a note's unsaved
typing is also kept in the browser's localStorage under `muster.noteDraft.<window id>.<note id>`
(`{base, baseRev, text, at}`), written 0.3 s after typing and at once when the page goes away.
The next page of the same window (a reload, the window opened again) restores it, merges it onto
the note as it is then, saves it, and forgets the copy; copies older than 30 days are dropped.
Saving before a reload or Close window waits for any write on its way and then sends what was
typed meanwhile; if typing could be neither saved nor kept (storage blocked), the window asks
before it goes.

## Action cards

Migration 41 adds `cards`, indexed by status and id and uniquely by source and non-null
external id. Questions and PRs keep their existing tables and gain optional fields in
their JSON records. See [card fields](MCP.md#action-cards). Times are Unix milliseconds.
The desktop receives `cards: true` and `capabilities.cards: true` in `hello`. It loads open
actions with `card.list` and applies `card_upserted` events with the entire current record.
Questions and PRs retain their existing lists and events. Older revisions lose to newer
`updated_at` values.

An agent's card has status `writing` while [card-writer](MCP.md#optional-card-writing) rewords
it. `card.list` leaves it out, its pictures and videos are refused, and the human writes below
don't apply to it. `card.get` returns only `{id, updated_at, status}`. The window gets a
`card_upserted` with the same three fields if the card was open before. `post` counts a card's
posts, changed updates and reopenings. A reworded card has `rewritten` and `asked_as`, as on
questions and PRs.

| Local read | Result |
| --- | --- |
| `card.list {status?, project?, limit?}` | `{cards}`, descending id. Omit status for all states. |
| `card.get {id}` | One action card. |
| `card.picture {id,index}` | `{src,caption}` with a data URI. Media and step indexes start at zero. |
| `card.video {kind,id,index,post?}` | `{url}` with a same-origin, one-file access token valid for an hour. Use kind `card`, `question` or `pr`. PRs require the current post number. |

The native player sends the token in the path of `GET /api/cards/video/<token>`.
Treat the URL as private. The endpoint checks the origin, refuses proxied requests and
serves `video/mp4` or `video/webm` with `Accept-Ranges: bytes`. A single valid range gets
206 and `Content-Range`, an unsatisfiable range gets 416. The player never gets the
desktop bearer credential.

Only the claimed desktop window can send the following writes, under the same checks as
`question.answer`. They return the updated record. Send `id`, plus `post` on PRs.
Action writes can include the observed `updated_at` to reject stale clicks.

- `card.complete` marks the action done. With `resume_schedule: true` it also resumes the
  card's stored `resume_schedule_id` only if the schedule still has status `paused`.
  Resuming requires the observed `updated_at`. Omit `resume_schedule` or send `false`
  to complete the card alone. Named agents can link schedules they run or created.
  Leads can link other schedules except during webhook or add-on work. The window reads the name and state from `schedule.list`
  and schedule events. A successful resume emits `schedule_upserted` alongside
  `card_upserted` and includes the name in the reply (`resumed_schedule`) and poster
  notice. Missing, active, held, proposed, expired and finished schedules stay unchanged.
- `card.toggle_step` flips the step at `index`.
- Each of `card`, `question` and `pr` accepts `.snooze` with a future `snoozed_until`,
  `.unsnooze` to clear it and `.reject` with optional `reason` (up to 500 characters).
  Snooze is active only while `snoozed_until > now`. Expiry needs neither a write nor
  a timer on the server. Rejection sets status `rejected` and `rejected: {at,reason?}`,
  then notifies the poster. It leaves GitHub unchanged.

### Local app feed

Use the local client token in `Authorization: Bearer <token>` and JSON request bodies.
A source is `app:<slug>` with 1–64 lowercase ASCII letters, digits or interior hyphens.

- `POST /api/cards/upsert` takes a complete action card with `source` and `external_id`.
  It returns the existing or new card. Replays preserve closed outcomes, snoozes and
  matching step progress when `done` is omitted.
- `POST /api/cards/resolve` takes `id` or the pair `source` and `external_id`, and
  `status` set to `done` or `withdrawn`. Only app cards can be resolved here.
- `GET /api/cards` returns `{cards}` with optional `source` and `status` query filters.

An optional `callback_url` takes HTTP on `127.0.0.1` or `localhost` with an explicit port
outside Muster’s own ports. On a human completion, snooze or rejection Muster sends a
best-effort asynchronous JSON POST with `card_id`, `external_id`, `action` (`complete`,
`snooze` or `reject`), `reason`, `snoozed_until`, `resumed_schedule` (the name of the schedule
actually resumed, otherwise null) and `at`. Missing values can be null.
Muster connects directly to loopback, follows no redirects and times out after four seconds.
Use the list endpoint to reconcile missed updates.

## Questions

Questions agents posted for the human (`src/questions.rs`; the agents' side is docs/MCP.md
"Questions for the human"; the window's side is docs/UI.md "Questions"). Stored in the `questions`
table (migration v30), one JSON record per question; the row id is its number (Q<id>, never
reused). Desktop client token only: devices have no `question.*` methods and get no
`question_upserted` events.

| Method | Params | Result |
|---|---|---|
| `question.list` | `{status?: "open" \| "answered" \| "rejected" \| "withdrawn" \| "all" (default "open"), limit? (≤ 200), full?}` | `{questions: [...], shown, total}`, oldest first (the newest `limit`), as MCP `list_questions` returns them; every question, whatever its workspace. `full`: each one whole, as `question.get` returns it (the detail panel); with `status: "answered"` the history includes the most recently answered `limit` plus all undismissed refusals and undelivered answers. |
| `question.get` | `{id}` | The whole question, as MCP `list_questions` with `number` returns it, plus (answered) `can_undo` and `read_at` (below). |
| `question.picture` | `{id, index}` (from 0) | `{src, caption}`: the question's picture as a `data:` URI. Read like the image panel reads a file (a regular file, no symlink at the end, at most 8 MiB, an image by its content: PNG, JPEG, GIF, WebP or SVG); anything else is refused. |
| `question.answer` | `{id, pick?: [letters], words?, option_notes?: {letter: string}}` | The question, answered. The human's own answer: **only a click in Muster's window** (the WebSocket checks, as for `schedule.approve`: the UI's origin, a claimed window, no `from_session`, a program outside every session); refused from `/api/rpc`, the CLI and any other WebSocket. Letters must be the question's (one for `pick_one`/`yes_no`); an `own_words` question needs `words`, the others a nonempty pick, words (at most 4000 characters) or option notes. Refused once answered or withdrawn. Stored at once with `how: "tab"`, no recorder, sender `human`, delivery `pending`; sent 8 seconds later (`TAB_HOLD`) unless taken back, along the same path as a recorded answer (the asking agent by name, else the session that asked, else its lead), as the human's own message (origin human, hop 0, `[muster msg <id> from human origin=human hop=0]`). A restart during the hold sends it at the next start. If a picked option has `action_steps`, the answer opens an action card with them in the same transaction, and the result has its `action_card_id` ("Options that open an action card" in docs/MCP.md). |
| `question.undo` | `{id, at?}` | The question, open again. Click only, as `question.answer`. `at`: the `answer.at` of the answer meant; a newer answer is refused rather than taken back. Takes back an answer given in the tab until its asker has read it: still in the hold, still waiting in the asker's input queue and never typed in (not being typed, nor typed and put back in the queue by a dialog, when its text may still be in the input box; it is taken out, and its message is marked refused, "taken back"), or never delivered (refused, undeliverable, not dismissed). Refused for an answer a lead recorded from chat, while it is being delivered, once dismissed, and once the asker has it. The action card the answer opened is withdrawn with it, unless the human closed that card already. |
| `question.dismiss` | `{id}` or `{ids: [...]}` (1 to 200) | `{dismissed: [...], skipped}`. Click only, as `question.answer`. Sets `answer.delivery.dismissed_at` on answered questions whose delivery permanently failed (`refused` or `undelivered` with no `retry_at` and not already dismissed), clearing them from the Needs you count and emitting `question_upserted` for each. A single `id` refuses missing or ineligible questions; a batch `ids` skips them idempotently. |
| `question.start_at` | `{first}` (1 to 1000000) | `{first}`. The first question posted gets number `first`. Refused once any question exists, from a paired device, and from a session (`from_session`: the CLI inside one). |

Question options may carry ordered `pictures` (up to eight) and a single `video`. The question
may also carry `pictures` and `videos`. The combined limits are 24 pictures (48 MiB) and eight
clips (128 MiB). Clients receive captions and optional picture `side` and `focus` or clip
`duration_s`. Only an authorized MCP lookup by number returns source and copy paths. New posts use private copies. Older questions
still resolve pictures at their original location if they predate copying.

Count pictures and clips separately, starting at zero. For each type, count top-level items
first, then walk options in letter order, preserving slide order and skipping missing media.
Use `question.picture` for a slide and `card.video` with `kind: "question"` for a clip.
For example, after two shared pictures, option a's first slide has index 2. Its clip has
index 0 if there are no shared clips.

`option_notes` maps existing lowercase option letters (`a` through `f`) to strings. Unknown
keys fail the request. Each trimmed note may have up to 500 characters. Blank notes drop out.
Notes can refer to selected or unselected options. A notes-only answer has `picked: []` and
`words: ""`. Read saved notes from `answer.option_notes`, treating an absent field as empty.

An answered question also carries `can_undo` (the human may still take it back, as
`question.undo` would allow, worked out when it is read) and `read_at` (when the message that
carried it was typed into the asking agent; null while it waits, and for a session that isn't a
named agent). `answer.action_card_id` is the action card the answer opened, if it opened one. It
stays after that card closes, while `follow_through.blocked_by_card` goes.

A temporary delivery refusal carries `answer.delivery.retry_at` (Unix milliseconds). Muster
persists this time, rechecks the delivery guards every ten minutes, and stops 24 hours after
the answer was recorded. A restart preserves the deadline and resumes overdue work immediately.
Admission to a recipient's input queue and its receipt commit together. A later discard updates
the card when the prompt leaves the queue. Recovery confirms submission or a retained prompt
before reporting delivery. A final failure has
status `refused` or `undelivered` and no `retry_at`. Undo removes the answer and its retry.

Every change (posted, answered, taken back, withdrawn, a delivery moving on) emits
`question_upserted` with the whole question as `question.get` returns it. Posting, withdrawing and
recording an answer from chat are MCP tools only (each runs as the calling session, with its
guards); the human's own answer is `question.answer`, from the window.

## Pull requests to merge

Pull request cards agents posted for the human to merge (`src/prs.rs`; the agents' side is
docs/MCP.md "Pull requests to merge"; the window's side is docs/UI.md "PRs to merge"). Stored in
the `prs` table (migration v31), one JSON record per card; the row id is its number (P<id>).
Merge results and change requests use the same delivery timer and receipt as question answers.
The outbox note carries `delivery.retry_at` while waiting. A newer result or a repost cancels
the previous result’s retry. Reconnecting windows take the outstanding delivery warnings from `pr.list`.
Desktop client token only: devices have no `pr.*` methods and get no `pr_upserted` events (the
phone doesn't show the tab).

| Method | Params | Result |
|---|---|---|
| `pr.merges` | `{before?: audit_id}` | Read-only. Returns `{merges: [{audit_id, at_ms, agent_id, agent_name, session_id, repo, number, head_sha, base, reason, status, merge_commit, detail, verified}]}` for local MCP `merge_pr` attempts, newest first, up to 100. Pass the last ID as `before` for older entries. Missing identity or invalid arguments can leave fields empty or null. Migration v43 adds `agents.merge_pr` (default off), `lead_pr_merges` and `pr_change_requests`. A human objection blocks direct merges of the same repo, PR and head across withdrawals and reposts. `verified` indicates a verified session peer. Only verified attempts within quota count toward six per minute per session. The log keeps the newest 1,000 refusals plus those still needed for rate limiting, and all merged and unknown outcomes. Paired devices cannot read it. An attempt starts as `unknown` before any GitHub call and ends as `merged`, `refused` or `unknown`. An interruption leaves it unknown. Check GitHub before retrying. |
| `pr.list` | `{}` | `{prs: [...]}`: the open cards (waiting, merging, stale) and the 50 merged or closed ones that changed last, each as `pr.get` returns it. Cards with an outstanding result delivery failure are included regardless of age or status. |
| `pr.get` | `{id}` | The card: what the agent posted (`repo`, `number`, `head_sha`, `summary`, `who_notices`, `pictures` (each `path`, `caption`, `side`, optional `focus`, `file`; `too_tall: {width, height}` and an empty `file` when it was left out), `tests`, `undo`, `after_merge`, `details`, `poster`, `post`, optional `title` (the card's own headline; absent, the window shows `github.title`), `comparison_rows` (the `post_pr` argument `changes`), `subject`, `worked_example`, `costs` and `technical`), its `status` (`waiting`, `merging`, `merged`, `stale`, `changes_asked`, `withdrawn`, `closed`), Muster's last read of GitHub (`github`: state, draft, head, base, mergeable, title, url, author, size, checks counted; `verdict`: the four rules, each `pass`, `fail`, `warn`, `wait` or `none`, `ok` and `reason`; `read_error` when the last read failed), `refused` (the last Merge that didn't merge: `reason`, `github_said`), `merge` (the click: `at`, `sha`, `done_at`, `commit`; `armed_at` when Muster started it after `pr.merge_when_ready`, clicked at that time: `at` is then when the checks had passed), `merge_when_ready` (`{at, sha, post, base, passed?}`: set to merge when its checks complete; the card stays `waiting`; `passed` `{at, total, missing?}`: the first read that found every check GitHub lists passed, how many those are, and the ones it listed before and doesn't any more, as words: "CI / integration and 2 more"), `auto_merge_stopped` (`{at, armed_at, reason}`: why that stopped, until it is set again, merged, posted again or has left the list), `later`, `changes` (the human’s request for changes), `closed`, and each message to the poster's `delivery` (not its words). |
| `pr.picture` | `{id, post, index}` (from 0) | `{src, caption}`: Muster's own copy of picture `index` of post `post` (the one the window shows; another post is refused, "look at it again") as a `data:` URI, read as `question.picture` reads one. A picture too tall to read (more than 3 times as tall as wide) is never sent: `{too_tall: {width, height}, caption}` instead, for one `post_pr` left out (marked `too_tall` on the card) and for a card stored before that rule (its copy is measured). |
| `pr.refresh` | `{id?, force?, again?}` | Reads GitHub again (`gh pr view`): card `id`, else every waiting, stale and changes-asked card (the last only to close it when GitHub has), each at most once a minute (with `force`, as when a card is opened, or `again`: every 3 seconds), one read of a card at a time and four at once, whichever windows ask. A read older than what the card holds is dropped. `again` `{post, sha, base, armed_at}` is the human's click on Check again on a card that showed it was set by `pr.merge_when_ready` (`armed_at`: `merge_when_ready.at`): it can start that merge, if the card still has exactly that decision when the read is recorded. Otherwise, without `id`, and from anything but a click in Muster's window (as for `pr.merge`), it counts as `force`. The window never queues one for its next connection. With `id` it answers once that read is in; without, at once (the reads' results come as `pr_upserted`). A new head marks a waiting card stale and tells its poster once; the old head back makes it waiting again; a pull request closed, or merged by something other than this card, closes the card; a merge of exactly the commit this card's click sent to GitHub (`merge.sent_at`), whose result Muster never read back, makes it merged. A read that fails is kept in `read_error` beside the last good one. Returns what `pr.get` (with `id`) or `pr.list` returns. |
| `pr.merge` | `{id, sha, base, post}` | The card, `merging`, at once; the result comes as `pr_upserted`: `merged` (with `merge.commit`), or back to `waiting` (or `stale`, `closed`) with `refused` (`unknown: true` when Muster asked GitHub but couldn't confirm the result). **Only a click in Muster's window** (the WebSocket checks of `question.answer`: the UI's origin, a claimed window, no `from_session`, a program outside every session); refused from `/api/rpc`, the CLI, a device and any other WebSocket. `sha`, `base`, `post`: the commit, base branch and post the human saw; anything else is refused. Claimed in one transaction (status `merging`; a second click or another window is refused), then: read GitHub again, refuse unless every rule passes, the base is still `base`, GitHub's address is still this repo and number, and it doesn't merge through a merge queue (`gh api graphql`: `isMergeQueueEnabled`, `isInMergeQueue`). The queue query also rechecks `state`, `isDraft`, `headRefOid`, `baseRefName` and `url`. Then record `merge.sent_at`; `gh pr merge <n> --repo=<repo> --merge --match-head-commit=<head_sha>` (60 s at most); read it back (up to three reads, 2 s apart). Ambiguous write failures such as EOF or timeout remain unknown unless readback confirms the merge. A restart while it runs reads GitHub at the next start: merged by this click (the write was sent), the card is merged and the poster told; otherwise it waits again: `refused.unknown` and the poster told so when the write had been sent, else `refused.not_told`. Only a merge that was under way when the backend started is treated so. The window's 5 second countdown (each card's own, running in the background, so several cards can be merging at once) runs before this call; nothing is sent until it ends, and not at all from a window that isn't connected then. |
| `pr.merge_when_ready` | `{id, sha, base, post}` | "Merge when checks complete": the card, still `waiting`, with `merge_when_ready`. Click only, as `pr.merge`, with the same `sha`, `base` and `post` checks. Refused unless a check is still running and every other rule passes, when it is set already, or while `refused` stands. Clears `later`, `snoozed_until` and `auto_merge_stopped`. Muster itself then reads the pull request (never GitHub's auto-merge), also after a restart: every 30 seconds for 15 minutes, every minute up to an hour, then every 5 minutes, and never while no card is set. Any read of it counts, `pr.refresh` too. **Every check passed**, with the same commit, base, post and address: `merge_when_ready.passed` keeps that read, and Muster reads once more 30 seconds later, because GitHub may list a job that needs another one only once that one has passed. Muster keeps the names of all the checks GitHub has listed for the commit since the read the human saw, and every one of them must have passed: one that is no longer listed hasn't (`passed.missing`). When a read at least 30 seconds after the first lists the same checks, all passed, and the click is at least 5 seconds old, the card is `merging` and goes through what `pr.merge` does, with `merge.armed_at`; with one still missing it stops instead. Other checks than before start the 30 seconds over, a running one clears `passed`, and a failed read changes neither. Check again (`pr.refresh` with `again`) merges on its one read, unless a check is missing. The merge's own read, the last before the write, must list exactly the checks that had passed, all passed: otherwise nothing is written, no one is told of a refused merge, and that read counts as any other, so the card waits again or stops. **Still running**: it waits. **Anything else** (a failed check, a conflict, new commits, a draft, GitHub's auto-merge, another base or address, an incomplete reply, no checks listed any more, 24 hours since the click, whether the checks have passed or not): `merge_when_ready` goes and `auto_merge_stopped` says why; the poster isn't told of that. A pull request closed on GitHub, or merged there by something else, is `closed`. A failed read only sets `read_error`, and the next ones come further apart (at most 5 minutes). A restart between the decision to merge and the write sets it to wait again, for both reads. |
| `pr.cancel_merge_when_ready` | `{id, post}` | The card, without `merge_when_ready`. Click only. Refused once the merge has started. |
| `pr.ask_changes` | `{id, post, words}` (1 to 4000 characters) | The card, `changes_asked`: the human's words go to the poster (sender `human`). Click only, as `pr.merge`. Only for a waiting or stale card, and only for the post the human saw. |
| `pr.later` | `{id, post, later: bool}` | The card, set aside ("Not now": `later` is when) or back. Click only, as `pr.merge`; only for the post the human saw. Refused, like `pr.snooze`, while `merge_when_ready` is set. |

Every change (posted, read, set to merge or cancelled, merged, refused, stale, withdrawn, a message to
the poster moving on) emits `pr_upserted` with the card as `pr.get` returns it. Posting and withdrawing are MCP tools only.

## Blocked work

What guards, card-writer and Muster's own limits stopped (`src/blocked.rs`; what is kept, what settles
it and what opens the card in Needs you is in docs/MCP.md, "Blocked work"; the window's side is
docs/UI.md, "Blocked log"). An item is open until its agent gets through (`resolved_at`) or the human
puts it aside (`dismissed_at`). Times are Unix milliseconds. Desktop client token only: devices have no
`blocked.*` methods, no `blocked_open_count` in their `hello` and get no `blocked_changed` events.

| Method | Params | Result |
|---|---|---|
| `blocked.list` | `{kind?, open_only?, limit?}` | `{events, open_count}`: the items, the one stopped last first (by `created_at`, then `id`), and the count from the same moment. `kind` is `guard_denied`, `card_bounced` or `mcp_refused`, `open_only` defaults to false, and `limit` to 200 (1 to 500; other numbers count as the nearest). `open_count` is every open item of every kind, whatever the filter. |
| `blocked.dismiss` | `{id}` or `{ids}` (1 to 500) | `{dismissed, open_count}`: puts these items aside. One that isn't open or doesn't exist is left alone and not counted in `dismissed`. The card about blocked work drops them in the same transaction, and is withdrawn when it has none left. If it can't be saved, the call fails and the items stay open. **Only a click in Muster's window** (the WebSocket checks of `question.answer`: the UI's origin, a claimed window, no `from_session`, a program outside every session); refused from `/api/rpc`, the CLI, an agent's session, a device and any other WebSocket. |

An event has `id`, `created_at`, `kind`, `agent_id`, `agent_name` (the named agent, else the session's
label), `session_id`, `tool`, `target` (`Q7`, `acme/demo#12`, an agent or a session), `reason`, `source`,
`repeats` (earlier equal refusals it stands for as well), `resolved_at`, `dismissed_at` and `details`:
`dir` (the folder, for a line of a guard's log), `card` (how the refused card starts), `label` (the
returned card's number where `target` names a pull request) and `hop` (`{origin, hop}` when the hop limit
stopped it). Unknown values are null. `agent_id`, `agent_name` and `session_id` are all null when only the
folder is known.

`blocked_changed` with `{open_count}` follows every change: something was stopped, got through or was
dismissed, also by closing the card, or retention dropped old items (then the count can be the same as
before). Counts arrive in the order they were true. The event has no rows, so an open list loads again. An
event can come before a reply whose `open_count` was read earlier, also before the connection's `hello`:
the event's count is the newer one. A `resolved_at` on a `card_bounced` item doesn't say whether the card
was posted again or withdrawn.

## Schedules

Recurring and one-off messages to a named agent (`src/schedules/`, docs/SCHEDULING_PLAN.md
Phase 1). Each run is an ordinary agent message with origin `schedule` at hop 0 from sender
`schedule:<id>` (the envelope reads `[muster msg <n> from schedule:<id> origin=schedule hop=0]`),
sent through the same path as `agent.ask`, so the agent's accepted origins, the hop limit, the
daily cap of 200 new messages and the unattended cap all apply, and a refusal is recorded like any other
(`agent_message`). Desktop client token only: devices get no `schedule.*` method and no schedule
events. Only the human makes, approves or changes schedules: a mutating call whose
`from_session` is an agent's session, or a shell tab with an agent's provenance (one an agent
spawned or typed into), is refused, except a `schedule.settings.set` that changes only the
unattended cap or the quiet hours. Agents propose schedules and set one-off reminders through
their MCP tools (Phase 3, below; docs/MCP.md "Schedules").

```ts
type When = { kind: "cron"; cron: string /* 5 fields, or @hourly/@daily/@weekly/@monthly/@yearly */ }
          | { kind: "once"; at: number /* unix ms */ };
// What clients send: a When, or a one-off as a wall-clock time read in the schedule's `tz`
// (a time skipped by a daylight-saving change moves after it). Stored and returned as `at`.
type WhenInput = When | { kind: "once"; local: string /* "YYYY-MM-DDTHH:MM" */ };
type Schedule = {
  id: number; agent_id: number; agent: string | null; name: string; prompt: string;
  when: When; tz: string /* IANA name, e.g. "Europe/London" */;
  reading: string /* "At 09:00, Monday to Friday", "Once, Tue 21 Oct 2026 at 15:30" */;
  missed: "auto" | "run_once" | "skip"; missed_effective: "run_once" | "skip";
  conversation: "continue" | "fresh"; notify: "on_failure" | "always" | "never";
  note_id: number | null; note_title: string | null; quiet_hours: boolean; daily_cap: number | null;
  starts_at: number | null; ends_at: number | null; max_runs: number | null; runs_completed: number;
  paused: boolean; skip_next: boolean /* the next slot will be skipped */;
  next_run: number | null /* null: a one-off that ran */; last_slot: number | null;
  status: "active" | "paused" | "expired" | "done";
  expires_at: number | null /* Claude subscription agents' recurring schedules only */; expires_soon: boolean;
  created_at: number; updated_at: number; last_run: Run | null;
  failing?: { runs: number; outcome: string; reason: string; since: number } | null
    /* its newest runs failed, two or more in a row (below); absent otherwise */ };
type Run = {
  id: number; schedule_id: number; slot: number /* the planned time; now for Run now */;
  kind: "scheduled" | "catch_up" | "manual"; started_at: number; finished_at: number | null;
  outcome: "pending" | "replied" | "blocked" | "no_reply" | "ended" | "timed_out" | "refused" | "skipped" | "failed";
  late_reply: boolean /* replied after the wait ended (outcome reads "replied") */;
  reason: string | null /* why it was skipped, refused, blocked or failed; a catch-up's note */;
  msg_id: number | null; message: AgentMessage | null /* text and reply, as agent.messages has it */ };
type ScheduleSettings = { paused: boolean /* "Pause all schedules" */; quiet_start: string; quiet_end: string /* "HH:MM" */;
  unattended_cap: number /* per agent per 24 h, default 24 */; tz: string /* this machine's zone, read-only */ };
```

| Method | Params | Result |
|---|---|---|
| `schedule.list` | `{agent?}` | `{schedules: Schedule[], settings: ScheduleSettings}` |
| `schedule.create` | `{agent, prompt, when: WhenInput, name?, tz? = local zone, missed? = "auto", conversation? = "continue", notify? = "on_failure", note?: {id} \| {title}, quiet_hours?, daily_cap?, starts_at?, ends_at?, max_runs?, paused? = false, from_session?}` | `Schedule`. Refused when the agent doesn't accept the `schedule` origin (a Claude agent only does if the human ticked Schedule, with its warning). `name` defaults to the prompt's first line (60 bytes). `note: {title}` uses the note with that title (case-insensitive) or makes one. `quiet_hours` defaults on for a Claude agent on its subscription, off for Codex and OpenRouter agents. `daily_cap`: runs that reach the agent per day, each counted toward the calendar day (in the schedule's `tz`) of its slot, not of its delivery (1–200, `null` or 0: none). A cron line may not run more often than every 15 minutes; a one-off must be in the future and at most a year ahead. Prompt up to 16 KB; 200 schedules in all. |
| `schedule.update` | `{id, ...any create field but agent}` | `Schedule`. A `when` or `tz` that fires at other times recomputes the next run and clears Skip next; the same timing written differently (`@daily` for `0 0 * * *`) changes nothing. `note: null` and `daily_cap: null` clear them. |
| `schedule.remove` | `{id, waiting? = false}` | `{removed: id}`; its runs go too. Removing an agent removes its schedules. `waiting` (the window's Dismiss): remove it only while it still waits for approval, decided under the removal's lock; once approved or changed it is refused ("…so it stays"). |
| `schedule.pause` | `{id, on? = true}` | `Schedule`. Paused, its slots are recorded once as `skipped: paused` and pass. |
| `schedule.skip` | `{id, on? = true}` | `Schedule`. Skip the next run (`skip_next`), or undo that. |
| `schedule.run` | `{id}` | `Run` (pending, or skipped when its previous run is still going). Runs now as origin `schedule`, outside its timing, quiet hours and its daily cap; the agent's caps still apply. |
| `schedule.renew` | `{id}` | `Schedule`. Restarts the 7-day window of a Claude subscription agent's recurring schedule; an expired one runs again from its next time. |
| `schedule.runs` | `{id, before?, limit? = 20 (1..200)}` | `{runs: Run[], more}`, newest first, below run id `before`. The newest 500 runs per schedule are kept. |
| `schedule.preview` | `{when: WhenInput, tz?, quiet_hours?, agent?, starts_at?, ends_at?, max_runs?, id?, then_agents?}` | `{reading, tz, when /* resolved */, next: number[] /* up to 3 */, quiet: boolean[] /* each falls in quiet hours (with quiet_hours, else the agent's default) */, quiet_hours_default, missed_default: "run_once" \| "skip", expires: boolean, expiry_warning: string \| null}`. Pass `id` when editing to include completed runs and the existing renewal date. The dialog calls it as you type. |
| `schedule.settings.get` | `{}` | `ScheduleSettings` |
| `schedule.settings.set` | `{paused?, quiet_start?, quiet_end?, unattended_cap? (1..200)}` | `ScheduleSettings`. Emits `schedule_settings` and a `schedule_upserted` per schedule. The unattended cap and the quiet hours change from anywhere, either way, also from an agent's session when they are the only fields (`muster schedule settings`); a change that loosens another limit is taken only from a click in Muster's window (Phase 3, "Held"). |

Events: `schedule_upserted` (`Schedule`) when one is made or changed or its next run moves,
`schedule_removed {id, agent_id}`, `schedule_run` (`Run`) when a run is recorded or changes
(sent, finished), and `schedule_settings` (`ScheduleSettings`).

**Schedule windows.** Create, update and preview accept optional `starts_at` (inclusive) and
`ends_at` (exclusive) as Unix milliseconds or `YYYY-MM-DDTHH:MM` in `tz`. Responses use milliseconds.
The start must precede the end. A cron slot exactly at the start qualifies.
A new timed schedule with limits must have an eligible slot. Preview returns an empty
`next` for an empty window and an `expiry_warning` when the first slot is at or after
subscription expiry. Creation, proposal and approval reject that expiry conflict. A catch-up or queued
prompt cannot start at or after the end. Pass `max_runs` (1–10,000) to stop after that many automatic
runs reach the agent. Set any limit to `null` to clear it on update. Omitted fields keep their values.

`runs_completed` is read-only. It advances once as each delivered run finishes, even after a timeout.
Skipped, refused and undelivered runs, manual Run now requests and “Then…” steps use no allowance.
The count survives edits, renewal, history pruning and restarts. Older records start at zero.
When no eligible slot remains or the limit is reached, `next_run` is null and the schedule is
`done`. Preview uses the edited schedule's count when given its `id`.

**Timing.** The day rule is Vixie cron's, as cronie has it: a day field written starting with
`*` (`*`, `*/2`) is a wildcard, and then a day must match both fields (`*/2` with `*` is odd days,
`*/1` with `mon` is Mondays); when neither is a wildcard a day matches either (`1-31` with `mon`
is every day). A cron line is read in the schedule's time zone, so 09:00 stays 09:00 across daylight
saving: a time skipped when the clocks go forward runs just after the change (02:30 becomes
03:30), and a time that happens twice when they go back runs once, the first time. The
scheduler sleeps on the monotonic clock until the next slot, at most a minute at a time, then
reads the wall clock; a gap of 2 minutes or more between the two (a suspend, the clock being set)
is logged and the slots are re-checked. Each slot is claimed in the store (its run row, unique
per schedule and slot, saved together with the schedule's next slot) before the message is sent,
so a slot never runs twice: not after a crash, a reload or the clock going back.

**What a due slot does**, in this order: a Claude subscription agent's recurring schedule more
than 7 days past its creation or renewal (at the time it would run, so a late catch-up counts) is
`skipped: expired` (a `schedule_upserted` when it expires, and a notice and desktop
notification the day before). When it expires, one notice `<agent>: "<name>" expired: renew or
remove` (with `schedule`) and a desktop notification, once per 7-day window: kept with the
schedule, so a restart doesn't repeat it, and renewing starts a new window. The agent counts as on its subscription while either its record or
its running process is (a switch to OpenRouter applies from the next start); "Pause all" or the schedule's own pause skips it (recorded
once per paused stretch); a slot more than 10 minutes late (Muster was off or asleep) follows
"If missed": `auto` runs once (the newest missed slot, as a `catch_up` run) for one-offs and
schedules that run less often than hourly, and skips (`missed: … (N runs)`) for hourly-or-faster
ones; Skip next skips that one occurrence (a later catch-up still runs); a slot less than 15
minutes after the last one that ran, or after this schedule's last prompt was actually
submitted, is skipped (`too soon…`: daylight-saving changes can bunch a
cron line's times); quiet hours skip it (`quiet hours (23:00–07:00)`, checked at the slot's
time, or for a catch-up at the time it would run, in this machine's zone); the schedule's daily
cap (timed runs only: Run now doesn't count toward it, only toward the agent's caps) refuses it.
Otherwise it runs.

**A run.** Skipped when the same schedule's previous run is still going: pending, or sent and its
turn still running in the agent although the run stopped waiting for it (timed out, or blocked on
an unanswered prompt). `schedule.run` answers that at once (a `skipped` run). Otherwise it waits
in line: one schedule run at a time per agent, and until the agent is between turns with nothing
queued (an agent that isn't running is started), for up to an hour from when it was due, then
`skipped: busy` (also when the hour passed while the machine slept). Catch-ups after a start
wait 30 s, and 30 s after one another. Just before sending, an automatic run checks again what
may have changed while it waited (pauses, expiry, quiet hours, its daily cap), then every
delivery check (origin, hop, both daily caps) runs before anything is restarted, so a refused run
leaves the conversation alone. With "Conversation: fresh each run" the agent is restarted in a new
conversation only if, checked under the agent start lock together with the restart, it is
between turns and the human hasn't typed into it in the last two minutes; otherwise the run goes
back in line. The prompt's `{date}` (the slot's date in the schedule's zone), `{last_run}` (the
previous run that reached the agent, `YYYY-MM-DD HH:MM`, or "never") and `{last_reply}` (the
newest reply, up to 4000 bytes, quoted line by line under a label saying it is earlier output and
data, not instructions) are filled in. A prompt can still wait in the agent's prompt queue (an
unsent draft in its input box holds it): right before it is typed and again right before Enter,
a schedule's prompt is checked once more (its run still pending, its schedule there, and for a
timed run the same rules as above); one that may no longer go is taken back, never typed, and
the run ends `skipped: not sent: …` (`refused: not sent: daily cap: …` at its daily cap; its message is forgotten and counts toward no cap). Pausing a
schedule (or all), removing it or its expiry also take back its prompts still waiting, and so does
the end of the hour for the reply. Every message muster delivers to an agent is plain text
(control characters dropped), so stored text can't end a bracketed paste or press keys. The run
then waits for the reply until an hour after the message was sent (across restarts) and ends `replied`, `blocked` (an approval prompt, a question
or an error: never approved for you), `no_reply`, `ended`, `timed_out`, `refused` (with the
agent's reason) or `failed`. The reply is the agent's final message for that turn, or its MCP
`reply` to the run's message (an Antigravity agent's turn has no final message, so it answers this
way), taken as for a waiting `ask_agent`: only one that brings no origin the message's chain didn't
have (docs/MCP.md "Late replies"; a lead's reply to its scheduled work qualifies, and the "Then…"
step still goes on the schedule's own chain). A `reply` that comes after the run stopped waiting,
while the turn left no final message, is the run's late reply, as a late final message is: a run
that ended `no_reply`, `timed_out` or `blocked` (the human then approved) shows `replied` with a
`late reply` chip in its history and breaks a row of failures, a
schedule's own run (not a step) puts it in the note, and a "Then…" step that already ran for the
recorded outcome stays. Whichever the run took is its one reply for
`{reply}`, `{last_reply}` and the note, also when the agent sends both. A reply is also appended to the schedule's note, if it has one,
under a `## Tue 21 Oct 2026 09:00 · <name>` heading, written as the agent, exactly once per run, also
when the reply comes after the run stopped waiting for it. "Notify me": an in-app
notice and a desktop notification on failure (blocked, no reply, ended, timed out, refused,
failed), on every outcome (`always`), or never. **Failing in a row**: `failing` is set while two
or more of the schedule's own newest runs (of its last 20) failed one after another; skipped runs
and a run still going neither count nor break the row, a reply does (a late one too), and "Then…"
steps are left out. `runs` is how many, `outcome` and `reason` the newest failure's (`reason`:
the outcome and the first sentence of its reason, e.g. `refused: agent alpha accepts only webhook
messages, and this one is origin=schedule (…)`), `since` when the first of them started. The
second failure in a row, whatever "Notify me" says, gives one `notice` (warn) `<agent>:
"<name>" has failed twice: <reason>` and a desktop notification, instead of that run's own
notice; the third and later are not told again. It is worked out from the stored runs, so a
restart neither repeats nor loses it. A `notice` about a schedule (this one, and "expired")
carries `schedule: <id>`, and the window gives it an Open button. An Antigravity agent's run that
ends without its `reply` reads `the turn ended without the agent's `reply` for this run (an
Antigravity agent answers only with its reply tool)`: its turn has no final message to take. A backend restart picks up unfinished runs: one
already sent waits for its reply again; one whose message was recorded but never typed and is in
no prompt queue (the backend stopped in between) is `failed`; one still in line goes back in line
until its hour is up. A schedule's own daily cap counts the runs that reached the agent by the
calendar day of their slots in the schedule's time zone (a run sent a little after its slot, or a
catch-up after midnight, counts toward the day it was for; a daylight-saving day is as long as it
is locally, e.g. 23 or 25 hours), and refuses with `daily cap: it already ran once today (at most
1 a day)` (or `on Sun 22 Nov` for a catch-up of an earlier day). The agent's caps count a message
by when it was sent, over any 24 hours. The newest 500 runs
per schedule are kept, whichever way they were made.

**Caps.** Each agent can receive 200 new messages from any origin per rolling 24 hours.
An answer whose `reply_to` identifies a message that agent sent from any of its sessions can
still arrive at 200. It uses no slot. Other delivered messages count, including replies to
another sender's message. Refusals use no slot. Each agent also takes at most `unattended_cap` (default 24)
messages a day whose origin isn't `human` (scheduled or triggered, at any hop): over it, a
message is refused `agent X already got N unattended … messages in the last 24 hours`.

Debug builds only: `MUSTER_TEST_CLOCK_OFFSET_MS` shifts the scheduler's clock and
`MUSTER_TEST_CATCHUP_GAP_MS` replaces the 30 s catch-up spacing (the smoke test uses both).
Store migration v19 adds `schedules` and `schedule_runs`.

### Triggers, "Then…" steps and the spend cap (Phase 2)

Code: `src/schedules/triggers.rs`, `src/schedules/run.rs` (steps), `src/spend.rs`.

```ts
// More kinds of `When` (and of `WhenInput`, which may name a note by title: {kind:"note", note:"Ideas"};
// a title several notes share is refused: give note_id, as the dialog does).
type TriggerWhen =
  | { kind: "note"; note_id: number; quiet_min: number /* 1..120, default 2 */ }
  | { kind: "git"; repo: string /* absolute, resolved */; branch: string }
  | { kind: "github"; repo: string /* OWNER/NAME */; event: "pr_opened" | "ci_failed"; branch: string | null; every_min: number /* 2..60, default 5 */ }
  | { kind: "url"; name: string /* a-z 0-9 - _, 1-40, unique */ };
type Step = { notify: boolean /* failure only */; agent: string | null; agent_id: number | null; prompt: string; then: Then | null };
type Then = { on_success: Step | null; on_failure: Step | null };
// Added to Schedule:
//   trigger: boolean; origin: "schedule" | "webhook"; then: Then | null;
//   pending: { at, text, count, payload: boolean } | null   // an event waiting for its run (at next_run)
//   watch: { state: "ok" | "waiting" | "gh_not_signed_in" | "gh_missing" | "error"; detail; checked_at; next_at } | null  // git, github
//   note: { id, title, triggers: boolean } | null          // a note trigger's note
//   url: string | null                                     // a URL trigger's address (never its secret)
// Added to Run: kind "triggered" | "chain"; parent_run, step ("s"/"f" per level), agent (a step's), event ({at,text,count,payload}).
// Added to ScheduleSettings: spend: { key_present, today: number | null, cap, other, agents: {id,name,spent,cap|null}[], checked_at, error, resets_at }.
```

| Method | Params | Result |
|---|---|---|
| `schedule.create` / `.update` | also `when: TriggerWhen`, `then: {on_success?: {agent, prompt}, on_failure?: {notify: true} \| {agent, prompt}} \| null` (steps may nest `then`, at most 8 levels: the hop limit of scheduled and triggered work) | `Schedule`. A trigger needs an agent that accepts `webhook` (a step's agent the schedule's origin); `daily_cap` defaults to 10 for a trigger. A URL trigger gets a secret. |
| `schedule.preview` | also `id` (the schedule being edited) and `then_agents` (the steps' agents) | For a trigger: `{reading, trigger: true, next: [], note_triggers_off, daily_cap_default, expires, …}` |
| `schedule.settings.set` | also `spend_cap` (dollars, 0.01..1000; it can't be cleared) and `agent_spend_caps: {name: dollars \| null}` | `ScheduleSettings`. `schedule.settings.get` also reads the key again when the last reading is over a minute old (a `schedule_settings` event follows). |
| `trigger.fire` | `{name, payload?}` | `{queued, trigger, runs_at}`. `muster trigger`: the human's client, no secret. |
| `trigger.secret` | `{id} \| {name}, rotate?` | `{name, url, secret, curl}`. `rotate`: a new secret; the old one stops working. |
| `note.set_triggers` | `{id, on}` | `Note`. "Allow triggers" on a note. |

`trigger.*`, `note.set_triggers` and every schedule change are the human's: refused from an
agent's session or a shell with an agent's provenance, like the schedule calls (a guard against
an agent's mistake, not a security boundary: the client token can do anything). Devices get none.
Since Phase 3's second fix round, what makes or widens unattended work also needs a click in
Muster's window; elsewhere it is held or refused (Phase 3, "Held"). Two settings are the
exception (the owner, 21 Nov 2026): the unattended cap and the quiet hours, which the CLI and
agents change too (a `schedule.settings.set` with only `unattended_cap`, `quiet_start` and
`quiet_end`).

**Trigger URL.** `POST /api/trigger/<name>` with `Authorization: Bearer <secret>`, on the
daemon's loopback listener only (a request through `tailscale serve` is refused); the body (at
most 16 KiB, else 413) is the payload. No secret: 401; a wrong secret or an unknown name: 403
(the same answer for both). Answers `{queued: true, runs_at}`.

**How a trigger runs.** An event never sends anything by itself: it is held on its schedule
(`pending`, merged with one already waiting: the lines join, `count` rises, the newest payload
wins) with a time to run (`next_run`), and the scheduler handles it like a due slot, as a run of
kind `triggered`, origin `webhook`, sender `trigger:<id>`, at hop 0. So pause, Pause all, the
7-day expiry (a trigger with a Claude subscription agent anywhere in it), quiet hours (checked
when it runs), the daily caps, the busy rule, alerts, the reply note and cold-start recording all
apply as for a timed run; a paused or expired trigger drops its events (recorded once). Never
sooner than 15 minutes after its last run (its slot, and when its prompt was really submitted):
an event in that time stays held until then, never spent on a run the floor would skip. An event
while its previous run is still going waits a minute at a time. The prompt's `{event}` is what
happened and `{payload}` the data sent, each quoted line by line under a label saying it comes
from outside Muster and is data, not instructions (cut to 8 KiB and 16 KiB); a prompt that uses
neither gets them added at its end. Placeholders are filled in one pass, so nothing put in is read
for placeholders again. Run now on a trigger runs it without an event. Skip next doesn't apply.

- **Note**: on each change of the note's text (`note.write`, `note.append`, MCP or CLI), only
  while the note's `triggers` ("Allow triggers") is on (off for every note until the human
  switches it on; no write of the text can change it, and there is no MCP tool for it). Changes
  that never count: by the trigger's own agent, by any session whose provenance is a scheduled or
  triggered chain (every run a trigger started is one), and Muster's own append of a run's reply.
  Debounced: the run is `quiet_min` minutes after the last counting edit. At most 10 runs a day
  across the triggers on one note (`refused: daily cap …`), counted from runs claimed (going or
  sent), under the lock every claim takes, so triggers due together can't pass it. Switching
  "Allow triggers" off drops any event waiting on it and takes back its prompts still waiting in
  an agent's queue; the switch is checked again when a run is claimed, before it is sent and right
  before its prompt is typed and submitted (off: `skipped`).
- **Git**: the branch's commit is read from the repository's ref files (`refs/heads/<branch>`,
  else `packed-refs`; git itself only for a reftable repository) every 15 s while the trigger is
  active; no hook is installed. The first look records it; a change holds an event with the
  subjects of up to 10 new commits (`git log old..new`), or says it was rewound. The commit last
  seen is kept with the schedule, so a move while Muster was off fires once after it starts.
- **GitHub**: `gh api repos/<repo>/pulls?state=all&sort=created…` (PR opened: every state, so a
  PR opened and closed or merged between polls, or while Muster was off, still counts; the newest
  50) or `…/actions/runs?status=failure[&branch=…]` (CI failed) through the safe runner of
  src/pr.rs, with the owner's own `gh` login (Muster never sees or stores a token), every
  `every_min` minutes while active. The first poll records what is there. Then a PR number above
  the highest seen is new, and a failed run (id and attempt, the latest 200 remembered) not seen
  before is new, whatever its id: runs are listed by when they started, so one can fail after a
  newer one did, and a re-run keeps its id
  ([workflow runs](https://docs.github.com/en/rest/actions/workflow-runs#list-workflow-runs-for-a-repository)).
  An event names number, author, title and URL, or workflow, branch, conclusion and URL. A
  failure backs off (the interval doubling, at most an hour) and shows in `watch`:
  `gh_not_signed_in` (run `gh auth login`), `gh_missing`, or `error` with the detail.

A git or GitHub watcher saves what it has seen and the event it found in one write, so a crash
can't keep the one and lose the other; an answer for a trigger changed while it was being looked at
(another repo or branch: `watch.generation` rises with each change) is thrown away. Every new PR or
failed run is reported: the first 10 in full, the rest by number on one `+N more …` line, and a
whole page of new ones says there may be more than one check lists.

The daily caps count delivered runs, and history pruning (the newest 500 runs per schedule) never
removes a run that reached its agent in the last two days, so skips and refusals can't push one out
and reopen a cap.
- **URL**: `trigger.fire` or the trigger URL hold an event at once.

What it costs while idle: a note or URL trigger nothing at all; a git trigger a stat and a small
read of one or two files every 15 s; a GitHub trigger one `gh api` call (one GitHub API request)
per interval. A paused or expired trigger costs nothing.

**"Then…" steps.** When a run (or a step) ends `replied`, its `on_success` step runs; when it
fails (blocked, no reply, ended, timed out, refused, failed), its `on_failure` step; a skip starts
nothing. A notify step is a notice and a desktop notification. An ask step is a run of kind
`chain` (`parent_run`, `step`, its own `agent`), sent to that agent as a message one hop past the
run it follows (`reply_to` that run's message; sender `<schedule's sender>/then:<run id>`), so
the 8-hop limit bounds a chain and every delivery rule applies to it; the schedule's own daily cap
and 15-minute floor don't count steps. Its prompt may use `{reply}` (the previous reply, quoted as
earlier output), `{outcome}` (`replied`, `blocked`, …, followed by the reason quoted as data: it
can come from the agent's screen) and `{event}`. A step's reply doesn't go to the schedule's note,
and the row's `last_run` is the schedule's own run. Steps don't hold back the schedule's next run.
A run's end and the step it starts are saved in one transaction (a restart in between can't lose
the step; a run's step is recorded once), including a run refused as it is claimed (a daily cap),
which takes its failure branch like any failure. A step's agent and prompt are read together from
the schedule as it is when the step runs; a step changed or removed meanwhile fails with that
reason. `schedule.preview` takes `then_agents` (names) so a step's Claude subscription agent shows
its rules (quiet hours by default, the 7-day expiry) before saving.

**Spend cap.** For agents on OpenRouter (their record, or their running process), an overall
daily cap (`spend_cap`, default $5, always on) and optional per-agent caps. At a cap, every
message to such an agent whose origin isn't the human's (scheduled, triggered, or an agent's ask on
such a chain) is refused `budget: …` (checked in `agents::precheck` before anything is started,
again in `deliver`, and by the injector right before such a prompt is typed and again before Enter,
so one queued before the cap was reached is taken back: a schedule's run ends `refused`, any other
message is recorded refused; before typing, a stale or missing reading is first renewed, so a
prompt waiting from before a reload is judged on a real reading, never refused only because none
was taken yet), and for raw keys (`session.input`, `muster keys`) sent on such a chain to an
OpenRouter session, with one alert per cap per day; a run already going finishes, and
what the human types is never blocked. Spent is read from OpenRouter's `GET /api/v1/key` with the
daemon's own key (passed to curl as a config on its stdin, never in an argument, the environment,
a log or a reply): `usage_daily` (OpenRouter's UTC day) for the overall cap; per agent (an
estimate), each rise in `usage` between two readings goes to the OpenRouter agents that were in a
turn in between (from every session state change and every prompt submitted, so no turn is too
short to see; split evenly when several were), or to `other` when none was. A rise across 00:00 UTC
counts toward the new day only up to its `usage_daily`. The key is read while an OpenRouter agent
works or has prompts waiting (at most every minute, and once when the last turn ends), before an
unattended message when the last reading is over a minute old or from another UTC day, and when
the settings are read; never while they are idle. With no reading of today in the last 15 minutes
(OpenRouter unreachable, or an answer without a usable `usage_daily`, which fails the reading),
or no key in this backend at all (an OpenRouter agent from an earlier backend can still be running
with its own), unattended work on OpenRouter is refused too. Each OpenRouter run's launch record
keeps a one-way fingerprint of the key it was launched with (a salted SHA-256, 64 bits; never the
key); a running agent whose fingerprint isn't that of the key this backend reads (a reload with
another key) is refused unattended work until it restarts ("Start fresh"). Kept in `runtime_state`
`openrouter-spend`. Why this source: it is what OpenRouter bills (cache discounts, reasoning
tokens and the provider it routed to included), for every request through the key; the CLIs don't
report OpenRouter's price, and the per-generation stats endpoint
(`GET /api/v1/generation?id=…`, `total_cost` in USD) needs generation ids that Claude Code and
Codex don't show. Sources (checked 2026-10-21):
[limits and the key endpoint](https://openrouter.ai/docs/api/reference/limits),
[generation stats](https://openrouter.ai/docs/api/api-reference/generations/get-generation).
guess: one credit is one dollar, as OpenRouter's dashboard shows it.

Store migration v21 adds `schedule_runs.parent_run`, `step`, `agent_id` and `event`, keeps
timed slots (`scheduled`, `catch_up`) unique per schedule, and adds `notes.triggers`. Debug builds
only: `MUSTER_TEST_TRIGGER_DELAY_MS` replaces a note's quiet minutes, `MUSTER_TEST_WATCH_EVERY_MS`
the git and GitHub intervals, `MUSTER_TEST_GH` the `gh` program and
`MUSTER_TEST_OPENROUTER_KEY_URL` the key endpoint (http allowed there).

### Agents' proposals and reminders, the file trigger (Phase 3)

Code: `src/schedules/agent.rs` (the agent tools and the estimate), `src/schedules/triggers.rs`
(files). The agent side is MCP (docs/MCP.md "Schedules"); this is the client side.

```ts
// Added to Schedule:
//   made_by: { agent_id, agent, kind: "proposal" | "reminder", reason, at, approved_at: number | null,
//              replaces?: { id, name, gone, paused } | null } | null
//            // null: the human made it. A proposal with approved_at null waits for approval.
//   estimate: { runs_per_week: number | null, max_per_day: number | null,
//               billing: "claude_subscription" | "openrouter" | "codex" | "other",
//               recent_unattended_7d: number, lines: string[], text: string } | null   // agent-made only
//   status: also "proposed" (waiting for approval: it has no next_run and never runs)
//           and "held" (made or widened outside Muster's window: waits the same way)
//   held: { what: ("made" | "changed" | "resumed" | "unskipped" | "renewed")[], at: number,
//           why: string } | null   // what was done outside the window, waiting for the owner's click
//   estimate is also set on a held schedule
// Another kind of When / WhenInput (origin webhook, like every trigger):
type FilesWhen = { kind: "files"; folder: string /* absolute, links resolved */; pattern: string | null /* "*.pdf": * and ? on file names */;
                   recursive: boolean /* up to 3 levels down */; quiet_min: number /* 1..120, default 2 */ };
// WhenInput also takes folder as "~/…"; pattern "" or "*" is none.
// Added to ScheduleSettings: watch_folders: string[]  // folders file triggers may watch; [] (the default): none
```

| Method | Params | Result |
|---|---|---|
| `schedule.approve` | `{id, seen?}` | `Schedule`. The owner approves an agent's proposal or a held schedule: checked again as if made now (its agent, and every step's, still takes the work; a one-off's time hasn't passed: otherwise refused, to edit or dismiss), then it runs like any schedule from its next time. A proposal that names a schedule it replaces (`made_by.replaces`) pauses that one in the same step, saved together with the approval; the result then has `replaced: {id, name, paused, gone?}` (`paused: false, gone: true` when it was removed before the click, which doesn't stop the approval), and a notice names it. A Claude subscription agent's 7 days start now for a proposal, a held new schedule or a held renewal, and stay as they were for a held change. `seen`: the `updated_at` the owner looked at (the UI sends it); a schedule changed since is refused. **Only a click in Muster's window** (below). Refused everywhere else: `/api/rpc` and so the CLI, a WebSocket without a window or the UI's origin, a paired device, an agent's session or an agent-driven shell (`from_session`), a client run inside a session, a connection whose program can't be told. See docs/SCHEDULING_PLAN.md "Approval and its limits" for what that does and doesn't stop. Dismissing is `schedule.remove` with `waiting`. |
| `schedule.propose` | `{from_session, prompt, reason, cron? \| at? \| in_minutes?, agent?, name?, tz?, conversation?, quiet_hours?, daily_cap?, starts_at?, ends_at?, max_runs?, note_id?}` | MCP `propose_schedule`'s result. Only from an agent's own session (`muster schedule propose`): it runs that tool as the agent (its rules, rate limit and audit). Anyone else is refused. |
| `schedule.remind` | `{from_session, prompt, in_minutes? \| at?, name?, tz?}` | MCP `set_reminder`'s result, likewise. |
| `schedule.pause` / `schedule.remove` | from an agent's session (any session that isn't a shell; for `schedule.pause`, also a shell an agent typed into) | Run as its MCP `pause_schedule` / `delete_schedule`, with that tool's rules (pausing only: `on: false` stays the human's). |
| `schedule.settings.set` | also `watch_folders: string[]` (the whole list; existing folders, `~/` allowed, made absolute with links resolved; not `/`; at most 20) | `ScheduleSettings`. Removing a folder stops the file triggers inside it: their waiting events go, their prompts still in an agent's queue are taken back, and a run due is `skipped`. |

**Held** (fix round 2). A click in Muster's window is a call over a WebSocket that came in with the
client token and an `Origin` of the UI (`http://127.0.0.1:<port>`, `localhost`, `tauri://`,
`wry://`), that holds a window (`window.claim`), names no `from_session`, and whose program is
known and outside every session: the socket's holders found in `/proc`, none of them descended
from a session's process. Only the processes seen holding the socket decide; when none is seen, the
owner's processes whose descriptors can't be read count as possible holders, judged by their
parents (fix round 3: a hidden program that doesn't hold the connection no longer decides for one
a process is seen holding). A program that can't be told (no `/proc`, as on macOS; the
connection not listed; no holder found; a lookup error) is not the window. Anything else is
outside the window, and there:

| Call | From outside the window |
|---|---|
| `schedule.create` | Made, but held: `status: "held"`, `held.what: ["made"]`, no `next_run`. At most 10 new held schedules wait at once (counted with the insert, so calls at once can't pass it); one nobody approves is removed after 7 days (decided again as it is removed: one approved meanwhile stays). |
| `schedule.update` | A change that only narrows (name, notify, quiet hours on, a new or lower daily or total cap, a new or later start, a new or earlier end, pausing) applies; any other (prompt, timing, time zone, steps, note, missed rule, conversation, quiet hours off, starting earlier, ending later, raising a cap or clearing a limit) is made but held (`changed`), and its prompts still in an agent's queue are taken back, Run now's included. |
| `schedule.pause` | `on: true` applies; `on: false` resumes it held (`resumed`). |
| `schedule.skip` | `on: true` applies; `on: false` undoes it held (`unskipped`). |
| `schedule.renew` | Held (`renewed`); the approval renews it from then. A schedule that doesn't expire is left as it is. |
| `schedule.settings.set` | Refused whole when it loosens a limit (resuming all, a higher spend cap, clearing or raising an agent's spend cap, another watched folder); tightening applies. The unattended cap and the quiet hours apply either way. |
| `note.set_triggers` | `on: true` refused; `off` applies. |
| `agent.update` | Refused: adding `schedule` or `webhook` to `accepts`, and changing the `provider` of a Claude agent that still takes scheduled or triggered work after the call or is named in a schedule (its own or a "Then…" step's): that changes whether its schedules expire after 7 days and what pays for them. Moving one to another `account_profile` applies (the owner, 21 Nov 2026). Only the owner can enable `self_handoff`, `tools_up_front` or `lead` in the window or via `/api/rpc` from a terminal outside every session. Adding to `spawn_workspaces` or enabling `lead` while the agent accepts `schedule` or `webhook` after the edit requires a window click. Anything else applies. The check and the write happen under one lock with the record as it is then, so an older edit can't put back what the owner took away. A new `working_location` is refused from outside the window too (see `agent.update`). |

A held schedule never runs (the scheduler, Run now and Skip next refuse it, a trigger isn't watched
or fired, and a run already waiting, a Run now or a "Then…" step included, is skipped before it is
sent and its prompt isn't submitted) until `schedule.approve`. Edits from the window keep it held; `schedule.remove` drops it.
`schedule.run` and `trigger.fire` stay as they were for an approved schedule: they run work already
approved, once, under the agent's caps.

A proposal is stored like any schedule with `made_by` and no `next_run`; every write to it keeps
`next_run` empty while it waits (the human may edit it before approving), and the scheduler,
Run now and Skip next refuse it. Approval requires an eligible future slot for a timed schedule. If none remains, a schedule it would replace stays unchanged. A proposal nobody approves is removed after 7 days, and a reminder
one day after it ran. Every schedule an agent made carries `estimate`: its runs in the coming 7
days within its dates, after quiet hours, daily caps and the remaining run allowance, what pays
(the agent's provider), and the caps that bound it, with the agent's unattended messages of the
last 7 days. Making a proposal sends a notice (and a desktop notification) that it waits.

**Files.** Only inside a folder in `watch_folders`, and only while the folder is still the one
the trigger was made on: it is resolved again when the trigger is made, at every look, when a run
is claimed, before it is sent and before its prompt is submitted, and a folder that is gone, was
swapped for a symbolic link (anywhere along its path, wherever the link leads) or is no longer
allowed is not read; its waiting event is dropped and its prompts still in a queue are taken back
(`watch.state` `error` with the reason). The folder is listed every 15 s while the trigger is
active (not paused, not expired): at most 5000 entries per look (more: `watch.state` `error`,
nothing read), `recursive` up to 3 levels, hidden names (`.…`), `node_modules`, `target`,
`__pycache__` and partial files (`~`, `.swp`, `.tmp`, `.part`, `.crdownload`, `.download`,
`.partial`) skipped. Symbolic links are never followed: the folder is opened with
`O_NOFOLLOW | O_DIRECTORY` and where the open handle really is must be the saved path, every
subfolder is opened through its parent's handle the same way, and every entry is looked at with
`AT_SYMLINK_NOFOLLOW`, so swapping a folder for a link while a look runs leads nowhere. A file
whose change time (ctime: set by the system on every write, rename or move into the folder) is
after the last saved look's boundary (`watch.stamp`: 2 s before that look began, not the newest
change seen, so a file changed during a look is not skipped), and that the overlap hasn't
reported already (`watch.recent`), is new or changed; with subfolders, so is every file in a
subfolder the last look didn't see (`watch.dirs`, device and inode: one made or moved in, whose
files keep their old change times). A change while Muster was off fires once after it starts, and
the first look only records. Removing a file starts nothing. An event names the folder and up to
10 changed files (`New or changed in ~/inbox: a.pdf, b.pdf (+3 more)`), quoted to the agent as
data, and is debounced like a note's (`quiet_min` after the last change). A change made while
the trigger's own agent was working, or any session handling scheduled or triggered work was,
or within 30 s after, is taken as an agent's own: recorded as seen, never an event (so a file
trigger can't feed itself or another). Who worked when is recorded from every session's state
changes (a span from entering a working state to leaving it), not seen at the looks, so a turn
that starts, writes and ends between two looks still counts; the spans are kept for an hour and
saved with the runtime state, so a backend reload keeps them (a session that worked in between
has a span to its last turn). guess: ctime is the system's clock, so a clock set back (or a
network file system's clock behind this one's) can hide changes until it catches up. What it
costs while idle: one directory listing (and a stat per entry) per 15 s. Debug builds:
`MUSTER_TEST_WATCH_EVERY_MS`, `MUSTER_TEST_TRIGGER_DELAY_MS` and `MUSTER_TEST_ABSORB_GRACE_MS`
(the 30 s) apply.

No store migration: schedule records and the settings are JSON (an older backend ignores a
`files` schedule it can't read, and keeps a proposal waiting).

## Windows, tabs and naming

A **window** is a client window; a channel is shown as a **tab** in exactly one window.

```ts
type Window = { id: number; name: string /* default: String(id) */; channel_ids: number[] /* tasks, in order */;
                open: boolean /* a connection holds it */; last_focused_at: number; created_at: number;
                layout: object | null /* v2: the frontend's split layout */ };
```

(Since v2 a tab is a session: see "Groups layout (v2)". What this section says about channels
as tabs still holds for `channel_ids`, the tasks whose window it is.)

`Channel` gains `window_id: number | null` and `auto_named: boolean`. Events:
`{"event":"window_upserted","data":Window}` and `{"event":"window_removed","data":{"id":n}}`.
`{"event":"window_taken","data":{"id":n}}` goes only to the connection whose window another page
took over (`window.claim` with `force`), and which is without a window from then on.
When a connection holding a window closes, the window is released (`open: false`), and deleted
(`window_removed`) if it has no sessions and no non-archived channels. Store migration: one window (`1`) is
created and every existing non-archived channel is put in it, in `sort_order`; existing
channels get `auto_named: false`. Channels and sessions whose `window_id` is null or points at
a deleted window are adopted by the next `window.claim` (with `channel_upserted` /
`session_upserted`).

Where new channels go: `window_id` if given; for MCP `spawn_session` creating a channel, the
caller's channel's window; else the open window with the latest `last_focused_at`, else the
lowest-id window, else a new window `1`.

**Auto naming.** A channel created without a name gets `auto_named: true` and `name` = the folder's
base name. While `auto_named`, the daemon re-derives `name` (emitting `channel_upserted` only on
change), in priority order: (1) the latest OSC title of an agent session in the
channel, cleaned: leading non-alphanumeric glyphs (spinners like `✳ ⠂ ⠐ ·`) and surrounding
whitespace stripped, ignored when empty, when it equals (case-insensitively) `claude`,
`claude code`, `codex`, `codex cli`, `agy`, `antigravity cli`, or the kind name (for shells also a shell's name: `sh`,
`bash`, `zsh`, `fish`, `dash`, `ksh`, `nu`, `tcsh`), when it looks like a path (starts with
`/` or `~`) or a `user@host` prompt; (2) the first prompt sent to the channel (`channel.create`
`prompt` or `session.send`/MCP `send_message` to one of its sessions): its first line, first 6
words, at most 40 chars; (3) the latest title of a shell session, with the same filters; (4) the
folder base name. Names are capped at 60 chars. `channel.rename` ends auto naming. A title
that is filtered out is ignored (the previous usable title stays). Titles are kept in memory;
the first prompt is stored with the channel.

**Opening a specific window.** The launcher passes the window id to the page: the native window's init script sets `sessionStorage["muster.window"]`, and browser URLs carry `&window=<id>` in the hash (`#code=...&window=3`). The frontend claims that id, keeps it in `sessionStorage`, and strips it from the URL.

**Worktrees.** `worktree` now defaults to `false`. A worktree is created at
`<data>/worktrees/<workspace slug>-<workspace id>/<channel id>` on branch `muster/<channel id>`
(deduplicated). When `channel.create` already has a name (given, or derived from its `prompt`),
the branch is renamed right away, so the result carries it. Otherwise the first time an
auto-named channel gets a derived name (priority 1–3), and on every `channel.rename` (whose
result carries the new branch), the daemon renames the branch to `muster/<slug(name)>` (deduplicated with
`-2`, `-3`...) if `owns_worktree` and the branch has no upstream (`git rev-parse
--abbrev-ref <branch>@{upstream}` fails). Failures are logged, never fatal. The worktree
directory never moves.

## Subagents

`SessionInfo.subagents` counts the built-in subagents a
Claude session is running right now (its Agent/Task tool): +1 on the tool's `PreToolUse`, -1
on its `PostToolUse`/`PostToolUseFailure`, reset to 0 on `SessionStart`, `SessionEnd`, `Stop`, `StopFailure` (a turn's end) and when the process exits, so a missed hook can't leave it stuck. Background
subagents return at launch, so only foreground ones are counted. Changes emit
`session_upserted`. The count survives application-backend replacement for the same
terminal generation and resets on an explicit terminal restart. Hook-derived state,
count, grace timestamp and reply attribution commit with the inbox cursor, so a
callback recovered after a lost acknowledgement cannot increment the count twice.

## Cold prompt cache

Muster estimates when Claude, Codex and Antigravity will need to read the conversation again at
full cost (`src/cache.rs`). It counts from `SessionInfo.last_turn_at` (Unix ms or null), the latest
model activity the daemon observed in this conversation. An older callback cannot move the clock
backwards. After an outage, the daemon uses the time the helper captured the callback
(`captured_at` in the hook inbox), or the time it reads a row from an older helper.

- Claude and Codex hooks count the model answering (`PreToolUse`, `PermissionRequest`), a
  turn's `Stop`, Codex's `notify` `agent-turn-complete` (not its title-generation turns). A
  subagent's hooks (`agent_id`) don't count (its own cache), nor does `StopFailure` (a rate limit
  or auth error may never have reached the model), `UserPromptSubmit` or `PostToolUse`.
- Antigravity's `state` callback counts when work starts (`working`, `thinking` or `tool_use`)
  and when work gives way to idle or a tool approval. Muster follows the callback even while a
  dialog covers the terminal. Startup, sign-in, errors, repeated idle reports and
  `UserPromptSubmit` leave the clock alone. A change of conversation ID clears the old clock.
- Until the CLI reports state through hooks, Muster uses screen transitions into or out of
  `working`. Timers, process exits and the temporary `working` state used to check a saved
  dialog during recovery do not count.

The clock is null for shells and before the first turn. A fresh run or Claude's `SessionStart`
with `source: "clear"` (`/clear`) clears it. Resuming keeps it across runs, including Claude's
`--resume` or `--continue` (`-r<id>`, `-r <id>`, `--resume=<id>`, `-c`), Antigravity's
`--conversation <id>`, `--conversation=<id>`, `--continue` or `-c`, and Codex's saved thread
(`codex resume … -- <id>`).

Muster stores the clock with the session (migration v20). On recovery, a resting Claude or
Codex session with a task title and a missing clock gets its saved `state_since` as an estimate.
Antigravity titles can appear before the first turn, so Muster waits for activity instead.
Migration v39 clears older Antigravity clocks once, including those saved for closed tabs.
Earlier versions could record an initial timestamp but missed later turns reported by callbacks.
The next observed turn starts the clock for the existing conversation.
When a task closes, Muster saves each named agent's clock and resume ID together
(`runtime_state` `agent-turn:<agent>`) and restores the clock on resuming the same conversation.

`SessionInfo.cache_ttl_min` is the lifetime that applies to the run, and
`SessionInfo.cache_cold_at` = `last_turn_at` + that lifetime. Both are null for shells,
when `cache_warn` is off or when Claude disables caching. Before the first turn, the lifetime
still applies and `cache_cold_at` is null. A lifetime of 0 means the session stays warm and
`cache_cold_at` stays null. Claude's lifetime also follows its launch
environment (read at each start, and from the saved launch after a backend restart; credentials
are only tested for being set, never read or stored):

- `DISABLE_PROMPT_CACHING`: no cache, so no warning; else `FORCE_PROMPT_CACHING_5M`: 5 min; else
  `CLAUDE_CODE_PROMPT_CACHE_TTL` (`5m`, `1h`); else `ENABLE_PROMPT_CACHING_1H`: 60 min.
- Otherwise a Claude on its subscription launched with `ANTHROPIC_API_KEY`,
  `ANTHROPIC_AUTH_TOKEN` or `CLAUDE_CODE_USE_BEDROCK` / `_VERTEX` / `_FOUNDRY` bills the API and
  gets `cache_ttl.claude_openrouter` (the API's 5 min), like OpenRouter. guess: a key set only in
  Claude Code's own settings (`apiKeyHelper`, `settings.json` `env`) is not seen and counts as the
  subscription.

Derived, not stored: every session follows a `prefs.set` at once (`session_upserted` for each
that changed). A session is **cold** while it waits (any state but `working`, `starting` and
`exited`) and now >= `cache_cold_at`.

Anthropic and OpenAI refresh the cache on each request that reads it, and Claude Code
itself treats the cache as warm "for one cache TTL after Claude Code last sent a request in this
conversation or Claude last responded" (https://code.claude.com/docs/en/prompt-caching). The
end of the last turn is the newest request the daemon can observe.

Default lifetimes (`prefs.cache_ttl`, minutes, 0 = never cold; researched 2026-10, Codex 2026-11-08):

| Key | Default | Source |
|---|---|---|
| `claude` (Claude Code, subscription) | 60 | Claude Code asks for a 1-hour cache for the main conversation while within the plan's usage (5 min on usage credits); `promptCacheTtl` / `CLAUDE_CODE_PROMPT_CACHE_TTL` change it. code.claude.com/docs/en/prompt-caching |
| `claude_openrouter` (OpenRouter, or an API key) | 5 | Anthropic's API default is 5 min; 1 h only when Claude Code is set to ask for it (`ENABLE_PROMPT_CACHING_1H`, `promptCacheTtl: "1h"`). platform.claude.com/docs/en/build-with-claude/prompt-caching, openrouter.ai/docs/features/prompt-caching |
| `codex_chatgpt` (Codex logged in with ChatGPT) | 0 (never) | OpenAI's Codex lead, 8 Nov 2026: "for logged in users across Codex & Work we keep cache forever and you don't have any penalty for coming back to an old conversation or resuming after a few hours" (x.com/thsottiaux). The CLI requests no lifetime (openai/codex `prompt_cache_ttl: None`). Codex on an API key can't be told apart without reading its credentials; it would get the API default of 30 min (a 12 h option exists; Codex doesn't ask for it). developers.openai.com/api/docs/guides/prompt-caching. Replaced `codex` (30, a guess) on 8 Nov 2026: a saved `codex` is ignored. |
| `codex_openrouter` | 30 | OpenAI's minimum cache lifetime for GPT-5.6 and later ("a minimum 30-minute TTL by default"); OpenRouter keeps routing a conversation to the same endpoint for 60 idle minutes ("Sticky sessions expire after 60 minutes of inactivity"; read 2026-11-08, it said 10 before). A saved 10 stays until changed in Cache warning settings. openrouter.ai/docs/guides/best-practices/prompt-caching |
| `antigravity` | 60 | Muster assumes one hour for all Antigravity models. The CLI does not report cache expiry. |

`prefs.get` and `prefs.set` carry `cache_warn` (bool, default true) and `cache_ttl` with the keys
above. Each value is a whole number from 0 (never cold) to 1440 minutes. Older saved preferences
get 60 for `antigravity`. A call such as `prefs.set {cache_ttl: {antigravity: 90}}` changes only
the fields given. An out-of-range value or unknown key rejects the whole call.

Antigravity uses the same cold send and wake warnings as other agents, and the cold-answer rule
(docs/MCP.md "Questions for the human": answers and card results start a cold, large conversation
fresh), and idle agent resets while it is asleep. Its cache estimate does not enable automated
messages.
Measured on this machine's transcripts (10 Nov to 17 Dec 2026, requests of 30k tokens and over):
after 30 to 55 idle minutes 85% of Antigravity requests still read 80% or more from cache, after
65 to 120 minutes 49%, after 2 to 6 hours 6%, after 6 hours none.

**Cold sends.** When the injector submits a prompt Muster delivers (an agent message, a
schedule run's message, panel events; not the human's own `session.send`) to a cold session, it
is still delivered, and recorded just before Enter is pressed (so a crash right after can't leave
it unmarked): the agent message gets `cold_idle_ms` (how long the agent had been idle; also on
the `agent_message` event and in a schedule run's `message`), and the channel's timeline a
`system` event `{text, level: "info", cold_start: {session_id, idle_ms, msg_id, panel}}`. A retry
of the same delivery (its message, else its panel batch, else its text) is recorded once
(`runtime_state` `cold-send:<session>`).

### Idle agent resets

With `prefs.auto_reset` on (off by default; changed only by a click in Muster's window, see
`prefs.set`), the backend looks at the named agents every 5 minutes (`src/auto_reset.rs`) and
gives a resting Claude or Antigravity agent with a very large conversation a new one by itself. The rule is the
cold-answer rule (docs/MCP.md "Questions for the human"; one function, `relay::rule_verdict`) with
one more line: resting (idle with an empty input queue and no sub-agent, background task or
just-typed turn under way, or asleep), nothing else on its way to it, nobody typing into it, no
reset, account move or self handoff already due, no prompt of the human's own taken in by it in
the last 24 hours, its size known (from Claude's status line or Antigravity's usage report), and either cold (past `cache_ttl`) and at
least 100,000 tokens, or warm, resting at least 15 minutes since its last turn (a follow-up
within minutes belongs in the conversation that knows the work) and at least 200,000 tokens.
Answers to questions keep warm conversations. Codex agents, agents of unknown size and plain
sessions: never. Each agent is decided under the same per-agent lock as an answer and the start lock.

Antigravity agents are reset only while asleep. agy reports no background tasks, so a running one may
have a command under way that Muster can't see, and stopping it would end that command. The agent's
own sleep setting (`sleep_after_min`) or the human's Sleep puts it to sleep; the next look resets it
there. Its size is kept with the id of the conversation it was reported for and counts only while the
agent resumes that conversation, so it survives a sleep, a backend restart and a failed wake, and
never passes for another conversation's. A size reported without a conversation id (by an older
helper) is shown by `agent context` but never leads to a new conversation, here or with an answer. It is
unknown when reported over 10 minutes before the agent's last turn. The `antigravity-messaging` setting plays no part: nothing is typed or sent.

**Not covered: an Antigravity agent that works in a repository** (`working_location` other than `home`). Started there,
agy gets its memory/ folder but not its home's `AGENTS.md`, which says to read it, and a reset leaves
Antigravity no note, so the new conversation would start without its notes. It keeps its conversation.
An answer can still start it in a new one, since the answer's own text says to read the notes, and a Claude agent is
reset wherever it works: its persona goes with it. `hello.capabilities.auto_reset_kinds` lists the
kinds a backend resets (absent from older ones: Claude only).

- A running Claude agent is put to sleep first, as `agent.sleep` does ("Sleep and wake"): the last
  check and the stop are one step against keys typed, messages and prompts on their way, and keys
  typed in the last two minutes keep it. After a backend restart, text in its input box that the
  backend didn't see typed (a draft can't be told from Claude's suggestion) keeps it.
- Asleep (just put to sleep, or asleep already), it is checked again, and while `auto_reset` is
  still on (checked under the lock `prefs.set` takes, as is the sleep's claim: once Off is saved,
  no reset claims an agent, and none forgets a conversation; one that claimed it just before keeps
  it asleep in its conversation) its conversation is forgotten: `resume_id` null, and then its session's
  `last_turn_at` and `cache_cold_at` null (nothing to re-read). Hooks from the stopped run of an
  asleep agent with no saved conversation (only a reset leaves one so: a sleep needs one) never
  change it, also when replayed after a backend restart (and, in memory, the stopped run is fenced
  before the conversation is forgotten, for a hook handled at that moment or during the wake). Whatever wakes it next starts a new conversation; no
  start is spent now. A backend restart between the sleep and this step leaves it asleep in its
  old conversation, for the next sweep.
- It leaves a Claude agent one quiet message from `muster` (origin `human`, hop 0; docs/MCP.md "Quiet messages"):
  `Muster started you in a new conversation while you were idle, because <why>. Read your memory/
  notes first, before anything else.` It never wakes the agent, arrives as context when its next
  turn starts, and expires unshown after 7 days like any quiet message. The agent's accepted
  origins, daily message cap and waiting quiet messages (fewer than 20) are checked before
  anything stops: an agent that couldn't take it keeps its conversation, and nothing is recorded.
  Antigravity takes no quiet messages, so its reset leaves none (`note_msg` null) and skips these
  checks; its home's `AGENTS.md` tells every new conversation to read its memory/ notes first.
- The agent's tab gets a `system` event `{text, level: "info", auto_reset: {agent, agent_id, why,
  size_k, stopped, note_msg}}` and the window a notice, text `Idle agent reset: <name> is asleep,
  and its next start is a new conversation, because <why>. Whatever wakes it starts the new one;
  its memory/ notes are kept.`

## Groups layout (v2)

The UI's structure is window → channel → split groups → tabs. A session still belongs to a
window directly. A channel holds folder, worktree, permissions, port block and name; its
`window_id` is its default window for new sessions and what `Window.channel_ids` lists. A
channel with tabs in multiple windows has a separate split layout in each window. UI protocol
2 stores `{v:2, active, layouts, sidebar, drawers?, rail?, pinned?, previous?}` in `Window.layout`.
The optional `rail` holds `{side: "left" | "right", hidden: boolean, width: number}`. Width
defaults to 310 pixels and is clamped to 260–440. Add-on pins remain. The UI removes
legacy Questions and PR pins and collapses empty splits. Open detail tabs use
`-(kind × 2^50 + id)` with kind 1 for actions, 2 for questions and 3 for PRs.
`previous` preserves the old window tree during migration. Notes gain `channel_id` in store migration v26.

- `SessionInfo.window_id: number | null`: the window the session is a tab in. Store migration
  v5: every existing session gets its channel's `window_id`; windows gain a `layout` column.
- Where a new session goes (`session.spawn`): `window_id` if given (must exist); else the
  parent session's window (`parent_id`: MCP `spawn_session` sets it to the caller, so an agent's
  new sessions land in the caller's window); else the channel's window; else where a new
  channel would go ("Where new channels go", which may create window 1). `channel.create`'s
  first session gets the channel's window. MCP `spawn_session` with `new_channel` puts the new
  channel in the caller's window (its own, else its channel's), also when `new_channel.workspace`
  names another workspace.
- `Window.layout: object | null`: opaque JSON owned by the frontend (channel selection, per-channel split trees and sidebar state),
  in `hello` `windows[]` and every `window_upserted`. `window.set_layout {id, layout}` → `{}`
  with no event. Stored as JSON: the content round-trips, object key order may not (keys come
  back sorted), as with `channel.set_layout`.
- **Channel folders** are shared by every window, as the channel order is: `hello.channel_folders`
  and the `channel_folders_changed` event carry `{folders: [{id, name, collapsed, members}],
  revision}`, `members` being channel ids (their order is the channels' own).
  `channel.set_folders` replaces the whole list. With `revision`, it is refused if the folders
  changed since that revision; the client makes its change again on the newer list, so two windows
  never undo each other. `channel.folders` (`{}`) returns the folders as they are now, for a client
  that was refused without having heard of the change. The client picks a new folder's id at random
  (up to 2^53 - 1), so two windows that each add one never pick the same. No change may add folders past
  200. Each has its own positive id and a name (cut to 100 characters); a channel that is archived, unknown or already in an earlier folder is left out.
  Backends before this kept folders in each window's `layout.sidebar.folders`: the first start with
  none saved copies those, the lowest window's first, then other windows' folders with another name
  (under a new id where theirs is taken). A channel filed by two windows goes where its own window
  filed it. All of them are kept, even past 200 (the log says so). Clients of an older backend (no `hello.channel_folders`) still use the layout. Not sent
  to paired devices.
- `session.set_window {id, window_id, from_window_id?}` → `SessionInfo`. Unknown window or
  session: error. With `from_window_id`, refused (`session N is no longer in window A (now in
  B)`) unless the session is still in that window. Moving to its own window is a no-op (no
  event). Otherwise emits `session_upserted`. The session stays in its channel (task), and
  keeps its process. The task's window **follows its tabs**: it becomes the new window when all
  its sessions are there, or when none of them is left in the task's window (so a task never
  holds on to a window without any of its tabs); then `channel_upserted` and `window_upserted`
  for the task's old and new windows. The window the session left, and the task's old window,
  are deleted (`window_removed`) when nobody holds them and they have no sessions and no
  non-archived channels.
- `window.claim` without an id takes the lowest-id unheld window with sessions, open panels
  or non-archived channels, including channels whose last terminal was closed; a released window is deleted only when it has no sessions and no
  non-archived channels (also at daemon start, for every window).
- Removing a channel's last session (`session.remove`) or failing to start a new session
  (`session.spawn`) leaves the channel open, along with its panels and notes.
  `channel.archive` closes the channel and all sessions and removes its panels;
  notes remain accessible through Notes. While sessions remain, the channel's default window
  follows them as above; after the last one is removed, it retains its current default window.
- `session.move` (between channels) doesn't change the session's window.
- **Hidden agent tabs.** `SessionInfo.hidden: boolean` (store migration v16, default false):
  a named agent's tab the human closed (`session.hide`; the UI's tab close does this for agent
  tabs). The session runs on with `window_id: null`, receives messages and keystrokes as
  before, and is never adopted by `window.claim`. When none of its channel's sessions is left in
  a window (all hidden), the channel's `window_id` becomes null too (`channel_upserted`, then
  the old window's update or `window_removed`), and `window.claim` doesn't adopt that channel
  either. `session.set_window` (and `channel.move`) clears `hidden`; the channel then follows its
  tab as above. Kept across backend reloads and restarts. Every `session_upserted` is published
  under the lock that made the change, so events reach clients in the order the changes were
  made (a hook's state change can't re-show a tab hidden just before). `muster ls --json` and
  `muster move` keep a hidden session's null window. `session.kill` stops a hidden agent
  like any session (its tab stays hidden, now exited); `session.remove` and `agent.remove` remove
  it.
- `channel.move` stays for API clients: it moves the task and all its sessions to the window.
- `muster ls` shows each session's own `window_id`; `muster move <target> --window N` calls
  `session.set_window`.

## Antigravity

### Automated messages

`antigravity-messaging` (`prefs.antigravity_messaging`, off by default and after an upgrade) decides
whether Muster types automated prompts into Antigravity agents and sessions (src/agy_switch.rs). While
it is off, Muster refuses each of them with one reason, at its entry, before anything is stored,
queued, spawned or woken: agent messages (`agent.ask` and the MCP message tools, whoever sends them),
`session.send` and `session.input` with a `from_session` (the CLI inside a Muster session),
`session.spawn` and `channel.create` of an Antigravity session (with or without a `prompt`) with a
provenance or `from_session`, `agent.start` of an Antigravity agent (or one switching to it), schedule, reminder and trigger runs (refused when they fire), answers to questions and
pull request card results, replies typed into an asker, waiting messages handed over at a kind switch
(marked expired and refused, so they never land later), panel event batches (left with their panels),
and wakes of an asleep Antigravity agent for any of these (and for a panel click). The prompt queue
checks again (src/inject.rs): an automated item for an Antigravity session is refused to its sender
when its queue is kicked, before it is typed, and right before Enter; turning the setting off takes
back every automated item already waiting. Untouched: the owner's keys in the tab, approvals,
interrupts, and Muster's own `/mcp` and `/clear` startup commands for agy (commands to the CLI, not
messages to the model). A call without `from_session` (`session.send`, `session.input`, and
`session.spawn` or `channel.create` of an Antigravity session, `agent.start` of an Antigravity agent)
still goes while it is off, but only from the owner, shown by its connection, since any program inside a session can
leave `from_session` out: a paired device (the phone), a WebSocket of Muster's window (the checks
`schedule.approve` makes), or `/api/rpc` from a program outside every session's process tree and
control group (`rpc::owner_terminal`, as for `--lead on`). Anything else, and a connection Muster
can't place, is refused with the same reason and why. See `antigravity_messaging.set` and docs/MCP.md
"Messages to Antigravity".

### Launching

Session kinds are `claude`, `codex`, `shell` and `antigravity`. In the tab's folder, Muster launches

```text
agy --settings=<session>/antigravity-settings.json --add-dir=<session>/antigravity-workspace <mode> [extra args]
```

(`--prompt-interactive=<prompt>` only when the workspace is omitted, below.)

The extra arguments allowed are `--model`, `--effort`, `--continue` (also `-c`) and
`--conversation`. A resumed launch receives its initial prompt once idle. The environment
includes `AGY_CLI_DISABLE_AUTO_UPDATE=true`, `AGY_CLI_HIDE_ACCOUNT_INFO=true` and
`AGY_CLI_OSC7501=off`. Antigravity uses its own login. Its catalog (`agent.models`) lists base
model names with the levels agy accepts for each: the Gemini models, the three Orchestrators (no
effort), Claude Opus 5.5, Claude Sonnet 5.5 and GPT-OSS 120B. agy resolves `--model claude-opus-5-5
--effort high` to its `claude-opus-5-5-high` slug (agy 1.5.13, 25 Nov 2026). A custom model (such as
a full slug) or explicit effort is also accepted.

The private settings file holds a title command, `muster hook antigravity state`, and, when
Muster's MCP server is supplied, a `permissions.allow` list: the user's own allow rules from
`~/.gemini/antigravity-cli/settings.json` plus `mcp(muster/*)`, so Muster's tools (and no other
server's) run without an approval prompt in every mode, as for Claude. agy 1.5.13 replaces the
user's `permissions.allow` list with the one in `--settings` for the session (checked 23 Nov
2026; its `ask` and `deny` lists still apply and still win), which is why the user's rules are
copied in. They are read at each launch; a missing or malformed file adds none.
The helper forwards only a validated `agent_state`, boolean `tool_confirmation_pending`
and a valid conversation ID as `session_id`. It drops account and usage fields before
the durable inbox or HTTP transport. Separately, it sends the plan quota's four allowlisted
buckets, as numbers only, and the conversation's id to `POST /usage/antigravity` (above); nothing else of the input. The `state` event updates the tab and supplies
the ID for `--conversation` on restart. Set `MUSTER_ANTIGRAVITY_SETTINGS=0` on the
daemon for screen detection alone. Once a callback arrives, it controls working and idle.
Visible dialogs take precedence. A trust or settings dialog needs an answer in the terminal.

Muster supplies its bearer-authenticated MCP server through a private
`antigravity-workspace/.agents/mcp_config.json` in the session directory. Set
`MUSTER_ANTIGRAVITY_MCP=0` on the daemon to omit that folder (and the allow rule, and the owner's
guards below, which live in it). A named
agent working in a project also gets its `memory/` directory as an added directory.

agy loads MCP tools lazily (1.5.13 and 1.6.4): the model gets each server's tool names, a schema file per
tool that it reads without a prompt, and one generic `call_mcp_tool` (ServerName, ToolName,
Arguments), not a tool per MCP tool; plan mode keeps it. The exception is a tool that `tools/list`
marks `_meta["antigravity/alwaysLoad"]: true` (for an agent with `tools_up_front`; docs/MCP.md
"Message tools up front"): the model gets it as a tool of its own, `mcp_muster_<tool>`. agy reads
rules from an added directory, so the same private workspace holds `.agents/AGENTS.md`: Muster's
tools are on server `muster`, called directly when loaded up front and with `call_mcp_tool`
otherwise; which of them to use instead of agy's built-in `invoke_subagent`, `run_workflow`,
`swarm`, `ask_question`, `schedule` and `send_message`; and a muster message is answered with
`reply` (agy's callbacks carry no final message). An Antigravity agent's generated persona says the
same (`reply` directly as `mcp_muster_reply` if it has that, else through `call_mcp_tool`); one
written before this is updated once at its next start.

Muster also appends the owner's `~/.claude/CLAUDE.md` after the tools note in
`.agents/AGENTS.md`, for every model: a Gemini agent gets the same rules as a Claude one
(before 5 Dec 2026, only `claude-*` models did). With MCP disabled, a separate rules-only
added directory holds the file.

Set `MUSTER_ANTIGRAVITY_RULES` on the daemon to select another UTF-8 file, or set it
to `off` to omit the copy. Muster reads it once per launch. A missing file is optional.
The rules and the tools note share agy's 24,000-byte limit for one file, so near it Muster writes a
shorter note: rules of up to 23,174 bytes always fit. With MCP disabled there is no note and they have
all 24,000, and rules agy already has from `~/.gemini/AGENTS.md` aren't copied, so only agy's own
limit holds for them.
A symlink, special file, text that isn't UTF-8, or a file too large for that refuses the launch: the
session doesn't start, so it never runs on a cut copy. The error shows in the tab ("restart
failed"), the spawn answer, the schedule run, or for an autostart in a warning notice and the daemon
log. It names the file and the way out, pointing `MUSTER_ANTIGRAVITY_RULES` at another file or
`off`; for a too-large file also its size, the limit and "trim the file". Muster copies the Markdown
literally, without expanding Claude Code `@path` imports.

agy loads MCP servers only when a turn starts or `/mcp` opens, and a conversation opened
before they loaded never gets their tools (the one it opens at startup never has them; one
opened later, or a resumed one, does). So a launch with the private workspace that resumes no
conversation passes no `--prompt-interactive`: before any other prompt Muster types `/mcp`
(waits up to 15 s for `✓ muster` in that panel), Esc, then `/clear`, and only then the first
prompt and anything queued. It does this only on an unused startup screen with an empty input
box; once a turn shows (the human typed first), the step is dropped. The input box is read with
"? for shortcuts" under it, with only the status line under it (agy hides the hint while the box
holds text), or with agy's command menu under it (a typed `/command`). The accept-edits
placeholder counts as empty, like the auto and plan ones.

Both a running turn and the command menu can show `esc to cancel`. Muster treats it as the
menu's footer only when the complete `↑/↓ Navigate · enter Select` hint (optionally followed
by `· tab Complete`) ends immediately above it and a slash command is visible in the box or
in the results above the hint. Both screen readers allow the results and hint to wrap across
the space between the last rule and the footer. A Working callback still blocks delivery.

When the box shows a slash command, Muster checks it against the queued text (ignoring
whitespace for line wrapping) and checks for human input since the paste. It checks the
same input sequence again under the terminal queue lock before enqueueing Enter, including
on a retry. A human edit that gets there first stops Enter.

Between the box and its footer agy can draw ruled blocks of status rows (`● [00:52:20] 25m
timer running` while a timer runs): the box is the nearest ruled block above them with a `>`
prompt line; at most four such blocks are passed, each one to three indented rows that start with
a symbol, and above them a draft's further lines must be indented or blank (a paragraph break),
with no blank last line.

**The owner's guards** (src/agy_guard.rs). Claude Code `PreToolUse` hooks the owner registered
(a guard that stops private details leaving the machine, one that refuses unclear cards) run for
Antigravity agents too. At each launch with the private workspace, Muster reads the command hooks
under `hooks.PreToolUse` and `hooks.Stop` of `~/.claude/settings.json` (or of the Claude Code settings file
`MUSTER_ANTIGRAVITY_GUARDS` names on the daemon; `off` for none) and writes them, with the tab's
folder, to `<session>/antigravity-guards.json` (outside the agent's workspace), and an agy hook
file `antigravity-workspace/.agents/hooks.json` (agy 1.5.13 loads it from an added directory, at
the start of the session) that runs `muster hook antigravity guard <that file>` before agy's
`run_command`, `call_mcp_tool`, `read_url_content`, `search_web`, `write_to_file`,
`replace_file_content`, `multi_replace_file_content`, `ask_question` and every `mcp_muster_*`
(a Muster tool loaded up front, which agy calls without `call_mcp_tool`). The command maps the
call to Claude Code's tool and arguments (`Bash` `{command}`, `mcp__<server>__<tool>` with the
call's `Arguments`, or for `mcp_muster_<tool>` its own arguments without agy's `toolSummary`,
`WebFetch`, `WebSearch`, `Write`, `Edit`, `MultiEdit`, `AskUserQuestion`),
runs each guard whose matcher names that tool (`|` or `,` lists, `.*`; any other regular
expression, grouping too, runs the guard, which checks the tool itself), unchanged and in parallel, with Claude Code's
`PreToolUse` input on stdin, in the tab's folder with `CLAUDE_PROJECT_DIR` set to it, and reads
the answers as Claude Code does: exit 2 or `permissionDecision: "deny"` refuses (agy shows the
agent "tool call denied by pre-tool hook: <reason>"), `"ask"` asks the human every time
(`force_ask`), and a guard that fails or passes its timeout lets the call go on. It always answers
agy with JSON within the slowest guard's timeout (agy 1.5.13 blocks a call whose hook fails);
when it can't read agy's input or the guard list it asks, and when a guard's answer on stdout is
past 1 MiB, or rewrites the call (`updatedInput`, which agy can't take). No guards configured: no
guard list and no `muster-guards` entry; the hook file is still written for `muster-prompt`.

**MCP card guards.** Independently of client hooks and launch snapshots, the
daemon rereads the global settings for each `post_question`, `post_pr`, `post_card` and
`update_card` call from any MCP client. These default to `~/.claude/settings.json` and
follow `MUSTER_ANTIGRAVITY_GUARDS` (path or `off`). For Codex callers, a file set in
`MUSTER_CODEX_GUARDS` adds its checks even when client hooks are disabled. Identical paths
are read once. Setting the Codex override to `off` leaves global checks in force.
Unreadable or invalid settings and more than 32 combined PreToolUse commands refuse
the write before matcher filtering. A missing default file is optional.

Matching commands run in the caller's channel folder
with `CLAUDE_PROJECT_DIR` set to that folder and a limited environment for paths, locale,
user and terminal settings. The hook receives `tool_name` set to `mcp__muster__<tool>` and
an object as `tool_input` (only the supplied patch for an update). In string values, CR and
CRLF become newlines and other control characters except newline and tab are removed.
Only the optional card writer sets
`muster_card_writer: true`; its guards run in the writer's folder with the daemon's environment.
A guard that can't start, times out or exits with a code other than 0 or 2 refuses the card. Both `deny` and `ask` return a tool error with the reasons before
the card is saved or published. The refusal itself is kept in the `blocked_events` ledger (see
[MCP](MCP.md), "Blocked work"). A client hook can also run the same command locally.

**Hop limit in the timeline.** When the hop limit stops an agent's message, reply, keys or new session, the
channels it is about get a `system` event with `text`, `level: "warn"` and `hop_limit: {from,
from_session, to: string|null, tool, origin, hop, max, quiet}`. `quiet: true`: a reply that is kept as
an end-of-chain note and wakes nobody. `tool` is the MCP tool, also for `muster new` (`spawn_session`), or
`muster keys`. See [MCP](MCP.md), "Hop limit".

**Prompt attribution** (`muster-prompt` in `antigravity-workspace/.agents/hooks.json`). At every
launch with the private workspace, Muster registers a `PreInvocation` hook running
`muster hook antigravity UserPromptSubmit`. It always answers agy with `{}` on stdout and exits 0.
Only the first invocation of an explicit user turn (`invocationNum == 0` and the newest step in
`transcriptPath` is `USER_INPUT` / `USER_EXPLICIT`) is forwarded, stripped to `prompt` and
`session_id` (excluding mid-turn tool steps, `Stop` continuations and system wakeups). On the
daemon, it feeds the same `UserPromptSubmit` attribution path as Claude and Codex: direct human
typing into an Antigravity tab resets origin/hop back to `human` / `0` and updates
`human_prompt_at`, while an envelope-bearing agent message keeps its chain and an unconfirmed hook
never lowers provenance on its own.

For Stop hooks, the same hook file registers one `muster hook antigravity stop <list>`
handler. It gives each command Claude Code's Stop input, including the conversation ID,
working directory, and the `stop_hook_active` flag from agy's `continuationActive`.
The guard inherits `MUSTER_SESSION_ID` and, in a spawned session,
`MUSTER_PARENT_SESSION_ID`. Its `transcript_path` names a
private temporary JSONL file in the session directory. It contains the last explicit user
request, assistant text, tool calls with their arguments, and tool results from that turn.
Each row has a `timestamp` (RFC 3339, UTC): the step's `created_at`, else its `timestamp`, else
(for a full transcript) the compact step's. A step without a valid one has the last time before
it in the turn, else the turn's first, else the current time.
Muster reads up to 16 MiB from the end of the CLI transcript and uses the matching full
transcript when agy marks fields as truncated. The temporary copy is removed after the hooks run.

Stop guards are advisory. A Claude Code `decision: "block"` or exit 2 asks agy to continue
with the guard's reason. Guards can inspect the active flag on the next Stop check. The
adapter also recognizes agy's own Stop continuation system message in the current turn,
because agy 1.5.13 in print mode can keep reporting a false flag. Either signal lets the
turn finish after one continuation. An unreadable turn, malformed answer, timeout or other hook failure
allows the stop. If another guard successfully requests continuation, its reason still applies.

On 23 Nov 2026, a signed-in check with agy 1.5.13 verified the title callback, hidden account
information, conversation resume and command approval. A second check that day, in a real
Muster tab on a Neon model, verified that an `ask_agent` to an Antigravity agent gets its
answer through `reply`, and that the agent can call `note_append` and `post_question`, with no
approval prompt. Older backends interpret
an Antigravity session as a shell and an Antigravity agent as Codex. Avoid downgrading while
these records exist.

### Codex tool and Stop guards

At each start or resume with hooks enabled, Muster snapshots the owner's Claude Code
`hooks.PreToolUse` and `hooks.Stop` commands from `~/.claude/settings.json` into
`<session>/codex-guards.json` (0600, outside the workspace). Set `MUSTER_CODEX_GUARDS`
on the daemon to a different settings file or `off`. A missing default file or no commands
also clears the previous snapshot. An unreadable or malformed settings file, a missing explicit
file, settings over 4 MiB, more than 32 commands per event or a snapshot over 1 MiB
prevents launch. `MUSTER_CODEX_GUARDS_REQUIRED=1` tells the hook that the snapshot must exist.
Neither CLI's user settings are changed. Codex must trust Muster's hooks. Declining trust
or setting `MUSTER_CODEX_HOOKS=0` skips these checks. The independent MCP card checks still apply.

The existing PreToolUse and Stop commands stay `<bin> hook codex <Event>` with `timeout=10`.
The helper decides first. It budgets eight seconds from entry for input and checks,
allows 250 ms for cleanup, then spends at most two seconds on telemetry, stopping
the wait at 9.25 seconds from entry. Guards see the full JSON within the 8 MiB stdin
limit. Overflow or a read error invalidates the input. Only the forwarded copy shortens
strings to 4,000 bytes (64 KiB for final replies) plus a truncation marker.

Matching commands run in parallel in the launch
folder with `CLAUDE_PROJECT_DIR` set, using the same matchers and answer rules as
Antigravity (src/guards.rs). Ordinary command failures and timeouts are nonblocking.
For Muster card writes, a matching guard that fails or times out refuses the call.
Malformed input or a missing or unreadable required snapshot also blocks.

Verified against codex-cli 0.180.0 with a local test provider (captures in
`src/fixtures/codex_0.180.0/`). Both events send JSON on stdin with `session_id`, `turn_id`,
`cwd`, `transcript_path` (null for ephemeral sessions), `model`, `permission_mode` and
`hook_event_name`. Successful checks produce no stdout. Refusals print one JSON object
and exit 0.

- **PreToolUse** supplies `tool_use_id`, `tool_name` and `tool_input`. Codex reports
  `exec_command` as `Bash` with `{command}`, and MCP as `mcp__<server>__<tool>` with
  the argument object. `apply_patch` carries the patch in `tool_input.command`.
  After checking the native call, Muster checks additions as `Write` and each update
  hunk as `Edit`, including its context. Both `Write` and `Edit` see deletes (empty
  replacement) and both paths of a move. These checks use patch text only. Muster
  never opens the target files. Unsupported patches are refused when a file guard
  applies. Both `spawn_agent` and the captured `collaborationspawn_agent` also reach
  `Agent` matchers with the original arguments. A guard's exit 2, `decision: "block"`,
  `deny`, `ask` or input rewrite produces
  `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"…"}}`.
  Codex treats a literal `ask` as a failed hook and proceeds with normal tool handling.
- **Stop** supplies `stop_hook_active` and `last_assistant_message`. The guard gets a
  temporary private Claude-format transcript from completed items in the last 16 MiB
  of this turn's rollout. It includes messages, shell commands, MCP calls with text
  results or errors, and file changes with one tool and outcome per path (including
  failed attempts and both sides of moves). Each row has the `timestamp` of its rollout
  event (RFC 3339, UTC). An event without a valid one, and a final message the rollout
  doesn't have, get the last time before them on any rollout row that names this turn,
  else the turn's first, else the current time. When the rollout is unavailable, the
  guard still sees the final message. The file is
  removed after the checks. Exit 2 or `decision: "block"` produces
  `{"decision":"block","reason":"…"}` and Codex continues. The scripts run again
  with `stop_hook_active: true`, but Muster allows that stop to prevent a loop.
  A blocked Stop is forwarded with `guard_blocked: true` and the rejected message
  removed. It is logged without ending the turn, changing the session to Idle or
  answering a pending ask. The accepted Stop or turn-complete notify supplies the reply.

Coverage depends on [which tools Codex hooks](https://developers.openai.com/codex/hooks#tool-coverage).
Hosted web search, direct app widget interactions and input or polls sent through
`write_stdin` have no separate PreToolUse check. File guards see native patches.
Shell commands that modify files reach `Bash`. Other tool names pass through as received.
The Stop transcript covers only the item types listed above.

## Channel permissions

Every `Channel` has `permissions: {codex_sandbox, claude_mode, antigravity_mode}`, a profile the human picks per
channel. The daemon maps it to CLI flags whenever a session's process starts (spawn and
restart), for every agent in the channel, including agents spawned through MCP:

| `codex_sandbox` | Codex flags |
|---|---|
| `read_only` | `--sandbox read-only` |
| `workspace_write` (default) | `--sandbox workspace-write -c sandbox_workspace_write.network_access=false` |
| `workspace_write_network` | `--sandbox workspace-write -c sandbox_workspace_write.network_access=true` |
| `full_access` | `--sandbox danger-full-access` |

| `claude_mode` | Claude Code flags |
|---|---|
| `plan` | `--permission-mode plan` |
| `default` | no flag, uses the account's Claude Code setting (`permissions.defaultMode`) |
| `accept_edits` | `--permission-mode acceptEdits` |
| `auto` (default) | `--permission-mode auto` |
| `bypass` | `--permission-mode bypassPermissions` |

| `antigravity_mode` | Antigravity flag |
|---|---|
| `plan` | `--mode=plan` |
| `accept_edits` | `--mode=accept-edits` |
| `auto` (default) | `--mode=auto` |
| `full_access` | `--dangerously-skip-permissions` |

Codex's flags are always passed, so its channel profile (not a `sandbox_mode` or
`network_access` in the user's own config) decides how a Codex session starts. Claude's
`default` profile passes no mode flag, so the user's own `permissions.defaultMode` applies
there; the other Claude profiles pass `--permission-mode`.
New and restarted Codex sessions also receive `-c approval_policy="on-request"` and
`-c approvals_reviewer="auto_review"`: the automatic approval-review behavior of
`--approve-for-me`, while preserving the channel's sandbox and network settings. The shorthand
itself conflicts with `--sandbox`, so Muster passes the equivalent settings separately.
These are per-process overrides; the user's Codex config is not changed, and already-running
sessions keep their current approval settings. Because Codex fires its `PermissionRequest` hook
before the automatic reviewer decides, a Codex session reports `needs_approval` only when the
approval dialog is on its screen, never from that hook. See the
[Codex CLI reference](https://learn.chatgpt.com/docs/developer-commands?surface=cli) and
[sandbox configuration](https://learn.chatgpt.com/docs/sandboxing).
The user's `extra_args` for a session (`session.spawn`, `channel.create` for its first agent,
MCP `spawn_session` `model`/`effort`/`args`) come after these flags, and since a CLI can let a
later flag win they are checked against an **allowlist** (also again on every restart):
Claude `--model`, `--effort`, `--fallback-model`, `--append-system-prompt`, `-c/--continue`,
`-r/--resume [id]`, `--verbose`, `-d/--debug [filter]`; Codex `-m/--model`, `-c/--config`
with the keys `model`, `model_reasoning_effort`, `model_reasoning_summary`, `model_verbosity`,
`hide_agent_reasoning`, `show_raw_agent_reasoning`, `-i/--image`, `--no-alt-screen`. (A Codex
run that reopens its conversation launches as `codex resume <the same flags> -- <thread id>`;
the thread is kept outside `extra_args`, so the stored arguments stay valid for older
backends: `runtime_state` `codex-thread:<session>` for a tab, the agent's record for an
agent.) Values
may be attached (`--model=x`, `-mx`, `-cmodel=x`). Anything else (sandbox, approval policy,
allowed tools, extra dirs, settings, profiles, positional arguments) is refused. Shells are
not affected.

Claude sessions also get `permissions.allow: ["mcp__muster"]` in their per-session settings
file, so calls to muster's own MCP tools skip Claude Code's `auto`-mode safety classifier
(about 1.5-4 s per call otherwise). Muster's own guardrails still apply to those tools.
Channels created before this existed have the defaults (store migration v3). `permissions` in
`channel.create` and `channel.set_permissions` must name `codex_sandbox` and `claude_mode`. Older clients may omit
`antigravity_mode`. New channels and agents use `auto` for Claude and Antigravity. A stored profile
missing `claude_mode` reads as `auto`. A stored `"default"` still uses the account setting.
A missing stored `antigravity_mode` reads as `plan` if Claude uses `plan` or Codex uses `read_only`,
and `auto` otherwise. An update that omits `antigravity_mode` keeps its current value.

Limits: the profile bounds what muster starts agents with; it is not a boundary against the
agents themselves. Codex's workspace-write sandbox can still read the whole disk, including
the discovery file with the client token, so with network access (`workspace_write_network`),
and in any unsandboxed mode (`full_access`, `bypass`, or commands the human approves), an agent
can call this API as the user, e.g. `channel.set_permissions` on its own channel. Pick those
modes only for work you would let run with your own access. Sources: `codex
--help` (0.164.0), the Codex config reference and "agent approvals & security" docs
(`sandbox_workspace_write.network_access`, off by default), `claude --help` (2.1.280) and
code.claude.com/docs/en/permissions (`default` is labelled "Manual", `manual` is an alias).

## Event log

`channel.timeline` reads the event log. Retention applies to noise only (`hook`,
`state_change`, `mcp_call`): those older than 30 days, and all but the newest 5000 of them per
channel, are deleted at daemon start and every hour. Notes, prompts, agent posts, approvals,
session start/exit and system notices are never pruned. `session.remove` deletes
the session's `hook` and `state_change` events. A `hook` event stores only a summary:
`{session_id, event, summary: {hook_event_name?, tool_name?, notification_type?, matcher?,
source?, reason?, type?, guard_blocked?}}` (strings up to 120 chars and an optional
`guard_blocked` boolean), never the full payload.
For agents (PLAN.md §10) the daemon also reads, before summarizing: SessionStart's `session_id`
and Codex notify's `thread-id` (the agent's conversation id), UserPromptSubmit's `prompt` (only its
`[muster msg …]` envelope) and the turn's final message (Stop `last_assistant_message`, Codex
notify `last-assistant-message`). The full text is `agent_messages.reply`. Migration v36
adds `final_delivery` to track its return to a waiting ask, its quiet carrier or its log-only
outcome. NULL covers historical replies and messages without a session sender. A new final
message and its pending state are saved together. Inserting its quiet note settles that
state in the same transaction. Restart resumes pending rows. The explicit `answer` remains
independent. `muster hook`
cuts payload strings at 4000 bytes, those final-message fields at 64 KiB.

Besides the Antigravity responses and Codex refusals above, `muster hook` prints only
Claude's `UserPromptSubmit` context when quiet messages are waiting.
It fetches them (`POST /quiet/take` with `{"msg": <id>}` when the prompt
starts with a Muster envelope, else `{"msg": null}`, and the payload's `permission_mode`; at most
1 s; skipped for a prompt that starts with `/` and for a subagent's prompt, one with an
`agent_id`), prints `{"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
"additionalContext": <context>}}` on stdout, and adds `muster_quiet: {agent: [ids], session:
[ids]}` to the payload it saves. `/quiet/take` marks the messages it returns offered to the
session's current run and updates provenance in one transaction, while
that run is the session's current one; it judges the turn by the `msg` it is given (a message
delivered to this session and not answered yet: that message's route; anything else: the
human's), holds messages checked for a narrower permission mode than the process's, and returns
only messages that turn may take (docs/MCP.md "Quiet messages"). Every main-agent
`UserPromptSubmit` callback checks the offers still awaiting confirmation. A human-typed turn
keeps hop 0. A hand-back counts ordinary offers. End-of-chain notes never raise provenance. Replaying the saved payload keeps those ids pending for that run (the
backend checks they were offered to it), and the run's next `PreToolUse`, `PostToolUse` or
`Stop` hook from its main agent (one with no `agent_id`: a subagent's never counts) marks them
shown (and the agent messages delivered), in the transaction that records that hook; a message
that expired meanwhile stays expired. A new main-agent `UserPromptSubmit` first drops the pending ones:
that prompt never ran, and they stay offered.
`SessionInfo.quiet_waiting` counts what waits for a later turn of the session (its agent's included, a plain session's for its current run,
on an exited tab too; runtime, recounted at start, at an agent's start and after expiry; a
change emits `session_upserted`). Store migration v32 adds `agent_messages.quiet`, `offered_at`,
`offered_run`, `shown_at`, `expired_at`, `width` (the receiver's Claude permission mode the send
was checked against), the `quiet_messages` table (a plain
session's, for run `to_run` with `width`, dropped when that run's process ends; `reply_to` is the
message the sender was handling, `late_reply_to` links a quiet late reply to the message it
answers, once per session) and `agents.tools_up_front`. Quiet widths in increasing order are
plan (0), default (1), accept edits (2), auto (3) and bypass (4). A run takes a message only
when its width is at most the saved width. Older bypass rows still contain 3 and wait for an
auto or narrower run or expire after seven days. Migration v33 adds `agents.lead` (0 by
default; an older backend ignores it, so a lead's sends are checked by their own origin again, and
reads a stored `lead` origin as `webhook`). Migration v35 adds `agents.spawn_workspaces` (a JSON
list of workspace ids, `[]` by default; an older backend ignores it, so its agents start sessions
only in their own workspace) and `sessions.delegated_by` (the agent whose grant started the
session, `SessionInfo.delegated_by`, docs/MCP.md "Starting sessions in another workspace"; an
older backend ignores it, so such a session reaches the workspace it runs in again).

## Claude account profiles

`AccountProfile` is `{id, name, config_dir, enabled, created_at, is_default}`. It references an existing
canonical directory, never credentials. `hello.account_profiles` and
`account_profiles_changed` carry the complete list. These fields are additive; older clients
may ignore them. `Workspace`, `SessionInfo`, and named-agent records include nullable
`account_profile_id`. Migration v13 leaves all existing records null.

Default (null, `"default"`) is Claude Code's default folder, `$HOME/.claude` with
`CLAUDE_CONFIG_DIR` removed, whoever started or reloaded the backend: the backend drops that
variable from its own environment at start, and a backend started from inside a Muster tab also
drops the tab's own `MUSTER_*` variables (and `PORT` when it is the tab's port). `is_default` is
computed, never stored: true for the enabled profile at that folder (the lowest id if several
reach it), which Default then is. While one is, the backend saves its id instead of null
(Claude sessions, Claude agents and workspace defaults, at start and when that profile is
registered or enabled; a live run keeps the profile of the folder its launch used), resolves
`"default"` and null choices to it, `agent.update` to it from Default is no move, and
`UsageSnapshot` has no Default row. A Claude launch that reopens a conversation (`--resume <id>`
in its arguments or an agent's resume id) saved only under another enabled profile's folder
(`<folder>/projects/*/<id>.jsonl`) runs on that profile and saves it on the session and its
agent, with one `notice` and one `system` event whose data has
`account_followed_conversation: {from, to, conversation}`.

| Method | Params | Result |
|---|---|---|
| `account_profile.list` | `{}` | `AccountProfile[]` |
| `account_profile.create` | `{name, config_dir}` | `AccountProfile`; requires an existing directory, rejects duplicate canonical paths and case-insensitive duplicate names |
| `account_profile.update` | `{id, name?, enabled?}` | `AccountProfile`; the directory is immutable; disabling leaves running processes alone |
| `workspace.set_account_profile` | `{id, account_profile}` | `Workspace`; profile ID or `"default"`; affects only future selection |
| `account_usage.get` | `{}` | `UsageSnapshot` (below) |
| `codex_usage.get` | `{}` | `CodexUsage \| null` (below); null when no recent Codex session log has plan limits |
| `antigravity_usage.get` | `{}` | `AntigravityUsage \| null` (below); null when no Antigravity tab has reported its quota |
| `usage_history.get` | `{since}` | `UsageHistory` (below): readings from `since` (Unix ms, clamped to the last 35 days and to now) on |
| `account_profile.same_account` | `{id, with: number \| null}` | `AccountProfile`; `with`: the profile it signs in to the same account as, `null`: its own account |
| `account_profile.login_changed` | `{account_profile: number \| "default"}` | `UsageSnapshot`; forgets that profile's (or Default's) usage and its same-account declaration |

`AccountProfile` also has `account_group: string | null` (opaque; equal values were declared
one account; migration v22). `UsageSnapshot` is `{evaluated_at, stale_after_ms, rows[],
suggestion, no_suggestion}`: one row for Default (none while a profile `is_default`), then one per profile, each `{choice, name,
enabled, eligible, ineligible_reason, account, same_account_as[], five_hour, seven_day}`.
`account` is equal for rows on one account (a declared group, or Default and a profile on its
folder). A window is `{status, used_percentage, resets_at (Unix s), observed_at (Unix ms of the
latest accepted, newly fetched report, or null), reported_at, reported_by}`, where `status` is `current`,
`stale` (observed more than `stale_after_ms` ago), `unconfirmed` (never shown to be newly
fetched), `reset` (its reset time passed) or `unknown`; `reported_by` names another profile on the
same account when its session reported the figure. `suggestion` is `{choice, name, choices[],
reason}` or null with `no_suggestion` saying why; it is advice only (docs/ACCOUNT_PROFILES.md
"Usage display and suggestions"). `hello.account_usage` carries the snapshot (null if unreadable)
and `account_usage_changed` sends a new one when an observation, a profile or a declaration
changes. Statuses age with time, so a client showing them re-reads `account_usage.get`
periodically. A plan change can lower Claude usage without changing the reset. A lower
percentage in the same window requires API-time growth and a gap greater than
`stale_after_ms` (30 minutes) between confirmed `observed_at` values. Callback arrival
time does not establish this gap. This rule applies separately to each window, including
when combining folders.

`CodexUsage` is `{observed_at (Unix ms), windows[], plan, limit}`, each window `{window_minutes,
used_percentage, resets_at (Unix s or null), observed_at (Unix ms, absent on older backends)}`.
Muster combines `token_count` events in time order per window length from the tails of Codex's
session logs (`$CODEX_HOME/sessions`, else `~/.codex/sessions`). It takes the six most recently
modified logs with plan limits among the 60 newest. When an event with a usable reading names
a different plan from the last known one, its windows replace the previous plan's windows even
if usage falls. An omitted plan keeps the last known plan. The top-level `observed_at` dates the last
event with any accepted window. Clients age each window by its own timestamp when available,
with the same `stale_after_ms` as Claude's figures. It sends no request to OpenAI. A run Codex
refuses at its usage limit writes a log with no plan limits, only the refusal
(`codex_error_info: "usage_limit_exceeded"`): `limit` is the newest such refusal after the figures,
`{at (Unix ms), until (Unix s Codex said to try again at, read from its message in local time, or
null), window_minutes (the window whose `resets_at` is within two minutes of `until`: the one that
ran out, or null)}`, else null. Clients show that window at 100% until `until` (with no such
window the figures stay and their tips name the refusal), and the usage history records it as a
100% reading at `at`.

`AntigravityUsage` is `{pools[]}`, one per quota pool with any known window, Gemini first:
`{id: "gemini" | "3p", name: "Gemini models" | "Gemini Opus", windows[]}` ("Gemini Opus" is the Claude and GPT models' pool), each
window `{window_minutes (300 or 10080), used_percentage, resets_at (Unix s, or null while the
pool is unused), observed_at (Unix ms of the last accepted change or renewal)}`. A figure can
fall before its reset. The daemon replaces or renews a reading, up or down, only with one agy
fetched later, as shown by what the same tab sent before, by when a running window began, or by
a 5-hour figure or window that moved on (docs/ACCOUNT_PROFILES.md, "Usage history"). A higher
weekly figure needs that too. A tab redrawing its cached quota is not a new fetch. A renewed
bucket keeps its stored reset time and gets a new observation time. History
records these repeats at most once per bucket every ten minutes.
Clients age each bucket with the same `stale_after_ms`. Muster sends
no request for it. `muster profile usage` prints it after the Claude table, and its `--json`
adds it as `antigravity`.

`UsageHistory` is `{now, since, series[]}`, one series per window of each account, in the sidebar's
order (Claude accounts as the snapshot groups them, then Codex, then the Antigravity pools; shortest
window first): `{key, tool: "claude" | "codex" | "antigravity", name, window_minutes, points[]}`.
`key` is the snapshot row's `account`, `"codex"` or `"antigravity:<pool>"`; `name` is the sidebar's
(a Claude account's profile names joined with " · "). Each point is `{at (Unix ms the reading was
true), used, resets_at (Unix s or null)}`, oldest first; the first may be from before `since`, so
a line can enter the chart at its left edge. Across providers, reset times within ten minutes
identify the same window. History rejects readings already expired at observation and, for
Claude and Codex, earlier windows. Within one window, only the confirmed Claude decrease
described above and an Antigravity reading fetched later can lower the percentage. Claude
status-line logs from other tools can backfill compatible earlier readings. They cannot
replace confirmed readings or extend a running window after live coverage begins. After
expiry they can cover a new window. Only confirmations accepted across the account's folders
determine those boundaries. Claude repeats count toward freshness and reset comparisons even
when omitted from the chart. Muster applies the chart range and ten-minute spacing for
unchanged readings after those comparisons.
For Claude and Codex a null reset cannot replace a running window.
A later window can start at a lower percentage. Codex history stores no plan identifier,
so the plan-change exception in `codex_usage.get` applies only to the current snapshot.
Readings are kept 35 days (docs/ACCOUNT_PROFILES.md, "Usage history").

These management methods are local-client-only (not available to paired devices or MCP).
There is no login, token, configuration-file copy, or directory deletion API.

`channel.create`, `session.spawn`, and `agent.create` accept `account_profile?: number |
"default"`. It is valid only for Claude. For new sessions, absent/null inherits from a Claude
parent/caller, then the workspace default; explicit `"default"` bypasses inheritance.
`agent.create` instead defaults to Default and pins its choice on
the agent record; `agent.update` moves it (below).

#### Moving a named agent to another account

`agent.update` with `account_profile` (an id or `"default"`) moves a Claude agent to that
profile; its current one is no change, a Codex agent is refused (even with `"default"`), and
the profile is checked as at creation (enabled, its folder present). It works from anywhere,
also for an agent that takes scheduled or triggered work (the CLI, an agent's session, a
script; until 21 Nov 2026 that took a click in Muster's window). Optional with it: `now` (default false),
`save_notes` (default false: asking starts a turn, and HANDOFF.md and memory/ carry the agent
over without one) and `handoff_reason` (a string, kept to 2,000 bytes; refused
without a move). Without `now`, a running agent keeps its current account and conversation
until its next start. `now` without `account_profile` (or naming the profile it already moves
to) applies the move that waits for its next start, as `now` with a move does (the window's
Restart now, `muster agent edit NAME --now`); refused when no move waits. With it,
`handoff_at` (the waiting move's `handoff.at`, what the window showed) refuses a move replaced
since. `save_notes: true` only from the human, as for `self_handoff` (a click in Muster's window,
or `/api/rpc` with the client token, no `from_session`, from a terminal outside every Muster
session; `muster agent edit --save-notes` passes `$MUSTER_SESSION_ID`): the request types a
prompt into the agent as the human's. Now first checks the new account, provider and working
location as a start would (a refusal stops nothing), then restarts through a sleep under the
start lock (src/sleep.rs: refused, as `busy`, while a prompt is being typed or waits, a message
is on its way or the human, or an agent's keys, typed into it in the last 15 seconds), then a start, which is the move's new
conversation; a run that stopped or fell asleep meanwhile isn't woken (`next_start`). A move sets `account_profile_id`, sets `reset_on_next_start` (a conversation
can't follow it to another account; a location change in the same call needs no
`reset_conversation`) and records `handoff: {from, at, reason?}` on the agent (`from`: the
profile the old conversation lives on, null for Default; a second move before a start keeps it).
Nothing stops or changes a running process. The next start (or tab restart) of the agent
always begins a new conversation while a move is pending, whatever conversation id was saved
meanwhile; it is checked first (the profile enabled), so a refused restart changes nothing. It
writes `<home>/HANDOFF.md` from Muster's own records (the move, the reason, the agent's last 5
delivered messages and replies, up to 10 older ones still waiting for a reply; never the old
profile's folder), moves the agent's tab to the new profile, and appends to its system prompt
that it moved and should read HANDOFF.md and memory/ (for an agent working in a repository, the
note's text itself). `handoff` is cleared once that run has started; later starts get neither.
HANDOFF.md starts with a line saying Muster wrote it; a HANDOFF.md without that line (the agent's
own) is renamed to `HANDOFF.agent.md` (or `HANDOFF.agent-N.md`) first, never overwritten.

The reply's `switch` says what happens: `{to, now, running, outcome, notes, notes_skipped?, error?, why?}`.
`to` is the new profile's name; `running`: whether it had a live run when the move was handled (a snapshot). `notes` is `asked` when `save_notes` is true and the agent is running, idle (state `idle`, nothing queued; an errored
run is not) and the account its run is on isn't at its limit (a current 5-hour or weekly figure
at 100%): Muster sends it
"You are moving to account <to>. Write anything you would need to continue into memory/ now."
(origin human) and waits for its reply, up to 10 minutes, also through a turn stopped on a
permission prompt (the owner can approve it), and only if that run is still live and idle when
the message goes; otherwise `skipped`, with
`notes_skipped` `off`, `not_running`, `busy` or `at_limit`. `why` (with `busy`, when known): why
the restart couldn't happen now, from the sleep's checks (an unsent draft, keys typed in the last
15 seconds, by the human or an agent: "keys were typed into it just now", ...). `outcome`: `next_start`;
`restarted` (`now`, and it was idle: put to sleep and started again on the new profile, a new
conversation, as above); `busy` (`now`, but it wasn't idle: it moves at its next start); `replaced`
(`now`, but a newer move had replaced this one: by the time the start lock was free, or while
the old run stopped, when it started with the newer move);
`after_notes` (`now` after the notes reply, if it is still running and idle and no newer move
replaced this one; what happened, a reply or none within the wait, is a `notice`); `failed` (`error`: a refused destination stops nothing, and the move still waits).

Selection is resolved before creation and saved on the session. Restarts never re-resolve
workspace defaults. Named-agent replacement sessions use the agent's pinned selection and
resume ID. Missing/disabled profiles, unavailable or redirected directories, and known
inherited authentication/endpoint conflicts fail rather than falling back. Restart performs
this preflight before interrupting the previous run. Error messages name conflicting
environment variables without their values. Default/null-pinned sessions keep the backend's
environment except `CLAUDE_CONFIG_DIR`, which they never get (see above).

The launcher sets only `CLAUDE_CONFIG_DIR` in the selected child's existing environment (or,
for a profile at the canonical `$HOME/.claude` with an absolute HOME, removes it, so Claude
Code uses `~/.claude` and `~/.claude.json`) and
uses the ordinary adapter arguments. It never opens profile contents or invokes Claude auth
commands. Configuration and account changes made outside Muster remain Claude Code's
responsibility; a profile ID is not a verified account identity. The terminal host's complete
environment field already carries the selection, so no host wire change is needed.

## Session environment

Every session gets: `MUSTER=1`, `MUSTER_SESSION_ID`, `MUSTER_CHANNEL_ID`, `MUSTER_URL`,
`MUSTER_TOKEN` (session token), `MUSTER_RUN` (random per process start, not a secret: it marks
the run's processes for reaping, and unlike `MUSTER_TOKEN` it survives agent CLIs that strip
`*TOKEN*`/`*KEY*`/`*SECRET*` variables from the commands they run), `MUSTER_BIN`, `PORT` and `MUSTER_PORT_BASE` (channel port block
of 10), `TERM=xterm-256color`, `COLORTERM=truecolor`.

A session with a `parent_id` (an agent started it with the MCP `spawn_session`) also gets
`MUSTER_PARENT_SESSION_ID`, that agent's session id. No other session has the variable, even when
the backend inherited one. `muster new` records no parent, so what it starts doesn't have it either.
Hooks can use it to tell a spawned session from a top-level one: Claude Code, Codex and Antigravity
run theirs with it, and Muster passes it on to the guards it runs in those hooks. The checks the
backend itself runs on a card ("MCP card guards") have neither this variable nor
`MUSTER_SESSION_ID`.

They are set when the process starts. After `session.move` the channel values (`MUSTER_CHANNEL_ID`,
`PORT`, `MUSTER_PORT_BASE`) are stale until the session restarts; `MUSTER_SESSION_ID` stays
right, so tools should look the channel up from the session (as `muster new` does).

## OpenRouter

Named agents can run on [OpenRouter](https://openrouter.ai) instead of their CLI's own login
(`Agent.provider`, store migration v18; existing agents stay on `subscription`). OpenRouter
bills per token to the owner's key, so the UI badges these agents and their tabs "OpenRouter ·
pay per use". Code: `src/openrouter.rs`.

**The key.** `OPENROUTER_API_KEY` in the backend's environment (at least 16 characters, no
spaces), read once when it starts. Then, before any thread starts, it leaves the backend's own
environment together with every other variable holding it, so git, gh, the terminal host and
sessions inherit none of it. It is held in memory only: never in the store, a log, `muster ls`,
an MCP or RPC reply (clients get `hello.openrouter.key_present`), the persona files, or the
launch records. Every run's saved launch, whatever its provider, has the variables Muster set to
the key (`ANTHROPIC_AUTH_TOKEN` or `OPENROUTER_API_KEY`) stored empty and listed beside the launch
(`key_refs`), and the key cut out of every other value and argument (a prompt that happened to
contain it), for good. Re-sending a launch fills in only the listed variables, and only in a
launch made for OpenRouter (`MUSTER_PROVIDER=openrouter`), so no text a user or an agent wrote can
ask for the key. It stays readable in the backend's own `/proc/<pid>/environ` (only by you), which keeps
the environment the process started with.

**Setting or changing it.** Restart the backend with it, from a shell that has it:

```sh
env OPENROUTER_API_KEY=sk-or-… muster reload        # terminals keep running
# with Bitwarden (fish): the field name is the example from your own note
env OPENROUTER_API_KEY=(bwx get bw://Projects/muster/local/OPENROUTER_API_KEY) muster reload
env OPENROUTER_API_KEY= muster reload               # clears it
```

`muster reload` normally starts the new backend with the environment of the process that runs
it. With `OPENROUTER_API_KEY` set there (even empty), that is what happens: the shell's
environment, and its key or none. Without the variable, while the backend has a key (an agent
applying a build from its session, where `OPENROUTER_API_KEY` never is), the command asks the
backend to restart itself (`daemon.reload_handoff`): the backend runs `<its launch path> reload`
with its own environment plus its key, as the window's "Restart backend" banner does, so the key
carries over without passing through argv, a file or a reply. The backend does this only when
the command is the binary it was started from (compared as canonical paths); otherwise the
command reloads from its own environment and prints that the key is dropped. A command that can't
see the backend's process (Claude Code's Bash in an OpenRouter session runs in its own PID
namespace) always has the backend restart itself, since it couldn't stop it; there an
`OPENROUTER_API_KEY` set in the command is refused. Such a command finds the backend by its
discovery file and token: the backend's `hello` must report the pid the file names. `muster stop` then
`env OPENROUTER_API_KEY=… muster` works too, but ends every session.

**Inherited settings.** Every session's inherited environment loses `OPENROUTER_API_KEY` and
every variable whose value contains the key. OpenRouter's own Claude Code setup has the owner
export `ANTHROPIC_AUTH_TOKEN=<key>`, `ANTHROPIC_BASE_URL=https://openrouter.ai/api` and an empty
`ANTHROPIC_API_KEY`; when the inherited `ANTHROPIC_AUTH_TOKEN` is the backend's key, the
OpenRouter `ANTHROPIC_BASE_URL` and the empty `ANTHROPIC_API_KEY` go with it, so no subscription
session or shell bills OpenRouter. A gateway or token of the owner's that isn't this key stays
(as before). A backend started from an OpenRouter session (marked `MUSTER_PROVIDER=openrouter`)
drops all the variables below from its environment.

**Where it goes.** Only into the sessions of agents set to OpenRouter, at each start:

| CLI | Environment | Arguments |
|---|---|---|
| Claude Code | `ANTHROPIC_BASE_URL=https://openrouter.ai/api`, `ANTHROPIC_AUTH_TOKEN=<key>`, `ANTHROPIC_API_KEY=` (empty), `ANTHROPIC_DEFAULT_{OPUS,SONNET,FABLE}_MODEL=~anthropic/claude-{opus,sonnet,fable}-latest[1m]`, `ANTHROPIC_DEFAULT_HAIKU_MODEL=~anthropic/claude-haiku-latest`, `CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST=1`, `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=1`; every inherited `CLAUDE_CODE_USE_*` provider selector (Bedrock, Vertex, Foundry, Mantle, Claude Platform on AWS, and later ones; not `CLAUDE_CODE_USE_POWERSHELL_TOOL`), `ANTHROPIC_MODEL` and `ANTHROPIC_SMALL_FAST_MODEL` are removed | `--model <OpenRouter id>` when the agent has one (else Claude Code's default, through the aliases above) |
| Codex | `OPENROUTER_API_KEY=<key>` | `-c model_provider="muster_openrouter" -c model_providers.muster_openrouter.name="OpenRouter (Muster)" -c model_providers.muster_openrouter.base_url="https://openrouter.ai/api/v1" -c model_providers.muster_openrouter.env_key="OPENROUTER_API_KEY" -c model_providers.muster_openrouter.wire_api="responses" -c shell_environment_policy.ignore_default_excludes=false` before Muster's own `-c` overrides (never stored with the session), then `-m <OpenRouter id>` (required: Codex's own model names lack the `openai/` prefix) |

Both also get `MUSTER_PROVIDER=openrouter`. Every other session (subscription agents, tabs,
shells, helpers an OpenRouter agent spawns) starts without any of it. The provider is read from
the agent's record at each start and saved on the session (`SessionInfo.provider`, what the
current or last run bills to); changing it applies from the next start, and `agent.start` on a
running agent whose run has the other provider answers `provider_pending: true`.

- `CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST`: Claude Code then ignores provider, endpoint and
  authentication variables (`ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY`,
  `CLAUDE_CODE_USE_*`) in settings files, so a profile's, project's or user's `env` block can't
  send the key to another endpoint. It also makes Claude Code skip the telemetry opt-out it
  otherwise applies on third-party providers (telemetry then follows `DISABLE_TELEMETRY`).
- `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB`: the Bash commands, hooks and stdio MCP servers Claude Code
  starts get no credentials (by name or value: the key, `MUSTER_TOKEN`, `CLAUDE_CONFIG_DIR`), so
  a routine `env` in Bash can't print the key into the scrollback Muster keeps; on Linux Bash also
  runs in its own PID namespace (it can't read the backend's `/proc/<pid>/environ`; `ps` and
  `kill` don't see processes outside it). Muster's hooks, which lose `MUSTER_TOKEN` this way, read
  the run's session token from `<data>/sessions/<id>/hook-token` (private, rewritten at each
  start). Muster's MCP server is HTTP with the token in the per-session config file, untouched.
- What remains: the CLI process itself holds the key (it has to). In a Codex session, Codex keeps
  `*KEY*`/`*SECRET*`/`*TOKEN*` variables out of the commands it runs (forced on above); its hooks,
  `notify` command and stdio MCP servers may still inherit `OPENROUTER_API_KEY` (guess: Codex has
  no scrub for those). The scrub matches credentials by name and value shape; a copy of the key
  under an innocent name and an innocent-looking value would get through (Muster never makes one).

Sources (checked 2026-10-20): OpenRouter's [Claude Code guide](https://openrouter.ai/docs/guides/guides/claude-code-integration)
(the variables, "`ANTHROPIC_API_KEY` must be explicitly empty", the alias values), Claude Code's
[environment variables](https://code.claude.com/docs/en/env-vars) (the provider selectors,
`CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST`, `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` and what the scrub
removes) and [authentication](https://code.claude.com/docs/en/authentication)
(`ANTHROPIC_AUTH_TOKEN` ranks above a subscription login), OpenRouter's
[Codex guide](https://openrouter.ai/docs/cookbook/coding-agents/codex-cli.md) and Codex's
[config reference](https://developers.openai.com/codex/config-reference) (`responses` is the only
wire API; `auth` can't sit next to `env_key`, hence Muster's own provider id). OpenRouter says
Claude Code is only guaranteed with Anthropic's own models, and Codex works best with OpenAI's;
the dialog says so. If Claude Code was signed in to a subscription in that configuration folder,
it may warn about an auth conflict on start (OpenRouter suggests `/logout` once); the auth token
still wins.

**Profiles.** A Claude profile still selects `CLAUDE_CONFIG_DIR` (settings, history); its check
for inherited auth or endpoint overrides runs on the inherited environment, before the OpenRouter
variables are added, so the two combine.

**Starting without the key.** An OpenRouter agent's start, restart or autostart fails with an
error naming `OPENROUTER_API_KEY` (before a running process is touched); `agent.create` and a
switch to `openrouter` are refused the same way.

**Recovery.** A launch prepared before a backend crash is completed by the next backend. If the
terminal host already started it, the next backend adopts that process as it runs and never
re-sends the launch (with the key since changed or gone, the host would refuse a different
launch, and a refused run is retired). One the host never started, prepared for OpenRouter
(`key_refs` not empty), waits while the backend has no key (nothing runs; starting that session
says it waits for the key) and is sent with the key by a backend that has one.

**The model list** (`openrouter.models`). The backend fetches `https://openrouter.ai/api/v1/models`
(public, no key; curl, https only, 20 s, at most 16 MB read as it arrives, the process killed past
that) and keeps the result in memory and in `<data>/openrouter-models.json`, refreshed at most
hourly (in the background once a list exists; after a failure, no new try for 5 minutes) and
served from the file when offline. With no list yet, every caller waits for the one fetch in
flight. Kept: models with `tools` in `supported_parameters` and text in and out; dropped: `:batch`
copies and `openrouter/*` routers. Sorted by vendor, newest first. `error` says why the last fetch
failed; with no list at all the dialog offers Custom… only (and asks again next time).
`stale`: the copy is over an hour old.

## Remote devices

A phone reaches the daemon through `tailscale serve` (docs/ANDROID.md). The daemon still binds
127.0.0.1 only.

**Proxied requests.** A request is *proxied* when its TCP peer socket belongs to the proxy uid
(`MUSTER_PROXY_UID`, default 0, i.e. a system tailscaled; ignored when the daemon runs as that
uid) or when it carries any `X-Forwarded-*`, `Forwarded` or `Tailscale-*` header. Proxied
requests reach only `/m/*`, `/api/device/*`, `/ws`, `/api/rpc` and `/api/health` (everything
else is `404`), and a client token is refused there (`401`): through the proxy only a device
cookie authenticates. `Tailscale-Funnel-Request` is always `403`. `X-Forwarded-For` (for logs and
rate limits) and `Tailscale-User-Login` are read only from a trusted proxy (the uid check).

**Pairing.** `device.pair_code` (client token only) starts a pairing; one is pending at a time
(a new one replaces it), valid `ttl_s` (default 120, 10..600), single use, with a 64-hex `code`
(the QR link `https://<host>/m/#pair=<code>`) and a 9-character `short_code` (base32 without
I/O/0/1; case, spaces and dashes ignored). Three wrong codes burn it; 5 attempts per minute per
source. Its URL's origin joins the persisted `remote_origins` list.

**Device cookie.** `__Host-muster_device=<64 hex>; HttpOnly; Secure; SameSite=Strict; Path=/;
Max-Age=2592000`, stored hashed (SHA-256). Honoured only without `?token=`/`Authorization`, and
(on `/ws`, `POST /api/rpc`, `pair`, `logout`) only with an `Origin` that is in `remote_origins` or
this daemon's local origin; cookie `POST`s also need `X-Muster: 1`. Devices expire after 30 days
without use (the expiry slides, renewed at most daily by `/api/device/me`, which re-sends the
cookie). A device's WebSocket closes at once on revoke, within 30 s of expiry, within 10 s after
90 s without any frame from the phone (the daemon sends a WebSocket ping every 30 s, which
browsers answer on their own, so only a phone that is gone stays that silent), and when one frame
to it takes over 30 s to send (a link that swallows everything, or a client that stopped
reading). Either way its queued output and attachments go with it. A device paired through a
trusted proxy with a `Tailscale-User-Login` is refused when a later request carries a different
login.

**Scopes.** Checked on every call (so a revoked or expired device fails on its next call, and
its sockets close at once on revoke):

| Scope | Methods |
|---|---|
| `view` | `ping`, `hello`, `session.attach/detach/screen/output/wait/queue`, `channel.timeline/diff`, `push.*` (the device's own alerts) |
| `interact` | `view` + `session.send/input/approve/interrupt/clear_queue/resume_queue/continue_input/resize`, `channel.mark_read/post`, binary `0x02` input frames |
| `manage` | `interact` + `channel.create/archive/rename`, `session.spawn/kill/restart/remove/rename`, `workspace.add`, `fs.complete`; never with a `permissions` or non-empty `extra_args` param |
| never | `device.*`, `agent.*`, `window.*`, `daemon.*`, `prefs.*`, `channel.set_permissions/set_layout/folders/set_folders/reorder/move`, `session.move/set_window`, `workspace.remove`, `channel.close_if_empty` |

Prompts a device sends are logged with `from: "device:<id>"`.

**Replay kinds.** `session.attach` takes `replay`:

- `"full"` (the default without `replay`): as for any client.
- `"screen"`: a rendered replay bounded by `replay_bytes` (default 64 KiB): the screen as the
  terminal emulator holds it plus as much recent history as fits, oldest lines dropped first
  (on the normal screen that history is what fills the phone's own xterm scrollback). Not just
  rows×cols as docs/ANDROID.md first planned: the phone's normal-screen scrollback comes from it.
- `{since: {offset, generation, epoch, size_rev}}`: where the client's terminal stands, copied
  from the `attach_info` of its last replay. The daemon answers `delta`, the raw output bytes
  from `offset` to now, when it still holds all of them (see below), `generation` and `epoch`
  are this run's, `size_rev` is the terminal's current size revision (no resize since, nor while
  this attach is taken), the run is still running as the terminal host itself answers (an ended run's replay moves a full-screen
  view into history, which appending can't do), the range is at most 64 KiB, and it is no
  bigger than the `screen` it would send instead; otherwise that `screen`.

With `replay` given, every replay frame of the attachment (the first, and those after a
restart, a lagging client or a terminal host stream reset) is preceded, on the same ordered
connection, by `{"event":"attach_info","data":{id, kind: "full"|"screen"|"delta", offset,
generation, epoch, size_rev}}`. It is connection-scoped, never broadcast, and describes only the
replay frame that follows it: the client applies it when that frame arrives, and drops it if the
connection ends first. `offset` is the raw output offset (bytes the run has written, as the
terminal host counts them) right after the replay: the client adds the length of every `0x01`
payload it receives to it, and sends the sum as `since` when it reattaches. `generation` is the
run's (null for a session from an earlier daemon run, which cannot be resumed); `epoch` is
random per daemon start; `size_rev` is the session's size revision this daemon run, read before
the replay is taken. A resize moves it before the terminal host is asked and again after it
answered, and while one is on its way the revision reads as unknown, so an attach that overlaps
a resize never gets a `delta`. `size_rev` is null when the daemon can't tell which size the
replay was drawn at (a resize during the attach, or a replay after a terminal host stream
reset); such a replay can't be resumed, and neither can a `since` without `size_rev` (sent by a
phone page loaded before the field existed: it gets a screen). A client attached
across a resize keeps its earlier `size_rev`, so its next return gets a screen. A `full` or `screen` replay
replaces the terminal; a `delta` is appended without a reset, so the client's terminal (and
its normal-screen scrollback) stays as it was. Replays after the first are `screen` for a
`screen`/`since` attachment and `full` otherwise.

The bytes for a `delta` come from a tail the daemon keeps per session (src/replay_tail.rs): an
attachment with `replay: "screen"` or `{since}` starts it (one more output stream from the
terminal host, the last 64 KiB of raw output in memory), and it runs while such a client is
attached and up to 30 minutes after the last one left, ending sooner once it has rolled past
the furthest offset a departed client reached. At most 8 tails exist at a time (the one left
longest ago makes room; when all 8 have a client attached, a new client gets only screens). A
daemon restart or `muster reload` drops the tails, so the first return after one is a `screen`.

| Method (client token only) | Params | Result |
|---|---|---|
| `device.pair_code` | `{ttl_s?, name?, scopes? = ["view","interact"], url?}` | `{pairing_id, code, short_code, url, origin, expires_at, port}`. `url` defaults to `https://<Self.DNSName from tailscale status --json>`. |
| `device.pair_status` | `{pairing_id}` | `{state: "pending"}`, `{state: "paired", device}`, or `{state: "burnt"\|"expired"\|"replaced"}` |
| `device.list` | `{}` | `Device[]`: `{id, name, scopes, ts_login, created_at, last_seen_at, last_source, expires_at, revoked_at, push}`; `push` is null while the device's alerts are off, else `{endpoint_host, created_at, last_ok_at, last_error, last_error_at}` |
| `device.revoke` | `{id}` or `{all: true}` | `{revoked: id[]}`. Also deletes each revoked device's push subscription. |

### Phone alerts

A paired phone can get an alert, screen off, when a session needs the human: the same moments
and the same dedup as the desktop notification (src/notify.rs: entering `needs_approval`,
`asking_question`, `error` or `stuck`; the same state and detail never twice within 60 s; one
alert per session per 5 s). Delivery is Web Push (RFC 8030) to the push service of the phone's
browser (FCM for Chrome on Android), with the message encrypted to the phone (RFC 8291) and the
daemon identified by its VAPID key (RFC 8292). `MUSTER_NO_NOTIFY=1` turns off desktop
notifications only. Schedule alerts stay on the desktop.

[Action cards](MCP.md#action-cards) can request an opening alert and repeating reminders.
An opening alert waits as `pending_alert` during quiet hours, until card-writer is finished with
the card, and while no desktop or phone alert can show it. Each check records `last_nagged_at`
and clears pending alerts before dispatch, preserving the interval across restarts without
changing `updated_at` or emitting `card_upserted`. More than two cards due on one check
produce one summary. The current wait starts at `opened_at` or, for older records, `created_at`.

Methods, for a device cookie only (the client token gets an error: the desktop has no phone of
its own); any scope may call them. The result of each, `PushStatus`, is
`{public_key, subscription}`: `public_key` is the daemon's VAPID key (base64url, an uncompressed
P-256 point, the browser's `applicationServerKey`), `subscription` is null or
`{endpoint, endpoint_host, created_at, last_ok_at, last_error, last_error_at}` (the keys stay in
the daemon).

| Method (device only) | Params | Result |
|---|---|---|
| `push.key` | `{}` | `PushStatus` |
| `push.status` | `{}` | `PushStatus` |
| `push.subscribe` | `{endpoint, p256dh, auth}` (from `PushSubscription.toJSON()`) | `PushStatus`. One subscription per device: replaces the device's earlier one. The same endpoint again keeps its delivery history. An error that refuses the subscription itself (endpoint or keys break the rules below, the device is revoked) begins `subscription refused: `; any other error may pass on a retry. |
| `push.unsubscribe` | `{}` | `PushStatus` (subscription null) |
| `push.test` | `{}` | `PushStatus` plus `{delivered, error}`: one test alert to this device, sent before the call returns. At most one per 5 s per device; it waits its turn like any alert and is refused at once when 64 alert requests already wait. |

Event, to that device's own connections only (never another device or the desktop):
`push_changed` `{device_id}`, after its subscription changed (subscribe, unsubscribe, a 404/410
deleting it) or a delivery's result was recorded. The phone asks `push.status` again.

**Endpoint rules** (checked on subscribe and again before every delivery): `https://` only,
lowercase; a plain DNS host name (no IP literals, no user info, no fragment, no trailing dot, at
most 2048 characters, only URL characters, and none of `[ ] { }`, curl's URL globbing); the host on the allowlist `fcm.googleapis.com`,
`*.push.services.mozilla.com`, `*.notify.windows.com` (`*.` = any subdomain, not the domain
itself), on port 443. `MUSTER_PUSH_HOSTS` (comma-separated `host`, `*.domain` or `host:port`;
an entry with a port allows only that port) extends it; it is the owner's configuration, never
something a device can set. `p256dh` must be a valid uncompressed P-256 point, `auth` 16 bytes
(base64url or base64, padding optional).

**Delivery.** `POST` to the endpoint with `TTL: 300`, `Urgency: high`, `Topic: muster-s<session
id>`, `Topic: muster-c<card id>` or `Topic: muster-cards` for a summary,
`Content-Encoding: aes128gcm` and `Authorization: vapid t=<JWT>, k=<public_key>`; the JWT is
ES256 with `aud` = the endpoint's origin, `exp` = now + 12 h, and `sub` = `MUSTER_PUSH_SUBJECT`
(an `https:` or `mailto:` URI), default `https://muster.invalid/web-push`, a neutral value that
says nothing about the owner. Redirects are never followed and the whole request is limited to
5 s. Every request made for alerts (each delivery, `push.test`, the ntfy post) goes through one
admission control, all devices and sessions together: at most 4 run at once and at most 64 wait
or run, past which new ones are dropped (`push.test` refused). A waiting delivery is checked
again when its turn comes: if the device was revoked or expired, or its subscription is no longer
the one it was queued for (same endpoint and keys; turned off, subscribed again, deleted by a
404/410), nothing is sent. 2xx records `last_ok_at`; 404 and 410 delete the
subscription; anything else (a redirect, 4xx, 5xx, no answer) records `last_error` and
`last_error_at`. A revoked device's subscription is deleted at once, an expired device's at the
next alert. The request goes through `curl` (`--proto =https`, `-q`, `--globoff`, and `globoff`
in its config: a URL is always one request); the endpoint and the token reach it on stdin, never
on its command line. The encrypted body is a 0600 file `<runtime>/push-<hex>.bin`, deleted when
the delivery ends however it ends; a start deletes such files older than 60 s that a killed
backend left.

**Payload** (the plaintext, padded with the RFC 8291 delimiter and zeros to exactly 1024 bytes, so
every alert is 1126 bytes on the wire): `{v: 1, kind: "session" | "card" | "cards" | "test", session_id,
card_id?, channel_id, state, state_since, state_seq, at, title, body}`. For sessions, `title` is
`#channel · session` and `body` is the state detail. Card alerts have a `card_id`, null
`session_id` and `state`, the alert time in `state_since`, the card number and title in
`title`, and the summary in `body`. A `cards` alert carries a count and a short list of card
ids without a `card_id`. Both kinds include a reminder to act on the computer. The title
and body are shortened until the JSON fits (at most 120 and 400 characters respectively).
The service worker (web/m/sw.js) uses tags
`s<session_id>`, `c<card_id>`, `cards` and `test` so each replaces only its own earlier alerts.
The worker keeps the newest `(state_since, at)` it has shown per tag (Cache Storage
`muster-push`) and drops an arriving alert that is not newer, whether or not the
newer one is still on screen (one check at a time per tag, so two pushes handled at once can't
swap); a dropped one re-shows what is on screen silently, or shows and closes a silent one.
Tapping a session alert opens `/m/#s=<session_id>`. Card and test alerts open `/m/`.
The worker answers the page's
`{type: "muster-sw-hello"}` (on a `MessageChannel` port) with `{alerts: 1}`; the page turns
alerts on, or shows them as on, only when the active worker answers that, and otherwise lets a
waiting newer worker take over (`muster-skip-waiting`) or asks for a reload. When the browser
renews the subscription (`pushsubscriptionchange`) the worker keeps it (Cache Storage
`muster-push`) until the daemon took it (a `result`) or refused it for good (HTTP 401/403, or an
error beginning `subscription refused: `); a network error, a 5xx, an unreadable answer or any
other error keeps it, and it is retried on later pushes and sent by the page on its next
connection. Turning alerts on reuses the browser's subscription only when the daemon holds that
very one; otherwise (it was deleted on 404/410, but the browser still hands it out) the page
unsubscribes and makes a fresh one.

**ntfy fallback.** With `MUSTER_NTFY_URL` set (an `http(s)` ntfy topic URL), every phone alert is
also posted there as plain text: `Title` (RFC 2047 encoded), `Priority: high`, `Click:
<phone origin>/m/#s=<id>` for sessions or `<phone origin>/m/` for cards once a phone was paired.
When card alerts are enabled, ntfy also receives card titles and summaries in plain text.
Use a self-hosted ntfy server you trust with this content.

The VAPID private key is generated on first use into `<data>/push_vapid_key` (0600) and kept:
replacing it makes every phone's subscription fail (403) until alerts are turned on again there.

### Backend lifetime and compatibility

`hello.terminal_host` identifies the standalone owner (`protocol`, `instance`, `pid`,
`data_dir`), or is null when no host is configured. Clients use this capability to
verify backend-only reload is safe. A legacy backend without this capability must
not be stopped as part of a supposedly non-disruptive update.

`state_seq` values are exact JavaScript integers reserved durably before use. They
change across backend restarts, so an approval queued against an old view is stale.
`hello.paused_deliveries` lists session IDs whose prompt queues need review after an
interrupted submission; use `session.queue` to inspect them.

`hello.ui_protocol` is the UI/application protocol major version, currently 1. A missing
value denotes the original v1 API. A UI receiving a different version rejects queued
calls and input until a compatible UI is loaded; this version is independent of the
terminal host IPC version and of the application release number.

UI builds include `muster-ui.json` with `{"protocol":1}`. `muster ui-install` copies a
complete build to `<data>/ui/releases/<id>` and atomically replaces `<data>/ui/current`.
The backend reads this pointer for each page request, falling back to embedded assets
only when no external release is configured. Invalid configured releases produce 503,
without changing running sessions or API availability. Installed HTML pins JS/CSS to
`/_ui/<id>/...` (desktop) or `/m/_ui/<id>/...` (phone), so old pages cannot mix bundles
with a later release. Phone release assets retain the phone CSP and proxy restrictions.

### Updates and window preferences

`prefs.viewer` holds what each browser once kept to itself, so one on another computer looks the
same: `font_size` (9 to 24), `theme` (`system`, `dark`, `light`), `last_agent`, `recent`,
`recent_folders`, `status_line`, `alt_to_terminal`, `jump_raises`, `agent_feed`, `hidden_runs`,
`usage_card`, `usage_hidden`, `codex_model`, `cold_dismissed` and `dismissed_updates`
(`web/src/viewer_prefs.ts` says what each means). A field nobody saved yet is absent. `prefs.set
{viewer}` changes the fields given. `{seed_viewer}` saves only those still absent: a browser sends
what it had kept before its first `hello` this way once, and only when one of the absent ones differs
from the default, so a new browser's defaults are never saved over anybody's, not even after a change
made on it. Lists hold at most 50 (recent)
or 500 entries and strings at most 300 bytes (paths 4,098); anything larger, or an unknown field,
refuses the whole call. Paired devices don't get `viewer`. Older backends send none, and each browser
keeps its own.

`hello.updates` (and the `updates_changed` event, sent whenever it changes) says what is
waiting: `{ui_release, backend, host}`.

- `ui_release`: the installed UI release new pages load (the `<id>` that `ui/current` names), or
  null while the backend serves embedded assets or `MUSTER_WEB_DIR`. A page compares it with
  the release in its own script path (`/_ui/<id>/app.js`); a difference means `ui-install`
  activated a newer UI, and reloading the page loads it.
- `backend`: a content id (the first 12 hex digits of a SHA-256) when the executable this
  backend was started from (its original path, such as `target/release/muster`, not the
  snapshot under the data dir) now holds a different build; null otherwise.
- `host`: a content id when the `muster-terminal-host` beside that executable differs from the
  running host (compared with the host's `/proc/<pid>/exe`); null otherwise, or when the
  running host's executable can't be read.

The backend checks every 2 s with `stat` only, and hashes a file once its size, mtime and
inode have held still for one check, so a build still being written is never hashed. No file
watcher and no polling by clients.

| Method | Params | Result |
|---|---|---|
| `daemon.reload_handoff` | `{exe}` | `{exe}`. The backend restarts itself: it runs `<its launch path> reload` detached with its own environment plus its OpenRouter key (if any), as `daemon.reload` does. `muster reload` asks for it when run without `OPENROUTER_API_KEY` while the backend has a key (so the key carries over), and always from a command that can't see the backend's process (a sandboxed command in its own PID namespace, which couldn't signal it). Refused (an error starting `handoff refused:`; the CLI then reloads the usual way where it can) without a known launch path, or when `exe` (the calling binary) isn't the launch path (canonical paths). Human only. |
| `daemon.reload` | `{expect}` | `{exe}`. `expect`: the `updates.backend` id the human was offered (at least 12 hex digits of its SHA-256). The backend hashes the file at its launch path `exe` again and refuses unless it is that build (refused: still being written, or replaced since) and not the build already running (refused: a second window's late click after the restart). Then it runs `<exe> reload` detached: the CLI's own safety checks, then it stops this backend and starts the build at `exe`. Terminals keep running; clients reconnect as after any backend restart. A reload the CLI refuses leaves this backend running and sends an error `notice`. Clients never queue it for a later connection. |
| `daemon.shutdown` | `{}` | `{}`. What `muster stop` does: runs this backend's own `muster stop` detached (it stops the backend and then the terminal host, ending every session), and once that has started emits `daemon_stopping` `{reason: "shutdown"}`. If it can't start, the call fails and nothing is emitted. Clients stop reconnecting only on `daemon_stopping` or this call's reply, never on a dropped connection. |
| `daemon.restart` | `{backend, host}` | `{exe}`. What `muster stop` then `muster` do, in one step: every session ends, then a new backend and terminal host start from the launch path `exe`, picked as a normal start picks them (so a waiting terminal host update is installed, and a waiting backend build too). `backend`, `host`: the `updates.backend` and `updates.host` ids the window was shown (null: none waiting). The backend hashes the launch file and the host beside it again and refuses unless they are still those builds (refused: still being written, or replaced since). It runs `<exe> restart-all --report-fd 3 --launch <exe> --app <sha256> [--host <sha256>]` detached (the full hashes it just read), with its own environment plus its OpenRouter key (if any), as `daemon.reload` runs `reload`. Before anything stops, that command takes the lifecycle lock (`<runtime>/lifecycle.lock`, which `muster stop` and `muster reload` also take, so one from a shell meanwhile is refused), checks that it can signal the backend and stop the terminal host (one of another protocol version too: identified by its `terminal.json` and the peer credentials of its socket, then sent SIGTERM), and prepares the release the new daemon will run (the snapshot a daemon start makes, under `<data>/application-releases/`), refusing unless its files have exactly those hashes and are executable. It reports on a socket pair (descriptor 3): `refused: <why>` (the call fails with that reason), or `ready`; then this backend emits `daemon_stopping` `{reason: "restart"}` and answers `go`, and only then does the command stop anything: this backend (waiting up to 120 s until it has really exited), then the host (30 s), then it starts the daemon from the release snapshot (`daemon --foreground --launch <exe>`: it runs that release and looks for updates at `exe`), without opening a window, and checks that the backend answering is the one it started (its `hello.build` that release's), on a new host started from the release's host. Before `ready` it also runs the snapshot once: its backend answers `--version` as this build, and its host starts on scratch directories and answers this build's protocol hello holding the fence it was given; a truncated host or one of another protocol version is refused there. If a step doesn't finish, it stops there and nothing is started over it. A command that exits without a word (an older build without `restart-all`) or says nothing for 20 s is ended and the call fails: nothing was stopped. A failure after `go` comes back as an error `notice` if this backend still runs, and is written to `<runtime>/restart-failed` for the next `muster` to print. Clients keep reconnecting after `{reason: "restart"}` and take only a `hello` from a backend with another `pid`, on a terminal host with another `instance`, as the restarted one; one whose `build` isn't the backend build the window was shown (or, with none shown, its previous build) is taken as restarted by something else, and says so. Never queued for a later connection. |
| `prefs.get` | `{}` | `{decorations, shell?, cache_warn, cache_ttl, auto_reset, antigravity_messaging, viewer, revision}`: preferences every window shares (stored in the database, so a new native window reads them before it is built). `decorations`: native windows show the system title bar (default true). `shell`: absolute path of the shell new shell sessions run; absent means the account's login shell (from the password database), else `$SHELL`, else `/bin/bash` (`hello.login_shell`; `hello.default_shell` is the one in use). `revision` rises with every `prefs.set`. |
| `prefs.set` | `{decorations?, shell?, cache_warn?, cache_ttl?, auto_reset?, antigravity_messaging?, viewer?, seed_viewer?}` | The new preferences; fields left out stay, unknown fields are refused. All fields are checked, then saved as one change: a refused call changes nothing and takes back no queued message. `cache_warn`, `cache_ttl`: see "Cold prompt cache". `auto_reset` (default false): see "Idle agent resets"; only from a click in Muster's window (the check `schedule.approve` makes), on or off: from anywhere else the whole call is refused. `antigravity_messaging` (default false, also for preferences saved before it existed): see "Antigravity", "Automated messages"; `true` only from the owner, shown by the connection: a click in Muster's window (the WebSocket makes the checks `schedule.approve` makes for this field, as for `auto_reset`), or `/api/rpc` from a terminal outside every Muster session (`rpc::owner_terminal`); from anywhere else the call is refused. `false` from anywhere. `shell` takes a path or a name on the backend's `PATH` and stores the absolute path of an executable file (else an error); `""` goes back to the login shell. Setting it is local only, like `daemon.shutdown`. Running shells keep theirs; new and restarted ones use it. Writes are serialized from read to broadcast; each emits `prefs_changed` with the result. A client ignores a reply or event with a lower `revision` than one it has already applied (a reply can arrive after a later change's event). |
| `antigravity_messaging.get` | `{}` | `{on}`: the `antigravity-messaging` setting (`prefs.antigravity_messaging`). `muster config antigravity-messaging`. |
| `antigravity_messaging.set` | `{on, from_session?}` | `{on}`. What `muster config antigravity-messaging on\|off` calls (it passes `$MUSTER_SESSION_ID` as `from_session`). `on: true` only from the owner, shown by the connection, never by a missing `from_session` alone: `/api/rpc` with no `from_session` from a program outside every session's process tree and control group (`rpc::owner_terminal`, as for `agent.update`'s `lead`), or a click in Muster's window (the WebSocket checks it first, as for `prefs.set`'s `auto_reset`); refused with why from anywhere else, a program inside a session that leaves out `from_session` and a connection Muster can't place included. `false` from anywhere. No device scope, no MCP tool. Emits `prefs_changed` and a `notice`; turning it off also takes back what waits in the prompt queues of Antigravity sessions (see "Antigravity", "Automated messages"). |

`daemon.reload`, `daemon.reload_handoff`, `daemon.restart` and `daemon.shutdown` run one at a time: while one
this backend started may still happen (until it fails, or this backend stops), the others are refused with
"Muster is already restarting or shutting down" (`muster reload` reports that instead of waiting).

What "human only" means for `daemon.reload`, `daemon.reload_handoff`, `daemon.restart`, `daemon.shutdown` (and `prefs.set`, which needs
the client token too): they are refused to paired devices (no device scope), to MCP (no tool)
and hooks (session tokens can't reach this API), and `daemon.*` to calls carrying a
`from_session` param (the CLI inside a session sends one). That is all. Any process running as
the user that holds the client token (the discovery file and `<data>/client_token` are readable
by the user's agents), or that can run `muster stop` / `muster reload` itself, can still restart
or stop Muster, as with `channel.set_permissions` (see "Channel permissions", Limits). Binding
a restart to the offered build (`expect`) does not change that either: a process of the user
can replace the launch file between the check and the start.

### Callback recovery

New host-managed runs set `MUSTER_HOOK_DB` for `muster hook`. Helpers append JSON callbacks
to the application's private `hook-inbox.sqlite`, independently of HTTP availability.
The backend reads insertion IDs in order; the application transaction saves agent reply,
resume ID, attribution and inbox cursor together before acknowledging deletion. A
repeated inbox row cannot be assigned to a newer message. Credentials must match the
session's recorded terminal generation. The existing `POST /hook/<event>` remains
available for legacy callbacks and does not acquire automatic transport retries.

The inbox limits pending payloads to 64 MiB and 100,000 events. Overflow is recorded
and reported, and the helper remains bounded by its two-second write deadline. Full
payloads stay in the private inbox only until acknowledged; the timeline still records
hook summaries. These are application features, outside terminal-host IPC.

### Agent working location

`agent.create` accepts optional `working_location`, default `{"mode":"home"}`.
Other values are `{"mode":"worktree","workspace_id":N}` and
`{"mode":"main","workspace_id":N}`. The workspace must exist, be a Git repo,
and have an existing directory. These select a working checkout; `home_dir` stays
unchanged. Worktree mode creates a dedicated channel/worktree on the first start
and reuses it thereafter. Main mode uses the workspace path in its own channel.

`agent.update` accepts `working_location`. When it differs, `reset_conversation`
(boolean) is required: false keeps the thread; true clears it at the next start.
Changing location requires a verified local window. Saving does not move or stop
a live session. Agent records expose `working_location`, `reset_on_next_start`, `handoff`,
and `working_directory` (the current session's cwd, or null). Location and pending
reset survive backend reloads. Old worktrees are retained when changing location.

## Add-on tabs

The desktop `hello` includes `addons: [{id, name, url, icon, agents}]` and `addon_revision`; device hello omits both.
`addon.list {}` returns `{addons, revision}` to local clients. Revisions are opaque strings, changed on every
registry write and backend start. Registry data lives in `addons.json` in the
private data directory. See [Add-on tabs](ADDONS.md) for the iframe and postMessage protocol.

| Method | Params | Result |
| --- | --- | --- |
| `addon.save` | `{addon: {id, name, url, icon?, agents?}, revision}` | `{}`; adds or replaces this registration, including agent ticks. |
| `addon.remove` | `{id, revision}` | `{}`; removes this registration. |
| `addon.message` | `{id, origin, agent, text}` | `{}` when accepted into delivery; an RPC error on refusal. |

All three writes use `rpc::from_window`, like `question.answer`: a local authenticated UI-origin
WebSocket holding a window, attributable to a program outside sessions, without `from_session`.
The CLI, `/api/rpc`, scripts and paired devices cannot call them. Params reject extra fields.
The refusal text is: “Add-on changes and messages are allowed only from Muster's window. Open
Add-on tabs there.” There are no add-on MCP tools. After a registry write the saving window reloads
to refresh its frame CSP. `addons_changed {}` tells every other desktop window to fetch `addon.list`.
Save/remove require the revision the dialog loaded; stale edits fail with “Changed in another window.
Reopen Add-on tabs to see it.” A new origin absent from the page’s loaded CSP shows a reload prompt.

Names are 1–40 characters; IDs are 1–40 lower-case ASCII letters, digits and hyphens with an alphanumeric
first and last character. Icons must be from the existing list, default `globe`. URLs are checked and
rebuilt with the web-preview parser against the UI and panel ports. Every ticked agent must exist.
For `addon.message`, `origin` is the browser origin of the URL the window framed. The daemon requires it to
equal the current registration’s origin and checks the agent tick before looking up the agent. It also checks
1–300 characters of text and 30 attempts per rolling hour per add-on; refused attempts count too.
The limit is in memory until backend restart.
The normal message record and envelope carry `from: "addon:<id>"`, `origin: "addon:<id>"`, `hop: 0`;
subsequent replies retain provenance and use the existing hop, recipient and delivery limits. Add-on origins
are per-message grants and cannot be set in agent `accepts`. The window exposes only the fixed message
errors listed in [Add-on tabs](ADDONS.md), never raw RPC errors.
