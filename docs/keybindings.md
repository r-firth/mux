# Zellij default keybindings

Mux implements the Zellij default bindings for the pane, resize, tab, and
session features it currently exposes. Bindings resolve to product actions;
the GUI and daemon do not hardcode key behavior into workspace mutations.

## Shared

| Keys | Action |
| --- | --- |
| `Ctrl+p` | Enter Pane mode; press again to return to Normal |
| `Ctrl+t` | Enter Tab mode; press again to return to Normal |
| `Option+h` / `Option+Left` | Focus left pane, or previous tab at the edge |
| `Option+l` / `Option+Right` | Focus right pane, or next tab at the edge |
| `Option+j` / `Option+Down` | Focus pane below |
| `Option+k` / `Option+Up` | Focus pane above |
| `Ctrl+p`, `a` | Turn the focused pane into its native ACP agent surface |
| `Ctrl+g` | Lock: every key goes to the program until `Ctrl+g` again |
| `Cmd+Shift+H` / `Cmd+Shift+S` | Open the Teleport sheet (hosts & sessions) |
| `Cmd+Shift+A` | Show or hide the Tailnet-wide agent fleet |
| `Cmd+J` | Go to the agent or pane that called (teleporting hosts if needed) |

`Alt` is the same modifier as `Option` on macOS. Shared bindings remain active
inside the supported modes, matching Zellij.

`Ctrl+g` locks Mux, as Zellij's Locked mode does: every key goes to the
program, `Ctrl+p`, `Ctrl+t`, `Ctrl+a` and `Option` with an arrow too, for
shell history, fzf's `Ctrl+t` or a Mux or tmux inside a pane, until `Ctrl+g`
unlocks it. The strip says `LOCKED` meanwhile. Enter or Escape returns from a
mode to normal terminal input. All other Normal-mode keys, including
`Ctrl+n`, `Ctrl+o`, and `:`, pass through to the foreground program.

Option composes characters, `Option+e` an accent and `Option+b` a `∫`.

A new split or tab starts in the focused pane's directory.

## Pane mode

| Keys | Action |
| --- | --- |
| `h/j/k/l` or arrows | Focus a neighboring pane |
| `Shift+h/j/k/l` or Shift+arrows | Trade places with the neighboring pane that way; the pane keeps the keys |
| `n` | Create a pane and return to Normal |
| `d` | Split downward and return to Normal |
| `r` | Split to the right and return to Normal |
| `Ctrl+n` | Enter Resize mode (Normal-mode `Ctrl+n` still reaches the terminal) |
| `f` | Toggle focused-pane zoom and return to Normal |
| `x` | Close the focused pane and return to Normal |
| `a` | Open the agent pane and return to Normal |
| `c` | Name the focused pane in its head; Return keeps it, Escape puts it back |

A named pane's head shows its name, `server` or `logs`, with what its shell
says beside it, and a tab without a name of its own goes by its focused
pane's name. The name stays with the pane when it moves to another tab and
after a restart. Clearing it hands the head back to the shell. Double-click
a pane's head to name it with the mouse.

A pane's head can also be dragged onto another pane of the tab. Dropped in
the middle, the two trade places; dropped near an edge, which the pane
marks in the tab's ink, the dragged pane moves to that side and they share
the room. Either way the dragged pane keeps the keys. Dropped on another tab's
chip, the pane moves into that tab, beside its focused pane, and a tab left
empty goes; dropped on the strip's `+`, it gets a tab of its own.

## Resize mode

Enter with `Ctrl+p`, then `Ctrl+n`. Use `h/j/k/l` or the arrow keys to move
the nearest boundary in that direction, and `=` to share the tab's room
evenly between its panes, so three
panes side by side get a third each. Enter or Escape returns to Normal.
This nested prefix preserves Zellij's resize muscle memory without stealing
Normal-mode `Ctrl+n` from Vim and other terminal applications.

