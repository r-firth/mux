# Remote workspaces, Tailnet & mobile

Mux's daemon runs anywhere macOS or Linux runs. A macOS Mux window can attach
to a remote `muxd` over SSH or directly over your Tailnet, watch coding agents
across every machine in one fleet, forward remote web servers on click, stage
dropped files, and pair with an Android-first Mobile PWA served directly by
`muxd`.

## 1. Run `muxd` on a Mac or Linux server

### Install the daemon and CLI

On macOS, `Mux.app` already includes `muxctl` and its embedded daemon. On
Linux (or a headless Mac server), build only `muxd` and `muxctl`—no GPUI or
Zig toolchain is required:

```sh
cargo build --release -p mux-daemon --bin muxd -p muxctl --bin muxctl
```

Put `target/release/muxd` and `target/release/muxctl` on your `PATH` (for
example `~/.local/bin`). Without `libghostty`, `muxd` runs its pure-Rust VT
replay engine and advertises `VtReplay`, which macOS Mux windows negotiate
automatically on attach.

### Option A: Zero-config over SSH (`muxctl stdio`)

If you already reach the machine over SSH and `muxctl` + `muxd` are on the
remote `PATH`, you do not need to open any TCP port or start `muxd` ahead of
time. When Mux connects over `ssh://`, it runs `muxctl stdio` over the SSH
connection, auto-starts a detached `muxd` on the remote Unix socket if one is
not running, and bridges Protocol v13 frames cleanly over stdin/stdout.

### Option B: Direct TCP on Tailscale & Mobile PWA

To accept direct authenticated connections over your Tailnet (or a specific
interface) and optionally serve the Mobile PWA:

```sh
# Bind native Protocol v13 TCP on this machine's Tailscale IPv4 address (default port 4800)
# and serve the Mobile PWA on port 4801:
muxd --listen-tailscale --web-listen 100.x.y.z:4801
```

Available `muxd` flags:

| Flag | Default | Purpose |
| --- | --- | --- |
| `--state-dir <PATH>` | macOS: `~/Library/Application Support/io.mux.Mux`<br>Linux: `~/.local/share/mux` | Directory for `daemon.sock`, `workspace.json`, `host-id`, `server-token`, `server.json`, and `drops/` |
| `--listen-tailscale` | off | Bind the TCP listener on the local Tailscale IPv4 address (mutually exclusive with `--listen`) |
| `--port <PORT>` | `4800` | Port used with `--listen-tailscale` |
| `--listen <ADDR:PORT>` | off | Bind the TCP listener on an explicit socket address (e.g. `127.0.0.1:4800`) |
| `--web-listen <ADDR:PORT>` | off | Serve the embedded Mobile PWA and `v1` HTTP/WebSocket API (recommended port `4801`) |
| `--auth-token <TOKEN>` | none | Explicit bearer token for TCP and Web listeners (overrides `MUX_AUTH_TOKEN` and `server-token`) |
| `--replay-bytes-per-pane <BYTES>` | `4194304` (4 MiB) | Maximum raw VT replay retained per pane |

### Option C: Enable the embedded server inside `Mux.app` (macOS)

On a Mac running `Mux.app`, you do not need to launch a separate `muxd`
process. Open Settings (`Cmd+,`) and scroll to **tailnet server & mobile pwa**:

- **`share on tailnet`**: enables the embedded daemon's authenticated TCP
  listener (default port `4800`, bound to your Tailscale IPv4 address when
  available, or `127.0.0.1` if Tailscale is down).
- **`mobile pwa`**: serves the embedded Mobile PWA gateway alongside TCP
  (default port `4801`).
- **`mobile pwa link`** (`copy`): copies a one-tap handoff link
  (`http://<host>:<web_port>/#token=<token>`) to your clipboard without
  displaying the raw token. Opening it in mobile Chrome authenticates
  automatically and clears the fragment.
- **`auth token`** (`copy`) / **`rotate token`** (`rotate`): copies
  `<state_dir>/server-token` (creating a `0600` token if absent) or generates a
  fresh 256-bit token and copies it.

The same actions are available from `Cmd+P` (`copy mobile pwa link`,
`copy server auth token`, and `server status`).

Settings are stored under the `server` block in
`~/Library/Application Support/io.mux.Mux/settings.json` (defaults shown):

