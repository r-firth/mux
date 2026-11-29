//! In-memory mock [`WebBackend`] for standalone PWA development, demos, and integration tests.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;

use crate::api::{
    API_VERSION, ActionResponse, AgentKind, ApproveRequest, AttachedPane, CreateSessionRequest,
    FleetAgentView, FleetEventKind, FleetNeed, FleetResponse, FleetState, HostInfoResponse,
    HostPeerView, HostsResponse, ListeningPortView, PaneSummary, PaneTextResponse, PromptRequest,
    SessionSummary, TabInk, TabSummary, WorkspaceActionKind,
};
use crate::crypto::base64_encode;
use crate::{BackendError, BackendEvent, BoxFuture, WebBackend};

struct PaneBuffer {
    replay: Vec<u8>,
    lines: Vec<String>,
    pending_line: String,
    seq: u64,
}

impl PaneBuffer {
    fn new(initial_ansi: &str, plain_lines: &[&str]) -> Self {
        Self {
            replay: initial_ansi.as_bytes().to_vec(),
            lines: plain_lines.iter().map(|s| (*s).to_owned()).collect(),
            pending_line: String::new(),
            seq: 1,
        }
    }

    fn append_output(&mut self, bytes: &[u8]) -> u64 {
        self.replay.extend_from_slice(bytes);
        if self.replay.len() > 128 * 1024 {
            let excess = self.replay.len() - 128 * 1024;
            self.replay.drain(..excess);
        }
        let text = String::from_utf8_lossy(bytes);
        for line in text.replace('\r', "").split('\n') {
            if !line.is_empty() {
                self.lines.push(strip_ansi_basic(line));
            }
        }
        if self.lines.len() > 1000 {
            let excess = self.lines.len() - 1000;
            self.lines.drain(..excess);
        }
        self.seq = self.seq.saturating_add(1);
        self.seq
    }
}

struct MockState {
    sessions: Vec<SessionSummary>,
    fleet: Vec<FleetAgentView>,
    panes: HashMap<String, PaneBuffer>,
    ports: Vec<ListeningPortView>,
    hosts: Vec<HostPeerView>,
    next_id: u64,
}

