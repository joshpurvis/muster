# muster CLI

Everything the UI can do to a running agent, from a shell or from another agent. The CLI talks
to the daemon over `POST /api/rpc` with the client token from the discovery file (see
docs/PROTOCOL.md). It starts the daemon when needed, except for `ls`/`status`, which just report
that nothing is running (`ls` prints `muster daemon: not running`, or `[]` with `--json`, and
exits 0). The design follows herdr's `agent list/read/prompt/wait` commands.

## Targets

Commands that act on a session take a **target**:

| Form | Meaning |
|---|---|
| `12` | session id 12 |
| `.` | this session (`$MUSTER_SESSION_ID`; error outside a muster session) |
| `fix-auth` | exact session name, else exact tab (channel) name, case-insensitive |
| `fix` | unique case-insensitive prefix of a session name or tab name |
| `tab/name` | session `name` inside tab `tab` (either part may be a prefix) |
| `fix src/main.rs` | a string that is exactly a session or tab name is taken whole, even with a `/` in it |

A tab name resolves to that tab's agent session when it has exactly one live agent (claude or
codex), else its only live session. Archived tabs and removed sessions are never matched. An
exited session only matches by id or exact name, and an exact name matches exited sessions only
when no live session has it. All digits is always an id (never a name or prefix). Ambiguous targets fail with exit code 2 and
list the candidates (`id  tab/name  kind  state`).

## Commands