```json
{
  "server": {
    "enabled": false,
    "listen_tailscale": true,
    "bind_addr": null,
    "tcp_port": 4800,
    "web_enabled": true,
    "web_port": 4801
  }
}
```

Set `bind_addr` to an explicit IP or `ip:port` string to override
`listen_tailscale`. Restart the daemon for listener or token-rotation changes
to take effect; if a network bind fails, the embedded daemon falls back to its
local Unix socket so local Mux always starts.

### Authentication tokens and state files

Whenever `--listen`, `--listen-tailscale`, or `--web-listen` is set without
`--auth-token` or `MUX_AUTH_TOKEN`, `muxd` generates a 32-byte (64-character
hex) random bearer token and writes it atomically to
`<state_dir>/server-token` with mode `0600`. Both the TCP listener and the
Web/PWA listener verify tokens in constant time. Local Unix socket connections
(`daemon.sock`, mode `0600`) never require a token.

Inspect the running server or view/rotate its token with `muxctl server`:

```sh
muxctl server status
muxctl server token
muxctl server token --rotate   # restart muxd afterwards to apply the new token
```

`muxd` also writes non-secret listener metadata (`pid`, `host_id`, `hostname`,
`tcp_listen`, `web_listen`) to `<state_dir>/server.json` (mode `0600`). It
never stores the bearer token in `server.json`.

## 2. Teleport from Mux

Press `Cmd+Shift+H` (or `Cmd+Shift+S`, or click the dot-matrix session name at
the right of the strip) to open the **Teleport sheet**.

The sheet combines three sources into one list, with saved entries taking
precedence:

1. **Sessions on the active host** (plus a `This Mac` row whenever the window
   is attached to a remote host).
2. **Saved hosts** from `<state_dir>/hosts.json` (mode `0600`).
3. **Tailscale peers** discovered automatically via `tailscale status --json`,
   and concrete `Host` aliases parsed read-only from `~/.ssh/config` (including
   safe `Include` files).

Each remote host shows a live status dot, a `mux` (teal) or `ssh` (gold) mode
pill, round-trip latency in milliseconds, session count, and waiting-agent
count in peach.

### Teleport sheet controls

| Keys | Action |
| --- | --- |
| `j` / `k` or Up / Down | Move across sessions and hosts |
| `Return` | Open the chosen session, or teleport this window to the chosen host |
| `Cmd+Return` | Open the chosen remote host in a new Mux window |
| `a` | Add a host inline (`alias uri`, e.g. `studio ssh://ryan@studio`, or a bare URI) |
| `d` | Refresh Tailnet and `~/.ssh/config` discovery and re-probe hosts |
| `l` | Jump straight back to `This Mac` |
| `n` | Start a new session on the active host |
| `r` | Rename the chosen session inline |
| `x` | Confirm inline (`y` / `Return`) to end a session or remove a saved host |
| `Escape`, `Cmd+Shift+H`, or `Cmd+Shift+S` | Close the sheet |

You can also open a window directly on a remote host from the command line:

```sh
open -na Mux.app --args --host studio
# or with an explicit URI:
open -na Mux.app --args --host mux://100.64.0.2:4800
```

While attached to a remote host, the strip's dot-matrix mark reads
`<host> · <session>` beside a status dot and either `<rtt>ms` or `ssh`. If your
Mac sleeps or switches networks, Mux reconnects automatically with backoff
(`500ms -> 1s -> 2s -> 5s`).

### Supported host URIs

| Form | Transport |
| --- | --- |
| `ssh://[user@]host[:port]` | SSH stdio tunnel (`muxctl stdio`), falling back to SSH Compatibility Mode |
| `mux://host[:port]` | Direct TCP + bearer token (defaults to port `4800`) |
| `tailscale://host[:port]` | Direct TCP over Tailnet (defaults to port `4800`), falling back to SSH stdio and SSH Compatibility Mode |
| `host`, `user@host`, `host:port`, `[ipv6]:port` | Treated as an SSH alias or destination |

To save a Tailscale or direct TCP host with its bearer token (and optional ink
`0..3`: Peach, Rose, Teal, Gold):

```sh
muxctl hosts add studio tailscale://studio.tailnet.ts.net --token "$(ssh studio muxctl server token)" --ink 2
```

