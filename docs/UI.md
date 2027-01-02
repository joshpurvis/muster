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
  falling back to its launch directory; with a panel, note or card open over it, the nearest terminal
  in that group's strip counts (left first). An empty channel uses its own folder. Changing directory
  does not automatically change channel membership. Closing the last terminal leaves the channel
  available to launch again.
- **Group**: one tile in a channel's split tree, with its own tab strip and one visible tab.
- **Tab**: a terminal session, panel, card or note. Each belongs to a window and channel. The same
  channel can have tabs in several windows, with an independent layout in each.
  The Needs you rail belongs to the window.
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
double-click puts it back to 240), or focus the edge and use Left/Right/Home/End. At 300px
the rows add tab counts and, where applicable, elapsed time, the agent's `cold` flag and schedule count.

**Organize channels.** Use the folder icon beside Channels or **New folder…** in the menu.
Drag a channel above or below another channel, onto a folder to put it last, or onto **Unfiled**
to take it back out. Escape cancels a drag. The channel menu also offers **Move up**, **Move down**
and **Move to folder**. If another window has just removed that folder, the channel stays where it is and
a message says so. Use a folder's menu to rename, reorder or remove it. Removing it leaves
its channels under Unfiled. Folders are one level deep and shared by every window, including which
ones are closed, like the channel order; a change shows in the other windows at once. A window
leaves out a folder whose channels are all in other windows (**Move to folder** still lists it), and
one without channels shows only folders made in it. Filing a channel leaves its working directory,
worktree and tabs alone.

Click a folder to expand or collapse it, or focus it and use Right or Left. A closed folder
shows activity or requests for attention in its channels. Jumping to another channel opens its folder.
With no folders, the sidebar keeps the original flat list.

**Read activity.** The dot and text summarize all sessions in the channel, even if the channel
has a named agent. Approvals, questions, errors and stuck sessions take priority over work in
progress. Counts such as **2 need you** or **2 working** refer to sessions. **Idle** stays grey
regardless of prompt caching. If every session has ended, a named agent's row says **Asleep** or
**Stopped** as appropriate. Hover for details about individual sessions. Unread names stay bold.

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
New channel in this project, Move up/down (within the folder or Unfiled) and Archive channel. Archiving confirms that sessions stop and panels are removed;
notes, files and worktrees remain. Empty channels show terminal and note launch controls.

A tab's “Move to channel” menu and dragging onto a channel row perform the same operation.
Moving a terminal also moves its owned panels; moving a panel moves its owner and sibling
panels. Notes move independently. Named agents keep their own channel. A moved terminal keeps
its running process and cwd; restarting applies the destination channel's permissions.

## Visual language

Unchanged from v0. Dark by default with a light theme (`prefers-color-scheme` plus a manual
toggle). All colors are CSS custom properties on `:root`. State colors: starting gray
(pulsing), working `#4ea1ff`, needs_approval / asking_question `#f0a020`, error `#f85149`,
stuck `#e0823d`, exited `#6a6a76` (hollow dot). Outside the Channels list, idle follows the agent's prompt cache
(`web/src/cache.ts` `cacheDot`, on tabs, the switcher and agent cards): green
`#3fb950` while warm (the next message is cheap; also an agent that never goes cold or has had no
turn yet, and every idle agent with the cache warning off), faded green `#55935e` (`#4a8656`
light) in its last 5 minutes, grey `#72727e` (`#7f7f8b` light) once cold or when its launch
switched prompt caching off (`cache_ttl_min` null). Idle shells have no cache and are grey. Tooltips and tab
accessible names add "cache warm", "cache going cold soon", "cache cold" or "prompt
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
  `⊟` (acting on the focused group), a chip naming the window (only with 2+ windows; its menu
  switches windows, see "Windows"), Jump `🔍 Ctrl Space`, and `⋯` (Switch window ▸ with 2+ windows,
  Rename window…, Theme ▸, Status line, Codex model…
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
from their terminal; the strip above the frame names which ("Panel · Chart"). **A channel with one group
keeps one group**: a new panel opens there as the selected tab, over the terminal, and never splits it. Drag
its tab to an edge to see both side by side. With two or more groups, a new panel joins the group to the
opener's right, or creates that split. Notes, cards and Discuss keep a single group too. Its tab has a panel icon, title and close button;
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
Saved layouts still use numbers: positive session IDs, panel tab IDs `-(panel_id + 1)`, note tab IDs `-(2^40 + note_id)`, and card ids `-(kind × 2^50 + id)` with kind 1 for actions, 2 for questions and 3 for PRs.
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
  by its text (two letters or more: the daemon searches, `note.search`, and the matching line is shown). An agent's `note_open` places
  the note as a panel opens: a tab of the channel's only group, else the group to the agent's right, or a
  new split there.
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

### Blocked log

What guards, card-writer and Muster's own limits stopped, newest first (`components/BlockedLog.tsx`,
`blocked_model.ts`; what is kept and what settles it is in docs/MCP.md, "Blocked work"). The shield in
the header of the **Needs you** rail opens it, and so does **Blocked log** in the command palette, also
when the rail is hidden. The shield has a red count while something is open, in every project. Without
one it is a plain icon.