The gaps between panes resize them too: drag one, and each pane's head shows
its size as it goes. The middle holds a gap for a moment on the way past, and
a double click evens the split out.

## Tab mode

| Keys | Action |
| --- | --- |
| `h` / `k` / Left / Up | Previous tab |
| `l` / `j` / Right / Down | Next tab |
| `1` through `9` | Select a numbered tab and return to Normal |
| `n` | Create a tab and return to Normal |
| `r` | Rename the active tab in its chip; Return keeps it, Escape puts it back |
| `c` | Give the active tab the next ink; it keeps it when moved and after a restart |
| `Shift+h` / `Shift+Left` | Move the active tab one place left |
| `Shift+l` / `Shift+Right` | Move the active tab one place right |
| `b` | Move the focused pane to a tab of its own, next to this one |
| `s` | Type into every pane of the tab at once, or stop, and return to Normal |
| `x` | Close the active tab and return to Normal |

While a tab is synced, each key and paste goes to every shell in it, each
pane's head says `sync`, and their edges take the tab's ink. An agent pane,
or one whose shell has exited, is left out.

Clearing a tab's name hands it back to whatever its shell shows. A moved
tab keeps its name; a numbered tab takes the number of its new place.
A tab without a name of its own is named for the program running in its
focused pane, `htop` or `npm`, while one runs, even under a shell that
leaves the title alone, and the pane's head says it beside the directory.
Once it has run ten seconds the head also says for how long (`cargo · ~/src
· 42s`), by the second for its first minute and by the minute after.
Mux starts zsh and bash titling their pane with the directory they are in
(`~/src/mux`, the tab saying `mux`), and zsh with the command while it runs,
as Ghostty's shell integration does, since neither titles a pane on a Mac by
itself. A title set by your own prompt or plugins wins. The window is
titled for the tab on screen and its session (`mux — main`).
With the mouse, drag a tab's chip along the strip to move it, and
double-click the chip of the tab on screen to rename it. A chip's dot turns
into a close mark under the pointer; click it, or middle-click the chip, to
close that tab without leaving the one on screen. A tab with something
running asks first there; `Ctrl+t x` and `Ctrl+p x` close at once. While a
command runs in a tab out of sight, the ground around its chip breathes in
its ink until the command ends; an editor or pager left open doesn't count. Right-click a chip for a menu of what Tab mode does to it,
with close other tabs besides.

Zellij's `Ctrl+o` session prefix intentionally has no Normal-mode binding yet.
This keeps foreground Control-key input untouched except for `Ctrl+p` and
`Ctrl+t`.

## Cursor

A pane shows a block cursor. A program that picks its own cursor, as Vim
does in insert mode, still gets it. The letter under a block reads in the
background's colour, and a pane without the keys marks where its cursor is
with a faint hollow block, as Ghostty does; so does the pane with them
while Mux is behind other windows. The cursor wears the tab's ink.

At a zsh or bash prompt the cursor is a blinking bar, and the program's own
while a command runs, as Ghostty's shell integration has it.

The cursor blinks when its program asks it to, as Vim's insert-mode bar
can. Only the pane with the keys blinks, and typing shows the cursor again
at once.

Right-clicking a pane opens its menu.

A dead key (`Option+E` then `E` for é) or an input method (Japanese,
Chinese, Korean) shows what it has composed so far at the cursor, underlined,
and types the finished text into the pane.

Selected text takes a warm wash over its own colours. Copied text loses the
spaces at the ends of its lines, and typing lets go of the selection.

A split without the keys fades back, as in Ghostty. The panes of a synced
tab all take the keys, so none fades.

While a program reads a password without showing it, as `sudo` and `ssh`
do, the pane's head says `password hidden`, so typing into what looks like
nothing is plainly going somewhere.

## Scrollback

The wheel or trackpad moves through a pane's history; a thin thumb on the
pane's right edge shows where while it is scrolled back. Drag the thumb to
move through the history, or click above or below it to jump there. A pill
at the bottom of the pane says how many lines are below, counting up while
the pane carries on printing; click it to go back down. Typing also returns
the pane to its latest output.