| Command | What it does |
|---|---|
| `muster` | Open a new window (reclaims a closed window with tabs first). The native window runs in its own detached process, so the command returns at once. |
| `muster open [path] [--window N]` | Open a window: window N, else a new one. With a path: add the folder (`workspace.add`), create a window unless `--window` is given (`window.create`), open a shell tab there (`channel.create` with `agent: "shell"`), then open the UI on that window. A shell rather than an empty task: since v2 a tab is a session, so a task without one has no tab and no window would show it. |
| `muster ls [--all] [--json]` (alias `list`) | Table of live sessions: `ID  WIN  TAB  NAME  KIND  STATE  FOR  DETAIL`. `FOR` is the time in state (`3m`). `--all` includes exited sessions. `WIN` is the session's own window (a tab is a session, so a task's sessions may be in different windows), or `hidden` for a named agent whose tab was closed (it still runs). `--json` prints `SessionInfo[]` (which carry `window_id`) with `channel_name`, `link` and `mention` added (docs/MCP.md "Links"). |
| `muster read <target> [-n LINES] [--screen] [--json]` | Print the last LINES (default 50) lines of output as plain text. `--screen` prints the visible screen instead. Trailing blank lines are dropped. `--json` prints `{id, lines}`. |
| `muster send <target> [TEXT...] [--interrupt] [--wait] [--until STATE]... [--timeout SECS]` | Send a prompt through the injection queue (bracketed paste, then Enter; queued while the agent is busy). TEXT words are joined by spaces; with no TEXT or `-`, stdin is read. `--interrupt` interrupts a busy agent first. `--wait` blocks until the agent has started and then reached a settled state (the default `until` set, see `wait`), prints the final state line (`id  tab/name  state  detail`) and exits 0, or 124 on timeout. `--until` implies `--wait`; `--timeout` (default 600) applies to the whole wait. Without `--wait` it prints `tab/name: sent` or `tab/name: queued (N waiting)`. Text starting with `-` goes after `--`. |
| `muster wait <target> [--until STATE]... [--timeout SECS] [--json]` | Block until the session is in one of the states. Default: idle, needs_approval, asking_question, error, stuck or exited. `needs_human` is accepted as a group. Prints the state line and exits 0 when matched, 124 on timeout (default 600 s). `--json` prints the `session.wait` reply. |
| `muster keys <target> KEY...` | Send keys: `enter`, `esc`, `tab`, `space`, `backspace`, `up/down/left/right`, `ctrl+<x>`, `alt+<x>` (a character or key name), `shift+tab`, `home`, `end`, `delete`, `pageup`, `pagedown`, modified cursor keys (`ctrl+left`, `alt+up`, `ctrl+shift+end`: xterm `CSI 1;m X`), a single character (itself), or `text:<literal>`. Names are case-insensitive. All keys go in one `session.input` with `keys: true`, so unmodified cursor keys follow the terminal's cursor mode. |
| `muster approve <target> [--always \| --deny]` | Answer the permission prompt. |
| `muster interrupt <target>` | Interrupt (Esc for agents, Ctrl-C for shells). |
| `muster new [PATH] [--profile PROFILE] [--kind claude\|codex\|shell\|antigravity\|none] [--worktree] [--base REF] [--name NAME] [--window N] [--prompt TEXT] [--json] [-- AGENT_ARGS...]` | New tab in PATH (default: cwd), default kind claude (`--agent` is the flag's old name, still accepted), no worktree unless `--worktree` (`--base` needs it). No `--name`: auto-named. `--window N` puts the tab (the task's first session) in window N, which must exist. No `--window`: inside a muster session, that session's window, else the daemon's default. `--kind none` creates a task without a session: it has no tab, so no window shows it until a session starts in it; the daemon closes a task when its last session is removed, never one that never had one. Arguments after `--` go to the agent CLI of the tab's first session, after muster's permission flags (`channel.create` `extra_args`), and again on its restarts: `muster new . --kind codex --prompt "hi" -- -m gpt-6.2-sol -c model_reasoning_effort=xhigh`. They need an agent (not `--kind none`), and only an allowlist of flags is accepted (model, effort, resume and similar; see docs/PROTOCOL.md "Channel permissions"): anything that could change the agent's permissions is refused, set the tab's permissions instead. Prints the new session id; `--json` prints `{channel, session}`. |
| `muster move <target> --window N` | Show the session (tab) in window N (`session.set_window`, with `from_window_id` so a concurrent move isn't overridden). Window N must exist. The session stays in its tab (task); the task's window follows once all its sessions are in N (or none is left in the task's window). Prints `id  tab/name: window A -> N`. The window isn't opened or raised. |
| `muster rename <target> <name> [--tab]` | Rename the session, or its tab with `--tab`. |
| `muster close <target>` | Close the session's tab: stop it if it runs and list it under Archived sessions, as the tab's own close does. Inside an agent's session it goes as that session (`session.close`, the MCP `close_session` tool's rules): only sessions it started, or their children; never its own or a named agent's. In a shell tab the human opened, or outside Muster, it closes any tab (a named agent's tab is hidden and keeps running, as its × does). Prints `ID  TAB/NAME: closed`. |
| `muster kill <target>` / `muster restart <target>` | Kill or restart the session. `muster kill` also stops a named agent whose tab was closed (hidden). |
| `muster events [--json] [--session TARGET] [--tab NAME]` | Stream daemon events (`GET /api/events`) until Ctrl-C, so scripts don't poll. Default: one line per session state change, `HH:MM:SS  ID  TAB/NAME  FROM -> TO  DETAIL` (local time of the change; `FROM` is `new` for a new session, `TO` is `removed` for a removed one). Each message to a named agent adds a line `HH:MM:SS  msg ID  FROM -> TO  origin=O hop=N  FIRST LINE` (with `refused: WHY` or `replied`). `--json`: every `session_upserted`, `session_removed`, `channel_upserted`, `channel_removed`, `window_upserted`, `window_removed`, `agent_upserted`, `agent_removed` and `agent_message` event, one JSON object per line exactly as the daemon sent it, flushed per line (plus `lagged`, below). `--session` keeps one session's events (and its tab's, its tab's window's and its own window's); `--tab` (exact tab name, else unique prefix) keeps that tab's, including a session moving out of it. Both are resolved once, at the start. Never starts the daemon: exit 1 when none runs. When the daemon stops, it prints `muster: the daemon stopped` to stderr and exits 0. After `lagged` (the reader fell behind) it re-reads the state and says so on stderr. |
| `muster pair [--name N] [--scope view\|interact\|manage] [--ttl SECS] [--url URL]` | Pair a phone (docs/ANDROID.md). Prints the `tailscale serve` commands when tailscale doesn't already proxy to this daemon's port, a QR code of `https://<host>/m/#pair=<code>` (needs `qrencode`), and the short code, then waits: `paired: <name> (device N)` and exit 0, or exit 1 when the code is burnt (three wrong codes), replaced or expired. Default scope `interact` (approve, prompt, keys); `manage` also opens and closes tabs. `--url` overrides the tailscale name. |
| `muster devices [--json]` | Paired devices: `ID  NAME  ACCESS  ALERTS  LAST`. ALERTS is `off`, `on`, `on (sent 2m ago)` or `failing` (phone alerts, docs/PROTOCOL.md "Phone alerts"). Never starts the daemon. |
| `muster devices revoke <id\|name>` / `--all` | Revoke: the device's connections close at once, its phone alerts stop (its push subscription is deleted) and it must pair again. |
| `muster agent new <name> [--profile PROFILE] [--kind claude\|codex\|antigravity] [--provider subscription\|openrouter] [--model M] [--effort E] [--persona TEXT \| --persona-file F] [--accepts ORIGINS] [--autostart] [--sleep-after TIME] [--claude-mode MODE] [--codex-sandbox SANDBOX] [--antigravity-mode MODE]` | Create an agent (PLAN.md §10, `agent.create`): its home dir `<data>/agents/<name>/` with `CLAUDE.md` / `AGENTS.md` from the persona and `memory/`. Default kind claude. `--accepts` is a comma list of `human`, `schedule`, `webhook` (default: `human` for claude and antigravity, all three for codex). `--autostart`: start it whenever the daemon starts. `--sleep-after 90m` (minutes, `Nm`, `Nh`; 5 minutes to 7 days): stop its process once it has been idle that long; a message sent with wake on wakes it into the same conversation (docs/PROTOCOL.md "Sleep and wake"). `--claude-mode plan\|default\|accept_edits\|auto\|bypass` / `--codex-sandbox read_only\|workspace_write\|workspace_write_network\|full_access`: its tab's profile. `--antigravity-mode plan\|accept-edits\|auto\|full-access` sets the mode for Antigravity. New agents use Claude `auto`, Codex `workspace_write` and Antigravity `auto` unless specified. Claude `default` uses the account setting. `--provider openrouter`: run Claude or Codex on OpenRouter, billed per token to the backend's `OPENROUTER_API_KEY` (refused without that key; a Codex agent there needs `--model` with its vendor, e.g. `openai/gpt-6.1-sol`; see docs/PROTOCOL.md "OpenRouter"). Prints `agent NAME (KIND, accepts …): home DIR` (`KIND on OpenRouter, pay per use` for one there). |
| `muster agent edit <name> [--overwrite-hand-edits] [--kind claude\|antigravity\|codex] [--profile PROFILE [--save-notes] [--reason TEXT]] [--now] [--provider subscription\|openrouter] [--model M] [--effort E] [--persona TEXT \| --persona-file F] [--accepts ORIGINS] [--autostart on\|off] [--sleep-after TIME\|off] [--self-handoff on\|off] [--tools-up-front on\|off] [--lead on\|off] [--merge-pr on\|off] [--claude-mode MODE] [--codex-sandbox SANDBOX] [--antigravity-mode MODE]` | Change an agent (`agent.update`): only the given fields change; an empty `--model ""` / `--effort ""` clears it. A persona rewrite refuses hand edits and shows a diff. Repeat with `--overwrite-hand-edits` to keep the existing file as `<file>.before-edit-<ms>`. Add `--persona-file PATH` to supply its text as the new persona. Revocation alone leaves a hand-edited file in place. Omitted permission settings keep their current values. Provider, model, effort and permissions apply from its next start (switching to OpenRouter needs the key). `--profile` moves a Claude agent to another account profile (name, id or `default`): its next start is a new conversation there with a `HANDOFF.md` from Muster's records, and memory/ comes along; the old conversation stays on the old profile. **Without `--now` a running agent keeps its current account and conversation until its next start**; the command says which happened (`reviewer moved to Work now: …` or `reviewer moves to Work at its next start …`). `--now` restarts it on the new account at once if it is idle, with nothing queued and no sub-agents or background commands still running. A busy agent moves at its next start. `--now` without `--profile` or `--kind` applies an account move already waiting, the same way (refused when none waits). Nothing is asked of the agent first unless `--save-notes`: then a running, idle agent whose account isn't at its limit is asked to write what it needs into memory/ (a turn on its current account). With `--now`, Muster waits for its reply, up to 10 minutes, then restarts it on the new account if it is idle; otherwise, and without `--now`, it moves at its next start. Without `--save-notes`, its memory/ notes come along and HANDOFF.md gives it its recent Muster messages (`--no-save-notes`, the old opt-out, is accepted and does nothing). Only the human asks for notes, since the prompt is typed into the agent as yours: `--save-notes` is refused inside any Muster tab (an agent's or a shell's) and from agents; run it in a terminal outside Muster, or tick "Wake it first to save notes" in the move dialog. `--reason` goes into HANDOFF.md. `--profile`, `--now` and `--reason` work from an agent's session too, also for an agent that takes scheduled or triggered work (`--save-notes` doesn't, as above). When `--now` can't restart it, the line says why (`… can't restart now (unsent text is in the input box), so it moves to Work at its next start.`); when its new account can't start (disabled, say), nothing is stopped and the move still waits. Adding `schedule` or `webhook` to `--accepts`, a new `--provider` for a Claude agent that still takes scheduled or triggered work after the change (or is named in a schedule), and a new working repository are refused here: do them in Edit agent in Muster's window. `--self-handoff on` lets a Claude or Antigravity agent start itself fresh from a handoff file (`muster start-fresh`, docs/MCP.md "Self handoff"): only the human turns it on, so it is refused when run inside any Muster tab (an agent's or a shell's, even without `$MUSTER_SESSION_ID`); run it in a terminal outside Muster, or tick it in Edit agent. `off` works anywhere. `--tools-up-front on` gives a Claude or Antigravity agent's sessions Muster's seven message tools in the prompt from the start instead of looking each one up (about 2,200 more tokens on every request, 2,700 on Antigravity, mostly cached; an Antigravity lead agent also gets the tools that run its workers, about 6,000 in all; from its next start; docs/MCP.md "Message tools up front"). Like `--self-handoff on`, only the human turns it on: refused inside any Muster tab, and for Codex agents. `off` works anywhere. `--lead on` makes a Claude, Codex or Antigravity agent a lead agent. In a turn a reminder or a schedule started, what it sends (`ask_agent`, `tell_agent`, `send_message`, `reply`, and `muster ask/send/new` from its tab) and the sessions it starts go as origin `lead`, which agents and sessions take like the human's, so it can start builders and message other agents from there; each message still counts one hop (8 at most), a trigger's work keeps the usual rules, and nothing scheduled work reaches can set reminders or schedules (docs/MCP.md "Lead agents"). The role is off by default and changes take effect immediately. Only the human can turn it on. If the agent accepts Schedule or Webhook after the edit (both are on by default for Codex), use Edit agent > More options > Lead agent in Muster's window. Schedule includes scheduled messages from other agents. For a human-only agent the owner can also use `--lead on` from a terminal outside Muster. `off` works anywhere. `--merge-pr on` separately lets a lead merge plumbing PRs without your click in any repository where your `gh` login can merge. This defaults to off even for existing leads. The same owner and window restrictions apply. Only active human-origin turns qualify. Active cards and commits you asked to change block direct merges. `--merge-pr off` revokes this grant alone. `--lead off` revokes both. `--kind claude`, `--kind antigravity` or `--kind codex` changes the CLI and starts a fresh conversation at the next start. The agent keeps its name, tab, memory/, persona, accepted origins, schedules, reminders, waiting messages and lead flag. Muster keeps the previous generated file as `<file>.before-<old kind>`, even when both CLIs use `AGENTS.md`. Model and effort reset to defaults and the provider to subscription unless specified. Codex on OpenRouter needs an explicit model. Leaving Claude clears the profile. Switching to Codex clears self handoff and tools up front; between Claude and Antigravity both stay as they are. Permissions follow the destination mapping in docs/PROTOCOL.md under “Switching an agent's kind”. Both Codex workspace modes become Accept edits. Use the window to switch onto or off a Claude subscription if the agent will accept Schedule or Webhook or a schedule names it. A running agent keeps its current CLI until its next start. Add `--now` to restart it if idle. To retry a deferred switch while the old CLI is still running, use `muster agent edit <name> --kind <saved-kind> --now`. Choose a Claude account, or grant options the old CLI doesn't have, in a separate edit after switching. Only the human switches (refused inside any Muster tab). Prints `updated NAME (…)`, and for a move or a switch what happens next. |
| `muster agent ls [--json]` (alias `list`) | `NAME  KIND  MODEL  ACCEPTS  SELF-HANDOFF  SESSION  STATE` (KIND reads `claude·openrouter` for an agent on OpenRouter; SELF-HANDOFF `on` when it may start itself fresh). Below the table, one line per agent with prompts waiting and why (`builder-2: 2 prompts wait: unsent text is in the input box: send it or clear it`). `--json` prints `agent.list`, each agent with `link` and `mention`. |
| `muster agent context [NAME ...] [--json]` | One row per named agent, or all agents when names are omitted. JSON fields are `name`, `kind`, `state`, `context_tokens`, `context_window_size`, `context_at`, `last_active_at` and `session_id`. Times are Unix milliseconds. Context comes from Claude’s last request in the conversation it would resume, or Antigravity’s title callback for the current run. Antigravity estimates tokens from the used percentage when the request counts are absent. `context_at` dates receipt of the reading. `last_active_at` dates the latest retained hook or state-change event for the current session. Unknown values print as `-` or JSON `null`, including Codex context. The command reads the running daemon without starting or waking agents. |
| `muster agent sleep <name>` | Put an idle agent to sleep now (`agent.sleep`): its process stops, its tab and conversation stay, and a message sent with wake on, a schedule run, `muster send` or typing into its tab wakes it (a message sent with wake off waits for it instead). Refused, with the reason, while it works, waits for you, has sub-agents or background commands still running (including work that carried over from `/clear`), has prompts waiting (it says why they wait) or unsent text in its input box, or before its conversation is saved. `muster agent ls` shows it as `asleep`. |
| `muster agent rm <name>` | Remove the agent and its session; the home dir (persona, memory) stays. |
| `muster agent start <name> [--fresh]` | Start the agent's session (cwd = its home dir, in the agent's own tab in the "agents" workspace), restart it if it exited, or report the running one; an asleep agent wakes (`… (woke it: it re-reads its conversation)`; with `--fresh`, `… (woke it into a new conversation: its old one is not re-read)`). Claude, Codex and Antigravity agents resume their last conversation. Codex uses `codex resume` after a finished turn. Antigravity uses `--conversation` once its status callback supplies a conversation ID. `--fresh` starts a new conversation (restarting a running agent), keeping the prompts that waited to be typed into it: they go into the new conversation once it is ready (`2 prompts wait: typed into the new conversation once it is ready …`); messages from other agents or schedules that waited go back to their senders as refused, since the restart may change what the agent is allowed to do. Prints the session id (`… (already running)`). An agent whose tab was closed keeps running hidden; this doesn't show it (its row in the sidebar does). |
| `muster ask <agent> [TEXT...] [--timeout SECS] [--json]` | Ask an agent and print its reply (`agent.ask`): starts it if needed, delivers with an envelope, waits for this message's turn to end (default 600 s, max 1800). TEXT as for `send` (none or `-`: stdin). Inside a muster session (`$MUSTER_SESSION_ID`) the ask is that session's: an agent's runs MCP `ask_agent` (its origin and hop, permission check, rate limit); outside one it is the human's (`human`, hop 0). There is no flag to set the origin. Exit 0 with a reply, 124 on timeout (the message stays delivered. A later final message can reach a Claude sender as a quiet note and stays in the message log. A later explicit `reply` follows MCP reply delivery rules), 1 when refused or the agent stopped without a reply (a prompt for the human, an error). If the agent reported no final message for this message, the end of its terminal is printed after a note on stderr that it may belong to another prompt (exit 0). `--json` prints the `agent.ask` reply. |
| `muster reply <msg_id> [TEXT...] [--no-wake] [--json]` | Inside an agent's session only: answer message `msg_id` (from its `[muster msg <id> …]` line) after the turn that received it. It calls the session's MCP `reply` with that session's own token (`$MUSTER_TOKEN`, else its token file), never through the client token, so nothing outside the session can answer as the agent (Codex hides `*TOKEN*` variables from the commands it runs, so a Codex agent uses the MCP tool `reply` instead) (once per message, only for messages delivered to this agent; docs/MCP.md "Late replies"). TEXT as for `send`. With `--no-wake`, unless a waiting ask takes it, the asker gets it at the start of its next turn that can take it instead of a new turn (MCP `reply` with `wake: false`; docs/MCP.md "Quiet messages"). Prints how it reached the asker (returned to the waiting ask, delivered as message N, waiting for its next turn, shown in the sidebar's message log). Exit 1 when it was refused before being stored, or stored but not delivered (a guard refused it, the asker is gone). Outside an agent's session it is refused: the human never replies to agent messages. |
| `muster start-fresh FILE [--json]` | Inside a named agent's session only: ask for its own fresh start from handoff file FILE (relative to the current directory), through the session's MCP `start_fresh` with its own token (Muster checks the call comes from that session's own processes). Only for agents the human allowed (`agent edit --self-handoff on`), Claude and Antigravity only (Antigravity with `antigravity-messaging` on), at most once every 30 minutes; FILE must exist inside the agent's home folder or working directory. Prints what happens next: once the agent is idle, Muster types `/clear` (its process and background tasks keep running) and then one prompt naming FILE (docs/MCP.md "Self handoff"). Exit 1 when refused, with why. |
| `muster note ls/new/read/write/append/rename/open/close/rm/triggers` | Plain-text notes shared with agents. See "Notes" below. |
| `muster link note\|panel\|tab\|agent <target> [--url]` | Print the Markdown link that mentions it to the human, `[Pairs to review](muster://note/91)`: clicked in Muster's window, it shows that note, panel, tab or agent (docs/UI.md "Links"). The target is a note id or title (as for `note`), a panel id, a session target (as above) or an agent name. `--url` prints the address alone. Reads only; exit 2 when there is no such thing. |
| `muster schedule add/ls/rm/pause/resume/run/skip/renew/history/approve` | Recurring and one-off messages to a named agent, and triggers (`--on note:/git:/gh:/url:/files:`); `approve` an agent's proposal. Inside an agent's session, `propose` and `remind`. See "Schedules" below. |
| `muster trigger <name> [DATA...]` / `--url <name>` | Fire a URL trigger now, or print its URL and secret. See "Triggers and Then" under "Schedules" below. |
| `muster pr list --repo OWNER/NAME [--limit N]` / `muster pr snapshot --repo OWNER/NAME NUMBER [--media-dir DIR] [--max-diff-bytes N]` | Read-only GitHub fetches for PR reviews, printed as JSON; no daemon needed. See "PR snapshots" below. |
| `muster queue TARGET [--clear\|--resume]` | Inspect waiting prompts and interrupted delivery records as JSON, with `waiting`: why they are not typed now, in plain words. After inspecting the terminal, `--resume` forgets only the interrupted record and lets the waiting prompts continue (the interrupted prompt is not resent); `--clear` discards all the queue records. Neither undoes commands or erases terminal input. |
| `muster ui-install PATH` | Stage and activate a complete built UI directory, without restarting either service. Refresh the window to load it (open windows offer a "Reload" banner within a few seconds). Previous release directories are retained for rollback and existing pages. Refuses incompatible manifests and symlinked content. `MUSTER_WEB_DIR` on the backend overrides installed releases. |
| `muster reload` | Replace the application backend while its terminal host and terminal processes keep running. Clients reconnect to the same endpoint. Refused, with the backend left running, when `MUSTER_PORT` or `MUSTER_PANEL_PORT` here is one the new backend couldn't use. A window's "Restart backend" banner runs this from the path the backend was started from (`daemon.reload`). The new backend gets the environment of the process that runs `reload`: typed in a shell, that shell's; from the banner, the running backend's (its OpenRouter key included). One exception: run without `OPENROUTER_API_KEY` in its environment while the backend has a key (an agent applying a build from its session), it asks the backend to restart itself (`daemon.reload_handoff`), so the new backend keeps the old one's environment and key, and says so; that needs this binary to be the one the backend was started from, else it reloads the usual way and notes the key is dropped. Run where the backend's process isn't visible (a sandboxed command in its own PID namespace, e.g. Claude Code's Bash in an OpenRouter session), it always has the backend restart itself; `muster ls` and the other commands find the backend there by its discovery file and token. `env OPENROUTER_API_KEY=… muster reload` sets or changes the key and `env OPENROUTER_API_KEY= muster reload` clears it, without ending any session. |
| `muster stop` | Explicitly stop both backend and terminal host, terminating sessions. A window's "Shut down Muster…" does the same (`daemon.shutdown`). A terminal host of another protocol version (started by an older build) is stopped too, by signal, once its identity is confirmed. Refused, with nothing stopped, while a restart or reload holds the lifecycle lock (`<runtime>/lifecycle.lock`); `muster reload` is refused the same way. |
| `muster restart-all` | `muster stop`, then start the daemon again, without opening a window: every session ends, open windows reconnect. Before anything stops it holds the lifecycle lock, checks that it can stop both (taking a handle on the backend's process, a pidfd, so a pid reused meanwhile is never signalled), and snapshots and checks the release it will start (this build and the terminal host beside it, as a daemon start does): the snapshot's backend must answer `--version` as this build, its host must start on scratch directories and answer this build's protocol (a truncated host, or one of another protocol version, is refused), and the data directory needs 64 MB free. It then starts the daemon from that snapshot, so a rebuild meanwhile changes nothing, and checks that the backend that answers is the one it started, running that snapshot on a new host started from it. It refuses before stopping anything when a check fails, and once something has stopped it goes on only when that step has finished (the backend exited, waiting up to 120 s; the host gone). A failure after that point is written to `<runtime>/restart-failed`; the next start (`muster`) prints it once, and `muster status` shows it. A window's "Restart Muster…" runs it (`daemon.restart`). Hidden from `--help`. |
| (any start) | `muster`, `muster daemon` and every command that starts the daemon wait while a restart, reload or stop holds the lifecycle lock (up to 4 minutes, saying so once), then use the backend it left, instead of starting one in the middle of it. |
| `muster config antigravity-messaging [on\|off]` | Print or change the `antigravity-messaging` setting (off by default): whether Muster types automated messages into Antigravity agents and sessions (agents' and sessions' messages, schedules, reminders, triggers, answers, panel events; docs/MCP.md "Messages to Antigravity"). `on` works only in a terminal outside Muster, or from the ⋯ menu in Muster's window: Muster checks the program behind the connection, so inside a Muster tab it is refused, also with `$MUSTER_SESSION_ID` removed; `off` works from anywhere. Prints `antigravity-messaging on` or `off`. While it is off, `send`, `ask`, `keys`, `new` (with or without `--prompt`) and `agent start` run inside a Muster tab are refused for an Antigravity target (checked the same way); `send`, `keys`, `new` and `agent start` from a terminal outside Muster still work, and `ask` is refused from anywhere (Muster types an agent message in). |
| `muster status` / `url` / `daemon` / `hook` | As before. With the native window on Linux, `status` also prints a `next native window:` line: the WebKitGTK renderer a window opened from this shell would use and why, and the fallback marker's path when there is one (README.md, "Native window renderer"). |

New sessions receive `$MUSTER_BIN` pointing to `<data>/bin/muster`; agent hooks use the
same stable executable path. Successful backend startup atomically switches it to a
private copy of that build, so callers survive deletion of the original checkout.
The first startup requires both executables side by side; backend-only updates can
reuse the saved host binary. This never restarts a running host. Executable snapshots
under `<data>/application-releases` are retained rather than pruned during updates.

Inside a muster session, `send`, `keys`, `ask` and `new` pass `$MUSTER_SESSION_ID` to the daemon
as `from_session`, so what an agent does through the CLI is attributed to it: `send` and `ask` run
as its MCP `send_message` / `ask_agent` (same guards and rate limits), and `keys` and `new` carry its
provenance (docs/MCP.md "Agents"). From a shell tab they carry that shell's provenance, which is the
human's unless an agent typed into it.

Output: human tables go to stdout, errors to stderr as `muster: <message>`. Exit codes: 0 ok,
1 error (including a `wait`/`send --wait` whose session exited before reaching the state),
2 bad or ambiguous target, 124 timeout.

`send --wait` on a shell: shells only show as working while a foreground job runs (sampled
every 250 ms), so a command that finishes at once is taken as started after about 1.5 s
(agents: 10 s).

## Panels

Run inside a Muster session (`MUSTER_SESSION_ID` is required). Commands use the same
task-scoped backend and limits as the MCP tools and print JSON.

```sh
muster panel open --title Review --app markdown --data '{"markdown":"# Review"}'
muster panel open --title Screenshot --app image --data '{"path":"shots/login.png","alt":"Login page"}'
muster panel open --title Preview --app custom --html-path ./review.html --data '{}'
muster panel update 1 --data '{"markdown":"# Updated"}' --title 'Updated review'
muster panel list
muster panel wait 1 --timeout-seconds 300
muster panel event 1 42
muster panel close 1
```

`open` and `list` print each panel's `link` and `mention` too. Open/update also accept `--html '<html>…</html>'` instead of `--html-path`. Open accepts
`--csp '{"resourceDomains":["https://cdn.example"]}'`; fetching remains blocked. HTML paths
must stay in the task cwd. Omit the ID on `wait` for any panel in the task; timeout is 0–1800
seconds (default 300). A timeout prints `{events: [], remaining: 0, timed_out: true}` and exits
successfully; a wait fails if the session moves to another task or restarts. `event` fetches
the full event that a panel prompt showed only as a placeholder (panel ID, then event ID).

## Notes

Plain-text notes you and agents share (docs/UI.md "Notes", docs/PROTOCOL.md "Notes"). Work
inside or outside a session; inside one, writes are attributed to that session's agent and share its MCP rate limit (a shell
tab counts as you). `<note>` is an id (all digits), an exact title (case-insensitive) or a unique
title prefix; ambiguous or unknown ones exit 2.