- The log opens on what is still open. Choose **Guard**, **Card bounced** or **MCP** to see one kind, and
  **All** beside **Open** to add what was resolved or dismissed. It lists the newest 500 that match, by when
  they were stopped.
- Each row has its kind, who was stopped (the agent, else the session, else the folder a guard's log
  named), the tool and what it was for (`Q7`, `P4 · acme/demo#12`, an agent), the time (the full date in
  the tooltip) and the whole reason. **×4** means that the row stands for four equal refusals. A row that is
  over says **Dismissed**, **Got through**, or for a returned card **Resolved**: it was posted again, another
  card of its kind got through, its pull request was merged, or its poster withdrew it.
- **Dismiss** puts a row aside at once, and **Dismiss all** the open rows on screen, so only the chosen
  kind. If Muster refuses, they come back with the reason. The card about blocked work in the rail
  drops the same items and leaves with its last one. Dismissed rows stay under **All**.
- The count and an open log follow every change without a reload. The log says that it is empty only once
  the backend has confirmed it. Tab reaches the list itself, so the arrow keys, Page Down and End scroll it
  also when no row has a button. Esc closes the log and returns focus to the shield. The phone UI has none.

### Needs you

Each window has one **Needs you** rail for pull requests, questions and actions from every
project. **Alt+I** and **needs you** on the status line hide or show it. Use the arrows in
the header to move it between the right edge and the space beside Channels. The command
palette offers both controls. Drag the inside edge, or focus it and use the arrow keys,
to resize between 260 and 440 pixels. Double-click the edge to return to 310 pixels.
Each window remembers its side, visibility and width.

The badge counts active items across all projects, including failed deliveries that still
need attention. A pull request set to merge when its checks complete isn't counted: it has a row
under **Merging when checks complete** at the end of the list, with how far its checks are,
**Cancel** and **Open**. If that stops, the card is back in the list and counted again. Choose a type and a project to narrow the list. **Deadline first** shows
the earliest deadlines first, followed by undated cards in order of longest wait. You can
also sort by age in either direction or group by project. Action cards that hold up production
(`blocking_prod`, docs/MCP.md) come before all of these, under **Blocking production**, longest
wait first. They have a red **Blocking prod** badge. The type, project and snoozed filters still
apply to them.

An answered question that is blocked links what it waits for under **Waiting for**: a question
(`Q12`), an action card (`A5`) or both. Click one to open its card.

- **Start** opens a detail tab in the posting channel if it’s in this window. Otherwise
  Muster tries the project, repository or folder name, then the current channel. A channel with
  one group stays that way: the card opens as a tab there; drag the tab to an edge to see it beside
  the terminal. In a split, the card opens in the last group.
  An outlined card with **Open** already has a tab. Closing the tab leaves the work pending.
- **Discuss** starts a fresh agent tab with the card's context and an instruction
  to wait for your question: in another group than the card's, or as a tab of the only group. It uses your last agent choice, defaulting to Codex when the
  last choice was a shell. It leaves existing conversations alone.