/// Thread-safe in-memory backend implementing [`WebBackend`] with realistic
/// coding-agent fleet cards, interactive mock shell panes, ports, and tailnet peers.
pub struct MockBackend {
    state: Mutex<MockState>,
    events: broadcast::Sender<BackendEvent>,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockBackend {
    /// Construct a mock backend pre-populated with realistic Mux sessions, fleet agents,
    /// listening ports, and Tailnet peer hosts.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn new() -> Self {
        let now = now_ms();
        let sessions = vec![
            SessionSummary {
                id: "sess-1".to_owned(),
                name: "mux-everywhere".to_owned(),
                active_tab_id: Some("tab-1".to_owned()),
                created_ms: now.saturating_sub(3_600_000),
                tabs: vec![
                    TabSummary {
                        id: "tab-1".to_owned(),
                        title: "fleet-wave1".to_owned(),
                        ink: TabInk::Peach,
                        active: true,
                        panes: vec![
                            PaneSummary {
                                id: "pane-1".to_owned(),
                                session_id: "sess-1".to_owned(),
                                tab_id: "tab-1".to_owned(),
                                title: "claude · mux".to_owned(),
                                cwd: "~/src/mux".to_owned(),
                                program: Some("claude".to_owned()),
                                cols: 100,
                                rows: 32,
                                active: true,
                                agent_state: Some(FleetState::Blocked),
                            },
                            PaneSummary {
                                id: "pane-2".to_owned(),
                                session_id: "sess-1".to_owned(),
                                tab_id: "tab-1".to_owned(),
                                title: "claude · mux-web".to_owned(),
                                cwd: "~/src/mux/crates/mux-web".to_owned(),
                                program: Some("claude".to_owned()),
                                cols: 100,
                                rows: 32,
                                active: false,
                                agent_state: Some(FleetState::Working),
                            },
                        ],
                    },
                    TabSummary {
                        id: "tab-2".to_owned(),
                        title: "shell".to_owned(),
                        ink: TabInk::Teal,
                        active: false,
                        panes: vec![PaneSummary {
                            id: "pane-3".to_owned(),
                            session_id: "sess-1".to_owned(),
                            tab_id: "tab-2".to_owned(),
                            title: "zsh · ~/src/mux".to_owned(),
                            cwd: "~/src/mux".to_owned(),
                            program: Some("zsh".to_owned()),
                            cols: 100,
                            rows: 32,
                            active: true,
                            agent_state: None,
                        }],
                    },
                ],
            },
            SessionSummary {
                id: "sess-2".to_owned(),
                name: "infra".to_owned(),
                active_tab_id: Some("tab-3".to_owned()),
                created_ms: now.saturating_sub(7_200_000),
                tabs: vec![TabSummary {
                    id: "tab-3".to_owned(),
                    title: "relay".to_owned(),
                    ink: TabInk::Gold,
                    active: true,
                    panes: vec![
                        PaneSummary {
                            id: "pane-4".to_owned(),
                            session_id: "sess-2".to_owned(),
                            tab_id: "tab-3".to_owned(),
                            title: "codex · tailnet-relay".to_owned(),
                            cwd: "~/src/tailnet-relay".to_owned(),
                            program: Some("codex".to_owned()),
                            cols: 96,
                            rows: 30,
                            active: true,
                            agent_state: Some(FleetState::Blocked),
                        },
                        PaneSummary {
                            id: "pane-5".to_owned(),
                            session_id: "sess-2".to_owned(),
                            tab_id: "tab-3".to_owned(),
                            title: "copilot · billing-api".to_owned(),
                            cwd: "~/src/billing-api".to_owned(),
                            program: Some("copilot".to_owned()),
                            cols: 96,
                            rows: 30,
                            active: false,
                            agent_state: Some(FleetState::Done),
                        },
                    ],
                }],
            },
        ];

        let fleet = vec![
            FleetAgentView {
                pane_id: "pane-1".to_owned(),
                session_id: "sess-1".to_owned(),
                session_name: "mux-everywhere".to_owned(),
                host_id: "host-mac-studio".to_owned(),
                host_name: "mac-studio".to_owned(),
                project: "mux".to_owned(),
                cwd: "~/src/mux".to_owned(),
                kind: AgentKind::Claude,
                kind_label: AgentKind::Claude.label().to_owned(),
                state: FleetState::Blocked,
                need: Some(FleetNeed::Permission),
                task: Some("Upgrade IPC protocol to v13 with VtReplay".to_owned()),
                activity: Some("Bash: cargo test --workspace".to_owned()),
                message: Some("Allow running: cargo test --workspace --all-targets?".to_owned()),
                tail: vec![
                    "Updated crates/mux-protocol/src/lib.rs (+142 -12)".to_owned(),
                    "Updated crates/mux-client/src/transport.rs (+218 -34)".to_owned(),
                    "? Allow Bash(cargo test --workspace --all-targets) [y/n]".to_owned(),
                ],
                since_ms: now.saturating_sub(42_000),
                started_ms: now.saturating_sub(920_000),
                turns: 6,
            },
            FleetAgentView {
                pane_id: "pane-4".to_owned(),
                session_id: "sess-2".to_owned(),
                session_name: "infra".to_owned(),
                host_id: "host-gpu-linux".to_owned(),
                host_name: "gpu-linux".to_owned(),
                project: "tailnet-relay".to_owned(),
                cwd: "~/src/tailnet-relay".to_owned(),
                kind: AgentKind::Codex,
                kind_label: AgentKind::Codex.label().to_owned(),
                state: FleetState::Blocked,
                need: Some(FleetNeed::Question),
                task: Some("Wire reverse TCP tunnel forwarding".to_owned()),
                activity: Some("Waiting for design choice".to_owned()),
                message: Some(
                    "Should reverse forwards bind 127.0.0.1 only or expose tailnet IP?".to_owned(),
                ),
                tail: vec![
                    "src/tunnel.rs: added multiplexed framing with backpressure".to_owned(),
                    "Question: bind 127.0.0.1 only by default? (y/n)".to_owned(),
                ],
                since_ms: now.saturating_sub(118_000),
                started_ms: now.saturating_sub(1_400_000),
                turns: 4,
            },
            FleetAgentView {
                pane_id: "pane-2".to_owned(),
                session_id: "sess-1".to_owned(),
                session_name: "mux-everywhere".to_owned(),
                host_id: "host-mac-studio".to_owned(),
                host_name: "mac-studio".to_owned(),
                project: "mux-web".to_owned(),
                cwd: "~/src/mux/crates/mux-web".to_owned(),
                kind: AgentKind::Claude,
                kind_label: AgentKind::Claude.label().to_owned(),
                state: FleetState::Working,
                need: None,
                task: Some("Build embedded Android-first Mobile PWA".to_owned()),
                activity: Some("Editing assets/terminal.js — VT100 truecolor canvas".to_owned()),
                message: Some("Implementing scrollback + sticky touch accessory bar".to_owned()),
                tail: vec![
                    "crates/mux-web/src/ws.rs: RFC 6455 handshake + fragmentation OK".to_owned(),
                    "crates/mux-web/assets/terminal.js: writing SGR 256/truecolor...".to_owned(),
                ],
                since_ms: now.saturating_sub(15_000),
                started_ms: now.saturating_sub(540_000),
                turns: 9,
            },
            FleetAgentView {
                pane_id: "pane-5".to_owned(),
                session_id: "sess-2".to_owned(),
                session_name: "infra".to_owned(),
                host_id: "host-mac-studio".to_owned(),
                host_name: "mac-studio".to_owned(),
                project: "billing-api".to_owned(),
                cwd: "~/src/billing-api".to_owned(),
                kind: AgentKind::Copilot,
                kind_label: AgentKind::Copilot.label().to_owned(),
                state: FleetState::Done,
                need: None,
                task: Some("Audit SQL query bindings".to_owned()),
                activity: None,
                message: Some(
                    "Converted 14 queries to parameterized statements; 82/82 tests green."
                        .to_owned(),
                ),
                tail: vec![
                    "test result: ok. 82 passed; 0 failed; 0 ignored".to_owned(),
                    "All done. Ready for review.".to_owned(),
                ],
                since_ms: now.saturating_sub(305_000),
                started_ms: now.saturating_sub(1_850_000),
                turns: 3,
            },
        ];

        let mut panes = HashMap::new();
        panes.insert(
            "pane-1".to_owned(),
            PaneBuffer::new(
                "\x1b[1;38;2;242;154;107m● Claude Code\x1b[0m \x1b[2m~/src/mux\x1b[0m\r\n\
                 \x1b[38;2;63;179;181m✓\x1b[0m Updated crates/mux-protocol/src/lib.rs (+142 -12)\r\n\
                 \x1b[38;2;63;179;181m✓\x1b[0m Updated crates/mux-client/src/transport.rs (+218 -34)\r\n\r\n\
                 \x1b[1;38;2;242;154;107m? Permission requested\x1b[0m\r\n\
                 \x1b[2m  cmd:\x1b[0m \x1b[1mcargo test --workspace --all-targets\x1b[0m\r\n\
                 \x1b[38;2;216;163;92m❯\x1b[0m Allow? [y/n] ",
                &[
                    "● Claude Code ~/src/mux",
                    "✓ Updated crates/mux-protocol/src/lib.rs (+142 -12)",
                    "✓ Updated crates/mux-client/src/transport.rs (+218 -34)",
                    "? Permission requested: cargo test --workspace --all-targets [y/n]",
                ],
            ),
        );
        panes.insert(
            "pane-2".to_owned(),
            PaneBuffer::new(
                "\x1b[1;38;2;63;179;181m◐ Claude Code\x1b[0m \x1b[2m~/src/mux/crates/mux-web\x1b[0m\r\n\
                 \x1b[2m  [1/3]\x1b[0m src/http.rs + src/ws.rs RFC 6455 codec\r\n\
                 \x1b[2m  [2/3]\x1b[0m assets/terminal.js VT100 + 256/truecolor canvas\r\n\
                 \x1b[38;2;242;154;107m❯\x1b[0m ",
                &[
                    "◐ Claude Code ~/src/mux/crates/mux-web",
                    "  [1/3] src/http.rs + src/ws.rs RFC 6455 codec",
                    "  [2/3] assets/terminal.js VT100 + 256/truecolor canvas",
                ],
            ),
        );
        panes.insert(
            "pane-3".to_owned(),
            PaneBuffer::new(
                "\x1b[38;2;242;154;107mmux\x1b[0m \x1b[2m~/src/mux\x1b[0m \x1b[38;2;63;179;181mmain\x1b[0m\r\n\
                 Type \x1b[1mhelp\x1b[0m, \x1b[1mcolors\x1b[0m, \x1b[1mls\x1b[0m, or \x1b[1mclear\x1b[0m.\r\n\
                 \x1b[38;2;242;154;107m❯\x1b[0m ",
                &[
                    "mux ~/src/mux main",
                    "Type help, colors, ls, or clear.",
                    "❯ ",
                ],
            ),
        );
        panes.insert(
            "pane-4".to_owned(),
            PaneBuffer::new(
                "\x1b[1;38;2;216;163;92m● Codex\x1b[0m \x1b[2mgpu-linux · ~/src/tailnet-relay\x1b[0m\r\n\
                 \x1b[38;2;63;179;181m✓\x1b[0m src/tunnel.rs multiplexed framing ready\r\n\
                 \x1b[1;38;2;242;154;107m? Question\x1b[0m Bind 127.0.0.1 only by default? [y/n] ",
                &[
                    "● Codex gpu-linux · ~/src/tailnet-relay",
                    "✓ src/tunnel.rs multiplexed framing ready",
                    "? Question: Bind 127.0.0.1 only by default? [y/n]",
                ],
            ),
        );
        panes.insert(
            "pane-5".to_owned(),
            PaneBuffer::new(
                "\x1b[1;38;2;63;179;181m✓ Copilot\x1b[0m \x1b[2m~/src/billing-api\x1b[0m\r\n\
                 test result: \x1b[32mok\x1b[0m. 82 passed; 0 failed; 0 ignored\r\n\
                 \x1b[38;2;216;163;92m❯\x1b[0m ",
                &[
                    "✓ Copilot ~/src/billing-api",
                    "test result: ok. 82 passed; 0 failed; 0 ignored",
                ],
            ),
        );

        let ports = vec![
            ListeningPortView {
                port: 3000,
                bind_addr: "127.0.0.1".to_owned(),
                pid: Some(41820),
                process_name: Some("next-server".to_owned()),
                pane_id: Some("pane-3".to_owned()),
                url: "http://127.0.0.1:3000".to_owned(),
            },
            ListeningPortView {
                port: 5173,
                bind_addr: "0.0.0.0".to_owned(),
                pid: Some(42105),
                process_name: Some("vite".to_owned()),
                pane_id: Some("pane-2".to_owned()),
                url: "http://127.0.0.1:5173".to_owned(),
            },
            ListeningPortView {
                port: 4801,
                bind_addr: "100.64.0.12".to_owned(),
                pid: Some(1204),
                process_name: Some("muxd".to_owned()),
                pane_id: None,
                url: "http://100.64.0.12:4801".to_owned(),
            },
            ListeningPortView {
                port: 8080,
                bind_addr: "127.0.0.1".to_owned(),
                pid: Some(44912),
                process_name: Some("billing-api".to_owned()),
                pane_id: Some("pane-5".to_owned()),
                url: "http://127.0.0.1:8080".to_owned(),
            },
        ];

        let hosts = vec![
            HostPeerView {
                host_id: "host-mac-studio".to_owned(),
                name: "mac-studio".to_owned(),
                hostname: "mac-studio.tail42.ts.net".to_owned(),
                tailnet_ip: Some("100.64.0.12".to_owned()),
                dns_name: Some("mac-studio.tail42.ts.net".to_owned()),
                pwa_url: Some("http://100.64.0.12:4801/".to_owned()),
                online: true,
                is_self: true,
                os: Some("macos".to_owned()),
                waiting_agents: 1,
                sessions_count: 2,
            },
            HostPeerView {
                host_id: "host-gpu-linux".to_owned(),
                name: "gpu-linux".to_owned(),
                hostname: "gpu-linux.tail42.ts.net".to_owned(),
                tailnet_ip: Some("100.64.0.29".to_owned()),
                dns_name: Some("gpu-linux.tail42.ts.net".to_owned()),
                pwa_url: Some("http://100.64.0.29:4801/".to_owned()),
                online: true,
                is_self: false,
                os: Some("linux".to_owned()),
                waiting_agents: 1,
                sessions_count: 3,
            },
            HostPeerView {
                host_id: "host-build-arm64".to_owned(),
                name: "build-arm64".to_owned(),
                hostname: "build-arm64.tail42.ts.net".to_owned(),
                tailnet_ip: Some("100.64.0.44".to_owned()),
                dns_name: Some("build-arm64.tail42.ts.net".to_owned()),
                pwa_url: Some("http://100.64.0.44:4801/".to_owned()),
                online: true,
                is_self: false,
                os: Some("linux".to_owned()),
                waiting_agents: 0,
                sessions_count: 1,
            },
            HostPeerView {
                host_id: "host-dev-vm".to_owned(),
                name: "dev-vm".to_owned(),
                hostname: "dev-vm.tail42.ts.net".to_owned(),
                tailnet_ip: Some("100.64.0.88".to_owned()),
                dns_name: Some("dev-vm.tail42.ts.net".to_owned()),
                pwa_url: Some("http://100.64.0.88:4801/".to_owned()),
                online: false,
                is_self: false,
                os: Some("linux".to_owned()),
                waiting_agents: 0,
                sessions_count: 0,
            },
        ];

        let (events, _) = broadcast::channel(256);
        Self {
            state: Mutex::new(MockState {
                sessions,
                fleet,
                panes,
                ports,
                hosts,
                next_id: 100,
            }),
            events,
        }
    }