### SSH Compatibility Mode (Windows & non-Mux boxes)

When a host does not have `muxd` installed (such as a Windows OpenSSH machine,
jump box, or appliance)—or when saved with `--compat-ssh`—Mux opens it in **SSH
Compatibility Mode**. The window attaches to a dedicated local session whose
panes run `ssh` with `ControlMaster=auto`, `ControlPersist=60`, and
`ServerAliveInterval=15` over a private `0700` control socket directory, so
splits and new tabs reuse the authenticated SSH connection immediately.

## 3. Tailnet-wide Agent Fleet

Mux watches the fleet on your Mac and on every online native `muxd` peer in the
background:

- **`Cmd+Shift+A`** opens the unified fleet roster grouped by host and project,
  with agents waiting on you at the top.
- Selecting a remote agent and pressing **`Return`** or **`g`** teleports the
  window straight to that machine, attaches its session, and focuses its pane.
- **`Cmd+J`** jumps from anywhere to the coding agent that began waiting most
  recently—even if it is running on another Tailnet host—teleporting the window
  automatically.

To get full prompt, tool, and permission visibility from Claude Code, Codex, or
Copilot on a remote host, install Mux's hooks on that machine once:

```sh
ssh studio muxctl hooks install
```

## 4. Feels-local remote plumbing

When attached to a remote native `muxd` host, everyday terminal habits stay
local:

### Automatic port forwarding

`muxd` scans listening TCP sockets owned by your pane processes every 3 seconds
(`lsof` on macOS, `/proc/net/tcp` + `/proc/net/tcp6` on Linux) and notifies
connected clients:

- **`Cmd`-click a `localhost:PORT` URL**: Hovering `Cmd` over any `http://` or
  `https://` link targeting `localhost:PORT`, `127.0.0.1:PORT`, `0.0.0.0:PORT`,
  or `[::1]:PORT` shows `forward & open` in the strip. Clicking binds a local
  listener on `127.0.0.1:PORT` (or an ephemeral local port if busy) and opens
  the rewritten `localhost:<local_port>` URL in your browser.
- **Tab `:PORT` badges and strip pills**: Tabs whose panes listen on TCP ports
  show clickable `:PORT` badges (turning sage when forwarded). Unattached
  listening ports appear in the strip; once any forward is active, a sage
  `fwd :PORT` (or `fwd N`) pill appears—click it to stop all active forwards.
- **Command palette (`Cmd+P`)**: Type `forward 3000`, `fwd :8080`, `port 5173`,
  or `:9000` to forward and open any port inline, choose a detected listening
  port row, choose an active `stop <host>:<remote> → localhost:<local>` row,
  or run `forwarded ports` / `stop all port forwards`.