A pane keeps as much history as your Ghostty does: the `scrollback-limit` in
its config, or Ghostty's own 10 MB, which is several thousand rows (more in a
narrow pane). Tab switches, splits and closes leave it alone, even while the
pane is printing. The daemon keeps only the last thousand rows or so, so that
is what a pane starts with when Mux opens or moves to another session.

| Keys | Action |
| --- | --- |
| `Cmd+Home` / `Cmd+End` | Go to the top or bottom of the history |
| `Cmd+PageUp` / `Cmd+PageDown` | Move a page through the history |
| `Shift+PageUp` / `Shift+PageDown` | The same, unless the program has no history (a full-screen program keeps them) |

The shell marks where each prompt begins; a prompt gone to washes for a
moment in the tab's ink, so the eye finds it. Mux starts zsh and bash so
they do; fish marks its own. While a pane is scrolled back, a faint
tick beside its scroll thumb marks each prompt in its history, orange for
a command that failed, and when the view starts partway through a
command's output, that command's prompt line stays pinned to the top of the
pane, with `exit 2` beside it if it failed and how long it ran if that was
a second or more; click it to go to the prompt, or right-click it to copy
the command, its output, or both.

A command that failed also gets a slim peach bar in the left margin beside
its prompt, as iTerm marks them, so a failure among many commands stands
out at a glance. Hover a bar to see how the command ended (`exit 2 · 3m`),
and click it to select what the command printed, ready for `Cmd+C`. The
marks stay when you close and reopen the window, since the session
remembers how its commands ended.

## Find

`Cmd+F` opens find in the focused pane's head, so it takes no rows from the
terminal. Every place the text appears in the pane, its history included, is
marked: the current one solid in the tab's ink, the rest washed in it, with a
tick for each on the pane's right edge to show where in the history it is.
The search starts from the latest output and works up. Lowercase text finds
either case; a capital makes the search exact. New output is searched as it
arrives.

| Keys | Action |
| --- | --- |
| Return, Up or `Cmd+G` | The next place up, in older output |
| Shift+Return, Down or `Cmd+Shift+G` | The next place down, in newer output |
| Escape | Close find, leaving the pane where it is |
| `Cmd+F` | Back to the field with its text selected, to type over it |


## Quick select

`Cmd+Shift+Space` puts a key or two, solid in the tab's ink, on every URL,
file path, commit hash, IP address and UUID on the focused pane's screen,
and fades the rest of it. Type a target's keys to copy it, or type them
with Shift to put it at the prompt. The targets nearest the bottom get the
easiest keys, the same text gets the same keys wherever it appears, and the
keys stay put while output moves underneath them.

| Keys | Action |
| --- | --- |
| A target's letters | Copy it |
| Shift and its letters | Type it at the prompt |
| Backspace | Take back the last letter |
| Escape or `Cmd+Shift+Space` | Close quick select |

## Right click

A right click on a terminal pane opens a menu by the pointer: copy, paste
and select all, split right or down, zoom, even out the panes, name the
pane or move it to a tab of its own, clear, find and close, each beside its
keys. "reset terminal" puts the pane back as it started, for a program that
left it garbled or stuck in a mode (also in `Cmd+P`). On a link it starts with opening or copying the link (for
a file, showing it in Finder or copying its path). On a command, or on
what it printed, it offers to copy the command (without the prompt), all
of its output, or both as a transcript (`$ make` and what it printed, to
paste into an issue or a chat), when the shell marks its prompts; "open
history in editor"
writes all the pane holds, history and screen, to a text file and opens it
in the system's text editor (also in `Cmd+P`). "show directory in Finder" opens the
folder the pane's shell is in now (also in `Cmd+P`). The arrows and Return
work it too; Escape or a click elsewhere puts it away. A program that takes
the mouse, such as an editor, gets the click instead, unless Shift is held.