- **Snooze** offers one or three hours, tomorrow at 09:00, next Monday at 09:00 or a duration
  such as `30m`, `2 hours` or `1w`. Use the **snoozed** filter to see wake times or **Wake now**.
  At the chosen time the card rejoins the active count automatically.
- **Reject** closes the card. Pick a reason or write one if useful. The poster receives the
  decision. Rejecting a PR card leaves the pull request on GitHub unchanged.

What you typed on a card and haven't sent stays with it while you drag its tab to another group or
look at another tab or channel: an answer, the words for **Ask for changes**, a reason for **Reject**.
Sending clears it. **Back**, **Cancel**, Esc and closing the card's tab drop the words for **Ask for
changes** and the reason; an answer stays until you send it. Reloading the window drops all three.

A card can include a comparison, screenshots, video, ready-to-copy text and technical details.
In a comparison table, a cell's number stands on its own line above its words. A worked example
comes after the rows, under a band that names the case (**Example · …**).
Click a picture to zoom. Video uses the desktop’s native controls and installed codecs.
**Copy** shows **Copied** on success. Text can also be selected directly. A sandboxed panel
can ask the host to copy plain text using `mk.copy(text)` from a click in its focused frame.

Action cards can have a numbered checklist, **Your steps**. The pages a step opens and the text
it pastes sit right under it: a button for each page and a **Copy** button for each value.
Longer text follows under **Ready to copy**, then the links for the whole card. **Details** is
folded and holds background only. Opening a link or copying text leaves the step unticked and
the card pending. Use **Mark as done** or the poster’s completion button to report the outcome.