| Command | What it does |
|---|---|
| `muster note ls [--json]` (alias `list`) | `ID  REV  BYTES  OPEN  UPDATED  BY  TITLE  LINK`. `--json` prints `note.list`, each note with `link` and `mention` (docs/MCP.md "Links"). |
| `muster note new [--title T] [TEXT...]` | Create a note (empty without TEXT; `-` reads stdin). Prints its id, and on stderr `link: [title](muster://note/ID)` to mention it with. Not shown until opened. |
| `muster note read <note> [--json]` | Print the text exactly (no newline added). `--json` prints the whole note, with its `rev`, `link` and `mention`. |
| `muster note write <note> --rev N [TEXT...]` | Replace the text (none or `-`: stdin, as is). `--rev` is the revision you read; refused when the note changed since. Prints `note ID: rev R: [title](muster://note/ID)`. |
| `muster note append <note> [TEXT...]` | Add at the end, on a new line (none or `-`: stdin, trailing newlines dropped). Never conflicts. Prints `note ID: rev R: [title](muster://note/ID)`. |
| `muster note rename <note> <title>` | Rename it. |
| `muster note open <note> [--window N]` | Show its tab in window N, else beside this session (needs a session). Prints `note ID: window N: [title](muster://note/ID)`. |
| `muster note close <note>` | Close its tab; the note stays. |
| `muster note rm <note>` | Delete it for good. Refused from an agent's session. |
| `muster note triggers <note> [on\|off]` | "Allow triggers": only then can a schedule's note trigger fire on its changes (off by default). Refused from an agent's session. |

