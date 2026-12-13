# Muster UI spec: channel workspaces

A window has a sidebar with one list of channels (each named agent lives in its channel's row),
and a tiled workspace for the selected channel. Each channel has independent split groups and tab strips. A tab is a terminal,
an agent panel or a note. Background terminals keep running when another channel is selected.
Jump and “next that needs me” select the destination channel before showing its tab.

Several windows may be open at once. The daemon owns every terminal: closing a window never
kills it, and reopening restores the window's channel selection, layouts and sidebar state.

## Concepts

- **Window**: one client window, numbered 1, 2, 3... Its `Window.layout` stores the selected
  channel, a split tree for each channel, and the sidebar's collapse state and divider position.
- **Channel**: a durable workspace holding a folder, optional worktree and branch, permissions,
  port block and name. New tab adds a terminal to the selected channel; New channel creates a
  separate workspace, except that a New channel without a new worktree, in a folder where this
  window already has a channel with sessions, joins that channel as a new tab (see New channel). New terminals and splits inherit the active terminal’s current directory,
  falling back to its launch directory; an empty channel uses its own folder. Changing directory
  does not automatically change channel membership. Closing the last terminal leaves the channel
  available to launch again.
- **Group**: one tile in a channel's split tree, with its own tab strip and one visible tab.
- **Tab**: a terminal session, panel or note. Each belongs to a window and channel. The same
  channel can have tabs in several windows, with an independent layout in each. The
  Questions tab is the exception: one per window, in whichever channel is shown (see "Questions").
- **Project**: the API's `Workspace`, a known folder. The sidebar does not group by it.

## Channels sidebar

The sidebar is one list of channels in a 240px dock, with Messages and Usage under it. Usage has
one row per Claude account, then Codex, then Antigravity's two quota pools, **Gemini** and
**Gemini Opus** (the Claude and GPT models agy runs), each with its 5-hour and weekly bars; a row's
tip names it in full, and a pool nobody has used yet reads 0% with no window running. Codex's
row reads 100% on the window that ran out once Codex refuses a run at its usage limit, until the
time it gave (docs/PROTOCOL.md, `CodexUsage`). **Details** in its heading (or Usage details… in
its right-click menu) opens the Usage details window: every
account's usage over the last 1, 7 or 30 days as one chart for the 5-hour or weekly window (a step
line per account that drops to 0 at each reset, dashed where no reading came for over an hour, a
"now" line with each figure beside it, and a thin dashed line after now carrying each window's pace
so far to its reset; hover for the figures at that time), then a table with each account's 5-hour
and weekly figures and reset times, the chosen window's pace ("65% at reset", or "100% by Thu
05:16" in warning colour) and how old its newest reading is. A row's colour button hides or shows
its line. Every account the sidebar can show has a row, with "none yet" until it has a reading,
and a **Sidebar** box: untick it to leave that account out of the sidebar's Usage list (saved per
window, like the card's open state; a profile later added to that account shows it again). With
every account left out, the list reads "Every account is hidden." with a Details link.
Readings are recorded from the update that added it, plus the Claude figures Muster already held
and any earlier readings a status-line log on this machine holds, and kept 35 days
(docs/ACCOUNT_PROFILES.md, "Usage history"). A named
agent has no section of its own: it lives in its channel's row (see "Agents in the sidebar"), and
agents whose channel isn't in this window (never started yet, or shown in another window) get a
row after the channels, before Notes. **Alt+G** hides or shows the entire sidebar. The window's ⋯
menu has Show/Hide sidebar, and the palette has Toggle sidebar. Visibility is saved per window.
Alt+Shift+G or Toggle channels panel collapses or expands the list, and also reveals the sidebar
when it is hidden. Drag the dock's right edge to widen it (200 to 420px, saved per window;
double-click puts it back to 240), or focus the edge and use Left/Right/Home/End; from 300px an
agent's row also shows its state and time, `cold`, and a clock chip with its schedule count.
Channel rows show a tab count, unread activity and an attention count when a session needs you.
The channels form one flat list in their saved order, with no project or account headings (older
saved grouping and collapse settings, and the old Agents section's split, are ignored).
Right-click empty space or the Channels heading, or its `⋯`, for New channel…, New agent…, New
schedule…, Pause all schedules (checked while on), Scheduling settings…, Session communication…
(sharing rules between workspaces, in a dialog), Hide channels and Hide sidebar. While Pause all
is on, an amber **All schedules paused · Resume** line stays under the heading. Channels that
share a name show their branch, or else their folder, under it.
Below the channels, a **Notes** row (with the number of notes) opens the notes list described
under "Notes": every note, type to filter, Enter opens it. Its menu has New note and, when the
window still has the old Notes workspace (tabs of notes that had no channel when channels came
in), Show unfiled note tabs. Under it, an **Archived sessions** row opens the list of closed tabs
described under "Archived sessions" (backends that don't keep them hide the row).

Select a channel to restore its tiles, tab order, active tabs, focused group and zoom. Double-click
its name to rename it. Its menu also offers New tab, New note, Permissions, Copy folder path,
New channel in this project, Move up/down (within the whole list) and Archive channel. Archiving confirms that sessions stop and panels are removed;
notes, files and worktrees remain. Empty channels show terminal and note launch controls.

A tab's “Move to channel” menu and dragging onto a channel row perform the same operation.
Moving a terminal also moves its owned panels; moving a panel moves its owner and sibling
panels. Notes move independently. Named agents keep their own channel. A moved terminal keeps
its running process and cwd; restarting applies the destination channel's permissions.

## Visual language

Unchanged from v0. Dark by default with a light theme (`prefers-color-scheme` plus a manual
toggle). All colors are CSS custom properties on `:root`. State colors: starting gray
(pulsing), working `#4ea1ff`, needs_approval / asking_question `#f0a020`, error `#f85149`,
stuck `#e0823d`, exited `#6a6a76` (hollow dot). Idle follows the agent's prompt cache
(`web/src/cache.ts` `cacheDot`, on tabs, channel rows, the switcher and agents' rows): green
`#3fb950` while warm (the next message is cheap; also an agent that never goes cold or has had no
turn yet, and every idle agent with the cache warning off), faded green `#55935e` (`#4a8656`
light) in its last 5 minutes, grey `#72727e` (`#7f7f8b` light) once cold or when its launch
switched prompt caching off (`cache_ttl_min` null). Idle shells have no cache and are grey. A channel row's idle dot is green if any agent in it is warm, else faded if
one is cooling, else grey (plain grey when it holds only shells); tooltips, and the tab and
agent-row accessible names, add "cache warm", "cache going cold soon", "cache cold" or "prompt
caching off". The phone UI still shows idle green. Inter 13px UI, JetBrains Mono
13px terminal, no web font downloads. Radii 6/10px, hairline borders, 120–160ms motion,
`prefers-reduced-motion` respected, inline SVG icons.

### Form controls

The desktop window is WebKitGTK. A select that keeps its native look gets GTK theme padding that
CSS can't see or size, and its line-height is forced to "normal", so in a fixed-height field the
bottom of its text is cut off. Headless Chromium (e2e runs and screenshots) draws it fine. So every
select draws its own closed control: one rule in `web/src/styles.css` gives each select
`appearance: none` and the themed chevron (`--select-chevron`, IconChevronDown in
`--text-muted`), whether or not it sits in a `.select-wrap`; the options list and keys stay
native. No rule gives a select a fixed `height` (`.field select` has `min-height: 32px`). A new
dialog needs nothing extra: a bare `<select>` is right. `web/src/form_controls_test.ts` (part of
`deno task test`) fails if the stylesheet breaks either rule; `web/dev/e2e_form_controls.ts` checks
every select and field in the dialogs after they render.

## Layout

```
┌ group ─────────────────────────────────────────┬ group ──────────────────────────────────┐
│ ● claude ⎇ ×│ ◐ shell │ +                     │ ● codex 🛡 │ ● logs │ +  ◫ ⊟ 🔍 ⋯        │
│ [approval banner when needed]                  │ codex                                   │
│ claude                                         │                                         │
│                                                ├ group ──────────────────────────────────┤
│                                                │ ● tests │ +                             │
│                                                │ shell                                   │
└ status line (22px, optional): ~/p/muster · ⎇ muster/fix-auth · 4 tabs  needs you: 1  ● connected ┘
```

### Channel terminal drawer

The terminal icon at the right of the status line and **Ctrl+`** toggle a shell drawer below the
selected channel’s tiles. The shell starts lazily in the channel’s main directory (not a tab’s
current directory). Hiding the drawer keeps the process running. Each channel in the window keeps
its own shell, open state and height across channel switches and window reloads; the shell is not
added to the tiled tab layout. The shortcut also works when the status line is hidden.

Drag the top edge to resize, or focus it and use Up/Down (20px), Home or End. Hiding returns focus
to the active tab. Alt+W while the drawer has focus hides it. Exited shells offer Restart; a failed
launch offers Try again. Archiving the channel stops its drawer shell along with its other sessions.

### Group tab strips
- Every group has a tab strip (31px), always shown, even with one tab. Tabs show the state dot,
  the kind icon, the label, an optional `⎇` (worktree) and permissions icon (amber for network
  or accept edits, red for full access or bypass; both on every tab of the task), and `×` on
  hover. The tab of a named agent whose current run is on OpenRouter (`SessionInfo.provider`, set when
  it starts) also has a small amber **OpenRouter** chip (its tooltip and accessible name:
  "OpenRouter · pay per use"): it bills per token. It stays until a restart applies another
  provider, and goes when the process exits. Billing text is at least 4.5:1 in both themes.
- After the queued count, an accent envelope badge with a number counts the **quiet messages**
  waiting for a later turn of the session (`SessionInfo.quiet_waiting`; sent with wake=false,
  docs/MCP.md "Quiet messages"). Its tooltip: "2 messages waiting for a later turn (sent without
  waking it)"; the same sentence ends the tab's tooltip and is the tab's accessible description,
  and that tooltip also shows when the keyboard reaches the tab, so keyboard and screen reader
  users get it too. It goes once a turn that showed them runs. An
  asleep agent's tab shows it as well (the count wakes nothing).
- **Label**: the session's own name, even when it is the channel's only session. Channel names
  appear in the sidebar, not repeated on every tab. Tooltip: tab name, channel, folder, branch,
  state detail.
- The active tab of the focused group has an accent top bar; other groups' active tabs are
  muted. Unread activity shows a bold label.
- Double-click, F2, and Rename in the menus or palette edit only the tab's session name.
  There is one input, labelled "Tab name". Rename channels in the sidebar. Enter commits,
  Esc cancels, and clicking away commits; blank or unchanged names are left alone. After
  Enter or Esc the keyboard returns to the tab, or to the terminal when renaming started
  from its menu or the palette. In a narrow strip the editor takes the whole strip. Middle-click
  closes. `+` at the end of each strip opens a new tab in that group (selected channel, last agent kind); `▾` next to it:
  New channel…, New worktree channel, New terminal in this channel, and Claude / Codex / Shell / Antigravity.
- The **top-right group's** strip ends with the window controls: Split right `◫`, Split down
  `⊟` (acting on the focused group), a chip naming the window (only with 2+ windows; click
  renames), Jump `🔍 Ctrl Space`, and `⋯` (Rename window…, Theme ▸, Status line, Codex model…
  (a model slug such as `gpt-6.3-astra` that new Codex tabs start with as `--model`, kept on their
  restarts; named agents keep their own model; also in the palette), Terminal gets Alt keys, Jump focuses the other window, System title bar (native window only), Command
  palette, Keyboard shortcuts, then Reload window, Close window, Restart Muster…, Shut down Muster…), plus a
  "Reconnecting…" pill when disconnected. The top-right group is the one touching the window's
  right edge highest up; a zoomed group carries the controls; narrow strips keep only Jump and
  `⋯`.
- Strips scroll sideways past their width (wheel scrolls, active tab kept in view) with an
  `N ▾` overflow list. Roving tabindex: ←/→/Home/End, Enter focuses the terminal, F2 renames.
- Context menu: Rename (same as double-click), Permissions… (task), Copy path, Copy branch, New
  terminal in this task, Split right ▸ / Split down ▸ (Move this tab, or a new Claude / Codex /
  Shell / Antigravity in this task there), Move to channel ▸, Move to window ▸ (existing windows plus
  "New window"), Switch account… (a Claude named agent's tab, once Claude profiles exist: see
  "Agents in the sidebar"; while a move waits for its next start, "Moves to Work at its next start" and
  Restart now on Work follow it, as in the agent's row menu), Restart, Interrupt, Close tab (a named agent's tab only hides: see "Agents in the sidebar"), and when it is the task's last session with a
  worktree, Close + remove worktree (confirmed in a dialog). Restart and Interrupt, here and in
  the terminal menu, ask first while an agent is mid-turn (working, stuck, needs approval or asking):
  "Claude is working" / "Codex is working", "Stop its current turn?" or "Restart it? Its
  current turn is lost; it reopens the same conversation." for agent sessions, with
  Cancel focused. Shells and idle agents don't ask, nor do the palette commands
  and shortcuts. Restarting a Claude tab, also one that ended when Muster shut down, reopens the
  conversation it last used (`--resume`), once a prompt was sent in it; after a `/clear` it
  starts empty until the new conversation has a prompt. A Codex tab does the same with
  `codex resume … <thread>` once the conversation has a finished turn. Only the tab's own
  conversation counts, never a sub-agent's; after `/new` a restart starts empty until the new
  conversation has finished a turn. (Both need Codex's hooks; with them off or not yet
  trusted, the first conversation to finish a turn is kept, `/new` isn't noticed, and a
  sub-agent finishing its turn can make the tab read idle while its own turn goes on, and
  answer an agent's `ask` with the sub-agent's message.) If the CLI says it no longer has that
  conversation (Claude: "No conversation found"; Codex: "No saved session found with ID …",
  also when a narrow pane wraps it) before the run sent any hook, the run ends, its status
  reads "couldn't reopen its conversation, so the next start begins a new one", and the next
  restart starts empty; any other failure keeps the conversation for the next try, as does a
  run that got as far as a hook (it opened the conversation, whatever its output quotes later). For an empty conversation any time,
  open a new tab.

### Agent panel tabs

Agents open built-in apps (Markdown, Image, Chart, Table, PR decision, PR overview) or custom MCP Apps
beside their terminal; the strip above the frame names which ("Panel · Chart"). A new panel joins the group
to the opener's right, or creates that split. Its tab has a panel icon, title and close button;
dragging, splitting, moving between windows, keyboard tab selection and group zoom work as
for terminals. The menu includes Reload panel and Close panel. Closing sends `closed` to the
opening agent; archiving the task removes all its panels. The phone UI ignores panels.

Panel input updates retain the frame; changed HTML and Reload panel replace it. A panel's app
lives in one layer per window, drawn over its tab's place in the layout, so switching channels or tabs,
zooming, splitting and dragging the tab to another group keep the app and anything typed in it.
Moving a panel to another window, reloading the window or a backend restart load the app again
from its last input: state the app kept only in the page (an unsent comment) is lost there.
Theme changes reach the app through the bridge. The built-in Markdown app renders text safely
and includes a comment field for sending a user event.
The other built-ins follow the theme and work by keyboard: Image opens at Fit (shrunk to the
panel, never enlarged past actual size; an SVG with only a viewBox fills it) and zooms like an
image viewer: − / + (buttons, `-` / `+` or `=`, Ctrl+wheel or a pinch around the pointer) step
from the size on screen, 100% (`1`) is actual pixels, Fit (`0`) goes back, Z or a click
switches Fit / 100% (a picture already shown at 100% when fitted goes to twice the fitted
size instead, so the switch always zooms; again goes back to Fit), and a picture bigger than the panel scrolls and drags to pan (the zoom
shows bottom left and is announced once it settles; the browser's own zoom keys never zoom Muster from
inside a panel); Chart shows values on hover or with the arrow keys and has a "Show data table" link;
Table sorts by header click and filters (`/` focuses the box, Esc clears it); PR decision
shows the agent's verdict and undo line first, has Merge (M), Request changes (R), Ask (A),
Open on GitHub (O), Skip (S), Hold (H), Send answers (Ctrl+Enter) and the user's own actions
(their key on the button, in a separate "Your actions" group that folds in small panels;
toggle actions switch on or off and go with the next send), answers the agent's questions in
place (G or the button under the header jumps to them, number keys 1–9 pick in the focused
question, arrows step, Tab and Shift+Tab move between questions, the recommended answer starts
picked; a line above the actions says what goes with the next decision, and Send answers is
off while Merge is being confirmed), and its pictures enlarge on click or Enter in a modal view (zoom
as in Image, drag to pan, arrows step, Esc closes); PR overview moves with J/K or the
arrows, opens with Enter (or O, or a double-click), merges a quick win with M (after the same
confirm as Merge), holds with H, goes through the PRs in order with N, filters with `/`, and
can show only the quick wins. In both, `?` lists the keys. An outward custom action (marked ↗) shows what
the agent will do and needs Enter or Confirm, like Merge (a toggle one, before it is switched
on). Merge first shows the exact `gh pr merge` command and the answers and options that go
with it, and needs a fresh Enter or "Confirm merge" (a held key never confirms; a change to
the PR, or to the answers or options, cancels the step); with failing checks it is disabled unless
Shift is held (Shift+M), and a hint beside it says so. Esc closes the confirm or a comment
box and returns to its button; Ctrl+Enter sends a comment or question. The latest action's
result shows above the action bar.

An app sends a message or opens a link only right after a real click or key inside it: the
sandbox proxy checks its own user activation (selecting the tab or focusing the panel does not
count) and passes at most 3 such requests per action; the host also rate-limits them. Links
open in the host browser.

While a panel has focus, Muster's navigation shortcuts still work: Jump (Ctrl+Space, Ctrl+K),
the palette (Ctrl+Shift+P), Alt+J, tab switching (Alt+1..9, Ctrl+Tab, Alt+[ / ]), Alt+Shift+[ / ],
Alt+arrows between groups, Alt+Z, Alt+Shift+Z (fullscreen), Alt+G, Alt+Shift+G, Alt+/ and F1, and Alt+W,
which closes that panel. Esc reaches the app first; one it leaves alone (see "Fullscreen")
leaves a fullscreen panel.
In the app's text fields, Alt+letters and Alt+arrows stay with the field, as in Muster's own.
Commands that act on an agent (approve, interrupt, new tabs) are not taken from a panel. Closing
a focused panel, or the agent closing it, hands the keyboard to the tab that takes its place.

A panel shows "Loading panel…" (with the app's first script error, if any) until the app
completes the MCP Apps handshake. After 10 s it shows what stalled (the sandbox did not load,
the app never sent `ui/initialize`, or it never sent `ui/notifications/initialized`) with the
app's last error and Reload panel. A load cut off by a dropped connection retries on reconnect.
Jump lists every panel by title (pulling one from another window), and the status line counts
panel tabs with terminals.
Saved layouts still use numbers: positive session IDs, panel tab IDs `-(panel_id + 1)`, note tab IDs `-(2^40 + note_id)`, the Questions tab `-(2^52)`;
`-1` remains the internal empty-pane sentinel. Legacy window trees migrate as described below.

### Notes

A note is plain text that the human and every agent share (gedit-simple: no formatting, no
heavy editor). It is a tab like a terminal or a panel: it drags between groups, onto an edge
(a new split) and to other windows, splits, zooms, goes fullscreen, and Alt+1..9, Ctrl+Tab and
Alt+[ / ] select it. Agents read and write it through MCP (`note_read`, `note_append`, …,
docs/MCP.md "Notes") and `muster note` (docs/CLI.md); the human types in it.

- **Opening**: "New note" in the palette or in a strip's `▾` menu (a tab in that group, the
  keyboard in its editor). "Notes…" (the sidebar's Notes row, palette, `▾`, a note tab's menu) lists every note, open or
  closed, newest first, with where it is (open here / in window N / closed), its first line, who
  edited it last and when: type to find one by its name or text, Enter opens it here (from
  closed, or pulled from another window), Ctrl+Enter makes a new note named after what was typed,
  Shift+Delete (or the row's bin) asks to delete it. Jump lists every note too, by its title and
  by its text (two letters or more: the daemon searches, `note.search`, and the matching line is shown). An agent's `note_open` shows
  the note in the group to its right, or a new split there, as a panel opens.
- **Editor**: a monospace `<textarea>` with line wrap on the terminal's background. Typing saves
  by itself half a second after it stops (Ctrl+S saves at once, and never opens the browser's
  "Save page"); leaving the editor, closing the tab, moving it to another window and reloading
  the window save first. A status line under it: Saved / Edited / Saving… / the reason a save
  failed (deleted, reconnecting, over 1 MB), "edited by you" or "edited by Claude (fix auth)"
  with how long ago, the caret's line and column, and the size. Every note tab of a group keeps
  its editor (hidden behind the visible tab), so switching tabs keeps its scroll.
- **Links**: web addresses (`http://`, `https://`) and Muster addresses (`muster://note/91`, see
  "Links") in a note's text open on Ctrl+click (⌘-click on a Mac); a plain click places the caret,
  as in any text. Ctrl+Enter (⌘Enter) opens the one the caret is in. Hovering one puts
  "Ctrl+click to open …" in the status line (a note by its title), and with the caret in one,
  "Ctrl+Enter to open …"; in a narrow note the caret's place and the triggers switch step aside
  while it shows. With Ctrl down the link under the pointer is underlined and the pointer becomes
  a hand. A press that turns into a drag opens nothing, and an agent's change under a resting
  pointer updates what the status line names. A web address opens in the browser (from the
  native window, the system browser); a Muster address shows what it names, as a click on it in
  a terminal does. Punctuation after an address in prose is not part of it
  (`see https://example.org/a.`), nor is a bracket it didn't open (`(https://example.org/a)`, a
  Markdown `[guide](https://example.org/a)`), nor markup around it (`**https://example.org/a**`);
  a comma or semicolon right before another address splits the two; a bracket it did open stays
  (`https://en.wikipedia.org/wiki/Rust_(language)`). Other schemes (`file://`, `mailto:`) and bare
  `www.` names are plain text (`findTextLinks` in web/src/links.ts; the editor stays a plain
  textarea, and web/src/note_links.ts finds which address is under the pointer).
- **Undo**: Ctrl+Z undoes the human's own edits in the note, Ctrl+Shift+Z or Ctrl+Y redoes them
  (⌘Z, ⇧⌘Z or ⌘Y on a Mac; on other keyboard layouts the keys in those places). Undo and redo
  are keyboard only: the browser's context menu greys its Undo and Redo by its own history, so
  they may be unavailable; when it does offer them they act on the note's history. It is the
  editor's own history (`web/src/note_undo.ts`), not the browser's: WebKitGTK, the native
  window's engine, has no key for its own, and a browser drops its own whenever an agent's
  change replaces the text. Typing undoes a word or a burst at a time (a pause of a second ends
  one), runs of Backspace or Delete likewise; a paste, a cut, a drop or each input method
  composition is one step. Control characters typed or pasted (an ESC) are dropped at once, as
  the daemon would drop them. An undo saves like typing, so the daemon and other windows get it,
  and scrolls what it changed into view. Someone else's change never gets undone: Ctrl+Z steps
  over it, taking back only the human's text around it. A step the change touched can't be
  taken back without rewriting theirs, so the history ends there (Ctrl+Z then does nothing).
  That includes a step the change may have touched where repeated text makes its place
  ambiguous (removing one of two identical lines), and a step where an agent made the very
  same change before it was saved. The history lives with the note in this window: moving the
  tab to another group keeps it; another window, or a reload, starts afresh.
- **Never lost**: typing not yet saved is kept in this browser until the daemon has it. After a
  reload, a closed window or a crash, the window's next page brings it back (a bar says so),
  merged onto the note as it is by then, and saves it. Reload window and Close window first wait
  for saves on their way; when typing can be neither saved nor kept, they ask first.
- **Live**: an agent's change appears at once in the open editor, with the caret and scroll kept
  where they were. Typing that isn't saved yet is merged with it, never lost: changes in
  different places both apply; changes to the same lines keep the human's and then the agent's
  version between marker lines, and a bar above the status line says so (docs/PROTOCOL.md
  "Notes", concurrent edits).
- **Tab**: note icon and title; double-click or F2 renames (one field, "Note"); `×`, middle-click
  and Alt+W (with focus on the strip, not in the text) close it. Closing keeps the note; only
  **Delete note…** (tab menu, palette "Delete this note…", the notes list) removes it, after the
  app's confirm dialog (Cancel focused). Menu: Rename, Split right / down, Zoom group,
  Fullscreen, Move to window ▸, All notes…, Close note, Delete note….
- **Keys**: in the editor, Muster's shortcuts that work in text fields still do (Ctrl+Space,
  Ctrl+K, Ctrl+Shift+P, Ctrl+Tab, Alt+Shift+…); Alt+letters and Alt+arrows stay with the text, as
  in any field; Esc stays too (fullscreen ends with Alt+Shift+Z or the Exit fullscreen button in
  the corner, as for a terminal). Ctrl+Z, Ctrl+Shift+Z and Ctrl+Y stay with the note ("Undo"),
  never reaching a terminal or another shortcut. The notes list is a combobox: the field keeps focus and the
  arrow keys move the selected row, which screen readers announce.
