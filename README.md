<p align="center">
  <img src="assets/logo.png" width="128" alt="Mux logo">
</p>

<h1 align="center">Mux</h1>

<p align="center">
  A native terminal workspace with Ghostty-powered terminals,<br>
  persistent Zellij-style panes, and first-class ACP agents.
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="docs/keybindings.md">Keybindings</a> ·
  <a href="docs/remote.md">Remote &amp; Tailnet</a> ·
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

<p align="center">
  <a href="https://github.com/r-firth/mux/releases/download/media/mux-showreel.mp4"><img src="https://github.com/r-firth/mux/releases/download/media/demo.webp" alt="Mux driven from the keyboard: Neovim splits into a git log and a test run whose pane rings when it finishes, a second tab turns its pane into a Claude Code agent that answers a question about the code, the editor zooms to fill the window and back, and the window quits and reopens with the test build still running" width="1200"></a>
</p>

## What is Mux?

Mux is a terminal application for macOS—not a TUI running inside another
terminal. It combines native [GPUI](https://www.gpui.rs/) rendering,
[libghostty](https://github.com/ghostty-org/ghostty) terminal emulation, and the
small part of Zellij that matters most: panes, tabs, sessions, and familiar
modal keybindings.

A background daemon owns every PTY. Close the window, reopen Mux, and the
shells and programs in your workspace are still running.

Coding agents are part of the workspace too. Mux is an
[Agent Client Protocol](https://agentclientprotocol.com/) client, so Codex and
other ACP-compatible agents can run in native panes with the working directory
and terminal context of the current tab—without turning the terminal into an
IDE.

## Highlights

- Real, independent PTYs in every pane
- Persistent tabs, panes, shells, and agent sessions
- Ghostty-owned terminal parsing, scrollback, input, selection, and mouse modes
- Zellij-style keyboard control that stays out of Vim and shell input
- Teleport to any Mac, Linux box, Tailnet peer, or SSH host from one sheet (`Cmd+Shift+H`), with SSH Compatibility Mode for machines without `muxd`
- Tailnet-wide fleet of the coding agents running in your panes, the ones waiting on you first, with one-key cross-machine jump (`Cmd+J`)
- Automatic port forwarding on `Cmd`-click of remote `localhost:PORT` URLs, clickable tab `:PORT` badges, remote Finder file drops, and OSC 52 clipboard sync
- Codex, Claude Agent, Gemini CLI, and GitHub Copilot CLI through ACP
- Scriptable `muxctl` over Unix sockets, SSH, or TCP (`-H`, `--json`, `hosts`, `ports`, `forward`, `capture`, `split`, `run --wait`, `upload`)
- Embedded Android-first Mobile PWA served by `muxd --web-listen` over Tailscale
- Native, GPU-rendered macOS interface with minimal permanent chrome, paired with a standalone macOS and Linux `muxd` daemon

## Install

Mux currently targets macOS. Download the Apple Silicon or Intel build from
[the latest release](https://github.com/r-firth/mux/releases/latest), unzip it,
and move `Mux.app` to Applications.

To build the current source, install the Xcode command-line tools and clone the
repository. The build script fetches the pinned Zig 0.17.0 toolchain when
needed:

```sh
git clone https://github.com/r-firth/mux.git
cd mux
MUX_ZIG="$(scripts/install-zig-macos.sh)" scripts/bundle-macos.sh
open target/Mux.app
```

The default build is signed locally with an ad-hoc signature, so building Mux
does not require an Apple Developer account. Distribution builds can set
`MUX_CODESIGN_IDENTITY` to a Developer ID Application identity; those builds
enable Hardened Runtime and add a trusted timestamp for notarization.

On Linux (or headless macOS servers), build the standalone daemon and CLI
without GPUI or Zig:

```sh
cargo build --release -p mux-daemon --bin muxd -p muxctl --bin muxctl
```

Mux discovers or starts its per-user daemon automatically. Closing the GUI
does not stop its shells. The daemon also writes the workspace down, so when
it starts again, after a restart of the Mac or an upgrade that replaces it,
the sessions come back: their tabs and splits, names and colours, and each
pane in the directory it was last in, with a fresh shell.

## Keyboard first

| Keys | Action |
| --- | --- |
| `Ctrl+p`, `d` | Split down |
| `Ctrl+p`, `r` | Split right |
| `Ctrl+p`, `a` | Turn the focused pane into an agent pane |
| `Ctrl+t`, `n` | Create a tab |
| `Option` + arrows | Move between panes and across tab edges |
| `Ctrl+p`, `f` | Zoom the focused pane |
| `Ctrl+p`, `x` | Close the focused pane |
| `Cmd+Shift+H` | Teleport: switch sessions or jump to a Tailnet, SSH, or saved host |
| `Cmd+Shift+A` | Show the fleet: every coding agent across this Mac and your Tailnet |
| `Cmd+J` | Go to the agent, or pane, that wants you—teleporting hosts if needed |

Everything else reaches the foreground program normally. See the
[complete keybinding reference](docs/keybindings.md) for pane, resize, tab,
session, and agent controls.

## Native agents

Press `Ctrl+p`, then `a` to turn the focused terminal pane into its tab-local
agent surface. The composer is keyboard-first: Return sends, Shift+Return adds
a line, `/` opens local and agent-advertised command completion, and `@` finds
files from the pane's live working directory. Prompts include bounded snapshots
of the other terminal panes in that tab by default; `/context none` disables
that for subsequent prompts.

`/new` starts another agent session in the same tab. Option+Left/Right moves
through those sessions, then continues into neighboring terminal panes or tabs
at the edge. `Ctrl+a` returns the pane to its terminal without ending the agent,
Escape cancels a running turn, and `/end` ends the selected agent session and
removes it from the session picker.

Mux includes launch profiles for Codex, Claude Agent, Gemini CLI, and GitHub
Copilot CLI. Custom ACP agents use the same `agent_servers` shape as Zed. Add an
entry to `~/Library/Application Support/io.mux.Mux/settings.json`, then restart
Mux:

```json
{
  "agent_servers": {
    "my-agent": {
      "type": "custom",
      "command": "/absolute/path/to/my-agent",
      "args": ["--acp"],
      "env": { "OPTIONAL_VARIABLE": "value" }
    }
  }
}
```

The command must be an ACP server that communicates over standard input and
output. Custom profiles appear alongside the built-ins in Settings and work
with `/new my-agent [cwd]`.

## The fleet

An agent's own interface works in Mux as it does anywhere: run `claude`,
`codex` or `copilot` from a shell in any pane. Mux follows each one where it
runs, across this Mac and any online Tailnet peer running `muxd`.
`Cmd+Shift+A` shows them all, grouped by host and project, with what each was
asked and whether it is working, done or waiting on you, beside the chosen
agent's live pane. Return steps into that pane to answer it (or teleports the
window there if the agent runs on another machine), Tab goes to the next agent
that waits, and `Cmd+J` goes straight to one from anywhere. `v` shows every
agent's live pane at once in a grid, the waiting ones first and calling in
peach.

Press `h` in the fleet, or run `muxctl hooks install`, to put Mux's hooks
into Claude Code, Codex and Copilot, so each reports its prompts, tools and
requests for permission. The hooks do nothing outside a Mux pane and come
out again with `muxctl hooks uninstall`. An agent without hooks is still
listed, with what its notifications say. `muxctl fleet` lists the agents,
waits on them, prompts them and reads them from a script.

## Remote workspaces, Tailnet & mobile

Any Mac or Linux machine running `muxd` can serve persistent workspaces over
SSH (`muxctl stdio`) or direct authenticated TCP on your Tailnet
(`muxd --listen-tailscale`). Press `Cmd+Shift+H` (or `Cmd+Shift+S`, or click
the dot-matrix session name in the strip) to open the Teleport sheet: sessions
on the current host, Tailscale peers discovered automatically, `~/.ssh/config`
hosts, and saved hosts sit in one list. Press Return to teleport the window in
place, or `Cmd+Return` to open a host in a new window. Hosts without `muxd`
(such as Windows OpenSSH boxes) open in SSH Compatibility Mode over a reused
OpenSSH `ControlMaster` connection.

Remote sessions keep the small local conveniences: `Cmd`-clicking a
`localhost:PORT` URL forwards the port automatically and opens it in your
browser, tabs show clickable `:PORT` badges for listening services, files
dropped from Finder upload to the remote host and paste their staged paths,
and OSC 52 copies straight to your Mac clipboard.

Pass `--web-listen` to `muxd` to serve the embedded Android-first Mobile PWA
and versioned HTTP/WebSocket API over your Tailnet, so you can approve waiting
agents, send prompts, inspect ports, or open a touch terminal from your phone.
Everything in the daemon is also scriptable remotely with `muxctl -H <host> --json`.

See the [Remote, Tailnet & Mobile guide](docs/remote.md) for server setup,
port forwarding, mobile PWA installation, and `muxctl` automation.

## Development

The workspace uses the Rust toolchain pinned in `rust-toolchain.toml`.

```sh
cargo fmt --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
```

Product builds and native terminal tests also require the pinned Zig toolchain.
See [CONTRIBUTING.md](CONTRIBUTING.md) for the complete checks and release
workflow.

## License

[Apache 2.0](LICENSE)