```sh
muster note new --title "Release checklist" "- [ ] changelog"
echo "- [ ] tag v0.4" | muster note append release
muster note read release --json | jq .rev     # then: muster note write release --rev 3 - < plan.txt
```

## Questions

Questions agents posted for you with the MCP tool `post_question` (docs/MCP.md "Questions for
the human"). Read-only here (apart from `start-at`): you answer in the Questions tab of Muster's
window (docs/UI.md "Questions"; only a click there answers as you), or a lead records the answer
you give it in chat with `record_answer`; either way the answer reaches the asking agent as a
message. Needs a running daemon (it doesn't start one).

| Command | What it does |
|---|---|
| `muster questions [--all] [--json]` | The open questions, oldest first: number, age, asker, product, what it holds up, the question, its lettered options with the asker's pick, what happens if you don't answer, and the asker now (idle for how long, asleep, cold: its next message re-reads its whole conversation). `--all`: answered and withdrawn ones too, with the answer, who recorded it (or "in the Questions tab") and how it was delivered. `--json` prints `question.list`. |
| `muster questions show <N\|QN> [--json]` | One question in full: context, example, each option's why, details, links, pictures, the asker's note to itself, the answer and its delivery. |
| `muster questions start-at <N>` | Before the first question is posted: make it QN, so numbers carry on from a list you kept elsewhere. Refused once any question exists, and from an agent's session. |

```sh
muster questions
muster questions show Q3
```

## Schedules

Recurring or one-off messages to a named agent (docs/PROTOCOL.md "Schedules", docs/UI.md "Agents
panel"). Each run is an ordinary message with origin `schedule` at hop 0, so the agent must accept
scheduled work (tick Schedule in Edit agent, in Muster's window; a Codex agent does by default)
and its caps apply. Only you make or change schedules: these commands are refused from an
agent's session, or from a shell tab an agent spawned or typed into (any other shell tab counts as
you), except `muster schedule settings --cap/--quiet`, which agents may run too, and the agent's
own `propose`, `remind`, `pause` and `rm` (below). Times print in this machine's zone.

**From the command line, new or wider schedules wait for your click.** An agent can run
`muster` as you, so what the command line makes can't run unattended on its word alone: a
schedule you `add`, `resume`, un-skip (`skip --undo`) or `renew` here is made but **held**. It
prints `Waiting for your approval: … click Approve in Needs you at the top of Muster's sidebar`, shows as
`held` in `muster schedule ls`, and runs only once you click **Approve** on its card (or goes with
`muster schedule rm <id>`; one nobody approves goes after 7 days). Pausing and removing apply at
once. Settings that loosen a limit (`resume --all`, a higher spend cap, another watched folder),
allowing triggers on a note and letting an agent take scheduled work are only in Muster's window:
here they are refused with where to do it (docs/SCHEDULING_PLAN.md "Approval and its limits").
The unattended cap and the quiet hours are not: `muster schedule settings` changes them either
way, here and in an agent's session.

Both `schedule add` and `schedule propose` accept `--starts-at` (inclusive), `--ends-at`
(exclusive) and `--max-runs` (1–10,000 delivered automatic runs). Use Unix milliseconds or
`YYYY-MM-DDTHH:MM` in `--tz`. Skips, refusals, manual runs and follow-up steps do not count.
The first limit reached stops the schedule. `schedule ls` shows dates and progress.

On non-expiring agents such as Codex or OpenRouter, you can approve a later phase more
than 7 days in advance. For example, run daily checks during the first week and three
checks a week thereafter. The end of the first phase prevents overlap even if a check is skipped.

Recurring Claude subscription schedules expire 7 days after approval unless renewed.
A later start does not move that deadline. Create and approve each phase less than 7 days
before its first slot. Muster refuses a phase whose first slot is at or after expiry.

```sh
muster schedule add worker --daily 09:00 --tz UTC --starts-at 2027-01-01T00:00 --ends-at 2027-01-08T00:00 --max-runs 7 "Review the queue"
muster schedule add worker --weekly mon,wed,fri@09:00 --tz UTC --starts-at 2027-01-08T00:00 "Review the queue"
```

| Command | What it does |
|---|---|
| `muster schedule add <agent> TIMING [options] [PROMPT...]` | Create one (`schedule.create`). TIMING is one of `--every 15m\|30m\|1h\|2h\|3h\|4h\|6h\|8h\|12h`, `--hourly` (or `--hourly=:MM`), `--daily HH:MM`, `--weekdays HH:MM`, `--weekly DAYS@HH:MM` (`mon@09:00`, `mon,thu@17:30`), `--cron "M H DOM MON DOW"` (at most every 15 minutes) or `--at WHEN` (once: `HH:MM` for the next one, `"YYYY-MM-DD HH:MM"`, or `+20m` / `+2h`). PROMPT as for `send` (none or `-`: stdin); it may use `{date}`, `{last_run}` and `{last_reply}`. Options: `--name`, `--tz ZONE` (default: this machine's), `--if-missed auto\|run\|skip`, `--fresh` (a new conversation each run), `--notify failure\|always\|never`, `--note <id\|title>` (append each reply there; a new title makes the note), `--quiet-hours on\|off` (default on for a Claude subscription agent), `--max-per-day N` (at most N runs a day, each counted toward the day it was scheduled for in its time zone, so a catch-up after midnight counts toward the day it missed; Run now doesn't count), `--paused`. Prints `schedule ID: <reading> (<zone>)` and that it waits for your approval (above); made in Muster's window instead, it prints its next time and, for a Claude subscription agent, the 7-day expiry. |
| `muster schedule ls [agent] [--json]` (alias `list`) | `ID  AGENT  STATUS  NEXT  LAST  NAME  (WHEN)`; says so first when all schedules are paused. `--json` prints `schedule.list`. |
| `muster schedule rm <id>` | Remove it and its history. |
| `muster schedule pause <id>` / `resume <id>` | Pause one; resume one (held for your click: above). `pause --all`: "Pause all schedules" on (each schedule's own pause stays); `resume --all` is refused here: resume all in Muster's sidebar (Channels ⋯, or All schedules paused · Resume). |
| `muster schedule run <id>` | Run it now (origin `schedule`, outside its timing and quiet hours). Prints `run N: started`, or `skipped` when its previous run is still going. |
| `muster schedule skip <id> [--undo]` | Skip its next run, or stop skipping it (`--undo` is held for your click). |
| `muster schedule renew <id>` | Ask to renew a Claude subscription agent's recurring schedule for 7 days: held, and your click on Approve renews it from then. |
| `muster schedule settings [--cap N] [--quiet HH:MM-HH:MM]` | Without flags, prints the unattended cap and the quiet hours (`schedule.settings.get`). `--cap N`: the unattended (scheduled or triggered) messages each agent may get a day, 1 to 200; `--quiet 23:00-07:00`: the quiet hours. Both change either way from here and from an agent's session; the other scheduling settings are under the sidebar's Channels ⋯ → Scheduling settings. |
| `muster schedule history <id> [--limit N] [--json]` | Its runs, newest first: `RUN  TIME  KIND  OUTCOME  REASON` (with how long a run took). `--json` prints `schedule.runs`. |

```sh
muster schedule add worker --weekdays 09:00 --note "PR summaries" Summarise the PRs opened since {last_run}
muster schedule add worker --at +20m Check whether the deploy finished
muster schedule ls
muster schedule history 3
```

### Triggers and Then (Phase 2)

`muster schedule add` takes `--on EVENT` instead of a timing: a **trigger**, whose runs have
origin `webhook` ("Triggered"), so its agent must accept it (tick Webhook in Edit agent; a Codex
agent does by default). Like any schedule made here, it waits for your click on Approve. Triggers run at most every 15 minutes and 10 times a day unless
`--max-per-day` says otherwise (docs/PROTOCOL.md "Schedules", Phase 2).

| EVENT | Fires when | Options |
|---|---|---|
| `note:<note>` | the note's text changes, then stays quiet for a while. **Only once you allow triggers on that note** (`muster note triggers <note> on`, or its status line): off by default. Edits by its own agent, by scheduled or triggered work, and Muster's own reply appends never count. | `--quiet-min N` (1-120, default 2) |
| `git:<repo>@<branch>` | the branch moves in that local repository (`~/` works; read every 15 s, no hook installed) | |
| `gh:<owner/repo>:pr-opened` | a pull request is opened (polled with your own `gh` login) | `--poll-min N` (2-60, default 5) |
| `gh:<owner/repo>:ci-failed[@branch]` | a GitHub Actions run fails (on that branch only, if given) | `--poll-min N` |
| `url:<name>` | its trigger URL is called with its secret, or `muster trigger <name>` | |
| `files:<folder>[/<pattern>]` | files appear or change in that folder (`files:~/inbox/*.pdf`; listed every 15 s). **Only inside a folder you allow under Scheduling settings → Watched folders** (none by default); a folder later swapped for a link stops it. Changes made while its agent, or any scheduled or triggered work, is working (or within 30 s after) don't count. | `--subfolders` (up to 3 levels down; a folder moved in counts as new), `--quiet-min N` (1-120, default 2) |

The prompt may use `{event}` (what happened) and, for a URL trigger, `{payload}` (the data sent),
both quoted as untrusted data; a prompt that uses neither gets them added at its end.

`--then "AGENT: prompt"` asks another agent when a run replies; `--on-failure notify` notifies you
when it fails, or `--on-failure "AGENT: prompt"` asks an agent. A step's prompt may quote the reply
as `{reply}` and say how the run ended with `{outcome}`; each step is one hop further down the same
chain. (Deeper chains: `schedule.create` with nested `then`, at most 8 levels.)

| Command | What it does |
|---|---|
| `muster trigger <name> [DATA...]` | Fire URL trigger `<name>` now, with DATA (words joined by spaces; `-` reads stdin) handed to its agent as quoted untrusted data. Prints when it runs (`at most every 15 minutes`). |
| `muster trigger --url <name> [--rotate]` | Print the trigger's loopback URL, its secret and a ready `curl` line (`--rotate`: a new secret; the old one stops working). |
| `muster note triggers <note> [on\|off]` | Say whether triggers are allowed on a note, or switch them `off`. `on` is refused here: allow them in Muster's window (the note's status line). |

Like schedule changes, these are refused from an agent's session or a shell an agent drives.

```sh
muster note triggers Ideas          # allowed? (switch them on in the note's status line)
muster schedule add researcher --on note:Ideas Expand the new items into a short plan each.
muster schedule add worker --on git:~/projects/muster@master Update the changelog note with: {event}
muster schedule add reviewer --on gh:octo/repo:pr-opened --poll-min 10 Review the new pull request.
muster schedule add worker --on url:deploy-done "The deploy finished: {payload}. Check the site."
muster trigger --url deploy-done        # then, from a script: curl … --data-binary @- <url>
muster schedule add worker --daily 02:00 --then "reviewer: Last night's failures: {reply}" --on-failure notify Run the test suite.
muster schedule add worker --on "files:~/inbox/*.pdf" File each new PDF in the right folder: {event}
```

### Agents' proposals and reminders (Phase 3)

An agent proposes a schedule and you approve it with a click on **Approve** in Needs you, at the top of Muster's sidebar;
the one exception is a one-off reminder an agent sets for itself up to 24 hours ahead (docs/MCP.md
"Schedules"). `muster schedule ls` shows a proposal as `proposed`, and `muster schedule rm <id>`
dismisses one. There is no command to approve one: the command line is what an agent has, so
`muster schedule approve` only says to click Approve (docs/SCHEDULING_PLAN.md "Approval and its
limits"). Schedules you make or widen from the command line wait the same way (above).

| Command | What it does |
|---|---|
| `muster schedule propose TIMING --reason "…" [--agent NAME] [options] [PROMPT...]` | **Inside an agent's session only**: propose a schedule as that agent (its MCP `propose_schedule`). TIMING as for `add`; options `--name`, `--tz`, `--fresh`, `--quiet-hours on\|off`, `--max-per-day N`, `--starts-at`, `--ends-at`, `--max-runs N`, `--note <id>`, `--replaces <id>` (a schedule this one replaces: your click on Approve pauses it). Prints `schedule ID: proposed (…)` and its estimated use. |
| `muster schedule remind --at WHEN [PROMPT...]` | **Inside an agent's session only**: a one-off reminder for itself, 5 minutes to 24 hours ahead (`+20m`, `15:30`, `"YYYY-MM-DD HH:MM"`), no approval (its MCP `set_reminder`). A relative time is sent as minutes (`in_minutes`), counted by the daemon, so `--at +5m` is exactly 5 minutes ahead. |

Inside a session, `muster schedule pause <id>` runs its `pause_schedule` (docs/MCP.md
"Scheduling"). A session doing human or lead work, including a lead handling scheduled work,
may pause any schedule. Muster shows who paused what. In other turns, including webhook and
add-on turns even for leads, the agent may pause only a schedule it runs or made. The
same holds in a shell an agent typed into. `muster schedule rm <id>` in an agent's session runs its
`delete_schedule` (one it made). Resuming, editing and approving stay yours.

```sh
# run by an agent, in its session:
muster schedule remind --at +20m Check whether CI on master passed and tell the human.
muster schedule propose --weekly fri@16:00 --reason "You asked for a weekly summary" Summarise the Ideas note
# then you click Approve in Needs you, at the top of the sidebar
```

## Agent skills

Muster ships two agent skills (in `skills/`, embedded in the binary): `muster-pr-review`, the
PR decision flow (review one snapshot, open a `pr_decision` panel, merge only on its Merge
event; for "help me review the open PRs", a `pr_overview` panel of every open PR first), and
`muster-panels`, a short guide to panels, the built-in apps and custom MCP Apps.
An agent loads one when the request matches its description ("review PR 812", "chart this").
Both only work inside a Muster session and say so otherwise.

```sh
muster skills install            # Claude Code (default folder and every profile) and Codex
muster skills install --claude   # or --codex; --dry-run shows the changes, writes nothing
muster skills status
```

A skill runs in your current agent, so the PR's text enters its context; for PRs from people
you don't trust, start a separate agent from the PR reviewer template (New agent) to keep it
isolated. Loading a skill never widens what you allowed the agent to do.

Targets: Claude Code `$CLAUDE_CONFIG_DIR/skills`, else `~/.claude/skills`, plus
`<folder>/skills` for every Claude profile (`muster profile ls`, disabled ones included), since
a session started under a profile reads skills from that profile's folder. The profiles are
read from Muster's database, read-only, so the daemon need not run. Each real folder is one
target: a profile that points at the default folder shares its line, labelled
`claude (default, Name)`; profile lines read `claude (Name)`. A profile folder that is missing
is reported as skipped and never created. A profile folder is only written to if its stored
path is absolute, has no control characters, resolves (symlinks followed) to a directory inside
your home other than home itself, and holds `settings.json`, `projects/`, `plugins/` or
`.claude.json` (checked by name only, never opened); anything else is reported as "skipped (not
a Claude config folder under your home)". Each folder is resolved once when planning and its
identity pinned: if it is moved or replaced before Muster writes, that target stops with
"changed while installing". Names and paths are printed with control characters escaped. Codex: `$CODEX_HOME/skills`, else `~/.codex/skills`
(where Codex's own skill-creator puts user skills); profiles do not change Codex's folder.
After adding a profile, run `muster skills install` again to cover it.
Each skill is `<target>/<name>/SKILL.md` (mode 0600, folders 0700), with a `.muster-installed`
marker beside it holding the SHA-256 of what Muster wrote. `install` lists each file as new,
updated, unchanged or locally modified. It writes nothing at all if a file was edited since
Muster wrote it, or Muster did not write it (`--force` replaces those), or if the `skills`
folder, a skill folder, SKILL.md or the marker is a symlink (even a dangling one), a special
file or larger than 256 KiB (refused even with `--force`: move it away). Each file is written
through an exclusively created, randomly named temporary file and a rename, SKILL.md before
its marker, and is checked again just before: a file that changed since the plan is left
alone and reported as "changed while installing". If a write fails, every file's result is
still printed and the command exits 1. Running it again is a no-op. `status` shows each skill
and target as missing, current, outdated (Muster's older version), locally modified or
blocked. The marker only records what Muster wrote; it is not proof of origin. Nothing else in those folders is touched. Start
a new agent session afterwards to pick the skills up.

## PR snapshots

`muster pr list` and `muster pr snapshot` fetch what a PR review needs from GitHub in one go,
in parallel and without the model, and print one JSON object that fits the `pr_overview` and
`pr_decision` panels (docs/MCP.md, "Built-in apps"). The agent adds only its judgement:
summary, risk, notes, questions. They never write to GitHub (no merge, review, comment or
label), need no running daemon, and use `gh` (logged in with `gh auth login`) and `curl`.

```sh
muster pr list --repo acme/api                  # open PRs, newest first (at most 200)
muster pr snapshot --repo acme/api 812          # one PR, pinned to its head commit
muster pr snapshot --repo acme/api 812 --verbose --max-diff-bytes 200000
```

`muster pr list --repo OWNER/NAME [--limit N] [--parallel N] [--verbose]` prints
`{repo, total, truncated, prs: [{number, title, author, url, created_at, draft, additions,
deletions, files, checks, review, labels, head_sha, base}]}`. `total` counts every open PR,
`truncated` is true when `prs` holds fewer (`--limit`, 1 to 200, default 200). `checks` is
`passing`, `failing`, `pending` or `none` (GitHub's rollup for the head commit); `review` is
`APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED`, `NONE` or `""`; at most 20 labels.

`muster pr snapshot --repo OWNER/NAME NUMBER [--media-dir DIR] [--max-diff-bytes N]
[--parallel N] [--verbose]` reads the PR's head, base and the repo's merge settings first,
then fetches everything else for exactly that head SHA: the diff from the merge base
(`compare/BASE_SHA...HEAD_SHA`, not `gh pr diff`, which follows the moving head), the check
runs and commit statuses of the head commit, and the pictures in the description. Then it
reads the PR again and fails with exit 3 if the head moved or the base branch was changed
meanwhile (new commits on the base branch do not count: the diff is from the merge base).
It prints:

```
{repo, number, title, author, url, state, draft, base, base_sha, head, head_sha,
 mergeable, merge_method_default, delete_branch_default,
 checks: {state, items: [{name, state, url?}]}, reviews: {decision, items: [{author, state}]},
 body, files: [{file, status, previous_file?, additions, deletions, binary, diff, truncated, note?}],
 files_complete, media: [{kind: "image", path, alt}], media_dir, media_skipped: [{url, reason}],
 fetched_at, checks_complete, checks_total?}
```

- `state` is `OPEN`, `MERGED` or `CLOSED`; `mergeable` is GitHub's (`MERGEABLE`,
  `CONFLICTING`, `UNKNOWN`). `merge_method_default` is GitHub's default for you when the repo
  allows it, else the first allowed of squash, merge, rebase; `delete_branch_default` is the
  repo's "delete head branches" setting.
- `checks.items[].state` is `pass`, `fail` (failure, timed out, action required, startup
  failure), `pending` (not completed), `skipping` (skipped, neutral, stale) or `cancel`;
  check runs are named `Workflow / job`. `checks.state` is `failing` if any fails, else
  `pending` if any is pending, else `passing`, and `none` without checks. All checks are
  read, 100 per request, up to 2000 (20 requests); `checks_complete` is false when there were
  more. Then `checks.state` is never `passing` or `none`: `failing` if a failure was already
  seen, else `pending`. `items` holds at most 200 (failing and pending first); `checks_total`
  (GitHub's count) appears when there are more, or when the list is incomplete. Only https
  `url`s are kept.
- `reviews.items` is each reviewer's latest review; `decision` is GitHub's review decision or `""`.
- `files[].diff` is that file's unified diff with its git header lines. All diffs together
  stay within `--max-diff-bytes` (default 400000), shared fairly: small files stay whole, the
  big ones are cut at a line end and marked `truncated`; one file's diff is at most 100000
  bytes (pr_decision's limit). `additions`/`deletions` always count the whole file. A file
  with no diff lines gets a `note` saying why: "renamed from OLD, content unchanged",
  "copied from OLD, content unchanged", "file mode changed only", "new empty file", "deleted
  empty file" or "binary file: no text diff". Only if GitHub refuses the diff as too large
  (HTTP 406/422), the files come from its JSON API instead (any other error, a rate limit
  above all, stands). That API lists at most 300 files (`files_complete` false when that
  limit may have been hit), and leaves out the text of huge files (empty `diff`, `truncated`,
  note "GitHub left out this file's diff (too large)"). It never says which files are
  binary, so `binary` is false there and a file without lines gets a note such as "new empty
  file (or a binary file: GitHub's file list doesn't say)".
- `body` is the raw description. All PR text is data: nothing from it reaches a command line.
- Pictures: only `https://github.com/user-attachments/assets/<id>` and
  `https://<name>.githubusercontent.com/<path>` URLs from the description (Markdown images,
  `<img>` tags, bare attachment links) are downloaded, the first 4, in parallel, each with
  curl at most 1.5 MB and 20 s, https only (redirects too, at most 5), and kept only if they
  are PNG, JPEG, GIF or WebP. For an attachment, GitHub's signed link from the rendered
  description is used, so private repos work too. That link is a short-lived credential: it
  goes to curl as a config on stdin (`curl -q ... -K -`), never on a command line (where
  other local users could read it in the process list), and is never printed. The pictures go
  into a new `.muster-pr-XXXXXXXX` directory (0700, random name) in the current directory, or
  `--media-dir DIR` (inside the current directory; its parent directories must exist and none
  may be a symlink; DIR itself must not exist yet; created 0700). Directories are opened one
  by one from the current directory without following symlinks, and the pictures are written
  as `1.png` and so on (0600, created exclusively, never through a symlink). `media[].path` is
  relative to the current directory, ready for pr_decision's `media`; `media_dir` is null
  when nothing was saved (the directory is then removed). Every other picture URL, and every
  failed download, is listed in `media_skipped` with the reason. Delete the directory after
  the review.
- On exit 3 or 4 the pictures are removed again.

GitHub limits: at most 4 requests to GitHub at once per command (`--parallel N` lowers it;
picture downloads count too). On GitHub's secondary rate limit it waits (its Retry-After,
else 2, 4, 8 s; at most 3 retries; a wait over 120 s stops instead); when the hourly limit
is used up it stops at once with `{"error": "rate_limited", "detail", "reset_at"}`.
A snapshot makes about 4 API requests (the PR, the diff, the checks, the PR again; one more
per 100 checks, up to 20 for checks, one more when the diff is too large) plus at most 4 picture downloads. A
list makes one request per 100 PRs for the numbers and one per 25 for the cards, run side by
side.

Exit codes: 0 ok; 2 bad arguments (repo must match `^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$`, the
number a positive whole number; nothing is fetched); 3 `{"error": "head_moved", detail,
head_sha, head_sha_now, base, base_now, state}`: run it again; 4 the PR is not open: the JSON
still has its `state`, `merged_at`, `merge_commit` and `closed_at` (closed at the start:
with the identity fields only; closed while reading: with the full snapshot); 5 gh failed:
`{"error", "detail"}` with error `gh_missing`, `gh_auth` (run `gh auth login`), `not_found`,
`rate_limited` or `gh_failed`. stdout is only the JSON; stderr is for humans (`--verbose`
adds each request's time).

## Claude profiles

Profiles are Muster-owned names and references to existing Claude configuration directories.
Muster never logs in, opens authentication files, copies configuration, or deletes a profile
directory. Set up each subscription login directly in the official Claude Code CLI first:

```sh
CLAUDE_CONFIG_DIR="$HOME/.claude-personal" claude
CLAUDE_CONFIG_DIR="$HOME/.claude-work" claude
```

For the default `~/.claude` folder, sign in with plain `claude` (or `env -u CLAUDE_CONFIG_DIR
claude`) instead: Muster starts that profile's sessions without `CLAUDE_CONFIG_DIR`, and setting
it, even to `~/.claude`, makes Claude Code keep a separate `~/.claude/.claude.json`.

Then register and select the directories:

```sh
muster profile add Personal "$HOME/.claude-personal"
muster profile add Work "$HOME/.claude-work"
muster profile ls --json
muster new . --profile Work
muster profile default . Personal
muster new . --profile default
muster agent new reviewer --profile Personal
muster agent start reviewer
# Once it is running and idle: record the move, then apply it.
muster agent edit reviewer --profile Work
muster agent edit reviewer --now
# Or both at once (applied now if it is idle, otherwise at its next start).
muster agent edit reviewer --profile Personal --now
```

`--profile` accepts an exact name (case-insensitive), numeric profile ID, or `default`.
Without it, `muster new` inherits the calling Claude session's profile before the workspace
default. Outside a Claude session it uses the workspace default, or Default.
`--profile default` explicitly selects Default: Claude Code's default folder, `~/.claude`,
whoever started or reloaded Muster (the backend drops an inherited `CLAUDE_CONFIG_DIR`). When
`~/.claude` is itself registered as a profile, Default is that profile: `muster profile ls`
marks it `default`, and sessions and agents saved as Default take it. The flag is only valid
for Claude. Named agents default to Default and keep
their profile for fresh conversations and replacement sessions until it is moved with
`muster agent edit NAME --profile PROFILE` (a new conversation on the new profile).

| Command | Meaning |
|---|---|
| `muster profile ls [--json]` | List references, including disabled profiles; a last column `default` marks the one Default is (`is_default` in JSON). Does not check login status. |
| `muster profile add NAME DIRECTORY` | Register an existing directory. Relative CLI paths are resolved locally; duplicate canonical paths are refused. |
| `muster profile rename PROFILE NAME` | Change the display label. Directory and session bindings stay fixed. |
| `muster profile disable PROFILE` | Prevent new launches and restarts; running sessions remain usable. |
| `muster profile enable PROFILE` | Allow new launches again. |
| `muster profile default PATH PROFILE` | Set a workspace default for future Claude tasks; `default` clears it. |
| `muster profile usage [--json]` | Each account's last reported 5-hour and weekly usage, reset times and when it was last observed, then a suggestion for where a new task has the most known room (or why there is none). Unknown, stale, unconfirmed and reset figures say so. Then Antigravity's two quota pools (Gemini models; Gemini Opus, the Claude and GPT models) as its tabs last reported them; `--json` adds them as `antigravity` (`antigravity_usage.get`, null when none reported). |
| `muster profile same-account PROFILE [OTHER]` | Declare that PROFILE signs in to the same Claude account as OTHER: one set of limits, shown on both, never added. Without OTHER it is its own account again. |
| `muster profile login-changed PROFILE` | You signed in to another account in PROFILE (or `default`): forget its usage and its same-account declaration. |

Usage comes from Claude Code's own status line in the Claude sessions Muster starts: Muster
keeps running your status line unchanged (your `statusLine` setting, found the way Claude Code finds it, never through a link; if unsure, Muster leaves that session's status line alone)
and forwards only the 5-hour and weekly figures. An account no session used here stays unknown;
Muster never sends a request to find out. `MUSTER_USAGE_REPORTER=off` in the backend's
environment turns the reporter off for sessions started afterwards. Details:
[ACCOUNT_PROFILES.md](ACCOUNT_PROFILES.md#usage-display-and-suggestions-implemented).

Use `/status` inside Claude Code to verify the actual account. A profile label identifies a
directory, not a checked identity. Known authentication or endpoint environment overrides
block named-profile launches with an explanation; no values are printed and nothing is
silently unset. Existing/default sessions preserve their original environment behavior.
Profile bindings survive session restart and backend recovery. Changing workspace defaults
never changes an existing session. To use a different directory, create a new session or agent.
Usage reporting, automatic placement, and account handoff are not implemented yet.