    fn emit(&self, event: BackendEvent) {
        let _ = self.events.send(event);
    }

    fn handle_shell_line(line: &str) -> String {
        let cmd = line.trim();
        match cmd {
            "" => String::new(),
            "help" => concat!(
                "\x1b[1;38;2;242;154;107mMux Mock Shell\x1b[0m\r\n",
                "  help    show commands\r\n",
                "  colors  print ANSI 16/256/truecolor swatch\r\n",
                "  ls      list workspace crates\r\n",
                "  clear   clear terminal screen\r\n",
            )
            .to_owned(),
            "ls" => concat!(
                "\x1b[38;2;63;179;181mcrates/mux-protocol\x1b[0m  ",
                "\x1b[38;2;63;179;181mcrates/mux-client\x1b[0m  ",
                "\x1b[38;2;242;154;107mcrates/mux-web\x1b[0m  ",
                "\x1b[38;2;216;163;92mcrates/mux-fleet\x1b[0m\r\n",
            )
            .to_owned(),
            "clear" => "\x1b[2J\x1b[H".to_owned(),
            "colors" => concat!(
                "\x1b[1mWarm Slabs:\x1b[0m ",
                "\x1b[48;2;242;154;107;30m PEACH \x1b[0m ",
                "\x1b[48;2;208;112;139;30m ROSE \x1b[0m ",
                "\x1b[48;2;63;179;181;30m TEAL \x1b[0m ",
                "\x1b[48;2;216;163;92;30m GOLD \x1b[0m\r\n",
                "\x1b[3mitalic\x1b[0m \x1b[4munderline\x1b[0m \x1b[7minverse\x1b[0m \x1b[38;5;214m256-color\x1b[0m\r\n",
            )
            .to_owned(),
            other => format!("echo: {other}\r\n"),
        }
    }
}

