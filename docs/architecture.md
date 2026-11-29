# Architecture

The product is a thin native GUI attached to a durable workspace daemon—on
this Mac or on a remote macOS or Linux host. The daemon is authoritative for
processes, workspace topology, and terminal state. A GUI (or the mobile PWA)
is a replaceable view and input source; closing it never implies closing a
shell.

```text
native GPUI GUI (macOS)          muxctl CLI                Mobile PWA / v1 clients
  GPUI + libghostty canvas        -H <host> --json          embedded HTTP/1.1 + WS
         |                              |                         |
         |  mux-client (Protocol v13: Unix / SSH stdio / TCP+token)  |  HTTP + RFC 6455 WS
         +------------------------------+                         |
                                        v                         v
                          workspace daemon (muxd — macOS / Linux)
                            sessions -> tabs -> pane layout
                            pane -> PTY + child + canonical terminal engine + VT replay
                            agent session -> external ACP process + durable UI snapshot
                            fleet -> coding agents in terminal panes (local + Tailnet)
                            remote -> TCP tunnels, port scan, file staging, OSC 52, pane files
                            mux-web -> optional embedded HTTP/WS gateway & offline PWA
```

## Boundaries

- `mux-workspace` owns stable product concepts: sessions, tabs, split trees,
  focus, actions, modes, and keymaps. It has no windowing or process code.
- `mux-protocol` owns the versioned GUI/daemon wire contract (currently
  Protocol v13). Frames are length-prefixed `postcard` binary payloads (up to
  16 MiB); terminal and tunnel payloads use `serde_bytes` rather than
  JSON/base64, and every output event is sequenced. Its version bumps on
  incompatible changes so an older daemon is rejected at the hello exchange
  instead of corrupting a new client's decoder. Protocol v13 adds client and
  server capability negotiation, `HostInfo`, optional bearer-token
  authentication for network transports, `AttachMode` (`GhosttyCheckpoint` vs.
  `VtReplay`), forward/reverse TCP port tunneling, listening-port discovery,
  chunked file staging, remote pane directory/file reads, and OSC 52 clipboard
  sync.
- `mux-terminal` owns the terminal-engine contract. The product implementation
  wraps a pinned `libghostty-vt` ABI and produces opaque checkpoints plus replay
  data. A pure-Rust `ReplayEngine` serves protocol tests, headless Linux
  daemons built without `libghostty`, and `AttachMode::VtReplay` clients.
- `mux-daemon` owns PTYs and children on macOS and Linux. A pane reader feeds
  the canonical terminal engine (and, when compiled with `ghostty`, a shadow
  `ReplayEngine` for `VtReplay` clients) before publishing output, so a slow
  or absent client cannot backpressure the shell. It also hosts optional TCP
  (`--listen` / `--listen-tailscale`, default port `4800`) and Web
  (`--web-listen`, default port `4801`) listeners backed by constant-time
  bearer token auth (`<state_dir>/server-token`, mode `0600`).
- `mux-client` is the transport-agnostic async SDK shared by the native GUI
  and `muxctl`. It connects over three transports via `TransportTarget`:
  local Unix domain sockets (`Unix`), SSH stdin/stdout pipes (`SshStdio`,
  running `ssh -T -e none ... -- <dest> muxctl stdio` with flag-injection
  validation), and direct TCP with bearer token handshake (`Tcp`, with
  `TCP_NODELAY`). It does not own workspace state.
- `mux-hosts` owns multi-host discovery, persistence, and SSH compatibility:
  atomic `hosts.json` registry (mode `0600`), URI parsing (`ssh://`, `mux://`,
  `tailscale://`, and bare SSH aliases), Tailscale peer discovery via
  `tailscale status --json` (bounded 3-second timeout), a read-only
  `~/.ssh/config` parser with bounded `Include` resolution (max depth 8, max
  64 files, cycle detection), unified priority-sorted `HostCatalog` merging
  Saved, Tailscale, and SSH config hosts with live probe states, and safe
  OpenSSH command builders for `muxctl stdio` tunnels and interactive SSH
  Compatibility Mode PTYs (`ControlMaster=auto`, `ControlPersist=60`,
  `ServerAliveInterval=15`).
- `mux-web` is a zero-`unsafe`, zero-framework HTTP/1.1 and RFC 6455 WebSocket
  server plus a 100% offline compile-time embedded Mobile PWA (`include_bytes!`
  served from a strict path allowlist with no external CDN URLs). It exposes a
  versioned `v1` JSON HTTP and WebSocket API backed by the `WebBackend` trait
  (implemented live by `DaemonWebBackend` in `mux-daemon`).
