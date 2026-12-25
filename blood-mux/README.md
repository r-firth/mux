# Mux / Blood rewrite

Experimental independent implementation, based on the Rust `mux-everywhere`
snapshot `45c82c653304cb2f608f094026bf5f4943b7878a`. The Rust build remains
canonical; nothing here replaces a running Mux daemon, reads existing Mux state,
or opens a listener. The target is feature parity with the latest Rust branch,
not a simplified terminal demo. No Rust runtime is linked into this library.

## First milestone

- `lib.blood`: pane split trees, ordered traversal, directional insertion,
  removal with sibling promotion, equalization by axis, and vacant-slot reuse.
  Local numeric IDs are provisional until the original UUID wire identity is ported.
- `framing.blood`: Mux v13's four-byte big-endian length envelope and 16 MiB
  limit; incremental one-frame-at-a-time reader retains partial headers and
  payloads, and rejects oversize frames before allocating payload memory.
  Postcard message serialization itself has **not** been ported.
- `terminal.blood`: owns a real pseudo-terminal using Blood's pinned upstream
  `pty` package, exposes ordered output chunks, bounded reads, input, resize, EOF
  and explicit process reaping. POSIX integration test launches a shell, changes
  its window size, supplies input, verifies returned bytes and exit status.
  No persistent daemon or VT emulation has been implemented yet.

## Build and verify

Install [Blood](https://github.com/anomalyco/blood/releases/tag/v0.0.21) 0.0.21
and Clang 16+; the package lock pins the upstream PTY dependency. On Linux/macOS:

```sh
cd blood-mux
blood pkg fetch
blood check
blood test
blood test --release
blood lint
blood test --engine vm layout_tests.blood framing_tests.blood
```

The native PTY test is POSIX-specific and skipped on other targets, so Windows
and macOS must still be tested independently. The compiler is pre-alpha; keep
this branch isolated. Terminal capabilities are explicit: the PTY dependency
needs its pinned platform FFI to implement the native OS primitives. Its own
C shim is used on POSIX, while upstream supplies a ConPTY backend on Windows.
The application code in this milestone is written in Blood.

## Next milestones (dependency order)

1. **Core parity:** UUID identities, sessions/tabs, directional focus, resize,
   zoom, keymaps, persisted workspace schema and deterministic Rust/Blood
   differential fixtures. Preserve layout and input ordering contracts.
2. **Wire parity:** exact Postcard schema + v13 hello and capability negotiation;
   generated Rust golden frames, malformed-input fuzzing, cross-version handling.
   Framing alone does not make the Blood daemon compatible yet.
3. **Real daemon:** Unix sockets, daemon-owned PTYs, ordered replay and attach
   cursors, multi-client attach/detach, bounded output retention, isolated state
   directory, restart recovery, process cleanup. Then make existing `muxctl`
   connect to the Blood daemon without weakening authentication.
4. **Terminal & UI:** keep Ghostty's proven VT/checkpoint behavior through a
   narrow Blood FFI boundary; evaluate Blood's native `ui` GPU renderer against
   the existing desktop interface. Reuse existing mobile web assets until their
   backend is compatible. Validate Linux first and then native macOS/Windows
   with real keyboard/input methods, scrollback, terminal workloads and frame
   timings; no claim of cross-platform UI parity before native validation.
5. **Distributed features:** remote SSH/Tailnet, protected network listeners,
   port tunnels, file staging, ACP sessions and fleet hooks, mobile HTTP/WS.
   Adversarial auth tests precede exposing any network listener.

Do not deploy this experiment over existing user sessions. Measure cold start,
idle RAM, throughput, input-to-render latency and correctness versus the same
Rust snapshot before deciding whether to replace a stable component.