- **Allow triggers**: a small switch in the status line (a lightning icon, `triggers off` /
  `triggers on · N` with the number of triggers watching the note; role switch; the tooltip says
  what it does and that agents can't change it) and a checked **Allow triggers** item in the tab
  menu. Off for every note until you switch it on; only then can a schedule's note trigger fire on
  the note's changes (docs/PROTOCOL.md "Schedules", Phase 2). While on, the tab shows a small amber
  lightning after its title (", triggers allowed" in its name and tooltip). Backends without it
  show neither.
- The status line's tab count includes notes. The phone UI has no notes (it receives none).

### Archived sessions

Every tab you have closed, newest first, all channels and accounts in one list
(`components/EndedSessions.tsx`, `ended.ts`). Opened from the sidebar's **Archived sessions** row
under Notes, or the palette's "Archived sessions (closed tabs)". It looks like the notes list:
a filter field (name, last title, channel, agent or folder) above the rows, grouped by the day they
closed (Today, Yesterday, weekday, then the date).

- Each row: the kind's icon, the session's name, a tag for the channel it was in (the channel's
  name and a colour of its own, taken from its id, one of the terminal palette's six hues; dashed
  and marked "archived" once the channel is archived), its last title (else its folder), the named
  agent and Claude profile it ran on, and the time it closed (the full date in the tooltip).
- Enter or a click shows what Muster still has of it: channel, agent, kind, account, last title,
  folder, when the tab opened and closed, how long it was open, how it ended (the exit code it had
  already stopped with, else still running when the tab closed) and, when its last run's hooks
  named one, the conversation id Claude Code or Codex gave it (copy buttons for the folder and the
  id). It says plainly that a closed tab's screen and output aren't kept. Esc (or **‹ All**) goes
  back to the list; Esc there closes it (focus returns to the sidebar row it was opened from).
- The selection and an opened row follow the session, not the position: a tab closing elsewhere
  while the list is open adds its row on top without moving them. The list reloads when a tab
  closes, a channel is renamed or archived, and after a reconnect.
- What is kept: one short record per closed tab, written in the same step that removes it
  (`session.remove`, an archived channel's tabs, an agent's `close_session` of a tab it started); never its output. Names, titles and channel
  names keep at most 300 characters. The newest 1000 are kept. **Remove agent** forgets the
  agent's closed tabs too. On a narrow window the rows drop the last title or folder and keep the
  account. Hiding a named agent's tab keeps the session running, so it isn't listed.
  A tab whose start failed never ran and isn't listed either. The list reloads while open when a
  tab closes. The phone UI has none.

### Questions

Agents that need the human post a question and carry on (docs/MCP.md "Questions for the
human"); the **Questions** tab is where the human sees and answers them (`web/src/components/QuestionsView.tsx`,
`web/src/questions.ts`).

- **The tab**: one per window, in whichever channel is shown (it moves with the channel you
  select). It starts first in the top-left group. It drags like any tab: to another place in its
  strip, into another group, or onto a group's edge for a split of its own; its menu's **Split
  right** / **Split down**, Alt+Shift+[ / ] and Ctrl+Alt+arrows move it too. It never goes to
  another window or channel. **Each channel remembers its own place** for it (`questionsIn` in the
  saved layout, per channel): put it somewhere in a channel and that channel shows it there every
  time you come back to it, after switching channels, Hide then show, a reload or a restart.
  Moving it in one channel never changes where it is in another. The place is exact: the same
  group and place in its strip (and the open tab there if it was), or a group of its own beside
  the same groups at the same size, including one inside a column or row (say under the right-hand
  terminal), not only along a window edge. A resize, or tabs moved around it, counts too: the
  channel records where it is each time it leaves. A channel where you never put it gets the place
  you last put it in any channel (`questionsAt`), in terms any channel can follow: the same group
  counting from the first, or the last group when it was in the last one, at the same place in the
  strip (or its end); a group of its own along a whole window edge becomes one along that edge with
  the same share of the window. Before you have put it anywhere, that is first in the first group.
  A channel it only passed through, without being moved or resized there, keeps following that
  place. Saves from before per-channel places use their one window place this way. Groups added or
  closed beside it while you were elsewhere (a panel opened next to a terminal) don't lose its
  place; only when every group it was next to is gone does it go where that channel's place says in
  those general terms. When it leaves a channel, the group it had alone there closes; when it
  comes back it is put at that channel's place again, so it is never lost or doubled. Pin icon,
  "Questions" and an amber badge counting open questions plus answers marked **Not delivered**. It doesn't rename or close: its
  menu (and Alt+W) **Hide Questions tab**, which the window remembers; the palette's
  **Questions**, Alt+J or the status line's "needs you" shows it again, wherever it is. Shown only
  when the backend has questions.
- The status line and window title count open questions alongside sessions that need you.
- **Matrix questions** open with the usual title, context and one-line example. The table below
  compares Today with each choice, change by change, followed by the worked example, Time,
  Money, Usage, Risk and any action needed from you. An amber dashed “not on the card” marks
  a missing fact. Column heads stick as you scroll. The asker's pick is labelled and the
  columns you select are tinted. Below 760px of card space, or with five or six options,
  the table shows Today beside one choice. The dock buttons switch the shown choice and
  select your answer. An own-words card compares Today with After. The dock keeps your
  answer box and Send together. Picture pairs show their focus area at natural size;
  **Enlarge** grows both inside the card so you can scroll them together. Background and
  technical notes are in **Details**. Cards without change rows keep the original layout.
- **Card pictures** open over the whole Muster window when you click a preview or press Enter on it.
  The whole picture fits on opening and when you resize the window. For a height-limited picture,
  click it or select **Full width** to read it by scrolling vertically. Click again or select **Fit**
  to see it all. Use ← and → or **Previous** and **Next** to cycle through the card’s pictures.
  Each opens fitted, with its caption. Esc, **Close**, or a click on the backdrop returns focus to the preview.
- **Layout**: a bar with **Open N** and **Answered N**; the list on the left (340px), "Holding up
  work" first, then "Can wait", oldest first in each, each row its number, the question, product,
  asker and age; the question on the right: its number, product, asker ("passed on by" a lead),
  when it was asked, an amber **Holding up work** tag, the question, its context, **Example**, its
  pictures on the original layout, the lettered options (each with its why;
  the asker's pick is marked "<asker>'s pick" and starts out chosen), a box for the human's own
  words (every question; the only box for an "own words" question), then **If you don't answer**,
  **Holding up** and **After you answer** (where the asker is now: working, idle, cold, asleep or
  not running, and so how the answer reaches it; when its conversation is cold and large, that the
  answer starts it in a new conversation: "builder-2 is idle and its conversation has gone cold and
  is large (about 216k): your answer starts it in a new conversation, which reads its notes
  first.", read from the backend's `asker_now.new_conversation` again whenever the asker's state
  or cold mark changes, so it matches what the delivery then does), **Send answer**, the question's links and
  **Open <asker>'s tab**. **Details** (closed) has the asker's details, its note to itself (which
  comes back with the answer), the picture paths and what it is about (a merge, money, …).
- **Links on a card**: a `[label](url)` in the context, example, options or details shows as its
  label, underlined, when the url is a Muster link (`muster://panel/393`, `note/`, `tab/`,
  `agent/`; [Links](#links)) or an http(s) address; nothing else from Markdown is read, so any
  other text shows as written. The question's links (under **Send answer**) take the same two
  kinds. A Muster link opens over the card, in the same tab and channel. A panel stays live.
  A note shows its text. A tab link, an agent link or **Open Builder's tab** shows recent
  terminal output you can read. The header names what you opened. **‹ Back to Q339** (with your card's
  number) or Esc returns to the link, with the card's scroll position, choices and draft intact.
  **Open as a tab** goes to the item itself. For an item in another channel, the button reads
  **Open in <channel name>**. A missing item shows a short message. A web link opens in the browser
  (only http(s), with a host and no user name before it). An image (`![alt](url)`) or an escaped
  bracket stays as written. In an option, a click on its link follows the link and leaves the
  option as it was; the keyboard reaches those links again on an "In the options:" line under them. The answer preview ("Sends a) …") shows a link as its label.
- **Answering**: click an option (pick several: tick any number; a chosen option clicked again is
  unchosen) or type, then **Send answer** (or Ctrl+Enter in the box). The first words typed replace
  the chosen options ("or answer in your own words": typing "No, hold it" under a preselected "Yes,
  merge it" never sends the yes too); an option clicked after typing goes with the words. A line
  under the box says what Send sends. What was picked or typed is kept per question while you
  look at others. The answer goes after 8 seconds; a toast says so with **Undo**, and the next
  open question is shown. Only a click in the window answers as the human (`question.answer`).
- **Undo**: until the asker has read the answer (in those 8 seconds, or while it waits in the
  asker's input queue because it is busy and was never typed into its box, or when it couldn't be
  delivered), the answered page and the toast offer **Undo**: the question is open again with your
  answer kept to change. Each answer's toast takes back that answer only, never one given after it.
  Once the asker has it, or it was typed into the asker's box (a dialog then put it back in the
  queue), Undo is refused.
- **Answered** includes the 50 most recent answers and all undismissed delivery failures. A temporary
  refusal leaves an amber line on the card, for example “Muster tries again at 05:40.” Muster
  retries every ten minutes for up to 24 hours, including after a backend restart. A permanent
  failure or an expired retry shows a red **Not delivered** mark on the row and counts in the
  Questions tab badge. Delivery clears the mark; **Dismiss** on the card (or **Dismiss N not delivered**
  in the toolbar) clears the warning from the badge and marks the row **Dismissed**. Undo returns a
  tab answer to Open. Removing a named agent withdraws its open questions so orphaned cards don't pile up.
  Each page shows **Your answer** (or "The answer" when a lead
  recorded it from chat), what was not chosen, **How** (here, or told to a lead in chat) and
  **What happened** (on its way, waiting for the asker's current step, read at a time, or why it
  didn't arrive; first, when Muster started the asker in a new conversation for it, that and why:
  "Muster started builder-2 in a new conversation for it, because the old one was cold and large,
  about 216k tokens and idle 3 h.", docs/MCP.md "Questions for the human").
- **Narrow** (the tab's group under 760px wide): the list and the question take turns; **‹
  Questions** goes back, and the send button spans the width. A peek fills the question area.
- Later steps add the key sheet and one-key answers, Later and Skip, filters by product and age,
  find, one question at a time, and pasting a picture into an answer.

When the owner enables card writing, a pending question or pull request stays out of the
lists, counts and arrival notices until its wording is ready. A rewritten card has an
**Asker's own words** fold in Details. If Muster publishes the original wording, the grey
**Not rewritten** line gives the reason, and Details lists any guard problems with the original.
A late reply leaves the displayed card as it was.

### PRs to merge

Agents that want a pull request merged post a card for it (docs/MCP.md "Pull requests to merge");
the **PRs to merge** tab is where the human looks at it and merges it with a click
(`web/src/components/PrsView.tsx`, `web/src/prs.ts`, `web/src/prs_model.ts`, `web/src/prs_merges.ts`). Muster's own code
merges, never a model.

- **The tab**: one per window, in whichever channel is shown, placed, moved, remembered per channel
  and hidden like an add-on tab (pinned key `prs` in the saved layout). Pin icon, "PRs to merge" and
  an amber badge counting waiting cards and cards with a **Not delivered** result, once per card.
  A delayed merge result or change request shows the next retry time. If delivery fails permanently
  or times out, the card and its list row show a red mark. The tab stays available while a result
  has a delivery problem. It is also shown while a card waits, or one was merged or closed in the
  last day, and the human hasn't hidden it; its menu (and Alt+W) **Hide PRs to merge tab**; the
  palette's **PRs to merge** shows it again. Not on the phone.
- **A new card**: a card an agent posts, or posts again, while the window is open is new until
  the human looks at it in the tab (`web/src/prs.ts` `arrivedPrs`). Cards there when the window
  opened are not new, and a refresh or **Not now** brings no new one; a card posted while the
  window was disconnected is new once the list is reloaded after the reconnect. One that arrives
  with the tab on screen is read from GitHub at once. With the tab on screen: when it shows a card
  that is done with (merged, closed, withdrawn) or nothing, the new card takes its place, unless
  the pointer is on a dock button, the keyboard is in the dock or strip, or the reader has
  opened the list, a large picture or a card link; otherwise the bar shows **N new: <title>**, a button that shows it (on
  a narrow tab, on a line of its own), and the strip scrolls to the new pill, ringed (and flashed
  as it comes) until it is looked at. The card shown, posted again while shown, gets **Posted
  again: <title>** until it is clicked. A screen reader hears each. Elsewhere (another tab in
  front, the tab hidden, or its group covered by a zoomed one): a toast **New PR to merge: <repo>
  #<n>** with **Show**, which opens the tab on that card; a hidden tab comes back only then
  (`web/src/prs_notice.ts`). Several new cards share one toast ("3 new PRs to merge: <the first>
  and 2 more"); a card that stops waiting leaves it, and a toast that has gone (timed out or
  dismissed) isn't named again by the next. While the window is out of sight the toast waits
  until it is back.
- **Reading GitHub**: Muster reads every waiting card's pull request when the tab is shown and every
  2 minutes while it is (never in the background), and the card's **Check again** reads it now.
- **Matrix PR cards** put Before and After the merge side by side, including in a phone-sized
  window. Below the summary, the table shows changes, a worked example, picture pairs and
  the four costs of merging. Missing facts show as amber dashed “not on the card” cells.
  **Enlarge** grows each picture in the pair in place with linked scrolling; a click on a picture
  opens it over the window, as on question cards. Who notices,
  tests, undo and after-merge steps follow. Technical notes are folded in **Details**.
  The GitHub checks and merge controls use the same dock on both layouts.
- **Layout**: a bar with **Waiting N**, **Merged N** and **All N with titles ▾** (a list grouped
  **Ready to merge**, **Can't merge yet**, **Not now**, oldest first in each; Esc or the keyboard
  leaving it closes it); a strip of pills, one per pull request, each with a mark for its state (✓
  ready, ○ no checks or set aside, … checks running, ! new commits, ✕ refused or a failed check; a set-aside
  pill is dimmed; ← and → move between them); then one
  card fills the tab: repo, number, poster and when it was posted, the title as GitHub has it, a
  banner when its state has one, what changes and (on the original layout) **Who notices**, the pictures (before beside after,
  in posting order), **<agent>'s words** (the tests it ran, how to undo it, what comes after the
  merge: marked as the agent's claim, not Muster's reading) and **Details** (the full commit, the
  agent's details, GitHub's words, the picture paths, the exact merge command).
  Muster links in the summary, the agent's words and its details open over the card.
  The **Open Builder's tab** button uses the poster's name and shows its recent output here. **‹ Back to #245**
  uses the PR number shown on the card. Esc also returns to the link.
- **The dock** (at the bottom, always in view): **Read from GitHub by Muster** with when, **Check
  again** and the size; the four rules (open and not a draft; the commit the agent posted; fits onto
  the base without conflicts; checks), each with a mark (✓ ✕ ! … ○), never colour alone; **Ask for
  changes**, **Not now** and **Merge <owner/repo> #<n>** (the target always on the button). Merge is
  off, with why, unless the last read passes every rule and no refusal stands. In a pane under 620px
  tall the dock ends the card instead of staying at the bottom.
- **Merge**: a click (a real pointer click) or Ctrl+Enter on the focused button starts that card's 5
  second countdown: the dock keeps its layout, says **Merging in N s**, the target and the commit,
  and **Cancel** takes Merge's exact place (a double click lands on Cancel). The countdown runs in
  the background (`web/src/prs_merges.ts`): moving to another card, clicking its Merge, opening a
  picture or the list, going to another tab or hiding the window never stops it, so several cards
  can count down and merge at once. Only that card's Cancel (or Esc in the tab while the card is
  shown, with the list, pictures and card links closed) stops it, or the card changing under it (posted again, no longer mergeable: a toast says
  why); its pill and its row in the list show … ("merging soon") until it ends. Nothing is sent
  until the countdown ends, nothing at all if the window has lost its connection then or its timer
  ran over 30 s late (a window asleep), and closing or reloading the window ends every countdown not
  yet sent. A send that fails says why on the card (and in a toast) until Merge is clicked again
  or the card is posted again; when the send went out but Muster's answer was lost (the
  connection dropped), the card says Muster may be merging it and keeps its place until Muster
  answers (a second Merge can't merge it twice: Muster refuses a card already merging).
  Then Muster asks GitHub to merge ("Asking GitHub to merge"), and the card ends merged ("<repo> #<n> is in master as commit abc1234", whether its poster
  was told, with **Next waiting** at the dock's other end), refused (a red banner with why and
  GitHub's first line; Merge off until a read passes), or "Not known yet" when Muster asked GitHub
  but couldn't confirm the result (Check again settles it). A result never takes focus, changes
  the card shown or switches to **Merged** (a new card posted afterwards may take a merged card's
  place: "A new card"): wherever the human is typing stays focused, and a card
  sent to merge from here keeps its place in the Waiting strip (marked ✓ once merged) until the tab
  is shown again or the filter changes after its merge has ended. Esc with the large view or the
  list open closes that, not the countdown. Plain Enter and Space on Merge do nothing; Merge ignores clicks for 0.6 s
  after its card appears or changes, a Cancel, a reorder, or the large view or list closing, and
  says so under the button when it ignores one. There is no other shortcut for it.
- **Stale**: when GitHub's newest commit isn't the one posted, the card says **Changed since it was
  posted: new commits**, its pictures are marked "older version", Merge is off, and the poster is
  told to post it again.
- **Ask for changes**: the dock becomes a box for your words (Ctrl+Enter sends; Esc or **Back**
  returns); they go to the poster and the card leaves the list until it is posted again. **Not now**
  moves it down the list and shows the next waiting card; on a card set aside the button reads
  **Undo Not now**.
- **Original-layout pictures**: a tall picture is shown at most 60% of the window high; click (or Enter) for the
  large view, on a solid ground with the rest of the tab out of reach: **Before | After** flips the
  pair in place, ← and → step through before 1, after 1, before 2…, Esc or a click outside the
  picture closes.
- **Too tall to read**: a picture more than 3 times as tall as it is wide (a full-page phone
  screenshot) is never shown, since fitted to the window it is an unreadable sliver. `post_pr` leaves
  it out and tells the poster; a card stored before that rule gets only its size from Muster. Its
  place in the pair keeps its Before or After label and shows a line instead ("Left out: “<caption>”
  is 390 × 8000 px, too tall to read here. <poster> was told to post a crop of one screen
  instead."; on an older card "Not shown: … Ask <poster> for a crop of one screen."), the picture on
  the other side shows as it is, the other pairs stay as posted, and the large view skips it.
- **Narrow** (under 760px): the pictures stay side by side, smaller; the dock stacks, Merge full
  width.

### Links

When you open a web link, the native Linux window passes the desktop's activation token so the
browser can come forward if your desktop allows it (`misc:focus_on_activate` on Hyprland).

Agents mention a note, panel, tab or agent to the human by its title, as a link that shows it
when clicked, instead of a bare number ("your three pairs are in note 91"). The address names a
kind and an id, or an agent's name, and nothing else (no token, no window), so it is safe in
transcripts and pasted elsewhere (src/links.rs, web/src/links.ts):

| Address | Opens as a tab |
|---|---|
| `muster://note/91` | the note: selected here, or opened as a tab of the group the link was clicked in (from closed, or from another window), as Jump does |
| `muster://panel/3` | the panel, selected here or brought from its window |
| `muster://tab/12` | session 12's tab |
| `muster://agent/reviewer` | the named agent's tab |

- **How it arrives**: an agent writes Markdown, `[Pairs to review](muster://note/91)`. Claude
  Code and Codex both print it as `Pairs to review (muster://note/91)`; Muster's terminal finds the
  address in the text (also when the line wraps inside it) and underlines it on hover. An
  address cut at a row's edge in a way Muster can't join again (a terminal redrawn after a resize)
  is no link rather than a link to the wrong id. A program
  that prints a terminal hyperlink (OSC 8) to a Muster address gets the same. Claude Code is not
  asked to print hyperlinks (`FORCE_HYPERLINK`): a terminal redrawn by the daemon (after a resize,
  then a reload or reconnect) drops them, and the title alone would lose its address.
- **On a question or PR card**: click an underlined label to see the live panel, note text or
  recent terminal output over the card. Back or Esc returns to the card. The question's own
  links work the same way. Web links open in the browser. See [Links on a card](#questions).
- **Click in a terminal**: a left click without a modifier follows a Muster link. Muster takes the press and
  release itself, so a program with mouse reporting on gets no click, no selection starts, and a
  middle-click (paste) or a click with a modifier does what it always did. A web address
  written out opens on Ctrl+click (⌘-click). A hyperlink to a web address (OSC 8, what
  Antigravity prints for a Markdown link) opens in the browser on a click, without a question;
  hovering it shows its address as a tooltip, since its text may say something else. Other
  hyperlinks (`file://`, `javascript:`, …) do nothing.
- **In a note**: the same addresses in a note's text, and web addresses, open on Ctrl+click or
  Ctrl+Enter ("Notes", "Links").
- **Gone**: a link to a deleted note, a closed panel or tab, or an agent that doesn't exist (or
  has never started) shows a short message saying so.
- **Only shows**: following a link shows its target over the card or in a tab. It never sends a prompt,
  approves, starts or stops a session or agent, or changes a note's text, so a link in untrusted text (a web page an agent printed) is safe to click.
- Agents get the link ready-made: tool and command results that return a note, panel, session or
  agent carry `link` and `mention` (docs/MCP.md "Links"), and `muster link` prints one
  (docs/CLI.md). Every agent's instructions say to mention things this way: the MCP server's
  instructions, and a named agent's CLAUDE.md or AGENTS.md ("Links"; an agent made before this
  gets the section at its next start, unless its file was replaced by hand).
- **Where**: on a card, the peek fills the card area in its current group. A panel from another
  window moves here for the peek and returns to its tab and split when you leave the card or
  close the peek. If its window is gone, the panel stays here as a regular tab.
  Following a terminal or note link to a panel closes its peek first.
  From a terminal, a note or the peek's **Open as a tab**
  button, the target opens in this window even with "Jump focuses the other window" on.
  A closed note or an item brought here opens in the originating tab's group when it can.
  A note opened from a terminal also joins that terminal's channel. An item already here is
  selected in its own channel and group. An agent's `note_open` and `panel_open` open beside
  its terminal.
- Not yet: outside Muster's window (another terminal, a browser) the address isn't registered
  with the system, so it does nothing there; the phone UI and Markdown panels show it as plain
  text.

### Dragging tabs
Pointer-based (not HTML5 DnD), with the v1 drop-zone overlay:
- Onto another group's body: left/right/top/bottom halves (outer 28%) split that group on that
  side with the tab in the new group; the center moves the tab into that group.
- Onto a group's tab strip: inserts at the marker (reorders within the same strip).
- Onto a group's own body edge (dragging the group's only or active tab): splits it; a group
  left empty by a drag closes.
- Onto the "→ Window N / → New window" targets that appear in the focused strip's right end
  while dragging: moves the session to that window (`session.set_window`), shown there (the
  daemon launches the window if no client shows it, `window.show`). A dropped tab becomes the
  active tab of its group, which takes focus.
- Esc, window blur or pointercancel abort. Drops that change nothing show no overlay.

### Groups
- Everything in v1 "Panes" carries over for groups: gutters (5px hit area, accent on hover,
  double-click equalizes), min sizes (splits never create a group smaller than ~240×120px;
  "Not enough room" toast), zoom (Alt+Z maximizes the focused group), focus ring and dim veil
  on unfocused groups, the reparented cached xterm instances, the exited-session bar, the
  approval banner (**Approve** Alt+A, **Always**, **Deny** Alt+Shift+A, "Jump to prompt"),
  and the right-click terminal menu. The right button is always Muster's: right-clicking a
  terminal opens this menu even when its program tracks the mouse (e.g. Codex), the program
  never gets a right-button press, release or drag (dropped where xterm's mouse reports become
  input, so also during a chord with another button and outside the terminal), and the
  browser's own menu never shows over a terminal (text fields keep theirs). Left and middle
  clicks, the wheel and motion still go to programs that track the mouse. The menu's Paste
  reads the clipboard; if the browser refuses, an error toast says to press Ctrl+Shift+V
  (which pastes without that permission). Failed copies show an error toast too. A zoomed
  group shows a "zoomed" badge in its strip (click restores). A zoomed group takes the whole
  window body, whatever its share of the split was.
- **Fullscreen** (Alt+Shift+Z, the `⤢` button at the right end of a panel's strip or of the web
  preview's bar, Fullscreen in the tab and terminal menus, and "Fullscreen tab" in the
  palette): one tab fills the whole window, with no tab strips, sidebar or status line. A
  panel keeps its strip, whose button turns into Exit fullscreen; a terminal gets a small
  Exit fullscreen button in its top-right corner. It acts on the group: switching tabs in it
  (Alt+1..9, Ctrl+Tab) stays fullscreen. Per window and in memory only: the saved layout never
  changes, so leaving it shows the layout exactly as it was, and a reload ends it. It also ends
  when focus moves to another group (Jump, Alt+J, Alt+arrows, a new split) or the group goes,
  and on Rename (its fields are in the strip). Works for terminals and panels alike. When the
  switch removes what had the keyboard (a tab in the hidden strip, the corner button), the
  keyboard goes to the tab shown, so a panel's own keys keep working.
  **Esc** goes back only when nothing else wants it:
  - never from a focused terminal (agents use Esc to interrupt, editors to leave a mode), nor
    from a text field; Alt+Shift+Z or the corner button go back from there;
  - an open menu, dialog, Jump, rename or "Close?" takes that Esc and closes first;
  - inside a panel's app, the app gets Esc first. The sandbox helper hands it over only when
    the app did not use it: not `preventDefault()`ed, not typed in a field, and no `<dialog>`
    open. So Esc closes a PR decision's picture or confirm, or clears a table's filter, before
    a second Esc leaves fullscreen. An agent's own app that uses Esc should call
    `preventDefault()`.
  - The web preview's page is another origin and its keys never reach Muster: with focus in
    the page, use the bar's button (Alt+Shift+Z works once focus is on the bar).
  An app's own `ui/request-display-mode` "fullscreen" still zooms its group (it reports
  `displayMode: "fullscreen"` in both cases); asking for "inline" also ends a fullscreen
  showing it. The phone UI has no panels or groups and is unchanged.
- A window with no channels shows a project launcher. An empty channel shows launch controls
  for that channel. Empty groups collapse to their nearest neighbour.
- `window.set_layout` saves a version 2 envelope (debounced 400ms):
  `{v:2, active, layouts:{channelId:LayoutState}, sidebar, previous?}`. Each layout retains the
  existing tree format. Arriving tabs join their own channel, including when it is in the
  background. Newly created tabs use the destination captured when their RPC started.
- Legacy window trees are partitioned by channel membership, preserving order and splits
  where possible. The original JSON is retained as `previous`. Notes inherit their opener's
  channel, then a neighbour in their tile, then the focused channel; unassigned notes without
  any channels use a Notes workspace. Real channel assignments are persisted with version
  guards. Existing channels sharing a project folder are never merged. UI protocol 2 prevents
  an older client from overwriting this layout format.

### Cold cache bar
After the prompt cache expires, the next message can cost as much as reading the whole
conversation again. Muster warns when the active Claude, Codex or Antigravity tab is idle,
waiting for input, stuck or in error past `SessionInfo.cache_cold_at` (see docs/PROTOCOL.md
"Cold prompt cache"). A thin blue bar appears under the terminal beside the CLI's input box.

> Idle 1 h 20 m. The prompt cache has likely expired, so the next turn re-reads the whole
> conversation at full cost. · **Start fresh** · ×

- The idle time is since the agent's last turn (its start or end), counted by this page's clock
  every 20 s. Hover the sentence to see how long Muster expects the cache to last.
  Antigravity uses a one-hour estimate for all models. Its idle dot fades after 55 minutes
  and turns grey at 60 minutes. Resuming keeps the clock. Starting a new conversation clears it.
- **Start fresh** (named agents only): the agent's Start fresh, a new conversation, for when the
  old context isn't needed.
- **×** dismisses the bar for this idle period only (per viewer, kept in localStorage across
  reloads): once a later turn ends and goes cold too, it comes back.
- It never takes the keyboard: its buttons don't take focus when pressed and the terminal keeps
  it. A polite live region inside it says once per idle period (not on each tab switch, and
  without the ticking time) "<agent>: the prompt cache has likely expired, so the next turn
  re-reads the whole conversation at full cost." It sits above the terminal's canvases, which can
  overhang it until xterm refits.
- The tab gets a small **cold** marker (after the OpenRouter badge), a tooltip line and ", prompt
  cache likely expired" in its accessible name; the agent's row in the sidebar (and its card) gets one
  beside its state (also in its accessible name). The markers stay while the bar is dismissed.

**Cache warning…** (`⋯` "Settings and more", with its state as the hint; palette "Cache warning
settings…"; backends with `prefs.cache_warn` only): a switch "Warn when an agent's cache has likely
expired" and the lifetime in minutes (0 for never, up to 1440) for Claude on a subscription
(default 1 h), Claude on OpenRouter or an API key (5 min), Codex logged in with ChatGPT (0: OpenAI
keeps these cached), Codex on OpenRouter (30 min) and Antigravity (estimated 60 min).
Each row explains its default. A Claude whose launch sets its own
cache switch follows that instead (docs/PROTOCOL.md "Cold prompt cache"); the bar's tooltip names
the lifetime that applies. Save sends only the fields edited in this dialog (compared with what
it opened with, so another window's change to a field left alone stays); every window follows at
once. Off hides the bar and every marker. Its body scrolls in a short window; Save stays on
screen.

**Idle agent resets…** (`⋯` "Settings and more", with on or off as the hint; palette "Idle agent
resets…"; backends with `prefs.auto_reset` only): one switch, "Start idle agents with long
conversations in a new one", off by default, under a line saying why (an agent with a very long
conversation re-reads all of it with its next message, which uses a lot of the plan; a new one
keeps its memory/ notes and reads them first; the switch's description) and three short lines on
when: named Claude agents at rest, 100k tokens once their cache has expired or 200k after 15
minutes idle; left alone while they work, have messages waiting or you are typing, and for a day
after you prompt them; the agent is put to sleep and its next start is the new conversation, each
reset shown in the sidebar's Messages with why. Save sends it only when it changed; only a
click in Muster's window changes it (the backend refuses it from the command line, a script or an
agent, docs/PROTOCOL.md "Idle agent resets"). Its body scrolls in a short window. Each reset
leaves the agent a quiet message from `muster` in the sidebar's message log ("Muster started
you in a new conversation while you were idle, because the old one was cold and large, about 182k
tokens and idle 10 h. Read your memory/ notes first, before anything else.", with its `waits for
a turn` chip, then `shown`), and a notice in the window ("Idle agent reset: alpha is asleep, and
its next start is a new conversation, because …"). Its asleep bar then reads "… wakes it into a
new conversation, which reads its memory/ notes first." (no cold tint: nothing is re-read), and
Wake's tooltip "Start it in a new conversation now"; the phone's composer line, which can't tell,
says only "Sending a message wakes it."

![Idle agent resets](screenshots/auto-reset-dialog.webp)

**Automated messages to Antigravity** (`⋯` "Settings and more", a checkbox; backends with
`prefs.antigravity_messaging` only): off by default. While it is off, Muster doesn't type an automated
message into an Antigravity agent or session: agents' and sessions' messages, schedules, reminders,
triggers, question answers and panel events are refused with a reason their sender sees, and an
asleep Antigravity agent stays asleep (docs/MCP.md "Messages to Antigravity"). What you type into
an Antigravity tab, or send from its prompt box, still goes. A click here counts as yours: it turns
the setting on or off (a toast says which), and every window follows. From a terminal outside
Muster, `muster config antigravity-messaging on|off` does the same; agents can't turn it on, and
neither can a command run inside a Muster tab (Muster checks the program behind the connection).

![Automated messages to Antigravity, turned on in the ⋯ menu](screenshots/agy-messaging-menu-on.webp)

Muster's own sends are noted too: an agent message, a scheduled run's message or panel events
typed into a cold agent are still delivered, and recorded as a **cold start**: a `cold start`
chip on the message in the sidebar's message log, in its message overlay, and on the
schedule run that sent it (tooltip: how long it had been idle, and that it likely re-read the
conversation uncached: an estimate).

### Status line (optional, on by default, toggle in the palette)
22px, muted: the focused tab's task name (only once it has a real name, not just its folder's;
truncated with an ellipsis, the full name in the tooltip, click copies), its folder (truncated
from the left, click copies), branch (click copies) and the number of tabs in the window (not
counting the Questions tab). Right: "needs you: N", the sessions that need you plus the open
questions (same as Alt+J), and a connection dot.

**Typing latency monitor** (palette, off by default, not kept across reloads): a small overlay above the status line timing each key typed into a terminal by stage, from keydown to the next animation frame after the first output that follows it (an estimate: output is not matched to keys, and the real paint time is not measured), with Copy (plain-text report) and Clear (`web/src/latency_monitor.ts`).

### Updates
A banner in the toast stack (bottom right, above the toasts; it stays until acted on or
dismissed) offers one waiting update at a time (`hello.updates`, `updates_changed`; see
docs/PROTOCOL.md "Updates and window preferences"), in this order:
1. **Backend update ready**: the executable the backend was started from holds a new build.
   "Restart backend" (`daemon.reload` with the offered build's id, so a file rewritten since is
   refused; disabled while disconnected, never queued): terminals keep running and the window
   reconnects.
2. **UI update ready**: the installed UI release differs from the one this page loaded (after
   `muster ui-install`). "Reload" (Ctrl+Shift+R).
3. **Terminal host update**: a new `muster-terminal-host` is beside that executable. Installing
   it needs a restart of Muster, which ends all sessions: "Restart Muster…" (disabled while
   disconnected) opens the restart dialog (see "Window and shutdown"), so the update is one
   confirmed click.

When the backend and the UI both changed, the backend banner comes first and the UI banner shows
after the restart. The banner is hidden while a dialog is open, and has its own polite live
region (apart from the toasts' status region) that announces each update once. `×` dismisses that update (per viewer, in localStorage) until a different one
of the same kind arrives; the next waiting update shows meanwhile.

If a backend restart changes the panel-server origin, this slot instead shows “Muster's backend
restarted. Reload this window to show panels and previews again.” Its **Reload window** button calls
the same action as Ctrl+Shift+R, including the unsaved-note guard. The window never reloads automatically
on reconnect, so Questions answers and Memory edits stay in place. This banner is hidden while a dialog
is open or Muster is stopping or restarting, and disappears if the origin returns to the one the page
loaded with; otherwise it stays until the user reloads.

### Window and shutdown
- **Reload window** (Ctrl+Shift+R, palette, `⋯`): saves a pending layout change, then reloads.
  Plain Ctrl+R stays with the terminal.
- **Close window** (palette, `⋯`): closes this window only; its tabs stay in it for the next
  `muster`. The native window closes itself; a browser closes only windows it allows a page to
  close (one opened by a script or with a single history entry, as Muster's `--app` windows
  are), else the item is hidden and a refused close says so in a toast.
- **System title bar** (`⋯`, palette; native windows only): shows or hides the window
  decorations of every native window. Kept by the backend (`prefs.set`), so new windows are built
  with it; open windows switch at once. Windows opened by an older build don't have the switch.
- **Restart Muster…** (`⋯`, palette, the terminal host banner): what `muster stop` then `muster`
  do, without a terminal. A dialog warning that it stops the backend and the terminal host and
  starts them again, ending every session and agent, with how many sessions are running, and that
  windows reconnect by themselves and Claude tabs can be restarted afterwards to reopen their
  conversation. Cancel is focused; "Restart" (red) calls `daemon.restart` with the builds this
  window was shown (never queued). The dialog then says "Checking that Muster can restart…" and
  that nothing has stopped yet, with no Cancel; Escape, the backdrop and shortcuts (the command
  palette, Jump) no longer close or replace it, and nothing else takes the screen from it (the
  request can't be withdrawn). A refusal (a build still being written or changed since, another
  restart, reload or shutdown under way, a check of the restart command) comes back as a toast
  before anything stopped. Otherwise every window shows "Restarting Muster…" (an alert dialog
  that takes the focus; no shortcut works meanwhile, nor on the shut-down screen) and keeps
  reconnecting; when a new backend on a new terminal host answers, the window carries on (the
  terminal host banner is gone) and a toast says Muster restarted (or, when the backend that
  answers runs another build than the restart was for, that something else started Muster
  meanwhile and every session ended). If that backend needs another
  UI, the screen says Muster restarted with a new interface, every session ended, and offers
  Reload window. If none answers within 3 minutes, the window shows the stopped screen, "Muster
  didn't come back": the restart didn't finish, sessions may have ended or some may still run, and
  to run `muster stop`, then `muster` (which prints why the restart didn't finish when the restart
  command recorded it), again after a minute if `muster stop` says the backend didn't stop or a
  restart is under way. If the old backend still answers then (the restart never went ahead), a
  toast says so instead. Native windows stay open and reconnect; no
  new window opens.
- **Shut down Muster…** (`⋯`, palette): a dialog warning that it stops
  the backend and the terminal host and ends every session and agent, with how many sessions are
  running. Cancel is focused; "Shut down" (red) calls `daemon.shutdown` (the dialog then says
  "Shutting down Muster…", with no Cancel, and holds the screen as a confirmed restart's does). Every window then shows
  "Muster is shut down" (an alert dialog that takes the focus) and stops reconnecting. Only
  `daemon_stopping` or the call's reply does that; a dropped connection just reconnects. Its
  Reconnect reloads the window only once Muster answers again; until then it says "Muster isn't
  running yet" (a reload would show the browser's own "can't reach 127.0.0.1" page instead).

### Overlays

**Dialogs** share one calm layout (`web/src/components/DialogKit.tsx`): a small title (what it
is for is read to screen readers, not printed under it, where a dialog has nothing more specific
to say), the field you came to fill in first and large (no box until hovered or focused), then
secondary settings as small pills in one row, each showing its current value (a pill that is a
choice is a native select drawn over by the pill, so its list, keys and screen-reader name are the
platform's; one that is on or off is a toggle; Permissions, Usage and the like open their detail
under the row). Settings few people change sit behind **More options**, whose closed line
summarises them ("Subscription · No autostart · Never sleeps"). Help that used to be a line under
every field is a tip (on hover, and in a dialog also when the keyboard reaches the control, until
the next key) and the field's screen-reader description; warnings about risk
(unattended use of a Claude subscription, OpenRouter billing, bypass and full access, destructive
confirms) stay in view. One footer under a hairline: the Ctrl+Enter hint on the left where the
dialog has it, then Cancel and one primary button.

- **Jump** (Ctrl+Space or Ctrl+Shift+K anywhere, Ctrl+K outside terminals; Ctrl+Space again closes it): fuzzy search over every tab and
  session in **all windows**, and folders for "new tab here" (recent folders and known
  workspaces; choosing one opens a tab there with the last agent kind), and every named agent,
  stopped ones too (choosing one starts it and pulls its tab here; its session isn't listed a
  second time), and every note, open or closed, by its title and text (see "Notes"). Rows show the state dot,
  label, window (for other windows), folder and state detail; one row per tab (session).
  Sessions that need you come first, then recent ones, then this window's tabs in order. Plain queries also match commands (ranked
  last). `>` switches to commands (Ctrl+Shift+P opens with `>`), and every command lists its
  shortcut. Choosing a tab in another window **pulls it into this window's focused group**
  (`session.set_window`) by default. The setting "Jump focuses the other window" (palette or `⋯`,
  stored in localStorage) makes it call `window.raise` instead, falling back to pulling when
  that returns `raised: false`. Raising doesn't select the tab over there (there is no RPC for
  that).
- **New channel…** (Alt+Shift+N): opens a separate workspace. Folder first and large (path
  input with `fs.complete`, defaults to the focused tab's folder; recent folders as small chips
  under it), launch choices (Claude · Codex · Shell · Antigravity · Empty; remembers the last agent kind) with
  the optional name beside them (blank = auto), an optional first prompt for any agent, then
  pills: **Worktree** (default **off**; disabled for a known non-git folder, with "Not a git repository" beside it;
  when on, a "from current HEAD" base branch field joins the row), the Claude profile and
  **Usage** (Claude only, see Claude profiles), and **Permissions** (reads "Permissions" at the
  defaults, otherwise what differs, e.g. "Claude: bypass"; amber for elevated permissions including Claude Auto, red with a
  warning shield for full access or bypass; opens the three controls under the row). Enter or
  Ctrl+Enter creates. With worktree off, a folder where this window already has a channel with
  sessions joins it instead (the selected channel first, if several match): the dialog says so,
  the button reads **Add tab** (**Open channel** for Empty), and the new session, with the
  Claude profile chosen here, opens as a tab in that channel's own folder and layout, so
  sessions on different accounts share one channel. A different name, or permissions other
  than that channel's (it says so), still create a separate channel; joining never changes a
  session's permissions. Channels with no sessions are not joined, because a failed start
  there would close them. Picking a folder from the switcher follows the same rule. Ctrl+Shift+N skips the dialog (see Worktrees). It has no model choice, so
  no provider choice either: running on OpenRouter is a named agent's setting (below).
- **Rename window…** (palette, `⋯`, the window chip): a small dialog; the title follows.
- **Permissions** opens from the tab menu, the shield icon or the palette. The shield (amber globe or shield for elevated permissions, red warning shield for full access or bypass) shows only on the focused tab: a channel's permissions are the same on all its tabs. New channels and agents start Claude and Antigravity in **Auto**. Claude checks actions before running them. Choose **Your default** to use the account’s Claude Code setting. Changes apply at the next launch.
- **New agent / Edit agent** and the **message** overlay: see "Agents in the sidebar".
- **Shortcuts sheet** (Alt+/ or F1). Context menus are custom and keyboard navigable. Toasts sit
  bottom-right. Modals trap focus. Never use `alert/confirm/prompt`.

### Claude profiles

**Settings and more → Claude profiles** registers existing Claude configuration directories,
renames their labels, and enables/disables them. Saved workspaces are not listed here. Setup and login
happen in the official Claude CLI, never in Muster. The dialog does not inspect authentication
or settings files. Directory bindings are fixed; disabling does not stop running sessions.

New channel shows a Claude profile pill for Claude only. Its initial choice is explicit
**Default** (the pill reads "Default profile"): Claude Code's default folder, `~/.claude`,
whoever started Muster, regardless of saved CLI workspace defaults. When `~/.claude` is itself a
registered profile, Default is that profile: the pills, labels and Usage show only its name, the
Claude profiles dialog has no Default row, and there is no separate Default choice. With profiles registered, a suggestion
to switch to the one with the most known room shows under the pills (**Use <name>** picks it and
leaves focus on the pill), and the **Usage** pill opens each profile's capacity table (with the
"keep" or "no suggestion" reason). Choose a registered profile for that new session. New tabs
and splits opened directly from a Claude tab inherit that tab's selection, including Default.
The tab tooltip identifies the profile; a named profile also appears in the optional status
line. These are user labels for directories, not verified account identities.

New Agent can pin a Claude profile (the same pills). Edit Agent shows the fixed selection,
disabled, without allowing it to change (a line under the pills says why), so its saved conversation never accidentally resumes under another profile.
The account itself is verified with `/status` in Claude Code. Backend versions without
profile support do not show these controls.

## Agents in the sidebar

Named agents (PLAN.md §10) have no section of their own: each one lives in its channel's row in
the Channels list (an agent owns one channel, `agent.channel_id`), with one right-click menu for
both. An agent whose channel isn't in this window (one that hasn't started yet, or whose channel
is shown in another window) gets a row of its own after the channels, before Notes, so every agent
stays reachable. You talk to an agent in its own terminal tab; there is no chat view. The old
Agents section, its divider and its notice line are gone (`web/src/sidebar.ts` builds the list;
`components/AgentCard.tsx` draws the rows' agent parts and the card).

| Part | What |
|---|---|
| Needs you | An amber box at the top of the list while anything waits for you; gone when empty. First the held queues, longest wait first: a session whose queued messages have waited 15 minutes for anything but the agent's own turn, or behind an hour of work without a pause (`SessionInfo.queue_held`, docs/PROTOCOL.md `session.queue`): an envelope, the agent's name (the session's when no agent owns it; a click shows its tab, as Jump does), **3 messages held 42 min · from lead, manager** (who sent them, never what they say; the tooltip has since when) and why in Muster's words (**Unsent text is in the input box: send it or clear it**). It goes by itself when the queue moves: nothing to dismiss. A toast and a desktop notification say the same once, when it becomes held. Then the schedules waiting for approval, oldest first: an agent's proposal (its name, **Proposed by reviewer · today 10:02**, "for worker" when it would run on another agent) and schedules made or changed outside the window (headed as their card is, below), each with **Approve**, **Edit…** and **Dismiss** (Remove… for a held change of one of yours); clicking its name opens its agent's card, which shows the whole proposal; right-click, Shift+F10 or the menu key give the same three. Then expired schedules (a Claude subscription agent's, 7 days after it was made or renewed), first to expire first: name (opens its agent's card), `digest · expired: renew or remove` in red, **Renew**, **Remove…** and **Hide** (until it expires again), `⋯` the schedule's menu; it goes once renewed or removed, and is not also listed as a failed run. Then the schedules whose last run failed (blocked, refused, no reply, timed out, agent ended, failed), newest failure first: name, `worker · next: …` and the outcome in red; from the second failure in a row (`Schedule.failing`) the chip reads **failed twice** (**failed 3 times**, …) and the reason shows under it, three lines at most (all of it, and since when, in its tooltip); click (or Enter) shows its runs under it (an arrow turns when they show), `⋯` is the schedule's menu, and **Hide** takes it out of the box, and its red chip off the row, until a run fails again (per viewer, remembered per schedule; the card still shows the run's outcome). An expired schedule counts in the row's red chip too. The notices for both ("has failed twice: …", "expired: renew or remove") stay 15 s and have an **Open** button: it shows the sidebar, opens the schedule's agent's card and its runs. Approve, Dismiss and Hide leave keyboard focus on the next item (else the agent's row, else the Channels heading). A Dismiss that arrives after the schedule was approved (in another window, or from a menu opened before) leaves it alone and says so (`schedule.remove` with `waiting`). The menu key on any of an item's controls opens that item's menu. |
| Row | An agent's channel row: the agent's state dot (its session's colours, half filled asleep, hollow stopped), the channel's name, the agent's own name faint beside it when the two differ (nothing is renamed), then the tab count or the need-you count, and `⋯`. A schedule waiting for approval puts an amber chip with a count on the row, a failed run a red one (the count of both); otherwise, with the sidebar widened past 300px, a clock chip with its schedule count, its state and time (`idle · 37m`, `asleep · 2h`, `stopped`) and `cold`. Clicking a chip opens the card. The row's spoken name says both names, its state, the tab or need-you count and what the chip says (also the plain schedule count). Channels that share a name keep the agent's name beside theirs, with the branch or folder under it. |
| Card | Hover a row for a moment, or focus it and press →, and a card opens beside the sidebar: the channel's name, "agent <name>" when it differs, the kind badge (CLAUDE / CODEX / ANTIGRAVITY), the state and time with `lead`, `auto`, `sleeps` and `cold` tags, a move to another account that waits for its next start (amber, **Moves to Work at its next start**; tooltip: until then it keeps running on its old account, and Restart now is in its menu), the OpenRouter badge with today's estimate (`OpenRouter · pay per use · ~$0.42 today (est.)`; **OpenRouter · until restart** / **from restart** while the running process bills otherwise), the persona's first line, buttons **Show** (Start when it isn't running), **New tab**, **Memory…**, **Start fresh** and `⋯` (the row's whole menu), its schedules with their run history and menus, and the channel's tab count and folder (or the agent's home folder). Opened by the keyboard, focus goes to its first button (→ again moves it back in while it is open); Tab walks its buttons and schedules and, past the last one, leaves it (it closes once focus leaves the row and the card; there is no focus trap); Esc, or ← on one of its buttons, closes it and puts focus back on the row. Opened by hover, it stays while the pointer is on the row, the card or one of its menus, closes shortly after it leaves (not while a menu or dialog it opened is up, or focus is in it), and Esc closes it while focus is outside the sidebar (before a terminal sees the key; an open menu or dialog takes Esc first); scrolling the list closes it. A dialog opened from it (Memory…, a run's message, Edit…) keeps it open behind, and closing the dialog gives focus back to the button that opened it. It narrows to the room beside the dock (down to 300px); in a window narrower than that it lies over the dock's right part. Opened by the keyboard, a click anywhere outside its row, menus and dialogs closes it. The menu key on its buttons opens the row's menu; on a schedule or its `⋯`, the schedule's. |
| Proposal | An agent's proposed schedule (Phase 3) is an amber card in its agent's card, above its other schedules (and a line in Needs you): **Proposed by reviewer · today 10:02**, the name, WHEN (the reading with its time zone, always: "At 08:30, Monday to Friday (America/Los Angeles time)", and for a one-off in another zone when that is here: "; 16:30 your time"), AGENT, ALSO (fresh conversation, quiet hours, a daily cap, a reply note, when set), the PROMPT (monospace, scrolls past 9 lines; the box takes the keyboard focus, so arrow keys scroll it, and a prompt over 8 lines or 600 characters has **Show all (N lines)** / **Show less** under it), THEN (every "Then…" step, nested ones indented under the step they follow: "When it replies: ask **deployer**", "When that step replies: …", "If it fails: notify you", each with its prompt in the same monospace box; **Show all** unfolds these too), WHY (the agent's reason, in italics: its words), REPLACES (when the agent named a schedule its proposal replaces: "Approving pauses schedule 12 (Nightly scout).", or that it is already paused or was removed since; the Needs you line says the same under it), and USE (the estimate, one sentence each: runs in the coming week and at most per day; what pays, amber with a shield for a Claude subscription agent, with its 7-day expiry and quiet hours; the agent's unattended cap and its last 7 days). Buttons **Approve** (`schedule.approve`; a toast with its next run; the schedule it replaces is paused in the same click, with a notice), **Edit…** (the schedule dialog, its head saying it stays waiting until approved) and **Dismiss** (`schedule.remove`, no confirm: it never ran). Right-click, Shift+F10 or the menu key: the same three. It never shows a next run or a history: it hasn't run. A schedule made or widened outside Muster's window (the command line, a script: `held`) gets the same card, headed **Made from the command line or a script** (or **Resumed …**, **Changed and resumed …**, **Renewed for 7 days …**) with when, and WHY reading "Waits for your approval: it came from the command line or a script, not from a click in Muster's window. Until you approve it, it doesn't run."; a held change of one of yours has **Remove…** (with the usual question) instead of Dismiss. Approve sends the `updated_at` the card showed, so a schedule changed since is refused. If a change made in the window itself comes back held (Muster couldn't tell its program), a toast says so and points at the card. |
| Click | Opens the channel at once, as any channel row. Then (after 450 ms, longer than the desktop's double-click time, so a double-click only renames the channel; nothing happens if the channel or agent went meanwhile) an agent that isn't running starts (`agent.start` with this window, so a new tab opens here), and one whose tab was closed or is in another window is shown exactly as Jump does: pulled into this window's focused group. An asleep agent's tab is only shown (looking never wakes it). Clicking a running agent whose provider changed shows a toast that the new provider applies when it restarts. Enter does the same; ↑/↓, Home and End move between rows; → opens the card. |
| Closing its tab | Hides it, never stops it. Every way to close the tab does this: the tab's ×, Alt+W, middle-click, Close tab in the tab menu and in the terminal's right-click menu, and the Close button on the "Exited · Restart · Close" bar. No "Close?" confirm; a toast says it keeps running, with a **Show** button that brings it back ("Click its row in the sidebar to show it again"). The daemon decides, not the window: `session.remove` of an agent's session hides it too, so closing before the agent list has loaded can't stop it. The session goes on in no window (messages still reach it; its row shows its live state), survives a backend reload or restart, and comes back with its scrollback on the toast's Show, a row click, Start / Show, Jump or Alt+J. Only Stop (and Start fresh, Remove…) stop it; Kill process in the terminal's right-click menu and `muster kill` still kill the process. Closing a window leaves its tabs as always. |
| Context menu (right-click, `⋯`, Shift+F10) | One menu for the row, headed with both names ("planning · agent orchestrator"): the agent's items, then under a "Channel" heading the channel's own (Rename, New tab, New note, Permissions…, Copy folder path, New channel in this project…, Move up / down, Archive channel…), then Hide channels and Hide sidebar. In a short window the menu scrolls (any long menu does); Shift+F10 or the menu key choose its first action, and the chosen item and checked items (Autostart, Pause all schedules) are told to screen readers. New tab or New note for a channel archived meanwhile says it is gone instead of opening elsewhere. The agent's items: Edit…, Memory…, Switch account… (Claude agents, once Claude profiles exist: Edit agent with its profile picker focused), New schedule… (preselects this agent), while a move to another account waits for its next start a heading "Moves to Work at its next start" and **Restart now on Work** (only while it runs; disabled with a `when idle` hint until it is idle with nothing queued, the same check as the move's Now; it calls `agent.update` with `now` alone and the toast says what happened), Start / Show (asleep: Show, and Wake with a `re-reads it all` hint when its cache has likely expired), Start fresh (a new conversation, restarting a running one), Sleep (`agent.sleep`; disabled until it runs and has a saved conversation; a toast says why the daemon refused), Stop (`session.kill`), Autostart (checked when on), Remove… (the app's confirm dialog: it stops, its tab closes; its folder stays; its schedules go too). |
| Schedules | In the agent's card, soonest next run first (waiting ones on top). Each schedule: a clock, its name (its tooltip and spoken label give the reading, with the time zone when it isn't this browser's), then `next: Mon 09:00` (`today 14:00`, `tomorrow 09:00`, `3 Nov 09:00` beyond a week), `skips next: …` with Skip next on, a **PAUSED** badge when paused, `expired · Renew`, or `done` (a one-off that ran); on the right, the last run's outcome as a chip (replied green, failures red, skips grey, running blue). An amber `expires tomorrow · Renew` line the day before a Claude subscription agent's schedule expires; once `expires_at` passes the row reads `expired · Renew` by the panel's own clock, without waiting for the backend. While Pause all is on, next times are struck through (tooltip says why). Hover: its reading ("At 09:00, Monday to Friday"). ↑/↓ move through the card's schedule rows. A trigger has an amber lightning instead of the clock and reads `waiting`, `runs: today 14:02` (an event is held: after a note's quiet minutes, or the 15-minute floor), or `triggers off for its note`; a git, GitHub or files watcher that can't check adds a red chip (`gh not signed in`, `gh not installed`, `can't check`) and, under the row, a line saying what to do (also in the row's accessible name). A schedule an agent made has a violet chip: `reminder` (a one-off it set for itself) or `from reviewer` (its proposal you approved); the tooltip says which and when. |
| Schedule menu (right-click, `⋯`, Shift+F10) | Edit…, Run now (outside its timing, quiet hours and daily cap; the agent's own caps still apply; opens the history), Pause / Resume, Skip next run (its time as the hint) / Don't skip next run, Renew (only for schedules that expire: 7 more days), History (checked when shown), Remove… (the app's confirm dialog; its run history goes, the messages it sent stay in the log). A trigger has no Skip next; Run now runs it without an event. A URL trigger adds **Copy trigger command** (a `curl` line with its URL and secret, `trigger.secret`; the toast says to keep it private) and **New secret…** (confirm; the old secret stops working). A note trigger whose note has triggers off adds **Allow triggers on <note>**. |
| Run history | Click a schedule (or Enter, or History) to show its runs under it, newest first, 20 at a time ("Older runs" pages `schedule.runs` with `before`). Each line: a dot in the outcome's colour, `Mon 09:00 · replied · 4m` (the planned time, the outcome, how long it took; skips and refusals have no duration); under it a `catch-up` or `run now` chip and the reason for a skip, refusal, block or failure (`busy: the agent was busy for an hour`, `quiet hours (23:00–07:00)`). Failures red, skips grey. A run that sent a message opens it in the message overlay (its text and reply). Live from `schedule_run` (also while a page loads; pages merge in). After a reconnect, histories are thrown away and the open ones load again; a failed load says so with Try again. A triggered run has a `triggered` chip and the first line of what happened (`+N more` for merged events). A "Then…" step reads right under the run it follows, indented on a guide line, with a `then: <agent>` chip; it never becomes the row's last outcome. |
| Asleep agent's tab | An `asleep` chip on the tab, and instead of the "Exited · Restart" bar a calm bar: "<name> is asleep for 2 h 10 m. The next message sent with wake on, or typing here, wakes it into the same conversation." (a message sent with wake off waits for its next turn instead; the chip's tooltip: "Asleep: a message sent with wake on, or typing here, wakes it") Once its prompt cache has likely expired the bar is tinted like the cold-cache bar and reads "…wakes it: it re-reads the whole conversation at full cost, since its prompt cache has likely expired.", with **Wake** and **Start fresh**. Its buttons never take focus, so typing goes on into the terminal: the daemon holds the keys, wakes the agent and types them once it is ready (Enter alone wakes it too). Focus changes and mouse clicks in the terminal don't wake it. If a wake fails (say its account profile is disabled), it stays asleep and the bar says so: "Waking <name> failed: <why>. It is still asleep: the next message sent with wake on, or typing here, tries again." Screen readers hear the bar once per sleep, again when its prompt cache expires while it sleeps (the wake then costs more), and when a wake fails. |
| New agent | The Channels heading's `⋯` (and its right-click), and the palette: the New agent dialog. |
| Message log | **Messages**, under the channel list. Collapsible (the expanded state is a per-viewer pref), newest first: `from → to`, time, the message's first line, origin and hop chips (non-human origins in amber), a `replied` chip, a `late reply` chip once the agent answered it later with `reply` (`late reply not delivered`, red, when a guard refused the delivery or the asker was gone), a `cold start` chip when it was typed into an agent whose cache had likely expired, for a quiet message (sent with wake=false) a `waits for a turn` chip (accent; "Waits for <name>'s next turn that can take it…"), then `shown` (green) once a turn's start showed it, or `expired` after 7 days unshown, each with a sentence as its tooltip (and as the entry's accessible description and its tooltip on keyboard focus, so keyboard users read it too), and for a refused message a red row with the reason. It follows the open channel's agent: opening an agent's channel filters it to messages to that agent (a `to <name> ×` chip shows all until another channel opens); a task channel shows all. "Older messages" pages `agent.messages`. Clicking an entry opens an overlay with the full message, its final message and where it went (returned to an ask, kept as a quiet note, or the reason it is only in the log), its later reply with how it reached the asker, and its route (a message that carried a late reply says "late reply to message N"). A quiet message's overlay adds its chip and a line under the title ("Waits for beta's next turn that can take it and arrives as context when that turn starts. Sending it didn't wake beta.", "Shown to beta at the start of a turn, 13:52.", or "Expired after 7 days without being shown to beta."), and its reply reads "A quiet note is shown during another turn and has no final message of its own." A message whose later reply went quietly to an asker says where the carrying message stands now, under the reply, from the daemon's `answer.quiet_state` (so it is right whichever page of the log holds the carrier, and for a plain session's, which has no entry here): "Waits for alpha's next turn that can take it (message 812); it arrives as context when that turn starts.", "Shown to alpha at the start of a turn, 14:05 (message 812).", "Expired after 7 days without being shown to alpha (message 812).", "Waits for session 5's next turn that can take it; …", or "Not delivered: the session ended before its next turn." |

Live updates come from `agent_upserted`, `agent_removed` and `agent_message` (the agent list and
the last 100 messages are loaded after each `hello`); states come from the agents' sessions.
Daemons without agents (`agent.list` is an unknown method) show a one-line note instead.
Schedules and their settings load after each `hello` too (`schedule.list`), then follow
`schedule_upserted`, `schedule_removed`, `schedule_run` and `schedule_settings`; a backend without
them (`schedule.list` is an unknown method) shows no schedule UI at all (no section, menu items,
palette commands or banner). The palette has New schedule…, Pause all schedules / Resume all
schedules (whichever applies) and Scheduling settings….

**Scheduling settings** (the Channels heading's `⋯`, palette): Pause all schedules (a switch; each schedule skips
its runs, recorded once, until resumed), quiet hours from / to (`HH:MM`, this computer's time zone,
named in the hint; they apply to schedules with quiet hours on, the default for Claude
subscription agents), and "Unattended messages per agent per day" (1–200, default 24: scheduled
and triggered messages, not the human's, over any 24 hours; past it the message is refused with
the reason), and, with a Phase 2 backend, **OpenRouter spend**: today's spend of the cap
(`$1.84 today of $5.00 · resets at 00:00 UTC (OpenRouter's day) · read 3 m ago`, red at the cap;
"Not read yet today"; the last failed reading's error and, with no reading in 15 minutes, that unattended OpenRouter work is refused until one succeeds, both in amber beside the last amount; "No OpenRouter key", with the refusal it means, when the backend has none),
the daily cap for all OpenRouter agents in dollars (always on), and one row per OpenRouter agent
with an estimate of what it spent today (`~$0.60 today (estimated)`) and its own optional cap ("no own cap"). With a Phase 3 backend, **Watched folders**: one folder per line that file triggers may watch (or folders inside them); empty, the default, means file triggers are off, and removing a folder stops the triggers inside it. Opening it asks the backend
again (it re-reads the key when its reading is over a minute old; the numbers update live). Save
sends only what changed (`schedule.settings.set`). The dialog scrolls in a short window.

**New / Edit schedule dialog** (the Channels heading's `⋯`, an agent's row menu, the palette, a schedule's Edit…):

- Layout: the Agent pill with the optional Name beside it, the prompt, When, then pills for If
  missed, Conversation and Notify me and check chips for "Save replies to a note" and "Skip quiet
  hours"; each pill's hover tip (and screen-reader description) says what its current choice
  does. **More options** holds Then…, the daily cap and the time zone, its closed line
  summarising them ("No follow-up · No daily cap · Europe/London").
- Agent (New only; Edit shows it as a fixed chip): Codex and OpenRouter agents first ("Best for
  scheduled work"), then Claude subscription agents that accept the Schedule origin, then the
  rest, greyed out and never selectable, with a hint (the pill's tip) to tick Schedule in Edit agent. The agent
  passed in (an agent's New schedule…) is preselected if it can take scheduled work, else the
  first Codex or OpenRouter agent; a Claude subscription agent is never preselected for you. A
  Claude subscription agent shows the amber unattended-use warning and one line: its recurring
  schedules stop after 7 days unless renewed, and quiet hours are on by default. With no agent
  that takes scheduled work, the field says so and offers **New agent…** (opens the New agent
  dialog on the Background worker template).
- Prompt (monospace), with a hint: `{date}`, `{last_run}` and `{last_reply}` are filled in each
  run. Name (optional; blank: the prompt's first line), beside the Agent pill.
- When: Every 15 minutes, Every 30 minutes, Every hour (at minute :MM), Every day at HH:MM,
  Weekdays at HH:MM (`MM HH * * 1-5`), Once a week on a day at HH:MM, Once at a date and time
  (`datetime-local`, named "in <zone>": a wall-clock time sent as `{kind:"once", local}` and
  read by the backend in the schedule's time zone; Edit shows a stored one-off in that zone),
  Custom (a cron line). Each change asks
  `schedule.preview` (debounced 250 ms; a newer answer always wins) and shows under it the
  reading, the next 3 runs (each `quiet hours: skipped` where it falls in them), "Stops after 7
  days unless you renew it" for a Claude subscription agent's recurring schedule, or the error
  (e.g. faster than every 15 minutes) in red. Edit maps a stored cron line back to its preset
  when it has one's shape, else Custom with the line as stored, and sends `when` only when a
  timing control changed what it describes (or a one-off's zone changed), so a `@daily` made
  with the CLI stays `@daily` and keeps Skip next when only the prompt is edited.
- Segmented choices are radio groups with one Tab stop: arrows, Home and End move and pick.
- If missed (Automatic · Run once when Muster is back · Skip; Automatic says what it does for
  this timing from the preview's `missed_default`), Conversation (Continue · Fresh each run:
  a new conversation each run, never while you're in a turn with it), Notify me (On failure ·
  Always · Never), "Save replies to a note" (an existing note's title from a list, or a new
  title, which makes that note), and "Skip quiet hours (23:00–07:00)" (follows the agent's
  default until changed).
- More options (open in Edit when a cap, another time zone or a Then… step is set; a bad cap or
  step shows its error under it while closed): Then… (below), at most N runs a day (each counted toward the
  day it was scheduled for, in the schedule's time zone; empty: no cap; Run now doesn't count) and the time zone (this browser's by default; 09:00 stays 09:00 across clock
  changes).
- Ctrl+Enter creates or saves; Esc closes. Create (`schedule.create`) shows the sidebar's list if it was
  hidden and toasts the next run; Save sends only changed fields (`schedule.update`). The
  backend's refusals (an agent that doesn't take scheduled work, a bad cron line) show in the
  dialog.

**Triggers and "Then…" in the dialog** (Phase 2 backends, whose settings carry the spend):

- **When** is a radio group: **At a time** (everything above) · **When something happens**. The
  second shows an event picker: *A note changes* (a note from a list, newest first; notes that share a title show their id and first line, and the trigger keeps the note by id; "after N minutes of
  quiet"), *A branch moves in a git repository* (its folder, `~/` works, and the branch, default
  master), *GitHub: a pull request is opened* (OWNER/NAME, a github.com URL works, "checked every
  N min", default 5), *GitHub: CI fails* (also an optional branch), *Its trigger URL is called*
  (a name, suggested from the schedule's name). Under it the preview reads it ("When the note
  “Ideas” changes (after 2 minutes of quiet)"); for a note whose triggers are off it adds, in
  amber, "Triggers are off for this note, so it won't fire yet. **Allow triggers on it**" (your
  click switches it on). A hint per kind says how it watches (the note rules and why it can't
  loop, git read every 15 seconds with no hooks, your own gh login, a URL on this computer only
  with a secret). If missed is hidden; the prompt hint adds `{event}` (and `{payload}` for a URL).
  With a Phase 3 backend the picker also has *Files appear or change in a folder*: the folder
  (suggested from your watched folders), "files named" a pattern (empty: any file; `*.pdf`),
  "after N min of quiet", and an **and subfolders (up to 3 levels down)** switch; the preview reads it ("When files
  named *.pdf appear or change in ~/inbox (after 2 minutes of quiet)") or says the folder isn't
  inside one you allow. With no watched folder yet, a note says file triggers are off until you
  choose folders, with **Scheduling settings…**, and Create stays off. That button opens the
  settings over the dialog, and their Save, Cancel (labelled **Back to the schedule**) and
  Escape all return to it with everything typed so far kept.
- In that mode the Agent list is of agents that accept triggered work (the Webhook origin), with
  the same grouping and hints ("tick Webhook (triggered) in Edit agent").
- **Then…** (under More options): "When it replies, ask [nobody · an agent]" with a
  prompt box when an agent is picked, and "When it fails (blocked, refused, no reply, an error)"
  as Nothing more · Notify me · Ask an agent (an agent and a prompt). The hint explains `{reply}`
  and `{outcome}` and that each step is one hop further (8 at most), or, for Notify me, that a
  failure always notifies then. Missing agents or prompts block Save with the reason. Deeper steps
  made with the API stay as they are while the step above them still asks an agent (a hint says how
  deep it goes). A step's Claude subscription agent shows in the preview too (quiet hours by
  default, "Stops after 7 days").
- More options: a trigger's daily cap shows "10 (a trigger's default)" when empty.

**New / Edit agent dialog** (New agent… in the Channels heading's `⋯`, the palette's "New agent…", a row's Edit…):

- Layout: New shows the template chips, then Name (large) beside the kind switch, then the
  persona; Edit shows the kind badge, name and home folder over Settings · Memory tabs. Then
  pills: Model, Effort, the Claude profile and Usage (Claude only), Working repository (and its
  checkout once a repository is chosen) and Permissions; then "Takes messages started by" as
  three check chips; then **More options** (Provider, Autostart, Sleep when idle, and for an existing
  Claude agent Can start itself fresh), whose closed
  line summarises them.
- New only: a template picker (Blank, Orchestrator, Researcher, Reviewer, PR reviewer, Background worker, from
  `agent.templates`) with the chosen template's one-line description under it (every template's
  as its hover tip); picking one fills every field (a name you typed is kept). Name and kind
  (Claude · Codex · Antigravity). Antigravity uses its own login and offers its Gemini models, Claude Opus 5.5, Claude Sonnet 5.5 and GPT-OSS 120B, each with the effort levels agy accepts for it (none for an Orchestrator or for Default).
- **Provider** (shown when the backend supports it; under More options): Subscription · OpenRouter. Subscription is
  the CLI's own login, as before. Without `OPENROUTER_API_KEY` on the backend, OpenRouter is
  disabled and a hint under it says how to set it (`env OPENROUTER_API_KEY=… muster reload` from a
  shell that has the key; the key is read only when the backend starts; see docs/PROTOCOL.md
  "OpenRouter"). An agent already on OpenRouter keeps the choice and the hint says it won't start.
  With OpenRouter chosen, an amber note (outside More options, as is the won't-start hint for
  an agent on OpenRouter without the key) says it bills per token to the OpenRouter key, not the
  subscription, and that Claude Code is built for Anthropic's models (Codex: OpenAI's work
  best). Switching provider keeps the model only when the other list has it.
- Model on OpenRouter replaces the Model dropdown: a search box over OpenRouter's models
  (`openrouter.models`: tool use only), then a list grouped by vendor with the CLI's own vendor
  first (Anthropic for Claude, OpenAI for Codex), each row the model's name, id, price per million
  tokens in / out and context size; Default first for Claude (Claude Code's choice through
  OpenRouter's latest Anthropic aliases), Custom… last (any id). Every word typed must match the
  id or the name; ↓ goes from the search box into the list, ↑/↓/Home/End move in it, Enter in the
  box picks the first match. The list is one Tab stop (the chosen model): the dialog's focus trap
  skips elements with `tabindex="-1"`, so Tab never walks the rows. Under it: how many models and where from, or, with no list, why it
  couldn't load and that Custom… still works. A Codex agent on OpenRouter has no Default: Create
  stays off until a model is chosen.
- **Moving to another account** (Edit, Claude): the profile pill is active. Picking another
  profile opens a panel under the pills: "Moving to Work starts a new conversation. Its memory/
  notes come along. The current conversation stays on Personal."; **At its next start** (default)
  · **Now** ("Restarts it only if it is idle. If it is busy, it moves at its next start.");
  **Wake it first to save notes**, off by default ("Off: nothing is sent to it. Its memory/ notes
  come along, and HANDOFF.md gives it its recent Muster messages."; ticked, it says Muster first
  asks it to write what it needs into memory/, a turn on its current account, then with Now that
  it restarts on the new account once it replies or after 10 minutes if idle, and without Now
  that it still moves at its next start), disabled with the reason when the agent
  isn't running, is busy, or its account is at its limit; and an optional reason for its handoff
  note. With a
  move, a changed working repository needs no keep-or-reset choice. Saving shows what happens
  in a toast (moved now, busy, asked to save notes, or at its next start). The Usage pill and
  its table work here too. A move that waits for the agent's next start gets its own panel in
  Edit agent: "Moves to Work at its next start", "Until then it keeps running on Personal.
  Restarting starts a new conversation on Work; its memory/ notes come along." and a **Restart
  now** button (disabled, with "It is busy. Restart now works once it is idle.", while it is
  busy, "It has messages waiting to be typed…" while prompts wait; for an agent that isn't running
  only "It isn't running: it starts on Work."; Restart now sends the move it showed, so one
  replaced from elsewhere meanwhile is refused). The picker follows the agent's account until
  you change it, so a move made from the CLI while the dialog is open isn't undone by Save. A
  restart of a busy agent's tab with a move waiting says it moves there (a new conversation). The
  agent's card in the sidebar shows the same "Moves to Work at its next start" line in amber
  under its state. A Claude agent's tab menu has Switch account… as well.
- Model and Effort pills for the agent's kind (`agent.models`): Default (the CLI's
  choice; the pill reads "Default"), the CLI's models (Claude's aliases such as `opus`; Codex's model ids;
  Antigravity's base names such as `claude-opus-5-5`, the Claude and GPT ones marked with their own
  quota) or levels, and
  Custom…, which shows a text field under the pills for any other value. A saved value the list doesn't have
  shows as Custom with its text, and Custom stays chosen (also with its field cleared) until
  another entry is picked. Effort lists the chosen model's levels where they differ from the
  CLI's (an Antigravity agent shows Effort only once a listed model with levels is picked); changing the model puts a listed level it doesn't offer back to Default (a custom one
  stays). Switching kind puts a model or level the new kind doesn't list back to Default.
  Edit of a Claude or Antigravity agent shows a **Runs on** choice (Claude | Antigravity) above the
  persona. Picking the other kind opens a "Switch to …" panel: its next start is a new conversation
  in that CLI; memory/, tab, schedules, reminders and waiting messages stay (and the lead flag); the
  persona is written to the new kind's file and the old one is kept beside it; switching to
  Antigravity clears the Claude-only settings. "At its next start" (default) or "Now" (restarts it
  only if idle). The Permissions pill shows the mapped mode. **Auto** maps to **Auto** in both directions.
  Claude's **Your default** also maps to Antigravity's **Auto** (docs/PROTOCOL.md "Switching an agent's kind").
  Claude-only options hide. Saving sends `kind` (and `now`); the toast says what happened.
  Only the owner's click (or terminal) switches. Then persona (monospace textarea, written to `CLAUDE.md` / `AGENTS.md`), accepted origins (Human, Schedule, Webhook (triggered) checkboxes,
  at least one), the Permissions pill opening only the control for the agent's kind, and an
  Autostart toggle (under More options).
- When an edit would replace a hand-edited persona file, the dialog shows the file name, changed-line
  count and a diff. Repeat the edit in the CLI with `--overwrite-hand-edits` to keep a
  `<file>.before-edit-<ms>` backup. Add `--persona-file PATH` to use that text as the new persona.
  Turning off lead or self-handoff alone saves the right change and preserves the hand-edited file.
- Ticking Schedule or Webhook on a Claude agent shows, in amber: "Anthropic's consumer terms are
  unclear about unattended use; scheduled work is safer on a Codex agent."
- Edit shows the kind badge, name and home folder, and a second tab, **Memory**: the files in
  the agent's `memory/` on the left, under an **Add files…** button and above a field to create
  a note by name, and a plain-text editor on the right with Delete and Save (Ctrl+S). Switching
  files or closing with unsaved changes asks first (closing: a second Esc discards).
  - Empty `memory/`: the right side explains it (the agent's notebook; its `CLAUDE.md` /
    `AGENTS.md` tells it to read these files when a conversation starts and to keep its notes
    there) and offers **Add files…** and **New note** (focuses the name field).
  - **Add files…** opens the browser's file picker (`<input type=file multiple>`; the native
    window shows the system's); dropping files anywhere on the tab does the same (a dashed
    outline while dragging). Each file goes through `agent.memory.add`: text files only (UTF-8,
    no NUL characters), at most 256 KB, a plain visible name (no folders, nothing starting with
    `.`); others are skipped with the reason. Nothing is replaced: a name that is taken gets a
    number (`notes.md` → `notes-2.md`). A note above the editor lists what was added (and
    renamed) and skipped, and says that the agent reads memory/ when a new conversation starts,
    so a running or resumed conversation needs to be asked to read memory/. Files picked or
    dropped while a batch is still being added join it (the outline says so), never dropped.
    The first added file opens, unless the open file has unsaved edits or the human edits or
    opens something before its text arrives.
  - **Delete** asks in a bar under the file's name (an `alertdialog` its buttons are described
    by; Cancel focused; Cancel or Esc answers no and puts focus back on Delete) and removes the
    file (`agent.memory.delete`; focus then goes to Add files…); a note never saved is just
    discarded. A delete that finishes after another file was opened or edited leaves that work
    alone. The question is in the tab, not the app's confirm dialog, which would replace the
    Edit dialog and lose its unsaved Settings.
  - Files are named exactly as listed (an agent's `notes.md ` is not `notes.md`); a new note's
    name can't have invisible characters or spaces around a folder name.
- **Sleep when idle** (off by default; under Autostart, in More options): after N minutes idle (5 to 10080, 60
  suggested) its process stops; its tab, scrollback and conversation stay, and a message sent with wake
  on, a schedule run, a panel click or typing into its tab wakes it (a message sent with wake off
  waits for it). The hint says a wake re-reads the
  whole conversation, at full cost once the prompt cache has expired, so sleeping after about the
  cache's lifetime costs nothing extra.
- **Can start itself fresh** (Edit only, Claude agents, off by default; under Sleep when idle, in More
  options): lets the agent clear its own conversation from a handoff file it wrote (MCP
  `start_fresh`, docs/MCP.md "Self handoff"). The hint says how it works, that it happens at most
  once every 30 minutes, and that only the owner can turn it on; the closed More options line says
  "Can start itself fresh" when on. Saving it from the window is the owner's click; the backend
  refuses to turn it on from anywhere an agent could reach.
- **Load message tools up front** (Edit only, Claude agents, off by default; after Can start
  itself fresh): its sessions get Muster's seven message tools in the prompt from the start
  instead of through Claude Code's tool search (`tools_up_front`, docs/MCP.md "Message tools up
  front"). The hint leads with the effect, then the cost and when it applies: "Puts Muster's
  message tools (ask_agent, tell_agent, reply and four more) in its prompt from the start, so it
  doesn't look each one up first. About 2,200 more tokens on every request, mostly cached.
  Applies from its next start." The closed More options line says "Message tools up front" when
  on. Only the owner's click turns it on (as for Can start itself fresh).
- **Lead agent** (Edit only, Claude and Antigravity agents, off by default; after Load message tools up front):
  in a turn a reminder or a schedule started, what it sends and the sessions it starts go as
  origin `lead`, which agents take like the owner's (`lead`, docs/MCP.md "Lead agents").
  The hint leads with that (starting builders, messaging other agents), then that each
  message still counts one step and a chain stops after 8, that a trigger's work keeps the usual
  rules and nothing scheduled work reaches can set reminders or schedules, and that only the owner
  turns it on. The closed More options line says "Lead agent" when on, and
  the agent's row in the list shows a "lead" tag. Only the owner's click turns it on (as for Can
  start itself fresh); it applies at once.
- **May start sessions in** (Edit only; after Sleep when idle): one chip per workspace other
  than the one the agent's tab is in, sorted by name, none ticked by default; the workspace's
  folder shows on hover. A tick lets the agent start sessions in that repository through MCP
  `spawn_session` (`spawn_workspaces`, docs/MCP.md "Starting sessions in another workspace").
  The hint: "Lets it start sessions in the ticked workspaces, so their CLAUDE.md, AGENTS.md and
  hooks apply. A new tab there gets its own branch in a Git workspace. They get this agent's
  permissions. It can follow and message the sessions it starts there, not your own. Only you can
  turn this on, here." The closed More options line says "May start in <name>" (or "in N
  workspaces"). Only the owner's click adds a workspace; the CLI and anything a session runs can
  only remove one. Save sends only the ticks changed in this dialog, applied to the list as it is
  then, so a workspace taken away from another window meanwhile stays off; a removed workspace
  drops off the list on the next save.
- Edit saves only changed fields (`agent.update`); provider, model, effort and permissions apply
  from the agent's next start, which the toast says when it runs. Edit's title shows the
  OpenRouter badge for an agent on it.
- Ctrl+Enter creates or saves. Creating shows the sidebar's list if it was hidden.

## Naming (no names up front)

New tasks (tabs) are created **without a name**. The daemon names the task (`auto_named: true`)
and keeps the name updated until the human renames it:
1. an agent's terminal title (Claude Code and Codex set a task summary via OSC 0/2), cleaned
   of spinner glyphs and ignored when it's just the program name or a path;
2. else the first prompt sent to the tab (first few words);
3. else a shell session's title (e.g. the running command);
4. else the folder name (shown muted).
Renaming (double-click, menu, `muster rename`) sets `auto_named: false` for good.

## Worktrees

Off by default. **Ctrl+Shift+N** creates a separate worktree channel: same
project and agent as the focused tab, no dialog. **Alt+Shift+N** opens New channel, where worktree is a toggle. The
worktree folder is keyed by the channel's id, so it never moves. The branch starts as
`muster/<id>`. The daemon renames it once, to `muster/<slug of the first real name>`, and again
on each explicit rename, as long as muster created the branch and it has no upstream.

## Windows

- `muster` (no arguments) opens a new window every time. It **claims** the lowest-numbered
  window that has tabs or saved channels but no client connected (so reopening after closing restores your
  tabs), else a new empty window. `muster open [path] [--window N]` opens a window on a folder
  (a new tab there) or reclaims window N.
- The window keeps its number in `sessionStorage`, so a reload reclaims the same window.
- `document.title` = `muster · <window name>` with a `(N) ` prefix when N sessions in this window
  need you. The native window mirrors the document title, and the WM helpers find windows by
  this title.
- Closing a window leaves its tabs (sessions) and layout attached to it. A released window with
  no sessions or non-archived channels is deleted by the daemon.
- Sessions created outside a window (CLI `muster new`, MCP `spawn_session`) go to the spawning
  session's window, else the task's window, else the most recently focused window, and join
  that channel's focused group in the destination window.

## Keyboard map

App shortcuts use Alt and Ctrl+Shift, intercepted in the capture phase before xterm. Keys
agents and shells rely on (Alt+M, Alt+B, Alt+F) are not app shortcuts. In text fields, plain
Alt+letters and Alt+arrows are left alone. The setting **Terminal gets Alt keys** sends every
Alt shortcut except Alt+Shift+… to a focused terminal. Ctrl+Shift+T/N are browser-reserved in
Chromium `--app` mode, so there Alt+T and Alt+Shift+N are the reliable fallbacks.
Enable **Terminal gets Alt keys** to use Antigravity’s Alt+J shortcut in its focused terminal.

| Keys | Action |
|---|---|
| Ctrl+Space or Ctrl+Shift+K (Ctrl+K outside terminals) | Jump (Ctrl+Space again closes it) |
| Ctrl+Shift+P | Command palette |
| Alt+T or Ctrl+Shift+T | New tab in the selected channel (last agent kind) |
| Ctrl+Shift+N | New worktree channel |
| Alt+Shift+N | New channel… dialog |
| Alt+G | Hide or show the entire sidebar |
| Alt+N | New terminal in the focused tab's task, as a tab in the focused group (picker menu 1 Claude, 2 Codex, 3 Shell, 4 Antigravity) |
| Alt+1…9 | Go to tab N of the focused group (hold Alt to see numbers) |
| Ctrl+Tab / Ctrl+Shift+Tab, Alt+] / Alt+[ | Next / previous tab in the focused group |
| Alt+Shift+[ / Alt+Shift+] | Move the tab left / right within its group |
| Ctrl+Alt+←↑→↓ | Move the tab to the neighbouring group in that direction (splitting at the window edge) |
| Alt+J | Jump to the next session that needs you (all windows; pulls its tab here, or raises its window with "Jump focuses the other window"), then to the Questions tab while questions are open. Order: most urgent state, then longest waiting; repeated presses cycle |
| Alt+D / Alt+Shift+D | Split the focused group right / down with a new shell in the focused tab's task (picker via menu) |
| Alt+W | Close the focused tab (inline confirm if working; a named agent's tab is hidden, its agent keeps running); an emptied group closes |
| Alt+←↑→↓ | Focus the group in that direction |
| Alt+Shift+←↑→↓ | Resize the focused group |
| Alt+Z | Zoom the focused group |
| Alt+Shift+Z | Fullscreen: the focused tab fills the window (again, or Esc outside terminals and text fields, goes back) |
| Alt+Shift+G | Collapse / expand the channel list, showing the sidebar if hidden (per window) |
| F2 (in a focused strip) | Rename what the tab shows (as double-click) |
| Alt+A / Alt+Shift+A | Approve / deny focused session's prompt |
| Ctrl+Shift+F | Find in terminal |
| Ctrl+Z / Ctrl+Shift+Z or Ctrl+Y (in a note) | Undo / redo the human's own edits in the note (see "Notes") |
| Ctrl+Shift+C / Ctrl+Shift+V | Copy / paste in terminal |
| Ctrl+= / Ctrl+- / Ctrl+0 | Terminal font size |
| Alt+/ or F1 | Shortcuts sheet |
| Ctrl+Shift+R | Reload the window (plain Ctrl+R goes to the terminal) |

## Behavior details
- Reconnect: an unobtrusive "Reconnecting…" pill with exponential backoff to 5s. On reconnect,
  call `hello`, re-claim the same window and re-attach every visible terminal. Terminals refuse
  input while disconnected, under a veil.
- Other windows' changes arrive as events. A tab moved away disappears (its terminals are
  detached with `session.detach` but stay cached for 5 minutes in case it comes back; showing
  it again re-attaches and the replay resets it), and a tab moved here appears.
- Only attach sessions shown in this window (a terminal attaches when its pane is first shown).
  Detach terminals of tabs that left.
- Every hello (first connect and reconnects) re-claims the window, then re-attaches. Each claim
  carries this page load's own random id (`page`), so a reconnect gets the window back even while
  its old connection lingers. If `window_removed` names this client's window, or a
  `window_upserted` for it says nobody holds it (`open: false`), it claims the same id again
  (created if missing). A claim answered with another window than the one asked for (another page
  shows it, as an old window that reconnects after `muster stop` and `muster`) switches to that
  window with a toast: "Window 1 is open in another Muster window, so this one shows Window 2
  now."
- Daemons without windows (hello has no `windows`): every session is a tab of this window, in
  task `sort_order`; the layout is kept in memory only; window UI (window chip, Move to window,
  Jump focuses the other window, Rename window) is hidden; new tabs send the folder name as
  `name`, since such daemons require one. A failed `window.claim` degrades the same way.
- Daemons with windows but before v2 (sessions without `window_id`): a session is a tab of its
  task's window. Without `session.set_window` ("unknown method"), moving a tab to another window
  or pulling it here falls back to `channel.move`, which works only for a task's lone session
  (else an error toast). Without `window.set_layout` the layout isn't saved (a reload rebuilds
  one group per channel). Durable empty channels require the matching protocol 2 backend.
- Desktop notifications (daemon, `notify.rs`) are unchanged.
- Per-viewer prefs in `localStorage` (try/catch): font size, theme, last agent kind, recent
  folders, Jump recency, status line on/off, the Codex model for new tabs, "Terminal gets Alt keys", "Jump focuses the other
  window", the sidebar's message log expanded or not, the failed runs hidden from Needs you, the active tab per window, and the
  dismissed updates. The system title bar is shared by every window and kept by the backend.
- `window.focused` is called on window focus and right after a claim when the page has focus.
- Performance: batch output per animation frame per terminal. Never re-render the Preact tree on
  output bytes.

### Named agent working repositories

New/Edit agent offers **Working repository**: an existing Git workspace, or the
agent home for a general-purpose agent. Selecting a repository defaults to a
**Dedicated worktree**; **Repository's main checkout** explicitly shares that
checkout's branch and uncommitted files. The agent gets its own channel in the
selected workspace, so normal workspace communication rules apply to its session.
The dedicated worktree is reused on subsequent starts. Changing location leaves
old channels and worktrees intact, including unfinished changes.

The agent home, persona and `memory/` remain independent of its working directory.
Repo launches receive the home persona in addition to project instructions and
access to the home memory directory; a read-only Codex profile stays read-only.
Changing location requires choosing **Keep the existing conversation** or **Start
a new conversation**. Saving affects the next start only: a currently running
agent continues in its existing directory. Restarting that agent applies the new
location, without restarting other sessions. The dialog displays its current
working directory; resetting a conversation never deletes memory.

## Add-on tabs

Pin a local app such as a test dashboard in the desktop window. Open **Add-on tabs…** from the
command palette or window settings menu, enter a name and loopback address, choose an icon and tick
the named agents it may message. **Save** reloads the window; terminal sessions keep running.

Each add-on remembers its place in each channel. Its tab menu's **Hide** removes it from this window;
**Show Counter** in the palette restores the demo. Moving or hiding it keeps its page running.
Its badge is separate from “needs you”. The phone page is unchanged.

An add-on can post a title and badge, open a bounded number of HTTPS links, and send short messages
to its ticked agents. It cannot read sessions, notes, questions or credentials through the bridge.
Registration and changes require the window, like answering Questions. See [Add-on tabs](ADDONS.md)
for the message protocol, origin checks, limits and Counter demo.

## Screenshots

The desktop window draws with WebKitGTK, so pictures of the desktop UI for pull requests, these
docs and design reviews are taken in WebKitGTK against the mock: `deno task shot:desktop
<steps.json> <dir>` (`web/dev/webkit_shot.sh`; steps format in `web/dev/webkit_shot.py`, example
`web/dev/webkit_shots/palette.json`). Headless Chromium stays for the behaviour checks in
`web/dev/`, and for the phone page, which runs in a phone's browser. The rules are in AGENTS.md,
"Screenshots of the UI".