- `mux-acp` is the product-facing agent boundary. ACP transport types stay
  behind it so protocol or SDK upgrades do not leak into the UI model. It runs
  stable ACP v1 through the maintained Rust SDK, owns external agent processes,
  normalizes streaming messages/tools/plans/permissions, and exposes modes and
  configuration without agent-specific UI code.
- `mux-fleet` owns the coding agents that run in terminal panes: which
  agent a process is, what its hooks and its output say it is doing, the
  project it works in, and putting Mux's hooks into an agent's settings and
  taking them out. It keeps no clock and starts no process; the daemon feeds
  it and says when things happened.

## Attach consistency

The client subscribes to live events before the daemon captures an attachment.
The attachment records `next_sequence`; `mux-client` discards any already-queued
event below that cursor as a duplicate. A sequence gap or a lagged live
broadcast produces `ResyncRequired` instead of silently losing terminal output.

With Ghostty, an attachment with `AttachMode::GhosttyCheckpoint` is an opaque
terminal snapshot at sequence `N` plus any output after `N`. The GUI restores
its local render replica from that snapshot and continues feeding ordered PTY
bytes. When a daemon does not advertise `ServerCapability::GhosttyCheckpoint`
(such as a standalone Linux `muxd` built without `libghostty`), or when a
browser/mobile client attaches via `mux-web`, the client requests
`AttachMode::VtReplay`: the daemon sends raw VT byte replay chunks with
`checkpoint: None`, which the GUI feeds into its local Ghostty emulator or
the PWA feeds into its terminal canvas. The daemon remains the canonical
emulator because it must process terminal effects and answer PTY queries even
when no client is attached.

This deliberately accepts a second terminal replica in each attached GUI. VT
parsing is inexpensive relative to rendering, and the design avoids serializing
a bespoke cell-diff protocol across an unstable C API. Measurements will decide
whether that trade remains correct.

## Rendering direction

The native shell uses GPUI for the window, input dispatch, shaping, and GPU
painting. A custom GPUI canvas consumes libghostty render-state snapshots
through the terminal boundary, paints exact cell backgrounds and cursor shapes,
and anchors shaped runs to Ghostty columns so fallback and wide glyphs do not
move later cells. GPUI Component supplies text inputs and the window root;
the chrome around them (the strip, slabs, sheets, tooltips and messages) is
drawn with plain GPUI elements in the mono face, without IDE chrome.

Ghostty owns selection formatting, bracketed paste, mode-aware keyboard and
mouse encoding, and the scrollback viewport. The GUI feeds its reusable
selection-gesture engine native pointer geometry. Accessibility, IME preedit,
hyperlink activation, search, cursor-blink scheduling, damage-aware row caches,
and broader compatibility testing remain base-terminal work and should be
completed before claiming parity with mature native terminals.

No rendering dependency is pulled into the daemon, and no GUI type crosses the
wire. This keeps an AppKit-specific shell or a future renderer experiment from
changing session ownership.

## Lifecycle

The native app discovers or starts its executable in detached daemon mode; its
local socket has mode 0600. The separate `muxd` binary exists for diagnostics
and integration tests, but is not required beside the application bundle.
Closing the GUI does not terminate the daemon or its shells. A daemon crash
remains distinct from closing the GUI and currently ends the live processes it
owns.

The daemon writes its workspace to `workspace.json` in the state directory
(mode 0600): each session's layout, tab names and inks, spawn command, and
the live working directory of every pane. It writes on each workspace change
and every five seconds if anything, such as a pane's directory, has moved.
A daemon that starts finds the file before it accepts clients and spawns a
fresh shell for every saved pane, keeping the pane, tab and session ids, so a
restart or a protocol upgrade loses the running programs but not the shape of
the workspace. A file it cannot read, or one from another format version, is
left alone.

What each pane showed is kept beside it, as plain text, in
`pane-text/<pane id>.txt` (mode 0600): the last thousand lines of its history
and screen, written every five seconds when they have changed, and removed
with the pane. A restored pane shows that text above a faint rule before its
new shell's prompt. A pane with only its prompt on it keeps nothing, and one
untouched since it was itself restored keeps what it came back with, so an
idle pane does not gather a rule at every restart.