With [card-writer](MCP.md#optional-card-writing) on, an agent’s action card appears once it is
reworded, like its questions and PRs. **Details** then has the **Asker's own words**. If the agent changes
the words of a card you have open, the card leaves the list and its tab says that card-writer is
rewording it, until the new version arrives.

### Questions

Pick one or several options as appropriate, or type an answer. **Suggested** marks the
asker’s recommendation. In a comparison the chosen columns are highlighted. Check the text
that will be sent, then use **Send answer** or Ctrl+Enter in the answer box. **Undo** in the
toast takes the answer back during the eight-second hold. The card also shows delivery and
whether you can still take it back. An undelivered answer stays visible until resolved or
dismissed. See [question delivery](MCP.md#questions-for-the-human).

### PRs to merge

The headline is the plain title the agent gave the card, else the pull request's title on GitHub.
When they differ, **Details** has the **GitHub title**.

Opening a PR card reads GitHub again. The dock checks that the request is open and ready
for review, the latest commit matches the posted one, it merges cleanly into its base and
checks have finished without failure. A stale commit needs a new post. **Details** includes
the commit, tests, risks when supplied, how to undo the change and a manual refresh.

**Merge pull request** starts a five-second countdown. **Cancel** stops it. Switching tabs
leaves it running. Muster checks the exact post, commit and base again before merging, makes
a merge commit and keeps the branch.

While a check is still running the button reads **Merge when checks complete**. Click it once you
have reviewed the card, and move on: Muster watches GitHub and merges that exact commit into that
base once every check has passed, also with the window closed or after Muster restarts. It is
Muster's own, so it works in any repository, also where GitHub's auto-merge is off.
**Cancel auto-merge** takes the button's place. Esc on the card and **Cancel** in Needs you do the
same. Nothing merges in the first five seconds, so a click by mistake can be taken back.
When every check has passed, Muster looks once more after 30 seconds and only then merges: GitHub may
list a job that needs another one only after that one has passed. If one more check shows up, also in
the last look right before the merge, Muster waits for it and starts over. A check that GitHub no
longer lists has not passed: the card names it, and Muster stops if it is still missing at the next
look. **Check again** is your own look: if every check has passed, it merges at once. It needs a
connected window, and counts only for the auto-merge the card showed when you clicked.
Like Merge, the button ignores Enter and Space (Ctrl+Enter works), and clicks that land right after
the card changed. Snooze, Discuss, Reject and Ask for changes come back once it is cancelled.

Muster stops instead of merging when a check fails, new commits arrive, the pull request conflicts,
becomes a draft, is closed or changes base, GitHub's own auto-merge is turned on, or 24 hours have
passed since your click, even if the checks have passed by then (the computer was asleep, say). The
card then says when and why, and a toast says it in the window you are in, with **Show**. If GitHub
can't be reached, Muster keeps trying. A merge that goes through shows **Merged … after checks passed**. If GitHub was asked to merge but didn't confirm it, a toast
says so, and another one follows once Muster finds it merged.

If the connection drops before Muster answers your click on **Merge when checks complete** or its
Cancel, the card says the outcome is unknown. Once the window is connected again, a toast says
whether Muster got the click.

**Ask for changes** sends your words to the poster.
See [merge checks and results](PROTOCOL.md#pull-requests-to-merge).

### Links

When you open an external link, the native Linux window passes a fresh desktop activation token
so the browser or application can come forward if your desktop allows it (`misc:focus_on_activate` on Hyprland).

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
- **In a terminal**, click a link to open it. Ctrl-click and ⌘-click also work. Muster takes
  the first press and release before the program can receive mouse reports. The second click
  in a double-click goes to the terminal for word selection. Shift-drag still selects text
  and middle-click still pastes. Hover to see the destination. Right-click for Open and Copy
  at the top of the terminal menu.
- **Web and app links** work in OSC 8 hyperlinks from Antigravity, Codex and Claude Code.
  Written-out HTTP(S) and Muster addresses also work across soft wraps. Muster addresses stay
  inside Muster. Web links go to the browser. Editor links must name an absolute local path
  using `vscode://file/`, `vscode-insiders://file/`, `cursor://file/`, `windsurf://file/` or
  `zed://file/`, optionally with a line and column. For example, `vscode://file/tmp/main.rs:8:2`
  goes unchanged to VS Code. Extension actions and remote editor commands are blocked.
  A `mailto:` link can name one simple address without headers.
  Only open external links you trust. New Codex sessions run with `features.tui_workspace=false`
  so Codex's workspace panel doesn't take over link clicks.
- **Files and folders** open in the desktop's default application. A local `file://` hyperlink
  can include escaped spaces, a query and a line range. A missing target shows a message.
  Plain paths like `/tmp/report.txt`, `~/src/` and `web/src/links.ts:42:7` become links only
  after Muster verifies them on hover. Until then the terminal receives clicks as usual.
  Relative paths use the tab's live directory, then its
  starting directory, the channel folder and its repository root. Hover shows the full path
  with any `:line`, `:line:column` or `#L10-L20` suffix. Open and Copy full path use the
  filesystem path alone. Muster refuses to open executable files, launchers, installer images
  and application bundles directly. You can still right-click and choose Copy full path.
- **In a note**, Muster and web addresses open on Ctrl+click or Ctrl+Enter ("Notes", "Links").
- **Gone**: a link to a deleted note, a closed panel or tab, or an agent that doesn't exist (or
  has never started) shows a short message saying so.
- **Muster links** only show their target over the card or in a tab. They never send a prompt,
  approve an action, start or stop a session or agent, or change a note's text.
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
  selected in its own channel and group. An agent's `note_open` and `panel_open` open as
  "Agent panel tabs" says.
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
- A card's tab moves among its channel's groups only, not to other channels or windows.
- Esc, window blur or pointercancel abort. Drops that change nothing show no overlay. Neither selects
  the dragged tab.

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
- **×** dismisses the bar for this idle period only (per viewer, in every window
  and browser): once a later turn ends and goes cold too, it comes back.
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
keeps its memory/ notes and reads them first; the switch's description) and four short lines on
when: named Claude agents at rest and Antigravity agents asleep, 100k tokens once their cache has
expired or 200k after 15 minutes idle; a running Antigravity agent may have a task Muster can't see,
so Sleep when idle (Edit agent) is what includes it, and one that works in a repository is always left
alone (docs/PROTOCOL.md says why); left alone while they work, have messages
waiting or you are typing, and for a day after you prompt them; a running agent is put to sleep and
its next start is the new conversation, with a notice saying why each time and, for a Claude agent,
a message in the Agents panel. A backend that resets Claude agents only (no `auto_reset_kinds` in
`hello`) gets the three lines about those. Save sends it only when it changed; only a
click in Muster's window changes it (the backend refuses it from the command line, a script or an
agent, docs/PROTOCOL.md "Idle agent resets"). Its body scrolls in a short window. Each reset
leaves a Claude agent a quiet message from `muster` in the sidebar's message log ("Muster started
you in a new conversation while you were idle, because the old one was cold and large, about 182k
tokens and idle 10 h. Read your memory/ notes first, before anything else.", with its `waits for
a turn` chip, then `shown`), and a notice in the window ("Idle agent reset: alpha is asleep, and
its next start is a new conversation, because …"). An Antigravity agent takes no quiet messages, so
it gets the notice and the line in its tab's timeline only. The agent's asleep bar then reads "… wakes it into a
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
from the left, click copies), branch (click copies) and the number of tabs. The right side shows
the active card count, a separate jump to waiting sessions and the connection indicator.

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
region (apart from the toasts' status region) that announces each update once. `×` dismisses that update (per viewer) until a different one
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
  a viewer preference) makes it call `window.raise` instead, falling back to pulling when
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
  session's permissions. Channels with no sessions are skipped. Picking a folder from the
  switcher follows the same rule. Ctrl+Shift+N skips the dialog (see Worktrees). It has no model choice, so
  no provider choice either: running on OpenRouter is a named agent's setting (below).
- **Rename window…** (palette, `⋯`, the window chip): a small dialog; the title follows.
- **Switch window…** (palette, `⋯`, the window chip): see "Windows".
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
| Row | The channel's activity and name, the agent's name beside it when different, and `⋯`. A row without a channel shows the agent's own state. A waiting schedule adds an amber count, a failed run a red one. Click the count to open the card. Wide rows also show the tab count, the agent's elapsed time when it is the only live session, `cold` and the schedule count. Channels that share a name show the branch or folder under it. |
| Card | Hover a row for a moment, or focus it and press →, and a card opens beside the sidebar: the channel's name, "agent <name>" when it differs, the kind badge (CLAUDE / CODEX / ANTIGRAVITY), the state and time with `lead`, `auto`, `sleeps` and `cold` tags, a move to another account that waits for its next start (amber, **Moves to Work at its next start**; tooltip: until then it keeps running on its old account, and Restart now is in its menu), the OpenRouter badge with today's estimate (`OpenRouter · pay per use · ~$0.42 today (est.)`; **OpenRouter · until restart** / **from restart** while the running process bills otherwise), other live sessions in the channel with their names, kinds and states, the persona's first line, buttons **Show** (Start when it isn't running), **New tab**, **Memory…**, **Start fresh** and `⋯` (the row's whole menu), its schedules with their run history and menus, and the channel's tab count and folder (or the agent's home folder). Opened by the keyboard, focus goes to its first button (→ again moves it back in while it is open); Tab walks its buttons and schedules and, past the last one, leaves it (it closes once focus leaves the row and the card; there is no focus trap); Esc, or ← on one of its buttons, closes it and puts focus back on the row. Opened by hover, it stays while the pointer is on the row, the card or one of its menus, closes shortly after it leaves (not while a menu or dialog it opened is up, or focus is in it), and Esc closes it while focus is outside the sidebar (before a terminal sees the key; an open menu or dialog takes Esc first); scrolling the list closes it. A dialog opened from it (Memory…, a run's message, Edit…) keeps it open behind, and closing the dialog gives focus back to the button that opened it. It narrows to the room beside the dock (down to 300px); in a window narrower than that it lies over the dock's right part. Opened by the keyboard, a click anywhere outside its row, menus and dialogs closes it. The menu key on its buttons opens the row's menu; on a schedule or its `⋯`, the schedule's. |
| Proposal | An agent's proposed schedule (Phase 3) is an amber card in its agent's card, above its other schedules (and a line in Needs you): **Proposed by reviewer · today 10:02**, the name, WHEN (the reading with its time zone, always: "At 08:30, Monday to Friday (America/Los Angeles time)", and for a one-off in another zone when that is here: "; 16:30 your time"), AGENT, ALSO (fresh conversation, quiet hours, a daily cap, a reply note, when set), the PROMPT (monospace, scrolls past 9 lines; the box takes the keyboard focus, so arrow keys scroll it, and a prompt over 8 lines or 600 characters has **Show all (N lines)** / **Show less** under it), THEN (every "Then…" step, nested ones indented under the step they follow: "When it replies: ask **deployer**", "When that step replies: …", "If it fails: notify you", each with its prompt in the same monospace box; **Show all** unfolds these too), WHY (the agent's reason, in italics: its words), REPLACES (when the agent named a schedule its proposal replaces: "Approving pauses schedule 12 (Nightly scout).", or that it is already paused or was removed since; the Needs you line says the same under it), and USE (the estimate, one sentence each: runs in the coming week and at most per day; what pays, amber with a shield for a Claude subscription agent, with its 7-day expiry and quiet hours; the agent's unattended cap and its last 7 days). Buttons **Approve** (`schedule.approve`; a toast with its next run; the schedule it replaces is paused in the same click, with a notice), **Edit…** (the schedule dialog, its head saying it stays waiting until approved) and **Dismiss** (`schedule.remove`, no confirm: it never ran). Right-click, Shift+F10 or the menu key: the same three. It never shows a next run or a history: it hasn't run. A schedule made or widened outside Muster's window (the command line, a script: `held`) gets the same card, headed **Made from the command line or a script** (or **Resumed …**, **Changed and resumed …**, **Renewed for 7 days …**) with when, and WHY reading "Waits for your approval: it came from the command line or a script, not from a click in Muster's window. Until you approve it, it doesn't run."; a held change of one of yours has **Remove…** (with the usual question) instead of Dismiss. Approve sends the `updated_at` the card showed, so a schedule changed since is refused. If a change made in the window itself comes back held (Muster couldn't tell its program), a toast says so and points at the card. |
| Click | Opens the channel at once, as any channel row. Then (after 450 ms, longer than the desktop's double-click time, so a double-click only renames the channel; nothing happens if the channel or agent went meanwhile) an agent that isn't running starts (`agent.start` with this window, so a new tab opens here), and one whose tab was closed or is in another window is shown exactly as Jump does: pulled into this window's focused group. An asleep agent's tab is only shown (looking never wakes it). Clicking a running agent whose provider changed shows a toast that the new provider applies when it restarts. Enter does the same; ↑/↓, Home and End move between rows; → opens the card. |
| Closing its tab | Hides it, never stops it. Every way to close the tab does this: the tab's ×, Alt+W, middle-click, Close tab in the tab menu and in the terminal's right-click menu, and the Close button on the "Exited · Restart · Close" bar. No "Close?" confirm; a toast says it keeps running, with a **Show** button that brings it back ("Click its row in the sidebar to show it again"). The daemon decides, not the window: `session.remove` of an agent's session hides it too, so closing before the agent list has loaded can't stop it. The session goes on in no window (messages still reach it; its row shows its live state), survives a backend reload or restart, and comes back with its scrollback on the toast's Show, a row click, Start / Show, Jump or Alt+J. Only Stop (and Start fresh, Remove…) stop it; Kill process in the terminal's right-click menu and `muster kill` still kill the process. Closing a window leaves its tabs as always. |
| Context menu (right-click, `⋯`, Shift+F10) | One menu for the row, headed with both names ("planning · agent orchestrator"): the agent's items, then under a "Channel" heading the channel's own (Rename, New tab, New note, Permissions…, Copy folder path, New channel in this project…, Move up / down, Move to folder, Archive channel…), then Hide channels and Hide sidebar. In a short window the menu scrolls (any long menu does); Shift+F10 or the menu key choose its first action, and the chosen item and checked items (Autostart, Pause all schedules) are told to screen readers. New tab or New note for a channel archived meanwhile says it is gone instead of opening elsewhere. The agent's items: Edit…, Memory…, Switch account… (Claude agents, once Claude profiles exist: Edit agent with its profile picker focused), New schedule… (preselects this agent), while a move to another account waits for its next start a heading "Moves to Work at its next start" and **Restart now on Work** (only while it runs; disabled with a `when idle` hint until it is idle with nothing queued, the same check as the move's Now; it calls `agent.update` with `now` alone and the toast says what happened), Start / Show (asleep: Show, and Wake with a `re-reads it all` hint when its cache has likely expired), Start fresh (a new conversation, restarting a running one), Sleep (`agent.sleep`; disabled until it runs and has a saved conversation; a toast says why the daemon refused), Stop (`session.kill`), Autostart (checked when on), Remove… (the app's confirm dialog: it stops, its tab closes; its folder stays; its schedules go too). |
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
  Claude or Antigravity agent Can start itself fresh), whose closed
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
  stays). In a new agent draft, changing CLI keeps compatible choices and resets the rest to Default.
  In Edit agent, **Runs on** lists Claude, Antigravity and Codex above the persona. The choices
  come from `switch_kinds`. Older backends can omit the control or offer fewer choices.
  Choosing another CLI previews its permissions and any different mode on the existing tab.
  Explicitly picking a mode applies it to both, even if it matches the preview. If another window
  changes the saved CLI, reopen the editor to review its current settings.
  Both Codex workspace modes become **Accept edits**. Accept edits and Auto become Codex
  **Workspace** without network access. See docs/PROTOCOL.md under “Switching an agent's kind”.
  Switching an existing agent resets model and effort to Default and provider to Subscription.
  Choose OpenRouter again under More options where supported. For unattended work, the panel
  explains billing, quiet hours and the 7-day schedule expiry when moving onto or off a Claude
  subscription, including for agents in Then steps. Selecting the original
  CLI restores its saved choices. The switch keeps the tab, memory/, schedules, reminders, accepted
  origins, waiting messages and lead role. Muster backs up the previous persona file before
  rewriting it, including when both CLIs use AGENTS.md. Leaving Claude clears its profile. Self
  handoff and tools up front stay between Claude and Antigravity and are cleared by a switch to
  Codex. Choose a destination Claude account or grant options the old CLI doesn't have in a separate edit. **At its next start** begins a new conversation on the next
  launch. **Now** restarts an idle agent immediately. The toast reports the result. Restart from
  the tab menu also names the pending CLI and asks before starting a fresh conversation.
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
- **Can start itself fresh** (Edit only, Claude and Antigravity agents, off by default; under Sleep when idle, in More
  options): lets the agent clear its own conversation from a handoff file it wrote (MCP
  `start_fresh`, docs/MCP.md "Self handoff"). The hint says how it works, that it happens at most
  once every 30 minutes, and that only the owner can turn it on; the closed More options line says
  "Can start itself fresh" when on. For an Antigravity agent it also says so while Automated messages
  to Antigravity is off, which it needs. Saving it from the window is the owner's click; the backend
  refuses to turn it on from anywhere an agent could reach.
- **Load message tools up front** (Edit only, Claude and Antigravity agents, off by default; after
  Can start itself fresh): its sessions get Muster's seven message tools in the prompt from the
  start instead of looking each one up (`tools_up_front`, docs/MCP.md "Message tools up front").
  The hint leads with the effect, then the cost and when it applies: "Puts Muster's message tools
  (ask_agent, tell_agent, reply and four more) in its prompt from the start, so it doesn't look
  each one up first. About 2,200 more tokens on every request, mostly cached. Applies from its next
  start." (2,700 for an Antigravity agent.) With Lead agent ticked on an Antigravity agent it adds
  "As a lead agent, it also gets the tools that start, watch and close its workers' sessions." and
  says about 6,000. The closed More options line says "Message tools up front" ("Message and lead tools up front" for that lead)
  when on. Only the owner's click turns it on (as for Can start itself fresh). The toggle shows
  while the picked CLI is Claude or Antigravity, and not for an agent on Codex (the kinds come from
  `tools_up_front_kinds`; a backend that doesn't send it has the setting for Claude alone). Save sends
  it only when it was changed in this dialog, so a stale one never turns it back on.
- **Lead agent** (Edit only, Claude, Codex and Antigravity agents, off by default). In a turn
  a reminder or a schedule started, what it sends and the sessions it starts go as
  origin `lead`, which agents take like the owner's (`lead`, docs/MCP.md "Lead agents").
  If Schedule or Webhook is ticked above, enabling the role requires a click in this window.
  Both are ticked by default for Codex. With Schedule ticked, the hint explains that this also
  covers scheduled messages from other agents.
  Each message still counts one step and a chain stops after 24 (after 8 if a webhook or an add-on
  started it). Webhook and add-on turns keep
  the usual rules, and nothing scheduled work reaches can set reminders or schedules.
  A lead can also start sessions in a git worktree of any registered workspace, other than your
  own channels' (docs/MCP.md "Starting a session in a worktree").
  Only the owner can turn it on. The change applies immediately. The agent's card shows
  a "lead" tag. Switching among supported CLIs preserves the lead role.
- **Merge plumbing PRs** appears under Lead agent when the role is on. Only the owner can
  grant it. It starts off, including for existing leads. On an active human-origin turn the
  agent can then merge without your click in any repository where your `gh` login can merge.
  An active PR card blocks this. Asking for changes blocks that commit even after withdrawal
  or reposting. Turning off Lead agent clears both grants. The closed More options line
  summarizes the grants. Inspect attempts through `pr.merges` (docs/PROTOCOL.md).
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
- **Switch windows in place.** The window chip's menu and `⋯` ▸ **Switch window** list every window:
  this one checked, others marked "open elsewhere · take over" or "closed". The palette ("Switch to
  Window 2") lists only the others, with the same marks. Choosing one shows it here, with its tabs and
  layout. The chip's menu also has **Rename window…** and **New window**.
- **Take over a window open elsewhere**, for example the desktop's from a laptop's browser over SSH.
  Choosing it moves it here in one click. The page that had it shows "Window 1 is open elsewhere"
  with **Take back Window 1** and **Open another window** (`components/Displaced.tsx`). Until one is
  clicked, that page detaches its terminals, so the two never fight over a terminal's size, and
  neither saves a layout nor claims a window, also after a reconnect. Shortcuts are off and the dialog has the
  focus, not a button, so a key meant for a terminal can't take the window back. When the other page
  lets the window go, the heading says it was closed elsewhere; the page's title says the same. Only a click takes a window over: a
  page that asks for a window another page shows (`#window=1`, a reload, a reconnect) still gets
  another one, and its toast offers **Take over Window 1**.
- **SSH from another computer.** Forward two ports, Muster's and its panels', each to the same number.
  With the default ports: `ssh -L 7433:127.0.0.1:7433 -L 7434:127.0.0.1:7434 <host>`, then open the
  link `muster url` prints there. The host can use other ports: `port` and `panel_port` in its
  `daemon.json` (`$XDG_RUNTIME_DIR/muster/`) say which. If the page loads but panels stay empty, compare
  `panel_port`: it follows `MUSTER_PANEL_PORT`, else it is `port` + 1, else, while another program has
  that one, a free port that changes with each start.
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
| Alt+I | Show or hide the Needs you rail |
| Alt+J | Cycle through sessions that need you, by urgency and then longest wait |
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
  now.", with **Take over Window 1** where the backend can hand it over. `window_taken` puts this
  page on its standby screen (see "Windows").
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
- Per-viewer prefs, kept by the backend (`prefs.viewer`) and shared by every window and browser: font size, theme, last agent kind, recent
  folders, Jump recency, status line on/off, the Codex model for new tabs, "Terminal gets Alt keys", "Jump focuses the other
  window", the sidebar's message log expanded or not, the failed runs hidden from Needs you, the
  Usage card and the accounts hidden in it, and the dismissed updates and cold cache bars.
  `localStorage` (try/catch) mirrors them, for the first paint and for older backends. The first page
  that connects with preferences of its own saves them; from then on the backend's win, so a new
  browser starts with them (`web/src/viewer_prefs.ts`).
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

Each add-on remembers its place in each channel. In a channel where you haven't placed it, it goes where
you last put it in any channel, with one exception: a channel with one group keeps one group. The add-on
joins that group as its last tab, even when it has its own split elsewhere; split it off there and that
channel keeps the split. Its tab menu's **Hide** removes it from this window;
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