## Pasting

`Cmd+V` pastes as the program in front asks for pastes.

A program can copy to the clipboard itself with OSC 52, as Neovim, tmux
and programs over ssh do; the strip says how many lines it copied. On a
remote native `muxd` host, OSC 52 writes are scanned by the daemon (capped at
1 MiB) and synced to your Mac clipboard with `clipboard synced from <host>` in
the strip. Reading the clipboard that way, as Neovim's OSC 52 paste does, is
asked about first, as in Ghostty: the strip says a program asks for the
clipboard, and `Cmd+V` while it says so gives it instead of pasting.

## Selecting

Drag to select, double-click for a word and triple-click for a line;
Option-drag selects a rectangle. Drag past the top or bottom of the pane
and it scrolls through the history while the pointer stays out there,
faster the further out it is. Typing into the pane lets go of the
selection, as in Ghostty, so a highlight never sits over text that has
since changed.

Shift with an arrow moves the end of a selection a character or a row, as
Ghostty's does, to take in a little more or less before copying. With
nothing selected, the keys go to the program.

## Shift-click

Shift-click extends the selection to where you click, from its far end, as
in any Mac text view: past its end grows it forward, before its start grows
it back.

## Option-click

Option-click in a pane to move the cursor to where you clicked, as in
Terminal: Mux presses the arrows that walk it there, so it works at a
shell's prompt, in an editor, anywhere the arrows move the cursor.
Option-drag still selects a rectangle.

At a shell's prompt a plain click does it too, as in Ghostty: click into
the command you are typing to put the cursor there. It needs the shell's
prompt marks, so a click on what a command printed only selects, and it
keeps to what is typed, never walking into the prompt or past the end.

## Dropping files

Drop files from the Finder on a pane to type their paths at its cursor,
each escaped for the shell and followed by a space, as Terminal does. The
pane lights in the tab's ink while files are held over it. The paths go in
as a paste, so nothing runs until Return.

When attached to a remote native `muxd` host, dropped files are uploaded in
chunks to the remote host's `<state_dir>/drops/` directory (mode `0600`, up
to 50 MiB per file), and their shell-escaped remote paths are pasted into the
pane once the upload finishes. Files whose names contain control characters
are skipped.

## Links & automatic port forwarding

Hold `Cmd` over a link in a pane's output, an OSC 8 hyperlink or a URL
written out in the text (even one wrapped across rows), to underline it and
see where it goes in the strip. `Cmd`-click opens it. File links are shown in
Finder rather than opened.

A path written in the output, such as a compiler's `src/main.rs:12:5` or
`~/notes.md`, is a link too: `Cmd`-click shows it in Finder, found from the
directory the pane's shell is in now (a folder opens). The strip says when
there is nothing there.

When attached to a remote native `muxd` host, hovering `Cmd` over an
`http://` or `https://` URL pointing at `localhost:PORT`, `127.0.0.1:PORT`,
`0.0.0.0:PORT`, or `[::1]:PORT` previews `forward & open` in the strip.
`Cmd`-click binds a local TCP forward on `127.0.0.1:PORT` (or an ephemeral
local port if `PORT` is already in use) and opens the rewritten
`localhost:<local_port>` URL in your browser.

Listening TCP ports owned by a remote tab's panes also appear as clickable
`:PORT` badges on the tab chip (up to two per tab, turning sage once
forwarded); clicking a badge forwards and opens that port. Background
listening ports not tied to a tab appear as `:PORT` pills in the strip until
any forward is active, when a single sage `fwd :PORT` (or `fwd N`) pill takes
their place—click it to stop all active forwards.

Port forwards can also be managed from `Cmd+P`:

- `forward port…` prefills `forward ` inline; typing `forward 3000`,
  `fwd :8080`, `port 5173`, or `:9000` and pressing Return forwards and opens
  that port.