The window keeps its own frame beside it, in `window.json`: where it was
last left and at what size, and whether it was zoomed. The app opens there
when a display still shows that frame, and centred otherwise.

Workspace mutations and focused terminal input share one ordered backend
queue. This prevents keystrokes immediately following a pane, tab, or session
change from being routed to the formerly focused PTY. A GUI can also select an
explicit state directory for isolated profiles and native integration tests.

The pane runtime also observes the PTY foreground process group. If a child
process enabled Kitty key-release reporting and exits without restoring it,
the daemon clears that orphaned mode when the shell regains the terminal and
publishes the reset in the same ordered output stream consumed by GUI replicas.
This keeps durable checkpoints and every attached client in agreement while
preserving enhanced keyboard input for live TUIs.

Panes find the shell's prompts by the OSC 133 marks it prints. The daemon
writes a `.zshenv` to `shell-integration/zsh` in the state directory and
starts zsh with `ZDOTDIR` there; it restores the user's `ZDOTDIR` (passed in
`MUX_USER_ZDOTDIR`), sources their own `.zshenv`, and adds precmd and preexec
hooks that print the marks, so the rest of their startup files load as
usual. bash is given a `PROMPT_COMMAND` that prints the prompt mark, and how the
last command ended, ahead of any the user exported, keeping `$?` for it,
and a `PS0` that marks where each command starts (bash 4.4 and later). The
GUI keeps how each prompt's command ended and how long it ran, from the
start and end marks, and lines them up with the prompts from the newest.

The daemon also owns ACP processes. Closing the native agent surface only
detaches that view; explicit `/end` closes the selected process and the GUI
hides its closed snapshot from the session picker. A new agent is started for a
pane ID rather than a GUI-supplied guessed path, so the daemon can resolve the
foreground shell's current directory at the moment of launch.

## Fleet

An agent run from a shell, `claude` or `codex` in a terminal pane, is a fact
about that pane, not a session Mux owns. The daemon learns of it from four
signals, taking each as it comes: the hooks Mux installs in the agent, OSC 7501
in the pane's output, a notification or a bell, and the process in front of
the pane's shell, which says an agent is there and when it has gone. Mux
never reads an agent's screen to guess its state.

Every pane's environment carries `MUX_PANE_ID` and `MUX_CTL`, the `muxctl`
beside the Mux that owns the pane. An installed hook is one shell line,
`[ -z "$MUX_PANE_ID" ] || "$MUX_CTL" hook claude Stop`, so it does nothing
outside a Mux pane, names no path an update could leave stale, prints
nothing and always succeeds. `muxctl hook` reads the agent's event and
reports it to the daemon for that pane. Installing touches only Mux's own
entries in `~/.claude/settings.json`, `~/.codex/hooks.json` and
`~/.copilot/hooks/mux.json`, and copies a file beside itself the first time
it changes it.

The daemon keeps one fleet for all its sessions, tells every client of each
change, and writes it to `fleet.json` in the state directory, so an agent
that has ended, or was running when the daemon stopped, is still listed
with the command that picks its session up again. The GUI holds a copy and
draws the fleet view from it: the roster is its own, and the chosen agent's
pane is that pane's ordinary terminal, shown alone, so stepping into it is
the same input path as typing in its tab. A pane of another session has no
terminal in this window, so the view asks the daemon for the end of its
text instead.

## Remote workspaces, tunnels & web gateway

Protocol v13 extends the single framed stream so remote workspaces behave like
local ones without opening sideband ports or extra SSH channels:

- **Host identity & auth**: Each daemon persists a `UUIDv4` in
  `<state_dir>/host-id` and, when `--listen`, `--listen-tailscale`, or
  `--web-listen` is enabled, loads or generates a 32-byte random hex token in
  `<state_dir>/server-token` (all `0600` atomic writes). Non-secret listener
  metadata is written to `<state_dir>/server.json` (mode `0600`, never storing
  the token). Network connections validate `ClientHello::auth_token` in
  constant time before sending `ServerHello` and reject unauthorized clients
  with `ErrorCode::Unauthorized` (`request_id: 0`). Local Unix sockets never
  require a bearer token.