impl WebBackend for MockBackend {
    fn host_info(&self, auth_required: bool) -> BoxFuture<'_, HostInfoResponse> {
        Box::pin(async move {
            HostInfoResponse {
                host_id: "host-mac-studio".to_owned(),
                hostname: "mac-studio.tail42.ts.net".to_owned(),
                os: std::env::consts::OS.to_owned(),
                arch: std::env::consts::ARCH.to_owned(),
                mux_version: env!("CARGO_PKG_VERSION").to_owned(),
                api_version: API_VERSION.to_owned(),
                auth_required,
                capabilities: vec![
                    "vt_replay".to_owned(),
                    "fleet_events".to_owned(),
                    "port_forwarding".to_owned(),
                    "tailnet_hosts".to_owned(),
                ],
            }
        })
    }

    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionSummary>, BackendError>> {
        Box::pin(async move {
            let guard = self
                .state
                .lock()
                .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
            Ok(guard.sessions.clone())
        })
    }

    fn create_session(
        &self,
        req: CreateSessionRequest,
    ) -> BoxFuture<'_, Result<SessionSummary, BackendError>> {
        Box::pin(async move {
            let (created, all_sessions) = {
                let mut guard = self
                    .state
                    .lock()
                    .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
                guard.next_id += 1;
                let id_num = guard.next_id;
                let session_id = format!("sess-{id_num}");
                let tab_id = format!("tab-{id_num}");
                let pane_id = format!("pane-{id_num}");
                let name = req
                    .name
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("session-{id_num}"));
                let cwd = req
                    .cwd
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "~".to_owned());
                let cols = req.cols.unwrap_or(80).clamp(20, 400);
                let rows = req.rows.unwrap_or(24).clamp(6, 200);
                let ink = match guard.sessions.len() % 4 {
                    0 => TabInk::Peach,
                    1 => TabInk::Rose,
                    2 => TabInk::Teal,
                    _ => TabInk::Gold,
                };
                let session = SessionSummary {
                    id: session_id.clone(),
                    name: name.clone(),
                    active_tab_id: Some(tab_id.clone()),
                    created_ms: now_ms(),
                    tabs: vec![TabSummary {
                        id: tab_id.clone(),
                        title: name.clone(),
                        ink,
                        active: true,
                        panes: vec![PaneSummary {
                            id: pane_id.clone(),
                            session_id: session_id.clone(),
                            tab_id,
                            title: format!("zsh · {cwd}"),
                            cwd: cwd.clone(),
                            program: req.command.or_else(|| Some("zsh".to_owned())),
                            cols,
                            rows,
                            active: true,
                            agent_state: None,
                        }],
                    }],
                };
                let banner = format!(
                    "\x1b[38;2;242;154;107mmux\x1b[0m session \x1b[1m{name}\x1b[0m ({cwd})\r\n\x1b[38;2;242;154;107m❯\x1b[0m "
                );
                guard.panes.insert(
                    pane_id,
                    PaneBuffer::new(&banner, &[&format!("mux session {name} ({cwd})"), "❯ "]),
                );
                guard.sessions.push(session.clone());
                (session, guard.sessions.clone())
            };
            self.emit(BackendEvent::SessionsChanged(all_sessions));
            Ok(created)
        })
    }

    fn attach_session(
        &self,
        session_id: &str,
    ) -> BoxFuture<'_, Result<(SessionSummary, Vec<AttachedPane>), BackendError>> {
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let guard = self
                .state
                .lock()
                .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
            let session = guard
                .sessions
                .iter()
                .find(|s| s.id == session_id)
                .cloned()
                .ok_or_else(|| BackendError::NotFound(format!("session {session_id} not found")))?;
            let mut attached = Vec::new();
            for tab in &session.tabs {
                for pane in &tab.panes {
                    let (replay_b64, seq) = guard.panes.get(&pane.id).map_or_else(
                        || (String::new(), 0),
                        |buf| (base64_encode(&buf.replay), buf.seq),
                    );
                    attached.push(AttachedPane {
                        pane: pane.clone(),
                        replay_b64,
                        seq,
                    });
                }
            }
            Ok((session, attached))
        })
    }

    fn attach_pane(
        &self,
        pane_id: &str,
    ) -> BoxFuture<'_, Result<(SessionSummary, Vec<AttachedPane>), BackendError>> {
        let pane_id = pane_id.to_owned();
        Box::pin(async move {
            let guard = self
                .state
                .lock()
                .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
            for session in &guard.sessions {
                for tab in &session.tabs {
                    if let Some(pane) = tab.panes.iter().find(|p| p.id == pane_id) {
                        let (replay_b64, seq) = guard.panes.get(&pane.id).map_or_else(
                            || (String::new(), 0),
                            |buf| (base64_encode(&buf.replay), buf.seq),
                        );
                        return Ok((
                            session.clone(),
                            vec![AttachedPane {
                                pane: pane.clone(),
                                replay_b64,
                                seq,
                            }],
                        ));
                    }
                }
            }
            Err(BackendError::NotFound(format!("pane {pane_id} not found")))
        })
    }

    fn write_input(&self, pane_id: &str, bytes: &[u8]) -> BoxFuture<'_, Result<(), BackendError>> {
        let pane_id = pane_id.to_owned();
        let input = bytes.to_vec();
        Box::pin(async move {
            let mut emitted_output = Vec::new();
            let mut updated_agent = None;

            {
                let mut guard = self
                    .state
                    .lock()
                    .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
                let Some(buf) = guard.panes.get_mut(&pane_id) else {
                    return Err(BackendError::NotFound(format!("pane {pane_id} not found")));
                };

                let mut echo = Vec::new();
                for &b in &input {
                    match b {
                        b'\r' | b'\n' => {
                            let line = std::mem::take(&mut buf.pending_line);
                            echo.extend_from_slice(b"\r\n");
                            let reply = Self::handle_shell_line(&line);
                            echo.extend_from_slice(reply.as_bytes());
                            echo.extend_from_slice(b"\x1b[38;2;242;154;107m\xe2\x9d\xaf\x1b[0m ");
                        }
                        0x7f | 0x08 => {
                            if buf.pending_line.pop().is_some() {
                                echo.extend_from_slice(b"\x08 \x08");
                            }
                        }
                        0x03 => {
                            buf.pending_line.clear();
                            echo.extend_from_slice(
                                b"^C\r\n\x1b[38;2;242;154;107m\xe2\x9d\xaf\x1b[0m ",
                            );
                        }
                        0x0c => {
                            echo.extend_from_slice(
                                b"\x1b[2J\x1b[H\x1b[38;2;242;154;107m\xe2\x9d\xaf\x1b[0m ",
                            );
                        }
                        0x20..=0x7e => {
                            buf.pending_line.push(b as char);
                            echo.push(b);
                        }
                        _ => {}
                    }
                }
                if !echo.is_empty() {
                    let seq = buf.append_output(&echo);
                    emitted_output.push((seq, echo));
                }

                // If typing into a blocked agent pane, move it to Working.
                if let Some(agent) = guard.fleet.iter_mut().find(|a| a.pane_id == pane_id)
                    && agent.state == FleetState::Blocked
                    && input.iter().any(|&b| b == b'\r' || b == b'\n')
                {
                    agent.state = FleetState::Working;
                    agent.need = None;
                    agent.activity = Some("Running after interactive terminal input".to_owned());
                    agent.since_ms = now_ms();
                    updated_agent = Some(agent.clone());
                }
            }

            for (seq, data) in emitted_output {
                self.emit(BackendEvent::PaneOutput {
                    pane_id: pane_id.clone(),
                    seq,
                    data,
                });
            }
            if let Some(agent) = updated_agent {
                self.emit(BackendEvent::FleetEvent(FleetEventKind::Updated {
                    agent: Box::new(agent),
                }));
            }
            Ok(())
        })
    }

    fn resize_pane(
        &self,
        pane_id: &str,
        cols: u16,
        rows: u16,
    ) -> BoxFuture<'_, Result<(), BackendError>> {
        let pane_id = pane_id.to_owned();
        Box::pin(async move {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
            for session in &mut guard.sessions {
                for tab in &mut session.tabs {
                    if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id) {
                        pane.cols = cols.clamp(20, 400);
                        pane.rows = rows.clamp(6, 200);
                        return Ok(());
                    }
                }
            }
            Err(BackendError::NotFound(format!("pane {pane_id} not found")))
        })
    }

    #[allow(clippy::too_many_lines)]
    fn workspace_action(
        &self,
        session_id: &str,
        action: WorkspaceActionKind,
    ) -> BoxFuture<'_, Result<SessionSummary, BackendError>> {
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let (updated, all_sessions) = {
                let mut guard = self
                    .state
                    .lock()
                    .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
                let next_id = {
                    guard.next_id += 1;
                    guard.next_id
                };
                let mut created_pane: Option<(String, String)> = None;
                let mut target_session = None;
                for session in &mut guard.sessions {
                    if session.id != session_id {
                        continue;
                    }
                    match &action {
                        WorkspaceActionKind::NewTab { title } => {
                            let tab_id = format!("tab-{next_id}");
                            let pane_id = format!("pane-{next_id}");
                            let label = title
                                .clone()
                                .filter(|t| !t.trim().is_empty())
                                .unwrap_or_else(|| format!("tab-{}", session.tabs.len() + 1));
                            let ink = match session.tabs.len() % 4 {
                                0 => TabInk::Peach,
                                1 => TabInk::Rose,
                                2 => TabInk::Teal,
                                _ => TabInk::Gold,
                            };
                            for t in &mut session.tabs {
                                t.active = false;
                            }
                            session.active_tab_id = Some(tab_id.clone());
                            session.tabs.push(TabSummary {
                                id: tab_id.clone(),
                                title: label.clone(),
                                ink,
                                active: true,
                                panes: vec![PaneSummary {
                                    id: pane_id.clone(),
                                    session_id: session.id.clone(),
                                    tab_id,
                                    title: format!("zsh · {label}"),
                                    cwd: "~".to_owned(),
                                    program: Some("zsh".to_owned()),
                                    cols: 96,
                                    rows: 30,
                                    active: true,
                                    agent_state: None,
                                }],
                            });
                            created_pane = Some((pane_id, label));
                        }
                        WorkspaceActionKind::SplitRight { pane_id }
                        | WorkspaceActionKind::SplitDown { pane_id } => {
                            let new_pane_id = format!("pane-{next_id}");
                            for tab in &mut session.tabs {
                                if tab.panes.iter().any(|p| p.id == *pane_id) {
                                    for p in &mut tab.panes {
                                        p.active = false;
                                    }
                                    let tab_id = tab.id.clone();
                                    tab.panes.push(PaneSummary {
                                        id: new_pane_id.clone(),
                                        session_id: session.id.clone(),
                                        tab_id,
                                        title: "zsh · split".to_owned(),
                                        cwd: "~".to_owned(),
                                        program: Some("zsh".to_owned()),
                                        cols: 80,
                                        rows: 24,
                                        active: true,
                                        agent_state: None,
                                    });
                                    created_pane = Some((new_pane_id, "split".to_owned()));
                                    break;
                                }
                            }
                        }
                        WorkspaceActionKind::ClosePane { pane_id } => {
                            for tab in &mut session.tabs {
                                tab.panes.retain(|p| p.id != *pane_id);
                            }
                            session.tabs.retain(|t| !t.panes.is_empty());
                        }
                        WorkspaceActionKind::FocusPane { pane_id } => {
                            for tab in &mut session.tabs {
                                let has = tab.panes.iter().any(|p| p.id == *pane_id);
                                tab.active = has;
                                if has {
                                    session.active_tab_id = Some(tab.id.clone());
                                }
                                for p in &mut tab.panes {
                                    p.active = p.id == *pane_id;
                                }
                            }
                        }
                        WorkspaceActionKind::RenameTab { tab_id, title } => {
                            if let Some(tab) = session.tabs.iter_mut().find(|t| t.id == *tab_id) {
                                tab.title.clone_from(title);
                            }
                        }
                    }
                    target_session = Some(session.clone());
                    break;
                }
                if let Some((pid, label)) = created_pane {
                    let banner = format!(
                        "\x1b[38;2;63;179;181mmux\x1b[0m pane \x1b[1m{label}\x1b[0m ready\r\n\x1b[38;2;242;154;107m❯\x1b[0m "
                    );
                    guard.panes.insert(
                        pid,
                        PaneBuffer::new(&banner, &[&format!("mux pane {label} ready"), "❯ "]),
                    );
                }
                let updated = target_session.ok_or_else(|| {
                    BackendError::NotFound(format!("session {session_id} not found"))
                })?;
                (updated, guard.sessions.clone())
            };
            self.emit(BackendEvent::SessionsChanged(all_sessions));
            Ok(updated)
        })
    }

    fn list_fleet(&self) -> BoxFuture<'_, Result<FleetResponse, BackendError>> {
        Box::pin(async move {
            let guard = self
                .state
                .lock()
                .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
            let mut agents = guard.fleet.clone();
            agents.sort_by(|a, b| {
                a.state
                    .rank()
                    .cmp(&b.state.rank())
                    .then_with(|| b.since_ms.cmp(&a.since_ms))
            });
            let waiting_count = agents.iter().filter(|a| a.state.wants_user()).count();
            Ok(FleetResponse {
                agents,
                waiting_count,
            })
        })
    }

    fn prompt_agent(
        &self,
        pane_id: &str,
        req: PromptRequest,
    ) -> BoxFuture<'_, Result<ActionResponse, BackendError>> {
        let pane_id = pane_id.to_owned();
        Box::pin(async move {
            if req.text.trim().is_empty() {
                return Err(BackendError::BadRequest(
                    "prompt text must not be empty".to_owned(),
                ));
            }
            let (updated_agent, pane_output) = {
                let mut guard = self
                    .state
                    .lock()
                    .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
                let rendered = format!(
                    "\r\n\x1b[38;2;242;154;107m❯\x1b[0m {}\r\n\x1b[2mWorking on prompt…\x1b[0m\r\n",
                    req.text.trim()
                );
                let pane_output = if let Some(buf) = guard.panes.get_mut(&pane_id) {
                    let seq = buf.append_output(rendered.as_bytes());
                    Some((seq, rendered.into_bytes()))
                } else {
                    return Err(BackendError::NotFound(format!("pane {pane_id} not found")));
                };

                let updated_agent =
                    if let Some(agent) = guard.fleet.iter_mut().find(|a| a.pane_id == pane_id) {
                        agent.state = FleetState::Working;
                        agent.need = None;
                        agent.task = Some(req.text.trim().to_owned());
                        agent.activity = Some(format!("Processing: {}", req.text.trim()));
                        agent.message = Some(format!("Received prompt: {}", req.text.trim()));
                        agent.tail.push(format!("❯ {}", req.text.trim()));
                        if agent.tail.len() > 8 {
                            let excess = agent.tail.len() - 8;
                            agent.tail.drain(..excess);
                        }
                        agent.turns = agent.turns.saturating_add(1);
                        agent.since_ms = now_ms();
                        Some(agent.clone())
                    } else {
                        None
                    };

                (updated_agent, pane_output)
            };

            if let Some((seq, data)) = pane_output {
                self.emit(BackendEvent::PaneOutput {
                    pane_id: pane_id.clone(),
                    seq,
                    data,
                });
            }
            if let Some(agent) = updated_agent {
                self.emit(BackendEvent::FleetEvent(FleetEventKind::Updated {
                    agent: Box::new(agent),
                }));
            }
            Ok(ActionResponse {
                ok: true,
                pane_id,
                message: "prompt dispatched".to_owned(),
            })
        })
    }

    fn approve_agent(
        &self,
        pane_id: &str,
        req: ApproveRequest,
    ) -> BoxFuture<'_, Result<ActionResponse, BackendError>> {
        let pane_id = pane_id.to_owned();
        Box::pin(async move {
            let sent = req
                .input
                .unwrap_or_else(|| if req.approved { "y" } else { "n" }.to_owned());
            let (updated_agent, pane_output) = {
                let mut guard = self
                    .state
                    .lock()
                    .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
                let rendered = if req.approved {
                    format!("{sent}\r\n\x1b[38;2;63;179;181m✓ Approved from mobile PWA\x1b[0m\r\n")
                } else {
                    format!("{sent}\r\n\x1b[38;2;208;112;139m✕ Denied from mobile PWA\x1b[0m\r\n")
                };
                let pane_output = if let Some(buf) = guard.panes.get_mut(&pane_id) {
                    let seq = buf.append_output(rendered.as_bytes());
                    Some((seq, rendered.into_bytes()))
                } else {
                    return Err(BackendError::NotFound(format!("pane {pane_id} not found")));
                };

                let updated_agent =
                    if let Some(agent) = guard.fleet.iter_mut().find(|a| a.pane_id == pane_id) {
                        agent.state = if req.approved {
                            FleetState::Working
                        } else {
                            FleetState::Idle
                        };
                        agent.need = None;
                        agent.activity = if req.approved {
                            Some("Continuing approved action…".to_owned())
                        } else {
                            None
                        };
                        agent.message = Some(if req.approved {
                            "Approved via mobile".to_owned()
                        } else {
                            "Denied via mobile".to_owned()
                        });
                        agent.tail.push(if req.approved {
                            "✓ Approved (y)".to_owned()
                        } else {
                            "✕ Denied (n)".to_owned()
                        });
                        if agent.tail.len() > 8 {
                            let excess = agent.tail.len() - 8;
                            agent.tail.drain(..excess);
                        }
                        agent.since_ms = now_ms();
                        Some(agent.clone())
                    } else {
                        None
                    };

                (updated_agent, pane_output)
            };

            if let Some((seq, data)) = pane_output {
                self.emit(BackendEvent::PaneOutput {
                    pane_id: pane_id.clone(),
                    seq,
                    data,
                });
            }
            if let Some(agent) = updated_agent {
                self.emit(BackendEvent::FleetEvent(FleetEventKind::Updated {
                    agent: Box::new(agent),
                }));
            }
            Ok(ActionResponse {
                ok: true,
                pane_id,
                message: if req.approved {
                    "approved".to_owned()
                } else {
                    "denied".to_owned()
                },
            })
        })
    }

    fn pane_text(
        &self,
        pane_id: &str,
        lines: u32,
    ) -> BoxFuture<'_, Result<PaneTextResponse, BackendError>> {
        let pane_id = pane_id.to_owned();
        Box::pin(async move {
            let guard = self
                .state
                .lock()
                .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
            let Some(buf) = guard.panes.get(&pane_id) else {
                return Err(BackendError::NotFound(format!("pane {pane_id} not found")));
            };
            let take = usize::try_from(lines.clamp(1, 2000)).unwrap_or(200);
            let start = buf.lines.len().saturating_sub(take);
            let slice = buf.lines[start..].to_vec();
            let text = slice.join("\n");
            Ok(PaneTextResponse {
                pane_id,
                lines: slice,
                text,
            })
        })
    }

    fn list_ports(&self) -> BoxFuture<'_, Result<Vec<ListeningPortView>, BackendError>> {
        Box::pin(async move {
            let guard = self
                .state
                .lock()
                .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
            Ok(guard.ports.clone())
        })
    }

    fn list_hosts(&self) -> BoxFuture<'_, Result<HostsResponse, BackendError>> {
        Box::pin(async move {
            let guard = self
                .state
                .lock()
                .map_err(|_| BackendError::Internal("state lock poisoned".to_owned()))?;
            Ok(HostsResponse {
                self_host_id: "host-mac-studio".to_owned(),
                hosts: guard.hosts.clone(),
            })
        })
    }

    fn subscribe(&self) -> broadcast::Receiver<BackendEvent> {
        self.events.subscribe()
    }
}

fn now_ms() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    u64::try_from(millis).unwrap_or(u64::MAX)
}

fn strip_ansi_basic(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}