- Detected remote listening ports appear as `forward <host>:<port>` rows, and
  active forwards appear as `stop <host>:<remote> → localhost:<local>` rows.
- `forwarded ports` summarizes active forwards in the strip, and
  `stop all port forwards` closes them all.

## Panes that call

A pane out of sight that rings the bell, or sends a desktop notification
(OSC 9 or OSC 777, as Claude Code and Codex do when they want you), is marked
until it is looked at. Its tab's dot turns peach with what it said beside the
name, and in the tab on screen the pane's head says it. A program that ran for
ten seconds or more and finishes out of sight, such as a build or a test run,
calls the same way, with how long it took: `cargo done in 3m`, or
`cargo failed (101) after 3m` when the shell says it failed (zsh and bash do,
as Mux starts them). One that ended cleanly is only news, as is a program
saying it is done with OSC 7501, so its dot, words and rings are in its tab's
own ink; peach is kept for what wants you, a failure among it, and a bell rung
after news turns it peach. While Mux is in the background, the first call also
bounces its Dock icon, and a program's notification shows in Notification
Center as Ghostty's do, titled for its pane. A bell in the pane you are
looking at flashes it for a moment in the tab's ink instead.
While a pane is zoomed, what a pane hidden behind it says shows in the
zoomed pane's head (`zoom · behind: tests passed`), since the hidden pane
has no head on screen.

`Cmd+J` ("go to the pane that called" in `Cmd+P`) goes first to a coding
agent waiting on you in a terminal pane, the one that began waiting last, in
whatever tab, session, or Tailnet host (teleporting this window automatically
if the agent lives on another machine); failing that to the pane that called
last and hasn't been looked at; or failing that to an agent surface in another
tab waiting for you to allow something.

A program that reports its progress with OSC 9;4, as Ghostty shows, gets a
thin bar along the top of its pane: the tab's ink while it goes, peach when
it fails, muted while it waits, and a faint band while it is busy without
saying how far. A tab out of sight carries the bar under its chip. A report
not renewed for 15 seconds goes away, as in Ghostty.

## Fleet

A coding agent run from a shell in a pane, `claude`, `codex`, `copilot` or
another Mux knows by name, is followed where it runs—locally and across any
online Tailnet peer running `muxd`. Its pane's head says its name, what it
was asked and its state, `waiting on you` in peach, and while any are running
a `fleet` chip sits at the head of the strip, with a peach dot and a count
when some wait on you.

`Cmd+Shift+A`, or a click on the chip, lays the fleet over the panes: a
roster on the left, the agents grouped under their host and project, each
with what it is doing, for how long and on which branch, and on the right the
chosen agent's own pane, live. The agents that wait on you come first.

| Keys | Action |
| --- | --- |
| Up / Down, `j` / `k` | Choose an agent |
| Tab / Shift+Tab | The next or previous agent waiting on you |
| Return, `Option+Right` | Step into the agent's pane (or teleport to its host if it runs on another machine) |
| `Option+Left` | Step back from the pane to the roster |
| `g` | Go to the agent's own host, session, and tab, and close the fleet |
| `v` | Show every agent's pane at once, in a grid |
| `n` | Start an agent in a new tab, in the chosen agent's project |
| `h` | Put Mux's hooks into the agents, or take them out with `u` |
| `r` | Pick an ended agent's session up again in its pane |
| `x` | Forget an ended agent |
| Escape or `Cmd+Shift+A` | Close the fleet, back to the tab it was opened over |

Click a row to choose it and double-click to go to its tab; a click in the
pane steps into it. An agent in another session shows the end of its pane
as text, and Return goes there; an agent on another Tailnet host teleports
the window to that host, attaches its session, and focuses its pane. With no
agents running the roster says so, and `n` starts one where you were. `Cmd+P`
lists each agent by name, and has "show the fleet", "show the fleet as a
grid", "start an agent here", and "hook coding agents…".