- **CLI forwarding**: Use `muxctl forward -L` / `-R` for scripted or reverse
  tunnels (see [Scriptable `muxctl`](#6-scriptable-muxctl)).

### Remote Finder file drops

Drag files from Finder onto a remote native pane. Instead of pasting a local
macOS path that does not exist on the remote host, Mux uploads each file in
chunks over Protocol v13 into the remote daemon's `<state_dir>/drops/`
directory (`drops/` mode `0700`, files mode `0600`, symlinks refused, up to
50 MiB per file and 16 concurrent uploads) and pastes the shell-escaped remote
paths at the prompt.

### OSC 52 clipboard sync & remote `@` files

- **OSC 52**: Copying in Neovim, tmux, or any remote CLI that emits OSC 52 is
  scanned by `muxd` (capped at 1 MiB) and written to your Mac clipboard, with
  `clipboard synced from <host>` in the strip.
- **Remote ACP `@` completion**: In a native agent pane on a remote host,
  typing `@` lists and reads files from the remote pane's live working
  directory via `muxd` (capped at 1 MiB per file, confined to the pane root
  with symlink-escape checks).

## 5. Android Tailnet Mobile PWA

When `muxd` runs with `--web-listen`, it serves a self-contained, offline-ready
Mobile PWA directly from the binary—no external CDN requests or reverse proxy
required.

### Setup & "Add to Home Screen"

1. On your Mac or Linux host on Tailscale, start `muxd` with `--web-listen`
   bound to its Tailscale IP (for example on port `4801`):

   ```sh
   muxd --listen-tailscale --web-listen 100.x.y.z:4801
   ```

2. Print the bearer token:

   ```sh
   muxctl server token
   ```

3. On your Android phone (connected to the same Tailnet), open Chrome and visit
   `http://<host>.<tailnet>.ts.net:4801/` (or `http://100.x.y.z:4801/`), or
   open the link copied from `Mux.app`'s **Settings** (`Cmd+,`) / `Cmd+P`
   (`copy mobile pwa link`), which carries `#token=<token>` for one-tap login.
4. If you opened the bare URL, paste the bearer token at the auth gate. The PWA
   stores it locally in `localStorage` and connects over HTTP and WebSocket.
5. In Chrome's menu, tap **Add to Home screen** (or **Install app**) to pin Mux
   as a standalone full-screen app.

> Tip: For HTTPS (which also enables browser notifications on Android), front
> the local web listener with `tailscale serve --bg http://127.0.0.1:4801` and
> run `muxd --listen-tailscale --web-listen 127.0.0.1:4801`.

### Mobile views

- **Fleet** (home): Lists coding agents ranked waiting-first with All / Waiting
  / Working / Done filters, recent pane tail lines, one-tap **Approve** /
  **Reject**, and an inline **Send Prompt** box.
- **Sessions**: Lists Tailnet peers and local sessions, lets you create new
  sessions, and jump straight into any tab's pane.
- **Terminal**: Interactive Canvas touch terminal backed by `AttachMode::VtReplay`,
  with pane picker, `A-` / `A+` font controls, scroll-to-live button, and a
  touch accessory bar (`Esc`, `Tab`, latchable `Ctrl`, arrows, `^C`, `^P`,
  `↵`, `Paste`).
- **Ports**: Shows listening TCP ports detected on the host.

### `v1` HTTP & WebSocket API reference

`mux-web` exposes a versioned `v1` JSON API designed to remain stable for both
the embedded PWA and future native Android/mobile clients.

#### Authentication

- `GET /api/v1/health` is always unauthenticated.
- All other `/api/v1/*` HTTP endpoints require `Authorization: Bearer <token>`
  or `Cookie: mux_token=<token>` when `auth_required` is true.
- `GET /api/v1/ws` accepts `Authorization: Bearer <token>`,
  `Cookie: mux_token=<token>`, `?token=<token>` during upgrade, or an initial
  `{"type":"auth","token":"<token>"}` WebSocket JSON message.

#### HTTP endpoints

| Method & path | Request / Query | Response |
| --- | --- | --- |
| `GET /api/v1/health` | — | `{ status, api_version, uptime_secs, auth_required }` |
| `GET /api/v1/info` | — | `{ host_id, hostname, os, arch, mux_version, api_version, auth_required, capabilities }` |
| `GET /api/v1/sessions` | — | `{ sessions: [SessionSummary] }` |
| `POST /api/v1/sessions` | `{ name?, cwd?, command?, cols?, rows? }` | `201` `SessionSummary` |
| `GET /api/v1/fleet` | — | `{ agents: [FleetAgentView], waiting_count }` |
| `POST /api/v1/fleet/{pane_id}/prompt` | `{ text, submit? }` (`submit` defaults `true`) | `{ ok, pane_id, message }` |
| `POST /api/v1/fleet/{pane_id}/approve` | `{ approved, input? }` | `{ ok, pane_id, message }` |
| `GET /api/v1/panes/{pane_id}/text` | `?lines=200` (`1..=2000`) | `{ pane_id, lines, text }` |
| `GET /api/v1/ports` | — | `{ ports: [ListeningPortView] }` |
| `GET /api/v1/hosts` | — | `{ self_host_id, hosts: [HostPeerView] }` |
| `GET /api/v1/ws` | RFC 6455 Upgrade | Bidirectional JSON WebSocket stream |

#### WebSocket messages (`/api/v1/ws`)

All messages are JSON objects tagged by `"type"` (snake_case). Terminal bytes
are base64-encoded in `data_b64` / `replay_b64`.

- **Client -> Server**:
  - `{"type":"auth","token":"..."}`
  - `{"type":"attach_session","session_id":"..."}`
  - `{"type":"attach_pane","pane_id":"..."}`
  - `{"type":"input","pane_id":"...","data_b64":"..."}`
  - `{"type":"resize","pane_id":"...","cols":80,"rows":24}`
  - `{"type":"subscribe_fleet"}`
  - `{"type":"workspace_action","session_id":"...","action":{"kind":"new_tab"|"split_right"|"split_down"|"close_pane"|"focus_pane"|"rename_tab", ...}}`
  - `{"type":"ping","ts":1234}`
- **Server -> Client**:
  - `{"type":"hello","api_version":"v1","host":...,"authenticated":true}`
  - `{"type":"sessions","sessions":[...]}`
  - `{"type":"attached","session":...,"panes":[{"pane":...,"replay_b64":"...","seq":0}]}`
  - `{"type":"pane_output","pane_id":"...","seq":1,"data_b64":"..."}`
  - `{"type":"pane_exited","pane_id":"...","exit_code":0}`
  - `{"type":"fleet_snapshot","agents":[...],"waiting_count":1}`
  - `{"type":"fleet_event","event":{"kind":"updated","agent":...}|{"kind":"removed","pane_id":"..."}}`
  - `{"type":"listening_ports","ports":[...]}`
  - `{"type":"error","code":"...","message":"..."}`
  - `{"type":"pong","ts":1234}`

## 6. Scriptable `muxctl`

Every `muxctl` command accepts global flags anywhere on the command line:

| Global flag | Env fallback | Purpose |
| --- | --- | --- |
| `-H, --host <TARGET>` | `MUX_HOST` | Saved alias, Tailscale peer, `~/.ssh/config` alias, or `ssh://` / `mux://` / `tailscale://` URI (omit for local Unix socket) |
| `--auth-token <TOKEN>` | `MUX_AUTH_TOKEN` | Bearer token for `mux://` or `tailscale://` (falls back to saved host token, or local `server-token` on loopback) |
| `--state-dir <PATH>` | `MUX_SOCKET` | Override local state directory |
| `--json` | — | Machine-readable JSON output |

### Host discovery & registry

```sh
muxctl hosts ls --json
muxctl hosts discover --json
muxctl hosts add gpu mux://100.64.0.9:4800 --label "GPU Box" --token "$TOK" --ink 1
muxctl hosts add winbox ssh://admin@winbox --compat-ssh
muxctl hosts ping gpu --json
muxctl hosts rm winbox
```

### Remote pane automation

```sh
# Check health and host capabilities
muxctl -H gpu health --json

# Create a session, split a pane, run a command and wait for it to finish, then capture output
muxctl -H gpu new --name build --panes 1 --json
muxctl -H gpu split build --axis down --json
muxctl -H gpu run build --wait --timeout-secs 120 -- cargo test --workspace
muxctl -H gpu capture build --lines 200 --json

# Upload a local file to the remote daemon's <state_dir>/drops/
muxctl -H gpu upload ./artifact.tar.gz --json
```

`capture`, `split`, and `run` all accept `--pane <id-or-prefix>` (defaulting to
the active tab's focused pane). `split` accepts `--axis right` (default) or
`--axis down`.

### Ports & TCP forwarding

```sh
# List listening TCP ports on a remote host
muxctl -H gpu ports --json

# Forward remote ports to localhost (-L) and expose a local port on the remote host (-R)
# Format: [bind_addr:]bind_port:target_host:target_port (repeatable; supports [::1] and *:)
muxctl -H gpu forward -L 3000:127.0.0.1:3000 -L 8080:127.0.0.1:8080
muxctl -H gpu forward -R 9000:127.0.0.1:9000 --json
```

### Remote fleet scripting

```sh
muxctl -H gpu fleet list --json
muxctl -H gpu fleet wait --until settled --timeout-secs 600
muxctl -H gpu fleet prompt <pane-id> "run the integration tests" --wait
muxctl -H gpu fleet read <pane-id> --lines 80
muxctl -H gpu fleet events
```

### Server & SSH stdio helpers

```sh
muxctl server status --json     # local daemon status, host_info, listening ports, token presence
muxctl server token             # print (or create with mode 0600) <state_dir>/server-token
muxctl server token --rotate    # generate a new bearer token
muxctl stdio                    # raw stdin/stdout bridge to local daemon.sock (auto-starts muxd)
```