- **Teleport & SSH Compatibility Mode**: Each macOS window attaches to one
  `HostTarget` at a time (`Local` or `Remote(HostEntry)`). Teleporting tears
  down the active client stream, connects to the target (direct TCP for
  `mux://`; direct TCP falling back to `ssh ... muxctl stdio` for
  `tailscale://`; `ssh ... muxctl stdio` for `ssh://`), and reattaches. When a
  host does not run `muxd` (or has `prefer_compat_ssh` set), the window opens
  a local session whose panes spawn `ssh` with `ControlMaster=auto` and
  `ControlPersist=60`, placing control sockets in a `0700` directory kept
  within macOS's `sun_path` limit. After sleep/wake or a dropped link, the
  backend reconnects automatically with `500ms -> 1s -> 2s -> 5s` backoff.
- **Port discovery & TCP tunneling**: Off the main daemon lock, a 3-second
  background poller inspects listening TCP sockets owned by pane descendant
  processes (`lsof -nP -iTCP -sTCP:LISTEN -F pcn` on macOS; `/proc/net/tcp`,
  `/proc/net/tcp6`, and `/proc/<pid>/fd` on Linux) and emits
  `ServerEvent::ListeningPortsChanged`. Forward (`OpenTunnel`) and reverse
  (`StartReverseForward` / `TunnelOpened`) TCP streams multiplex over the
  existing Protocol v13 connection (`TunnelData` sent with
  `UNACKNOWLEDGED_REQUEST_ID` for low latency; capped at 256 active tunnels
  and 64 reverse forwards per connection, cleaned up on disconnect).
- **File staging, remote `@` reads & OSC 52**: `Request::StageFile` streams
  chunked uploads into `<state_dir>/drops/<upload_id>-<filename>` (`drops/`
  mode `0700`, files `0600`, symlinks rejected, 50 MiB file limit, 16
  concurrent uploads max, `.part` files cleaned up on disconnect).
  `Request::ListDirectoryFiles` (up to 50,000 entries, depth 32) and
  `Request::ReadPaneFile` (canonical root containment, symlink-escape guard,
  1 MiB cap) power remote ACP `@` file completion. A streaming 1 MiB-capped
  OSC 52 scanner on PTY output emits `ServerEvent::ClipboardSet` to sync the
  remote clipboard back to the attached desktop client.
- **Tailnet-wide fleet**: Lightweight background watchers connect to online
  native `muxd` peers (and to the local daemon while the window is teleported
  to a remote host), merging remote `FleetEvent` streams into the GUI's fleet
  roster and `Cmd+J` jump resolver.
- **Mobile PWA gateway (`mux-web`)**: When `--web-listen` is configured,
  `muxd` hosts `mux-web` directly in-process over `DaemonWebBackend`, sharing
  the same bearer token. HTTP routes under `/api/v1/*` (except unauthenticated
  `/api/v1/health`) require `Authorization: Bearer` or `Cookie: mux_token=`;
  `/api/v1/ws` upgrades to RFC 6455 WebSockets and supports `AttachMode::VtReplay`
  terminal streaming, live fleet snapshots/events, and approve/prompt actions.

## Agent boundary

Mux behaves as an ACP client analogous to Zed. Codex, Claude Agent, and Gemini
are launch profiles, not bespoke integrations. After initialization, the
adapter stores an application-facing snapshot and translates ACP notifications
into durable timeline events. Model, reasoning effort, and modes come from the
agent's advertised configuration, so the GUI never assumes Codex-specific IDs.
Agent-native slash commands likewise come from ACP's live
`available_commands_update` snapshot and are combined with Mux's small local
lifecycle command set in the composer's keyboard completion overlay. Custom
agents are ordinary `AgentSpec` launch recipes loaded from Zed-compatible
`agent_servers` settings; they use the same ACP adapter and UI as built-ins.

Authentication remains agent-owned. Mux stores the stable auth methods from
`initialize`; when `session/new` returns `auth_required`, it presents those
methods in the agent sheet, sends ACP `authenticate` with the selected method ID, and retries
`session/new`. Credentials never enter Mux IPC or durable agent snapshots.

Tab terminal context is on by default. The GUI adds selected text or visible
viewport text from the other panes as separate, size-bounded ACP content blocks
marked as untrusted terminal data. `@` completion indexes the live working
directory off the render thread (or via `ListDirectoryFiles` / `ReadPaneFile`
on a remote native `muxd` host); chosen files are read asynchronously under
per-file and total size limits and sent as distinct, explicitly untrusted ACP
content blocks. The client advertises only capabilities it actually implements;
agents cannot silently acquire a filesystem or terminal proxy.

See [validated risks and decisions](risks.md) for the pinned Ghostty and ACP
assumptions that need deliberate revalidation during dependency upgrades.