`v` turns the fleet into a grid: every agent's pane at once, live, each
in a tile under a head of two lines, its name, project and state, then
what it was asked. The agents that wait on you come first, then those that
are done, working, idle and ended. A waiting agent's tile has a peach edge,
says what it asks in its head, and calls in peach on the ground around it,
as a pane that calls does. The panes keep their own sizes; a tile draws its
pane smaller, never too small to read, and shows the left of it and the
foot of what it holds, where its latest output is, when the whole does not
fit. Tiles share the window by how many agents there are, two side by
side or twelve in four columns, and more than fit go a page at a time, the
foot saying which. "show the fleet as a grid" in `Cmd+P` opens it directly.

| Keys | Action |
| --- | --- |
| Arrows, `h` / `j` / `k` / `l` | Choose a tile |
| Tab / Shift+Tab | The next or previous agent waiting on you |
| Return | Type to the chosen agent: back to the roster, in its pane |
| `g` | Go to the agent's own tab and close the fleet |
| `v` or Escape | Back to the roster |

Click a tile to choose it, and double-click to type to its agent.

Mux knows an agent is there from the process in front of the pane's shell.
What it is doing comes from the agent itself: with Mux's hooks in Claude
Code, Codex or Copilot, each prompt, tool, request for permission and end
of a turn; otherwise OSC 7501, a notification or a bell. The hooks do
nothing outside a Mux pane, and `h` in the fleet, or `muxctl hooks`, puts
them in and takes them out.

## Closing what is running

Closing a pane, or a tab, whose shell is running something in front of it,
such as a build or an editor, doesn't end it straight away: the strip names
what would end, and closing it again within a few seconds goes ahead. A pane
at its prompt closes at once.

## Exited panes

A shell that exits cleanly in the pane being typed in closes that pane, or its
tab when it was the tab's only pane. Any other exit, such as a failure or a
pane that ended while another had the keys, stays on screen with a rule that
says how it ended. While it has the focus, these keys act on it:

| Keys | Action |
| --- | --- |
| Return | Close the pane (its tab, when it is the tab's only pane) |
| `n` | Start a new shell in its place, keeping the tab and the region |

The session's last pane is never closed; Return starts a new shell there.

## Go to

`Cmd+P` (or `Cmd+Shift+P`) opens a palette over the workspace. With nothing
typed it is a map of the session: each tab with its number, the panes of a
split tab under it with what each is running, the other sessions, then each
command beside the keys that do it. It opens on the tab you were in before
this one, so `Cmd+P` then Return goes back.

Typing narrows the list to rows with those letters in order: `sr` finds split
right and `cw` finds the pane running `cargo watch`. A word also finds a pane
by its tab's name, and a tab by what its panes are running. A number goes to
that tab. Agents are listed once you type one's name: `codex` opens Codex in
the pane with the keys, or shows the Codex session already in the tab.
The commands run in the session's panes are found the same way, the focused
pane's first, newest first and each once, with `exit 2` beside one that
failed, how long each ran and, for another pane's, where (`exit 2 · 3m ·
tab 3`): `cargo t` then Return goes to where `cargo test` was run, in
whatever tab, and Shift+Return types it at the prompt instead, to run
again or change first. Typing `failed` lists the commands that failed, newest
first. When attached to a remote native `muxd` host, the palette also lists
active port forwards (choose one to stop it), detected listening ports, and
`forward port…`, `forwarded ports`, and `stop all port forwards`; typing
`forward 3000`, `fwd :8080`, `port 5173`, or `:9000` offers a row to forward
and open that port directly. `teleport: hosts & sessions` (`Cmd+Shift+H`) opens the Teleport sheet. For the
embedded macOS server, `Cmd+P` also offers `server status`,
`copy mobile pwa link`, and `copy server auth token`.
When nothing matches, the one row left finds what you typed in the pane
with the keys, as `Cmd+F` would.

| Keys | Action |
| --- | --- |
| Up / Down, `Ctrl+p` / `Ctrl+n`, Tab / Shift+Tab | Choose a row |
| Return | Go there |
| Shift+Return | Type a command run before at the prompt |
| Escape or `Cmd+P` | Close the palette |

## Teleport sheet (Hosts & Sessions)

Click the dot-matrix name at the right of the strip (`<session>` locally,
`<host> · <session>` when attached to a remote host), press `Cmd+Shift+H` or
`Cmd+Shift+S`, or choose `teleport: hosts & sessions` in `Cmd+P` to drop the
Teleport sheet from it.

The sheet lists sessions on the active host, `This Mac` when you are attached
to a remote host, and all discovered Tailscale peers, `~/.ssh/config` hosts,
and saved hosts—each with a live status dot, `mux` or `ssh` pill, RTT in
milliseconds, session count, and waiting-agent count in peach.

| Keys | Action |
| --- | --- |
| `j` / `k` or Up / Down | Choose a session or host |
| Return | Open the chosen session, or teleport this window to the chosen host |
| `Cmd+Return` | Open the chosen remote host in a new Mux window (`Mux --host <target>`) |
| `n` | Start a new session in the focused pane's directory |
| `r` | Rename the chosen session in its row; Return saves, Escape cancels |
| `a` | Add a host inline (`alias uri`, e.g. `studio ssh://ryan@studio`, or a single URI); Return saves, Escape cancels |
| `d` | Refresh Tailnet and `~/.ssh/config` host discovery and re-probe hosts |
| `l` | Jump straight back to `This Mac` when attached to a remote host |
| `x` | Ask inline to end the chosen session or remove a saved host; `y` or Return confirms, `n` or Escape keeps it |
| Escape, `Cmd+Shift+H`, or `Cmd+Shift+S` | Close the sheet |

See the [Remote, Tailnet & Mobile guide](remote.md) for host URI syntax,
Tailscale discovery, and SSH Compatibility Mode.

## Settings sheet

`Cmd+,` opens settings: the agents `Ctrl+a` offers, each on or off, followed by
**tailnet server & mobile pwa** for sharing `Mux.app`'s embedded daemon over
Tailscale (`share on tailnet`, `mobile pwa`, `mobile pwa link` to copy the
one-tap `#token=…` handoff URL, `auth token` to copy `server-token`, and
`rotate token` to generate a fresh 256-bit bearer token).

| Keys | Action |
| --- | --- |
| `j` / `k` or Up / Down | Choose an agent or server row |
| Space or Return | Toggle a setting, copy the Mobile PWA link or auth token, or rotate the token; toggles save at once |
| `o` | Show `settings.json` in Finder |
| Escape or `Cmd+,` | Close the sheet |

The sheet reads `settings.json` and live `<state_dir>/server.json` metadata
each time it opens, so edits made by hand under `agent_servers` or `server`
appear without a restart. While the file doesn't parse, the sheet says so and
saves nothing.

## Agent surface

The focused pane becomes a native, tab-local agent surface; it is not a fixed
sidebar and the PTY behind it remains alive. The same pane-navigation model is
used throughout.

| Keys | Action |
| --- | --- |
| `Ctrl+a` | Return this pane to its terminal without ending the agent |
| Return | Send the draft or accept the selected completion |
| Shift+Return | Insert a newline |
| `/` | Complete Mux commands and live commands advertised by the ACP agent |
| `@` | Complete a file from the focused pane's working directory (works on remote native `muxd` hosts too) |
| Up / Down | Move through an open completion menu |
| Tab | Accept the selected completion |
| Escape | Close completion first; otherwise cancel the active agent turn |
| Option+Left / Right | Move through tab-local agent sessions, then panes/tabs at the edge |
| Option+Up / Down | Focus the terminal pane above or below |

`/new [agent] [cwd]` starts another session, `/end` ends the selected session
and removes it from the session picker, and `/help` renders the full local and
agent-advertised command reference in the conversation. Native controls remain
an optional mouse path.
