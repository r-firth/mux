//! Live [`mux_web::WebBackend`] implementation backed by [`DaemonState`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use mux_fleet::{FleetAgent, FleetEvent};
use mux_protocol::{
    AttachMode, CreateSession, ListeningPort, RemoteError, ServerCapability, ServerEvent,
    SessionSelector, SpawnCommand,
};
use mux_terminal::TerminalSize;
use mux_web::api::{
    API_VERSION, ActionResponse, AgentKind as WebAgentKind, ApproveRequest, AttachedPane,
    CreateSessionRequest, FleetAgentView, FleetEventKind, FleetNeed as WebFleetNeed, FleetResponse,
    FleetState as WebFleetState, HostInfoResponse, HostPeerView, HostsResponse, ListeningPortView,
    PaneReplayResponse, PaneSummary, PaneTextResponse, PromptRequest, SessionSummary, TabInk,
    TabSummary, WorkspaceActionKind,
};
use mux_web::crypto::base64_encode;
use mux_web::{BackendError, BackendEvent, BoxFuture, WebBackend};
use mux_workspace::{PaneId, SessionId, SplitAxis, TabId, WorkspaceCommand};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::state::{DaemonState, WebSessionSnapshot};

const WEB_EVENT_CHANNEL_CAPACITY: usize = 512;
const FLEET_TAIL_LINES: u32 = 6;
const PORTS_CACHE_MAX_AGE: Duration = Duration::from_secs(1);

/// Live backend powering the embedded `mux-web` Mobile PWA HTTP + WebSocket gateway.
pub struct DaemonWebBackend {
    state: Arc<DaemonState>,
    web_port: Arc<AtomicU16>,
    events: broadcast::Sender<BackendEvent>,
    bridge_task: Option<JoinHandle<()>>,
    /// Desktop pane sizes saved before a mobile client shrinks a pane so the
    /// daemon can restore the desktop PTY dimensions on mobile detach/close.
    saved_desktop_sizes: parking_lot::Mutex<HashMap<PaneId, TerminalSize>>,
}

impl DaemonWebBackend {
    /// Construct a live [`WebBackend`] attached to `state`.
    ///
    /// When constructed inside a Tokio runtime, spawns a single lightweight
    /// bridge task forwarding live pane output, pane exits, workspace changes,
    /// fleet events, and listening-port changes to connected WebSocket clients.
    #[must_use]
    pub fn new(state: Arc<DaemonState>, web_port: Option<u16>) -> Self {
        let (events, _) = broadcast::channel(WEB_EVENT_CHANNEL_CAPACITY);
        let bridge_task = tokio::runtime::Handle::try_current()
            .ok()
            .map(|handle| spawn_event_bridge(&handle, Arc::clone(&state), events.clone()));
        Self {
            state,
            web_port: Arc::new(AtomicU16::new(web_port.unwrap_or(0))),
            events,
            bridge_task,
            saved_desktop_sizes: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    /// Update the actual bound web port (useful when binding `:0`).
    pub fn set_web_port(&self, port: u16) {
        self.web_port.store(port, Ordering::Relaxed);
    }

    fn map_sessions(&self) -> Vec<SessionSummary> {
        let fleet_states: HashMap<PaneId, WebFleetState> = self
            .state
            .list_fleet()
            .into_iter()
            .map(|agent| (agent.pane_id, map_fleet_state(agent.state)))
            .collect();
        self.state
            .web_sessions()
            .into_iter()
            .map(|snap| snapshot_to_session_summary(snap, &fleet_states))
            .collect()
    }

    fn map_session(&self, selector: &SessionSelector) -> Result<SessionSummary, BackendError> {
        let snap = self.state.web_session(selector).map_err(map_remote_error)?;
        let fleet_states: HashMap<PaneId, WebFleetState> = self
            .state
            .list_fleet()
            .into_iter()
            .map(|agent| (agent.pane_id, map_fleet_state(agent.state)))
            .collect();
        Ok(snapshot_to_session_summary(snap, &fleet_states))
    }

    fn build_fleet_view(&self) -> FleetResponse {
        let mut agents: Vec<FleetAgentView> = self
            .state
            .list_fleet()
            .into_iter()
            .map(|agent| map_fleet_agent(&self.state, &agent))
            .collect();
        agents.sort_by(|left, right| {
            left.state
                .rank()
                .cmp(&right.state.rank())
                .then_with(|| right.since_ms.cmp(&left.since_ms))
        });
        let waiting_count = agents
            .iter()
            .filter(|agent| agent.state.wants_user())
            .count();
        FleetResponse {
            agents,
            waiting_count,
        }
    }
}

impl Drop for DaemonWebBackend {
    fn drop(&mut self) {
        if let Some(task) = self.bridge_task.take() {
            task.abort();
        }
    }
}

fn spawn_event_bridge(
    handle: &tokio::runtime::Handle,
    state: Arc<DaemonState>,
    events_tx: broadcast::Sender<BackendEvent>,
) -> JoinHandle<()> {
    let mut pane_tap = state.subscribe_pane_tap();
    let mut fleet_rx = state.subscribe_fleet_events();
    let mut global_rx = state.subscribe_global_events();

    handle.spawn(async move {
        loop {
            tokio::select! {
                ev = pane_tap.recv() => {
                    match ev {
                        Ok(ServerEvent::PaneOutput { pane_id, sequence, bytes, .. }) => {
                            let _ = events_tx.send(BackendEvent::PaneOutput {
                                pane_id: pane_id.to_string(),
                                seq: sequence,
                                data: bytes,
                            });
                        }
                        Ok(ServerEvent::PaneExited { pane_id, status, .. }) => {
                            let exit_code = status.code.and_then(|c| i32::try_from(c).ok());
                            let _ = events_tx.send(BackendEvent::PaneExited {
                                pane_id: pane_id.to_string(),
                                exit_code,
                            });
                        }
                        Ok(ServerEvent::WorkspaceChanged { .. }) => {
                            let fleet_states: HashMap<PaneId, WebFleetState> = state
                                .list_fleet()
                                .into_iter()
                                .map(|a| (a.pane_id, map_fleet_state(a.state)))
                                .collect();
                            let sessions = state
                                .web_sessions()
                                .into_iter()
                                .map(|snap| snapshot_to_session_summary(snap, &fleet_states))
                                .collect();
                            let _ = events_tx.send(BackendEvent::SessionsChanged(sessions));
                        }
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                ev = fleet_rx.recv() => {
                    match ev {
                        Ok(FleetEvent::Changed(agent)) => {
                            let view = map_fleet_agent(&state, &agent);
                            let _ = events_tx.send(BackendEvent::FleetEvent(
                                FleetEventKind::Updated { agent: Box::new(view) },
                            ));
                        }
                        Ok(FleetEvent::Removed { pane_id }) => {
                            let _ = events_tx.send(BackendEvent::FleetEvent(
                                FleetEventKind::Removed { pane_id: pane_id.to_string() },
                            ));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                ev = global_rx.recv() => {
                    match ev {
                        Ok(ServerEvent::ListeningPortsChanged { ports }) => {
                            let views = ports.into_iter().map(map_listening_port).collect();
                            let _ = events_tx.send(BackendEvent::ListeningPortsChanged(views));
                        }
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    })
}

impl WebBackend for DaemonWebBackend {
    fn host_info(&self, auth_required: bool) -> BoxFuture<'_, HostInfoResponse> {
        Box::pin(async move {
            let info = self.state.host_info();
            HostInfoResponse {
                host_id: info.host_id,
                hostname: info.hostname,
                os: info.os,
                arch: info.arch,
                mux_version: info.mux_version,
                api_version: API_VERSION.to_owned(),
                auth_required,
                capabilities: info
                    .capabilities
                    .into_iter()
                    .map(capability_label)
                    .collect(),
            }
        })
    }

    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionSummary>, BackendError>> {
        Box::pin(async move { Ok(self.map_sessions()) })
    }

    fn create_session(
        &self,
        req: CreateSessionRequest,
    ) -> BoxFuture<'_, Result<SessionSummary, BackendError>> {
        Box::pin(async move {
            let name = req
                .name
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| next_default_session_name(&self.state));
            let cwd = resolve_create_cwd(req.cwd.as_deref())?;
            let command = build_spawn_command(req.command.as_deref());
            let initial_size = TerminalSize {
                cols: req.cols.unwrap_or(80).clamp(1, 500),
                rows: req.rows.unwrap_or(24).clamp(1, 300),
                cell_width_px: 0,
                cell_height_px: 0,
            };
            let created = self
                .state
                .create_session(CreateSession {
                    name,
                    cwd,
                    command,
                    initial_panes: 1,
                    initial_size,
                })
                .map_err(map_remote_error)?;
            self.map_session(&SessionSelector::Id(created.id))
        })
    }

    fn attach_session(
        &self,
        session_id: &str,
    ) -> BoxFuture<'_, Result<(SessionSummary, Vec<AttachedPane>), BackendError>> {
        let selector = parse_session_selector(session_id);
        Box::pin(async move {
            let (attachment, _) = self
                .state
                .prepare_attach(&selector, AttachMode::VtReplay)
                .map_err(map_remote_error)?;
            let summary = self.map_session(&SessionSelector::Id(attachment.session.id))?;
            let pane_summaries = index_pane_summaries(&summary);
            let panes = attachment
                .panes
                .into_iter()
                .filter_map(|pane_att| {
                    let pane_id_str = pane_att.pane_id.to_string();
                    let pane = pane_summaries.get(&pane_id_str)?.clone();
                    let replay_bytes: Vec<u8> = pane_att
                        .terminal
                        .replay
                        .into_iter()
                        .flat_map(|chunk| chunk.bytes)
                        .collect();
                    Some(AttachedPane {
                        pane,
                        replay_b64: base64_encode(&replay_bytes),
                        seq: pane_att.terminal.next_sequence.saturating_sub(1),
                    })
                })
                .collect();
            Ok((summary, panes))
        })
    }

    fn attach_pane(
        &self,
        pane_id: &str,
    ) -> BoxFuture<'_, Result<(SessionSummary, Vec<AttachedPane>), BackendError>> {
        let pane_id_str = pane_id.to_owned();
        Box::pin(async move {
            let parsed = parse_pane_id(&pane_id_str)?;
            let session_id = self
                .state
                .session_id_for_pane(parsed)
                .map_err(map_remote_error)?;
            let (attachment, _) = self
                .state
                .prepare_attach(&SessionSelector::Id(session_id), AttachMode::VtReplay)
                .map_err(map_remote_error)?;
            let summary = self.map_session(&SessionSelector::Id(session_id))?;
            let pane_summaries = index_pane_summaries(&summary);
            let pane_att = attachment
                .panes
                .into_iter()
                .find(|pane| pane.pane_id == parsed)
                .ok_or_else(|| BackendError::NotFound(format!("pane not found: {pane_id_str}")))?;
            let pane = pane_summaries
                .get(&pane_id_str)
                .cloned()
                .ok_or_else(|| BackendError::NotFound(format!("pane not found: {pane_id_str}")))?;
            let replay_bytes: Vec<u8> = pane_att
                .terminal
                .replay
                .into_iter()
                .flat_map(|chunk| chunk.bytes)
                .collect();
            let attached = AttachedPane {
                pane,
                replay_b64: base64_encode(&replay_bytes),
                seq: pane_att.terminal.next_sequence.saturating_sub(1),
            };
            Ok((summary, vec![attached]))
        })
    }

    fn write_input(&self, pane_id: &str, bytes: &[u8]) -> BoxFuture<'_, Result<(), BackendError>> {
        let pane_id = pane_id.to_owned();
        let bytes = bytes.to_vec();
        Box::pin(async move {
            let parsed = parse_pane_id(&pane_id)?;
            self.state
                .write_input(parsed, &bytes)
                .map_err(map_remote_error)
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
            let parsed = parse_pane_id(&pane_id)?;
            if let Some(previous) = self.state.pane_size(parsed) {
                self.saved_desktop_sizes
                    .lock()
                    .entry(parsed)
                    .or_insert(previous);
            }
            let size = TerminalSize {
                cols,
                rows,
                cell_width_px: 0,
                cell_height_px: 0,
            };
            self.state
                .resize_pane(parsed, size)
                .map_err(map_remote_error)
        })
    }

    fn detach_pane(&self, pane_id: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        let pane_id = pane_id.to_owned();
        Box::pin(async move {
            let parsed = parse_pane_id(&pane_id)?;
            if let Some(desktop_size) = self.saved_desktop_sizes.lock().remove(&parsed) {
                let _ = self.state.resize_pane(parsed, desktop_size);
            }
            Ok(())
        })
    }

    fn workspace_action(
        &self,
        session_id: &str,
        action: WorkspaceActionKind,
    ) -> BoxFuture<'_, Result<SessionSummary, BackendError>> {
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let parsed_session = resolve_session_id(&self.state, &session_id)?;
            match action {
                WorkspaceActionKind::NewTab { title } => {
                    self.state
                        .workspace_command_with_mode(
                            parsed_session,
                            WorkspaceCommand::NewTab,
                            AttachMode::VtReplay,
                        )
                        .map_err(map_remote_error)?;
                    if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
                        self.state
                            .workspace_command_with_mode(
                                parsed_session,
                                WorkspaceCommand::RenameTab(title),
                                AttachMode::VtReplay,
                            )
                            .map_err(map_remote_error)?;
                    }
                }
                WorkspaceActionKind::SplitRight { pane_id } => {
                    let parsed_pane = parse_pane_id(&pane_id)?;
                    let _ = self.state.workspace_command_with_mode(
                        parsed_session,
                        WorkspaceCommand::SetFocusedPane(parsed_pane),
                        AttachMode::VtReplay,
                    );
                    self.state
                        .workspace_command_with_mode(
                            parsed_session,
                            WorkspaceCommand::SplitPane(SplitAxis::Horizontal),
                            AttachMode::VtReplay,
                        )
                        .map_err(map_remote_error)?;
                }
                WorkspaceActionKind::SplitDown { pane_id } => {
                    let parsed_pane = parse_pane_id(&pane_id)?;
                    let _ = self.state.workspace_command_with_mode(
                        parsed_session,
                        WorkspaceCommand::SetFocusedPane(parsed_pane),
                        AttachMode::VtReplay,
                    );
                    self.state
                        .workspace_command_with_mode(
                            parsed_session,
                            WorkspaceCommand::SplitPane(SplitAxis::Vertical),
                            AttachMode::VtReplay,
                        )
                        .map_err(map_remote_error)?;
                }
                WorkspaceActionKind::ClosePane { pane_id } => {
                    let parsed_pane = parse_pane_id(&pane_id)?;
                    let _ = self.state.workspace_command_with_mode(
                        parsed_session,
                        WorkspaceCommand::SetFocusedPane(parsed_pane),
                        AttachMode::VtReplay,
                    );
                    self.state
                        .workspace_command_with_mode(
                            parsed_session,
                            WorkspaceCommand::ClosePane,
                            AttachMode::VtReplay,
                        )
                        .map_err(map_remote_error)?;
                }
                WorkspaceActionKind::FocusPane { pane_id } => {
                    let parsed_pane = parse_pane_id(&pane_id)?;
                    self.state
                        .workspace_command_with_mode(
                            parsed_session,
                            WorkspaceCommand::SetFocusedPane(parsed_pane),
                            AttachMode::VtReplay,
                        )
                        .map_err(map_remote_error)?;
                }
                WorkspaceActionKind::RenameTab { tab_id, title } => {
                    let parsed_tab = parse_tab_id(&tab_id)?;
                    self.state
                        .workspace_command_with_mode(
                            parsed_session,
                            WorkspaceCommand::SelectTab(parsed_tab),
                            AttachMode::VtReplay,
                        )
                        .map_err(map_remote_error)?;
                    self.state
                        .workspace_command_with_mode(
                            parsed_session,
                            WorkspaceCommand::RenameTab(title),
                            AttachMode::VtReplay,
                        )
                        .map_err(map_remote_error)?;
                }
            }
            self.map_session(&SessionSelector::Id(parsed_session))
        })
    }

    fn list_fleet(&self) -> BoxFuture<'_, Result<FleetResponse, BackendError>> {
        Box::pin(async move { Ok(self.build_fleet_view()) })
    }

    fn prompt_agent(
        &self,
        pane_id: &str,
        req: PromptRequest,
    ) -> BoxFuture<'_, Result<ActionResponse, BackendError>> {
        let pane_id_str = pane_id.to_owned();
        Box::pin(async move {
            let parsed = parse_pane_id(&pane_id_str)?;
            let mut bytes = req.text.into_bytes();
            if req.submit {
                bytes.push(b'\r');
            }
            self.state
                .write_input(parsed, &bytes)
                .map_err(map_remote_error)?;
            Ok(ActionResponse {
                ok: true,
                pane_id: pane_id_str,
                message: "prompt written to pane".to_owned(),
            })
        })
    }

    fn approve_agent(
        &self,
        pane_id: &str,
        req: ApproveRequest,
    ) -> BoxFuture<'_, Result<ActionResponse, BackendError>> {
        let pane_id_str = pane_id.to_owned();
        Box::pin(async move {
            let parsed = parse_pane_id(&pane_id_str)?;
            let bytes = if let Some(custom) = req.input.filter(|s| !s.is_empty()) {
                if custom.ends_with('\r') || custom.ends_with('\n') {
                    custom.into_bytes()
                } else {
                    format!("{custom}\r").into_bytes()
                }
            } else if req.approved {
                b"y\r".to_vec()
            } else {
                b"n\r".to_vec()
            };
            self.state
                .write_input(parsed, &bytes)
                .map_err(map_remote_error)?;
            let label = if req.approved { "approved" } else { "rejected" };
            Ok(ActionResponse {
                ok: true,
                pane_id: pane_id_str,
                message: format!("permission {label}"),
            })
        })
    }

    fn pane_text(
        &self,
        pane_id: &str,
        lines: u32,
    ) -> BoxFuture<'_, Result<PaneTextResponse, BackendError>> {
        let pane_id_str = pane_id.to_owned();
        Box::pin(async move {
            let parsed = parse_pane_id(&pane_id_str)?;
            let text = self
                .state
                .pane_text(parsed, lines)
                .map_err(map_remote_error)?;
            let line_vec = if text.is_empty() {
                Vec::new()
            } else {
                text.lines().map(str::to_owned).collect()
            };
            Ok(PaneTextResponse {
                pane_id: pane_id_str,
                lines: line_vec,
                text,
            })
        })
    }

    fn pane_replay(
        &self,
        pane_id: &str,
    ) -> BoxFuture<'_, Result<PaneReplayResponse, BackendError>> {
        let pane_id_str = pane_id.to_owned();
        Box::pin(async move {
            let parsed = parse_pane_id(&pane_id_str)?;
            let session_id = self
                .state
                .session_id_for_pane(parsed)
                .map_err(map_remote_error)?;
            let (attachment, _) = self
                .state
                .prepare_attach(&SessionSelector::Id(session_id), AttachMode::VtReplay)
                .map_err(map_remote_error)?;
            let pane_att = attachment
                .panes
                .into_iter()
                .find(|pane| pane.pane_id == parsed)
                .ok_or_else(|| BackendError::NotFound(format!("pane not found: {pane_id_str}")))?;
            let size = self.state.pane_size(parsed).unwrap_or(TerminalSize {
                cols: 80,
                rows: 24,
                cell_width_px: 0,
                cell_height_px: 0,
            });
            let replay_bytes: Vec<u8> = pane_att
                .terminal
                .replay
                .into_iter()
                .flat_map(|chunk| chunk.bytes)
                .collect();
            Ok(PaneReplayResponse {
                pane_id: pane_id_str,
                cols: size.cols,
                rows: size.rows,
                replay_b64: base64_encode(&replay_bytes),
            })
        })
    }

    fn list_ports(&self) -> BoxFuture<'_, Result<Vec<ListeningPortView>, BackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let ports = tokio::task::spawn_blocking(move || {
                state.refresh_listening_ports_if_stale(PORTS_CACHE_MAX_AGE)
            })
            .await
            .map_err(|err| BackendError::Internal(format!("port scan task failed: {err}")))?;
            Ok(ports.into_iter().map(map_listening_port).collect())
        })
    }

    fn list_hosts(&self) -> BoxFuture<'_, Result<HostsResponse, BackendError>> {
        let state = Arc::clone(&self.state);
        let raw_port = self.web_port.load(Ordering::Relaxed);
        let web_port = (raw_port != 0).then_some(raw_port);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || discover_hosts(&state, web_port))
                .await
                .map_err(|err| BackendError::Internal(format!("host discovery task failed: {err}")))
        })
    }

    fn subscribe(&self) -> broadcast::Receiver<BackendEvent> {
        self.events.subscribe()
    }
}

fn discover_hosts(state: &DaemonState, web_port: Option<u16>) -> HostsResponse {
    let info = state.host_info();
    let sessions_count = state.list_sessions().len();
    let waiting_agents = state
        .list_fleet()
        .iter()
        .filter(|agent| agent.state.wants_user())
        .count();

    let discovery = mux_hosts::discover_tailscale_peers();
    let self_tailnet_ip = discovery
        .self_node
        .as_ref()
        .and_then(|node| node.ipv4.clone().or_else(|| node.ipv6.clone()));
    let self_dns_name = discovery
        .self_node
        .as_ref()
        .map(|node| node.dns_name.clone())
        .filter(|name| !name.is_empty());
    let self_pwa_url = web_port.and_then(|port| {
        let host = self_dns_name.as_deref().or(self_tailnet_ip.as_deref())?;
        Some(format_http_url(host, port))
    });

    let mut seen_ids = HashSet::new();
    seen_ids.insert(info.host_id.clone());

    let mut hosts = vec![HostPeerView {
        host_id: info.host_id.clone(),
        name: info.hostname.clone(),
        hostname: info.hostname.clone(),
        tailnet_ip: self_tailnet_ip,
        dns_name: self_dns_name,
        pwa_url: self_pwa_url,
        online: true,
        is_self: true,
        os: Some(info.os.clone()),
        waiting_agents,
        sessions_count,
    }];

    for peer in discovery.peers {
        if peer.is_self || !seen_ids.insert(peer.id.clone()) {
            continue;
        }
        let dns_name = (!peer.dns_name.is_empty()).then(|| peer.dns_name.clone());
        let tailnet_ip = peer.ipv4.clone().or_else(|| peer.ipv6.clone());
        let pwa_url = web_port.and_then(|port| {
            let host = dns_name.as_deref().or(tailnet_ip.as_deref())?;
            Some(format_http_url(host, port))
        });
        hosts.push(HostPeerView {
            host_id: peer.id.clone(),
            name: peer.short_name().to_owned(),
            hostname: if peer.host_name.is_empty() {
                peer.short_name().to_owned()
            } else {
                peer.host_name
            },
            tailnet_ip,
            dns_name,
            pwa_url,
            online: peer.online,
            is_self: false,
            os: (!peer.os.is_empty()).then_some(peer.os),
            waiting_agents: 0,
            sessions_count: 0,
        });
    }

    if let Ok(registry) = mux_hosts::HostRegistry::load(state.state_dir()) {
        for entry in registry.hosts {
            if !seen_ids.insert(entry.id.clone()) {
                continue;
            }
            let (hostname, tailnet_ip, dns_name) = match &entry.transport {
                mux_hosts::HostEndpoint::Tailscale { dns_name, ip, .. } => {
                    (dns_name.clone(), ip.clone(), Some(dns_name.clone()))
                }
                mux_hosts::HostEndpoint::MuxTcp { addr, .. } => (addr.clone(), None, None),
                mux_hosts::HostEndpoint::Ssh { destination, .. } => {
                    (destination.clone(), None, None)
                }
            };
            hosts.push(HostPeerView {
                host_id: entry.id.clone(),
                name: entry.label.clone(),
                hostname,
                tailnet_ip,
                dns_name,
                pwa_url: None,
                online: false,
                is_self: false,
                os: None,
                waiting_agents: 0,
                sessions_count: 0,
            });
        }
    }

    HostsResponse {
        self_host_id: info.host_id,
        hosts,
    }
}

fn snapshot_to_session_summary(
    snap: WebSessionSnapshot,
    fleet_states: &HashMap<PaneId, WebFleetState>,
) -> SessionSummary {
    let session_id = snap.session_id.to_string();
    let tabs = snap
        .tabs
        .into_iter()
        .enumerate()
        .map(|(index, tab)| {
            let tab_id = tab.tab_id.to_string();
            let ink_index = tab.ink.map_or(index, usize::from);
            let ink = match ink_index % 4 {
                0 => TabInk::Peach,
                1 => TabInk::Rose,
                2 => TabInk::Teal,
                _ => TabInk::Gold,
            };
            let panes = tab
                .panes
                .into_iter()
                .map(|pane| PaneSummary {
                    id: pane.pane_id.to_string(),
                    session_id: session_id.clone(),
                    tab_id: tab_id.clone(),
                    title: pane.title,
                    cwd: pane.cwd.display().to_string(),
                    program: pane.program,
                    cols: pane.size.cols,
                    rows: pane.size.rows,
                    active: pane.active,
                    agent_state: fleet_states.get(&pane.pane_id).copied(),
                })
                .collect();
            TabSummary {
                id: tab_id,
                title: tab.title,
                ink,
                active: tab.active,
                panes,
            }
        })
        .collect();

    SessionSummary {
        id: session_id,
        name: snap.name,
        active_tab_id: Some(snap.active_tab_id.to_string()),
        tabs,
        created_ms: snap.created_ms,
    }
}

fn index_pane_summaries(summary: &SessionSummary) -> HashMap<String, PaneSummary> {
    let mut map = HashMap::new();
    for tab in &summary.tabs {
        for pane in &tab.panes {
            map.insert(pane.id.clone(), pane.clone());
        }
    }
    map
}

fn map_fleet_agent(state: &DaemonState, agent: &FleetAgent) -> FleetAgentView {
    let host = state.host_info();
    let session_name = state
        .session_name(agent.session_id)
        .unwrap_or_else(|| agent.session_id.to_string());
    let tail = state
        .pane_text(agent.pane_id, FLEET_TAIL_LINES)
        .map(|text| {
            text.lines()
                .map(str::to_owned)
                .filter(|line| !line.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    let kind = map_agent_kind(agent.kind);
    FleetAgentView {
        pane_id: agent.pane_id.to_string(),
        session_id: agent.session_id.to_string(),
        session_name,
        host_id: host.host_id,
        host_name: host.hostname,
        project: agent.project.name.clone(),
        cwd: agent.cwd.display().to_string(),
        kind,
        kind_label: kind.label().to_owned(),
        state: map_fleet_state(agent.state),
        need: agent.need.map(map_fleet_need),
        task: agent.task.clone(),
        activity: agent.activity.clone(),
        message: agent.message.clone(),
        tail,
        since_ms: agent.since_ms,
        started_ms: agent.started_ms,
        turns: agent.turns,
    }
}

fn format_http_url(host: &str, port: u16) -> String {
    let trimmed = host.trim_end_matches('.');
    if trimmed.contains(':') && !trimmed.starts_with('[') {
        format!("http://[{trimmed}]:{port}")
    } else {
        format!("http://{trimmed}:{port}")
    }
}

fn map_listening_port(port: ListeningPort) -> ListeningPortView {
    let host_for_url = match port.bind_addr.as_str() {
        "0.0.0.0" | "::" | "*" | "" => "127.0.0.1",
        other => other,
    };
    let url = format_http_url(host_for_url, port.port);
    ListeningPortView {
        port: port.port,
        bind_addr: port.bind_addr,
        pid: port.pid,
        process_name: port.process_name,
        pane_id: port.pane_id.map(|id| id.to_string()),
        url,
    }
}

const fn map_agent_kind(kind: mux_fleet::AgentKind) -> WebAgentKind {
    match kind {
        mux_fleet::AgentKind::Claude => WebAgentKind::Claude,
        mux_fleet::AgentKind::Codex => WebAgentKind::Codex,
        mux_fleet::AgentKind::Copilot => WebAgentKind::Copilot,
        mux_fleet::AgentKind::Gemini => WebAgentKind::Gemini,
        mux_fleet::AgentKind::OpenCode => WebAgentKind::OpenCode,
        mux_fleet::AgentKind::Cursor => WebAgentKind::Cursor,
        mux_fleet::AgentKind::Amp => WebAgentKind::Amp,
        mux_fleet::AgentKind::Aider => WebAgentKind::Aider,
        mux_fleet::AgentKind::Goose => WebAgentKind::Goose,
        mux_fleet::AgentKind::Droid => WebAgentKind::Droid,
        mux_fleet::AgentKind::Agy => WebAgentKind::Agy,
    }
}

const fn map_fleet_state(state: mux_fleet::FleetState) -> WebFleetState {
    match state {
        mux_fleet::FleetState::Unknown => WebFleetState::Unknown,
        mux_fleet::FleetState::Idle => WebFleetState::Idle,
        mux_fleet::FleetState::Working => WebFleetState::Working,
        mux_fleet::FleetState::Blocked => WebFleetState::Blocked,
        mux_fleet::FleetState::Done => WebFleetState::Done,
        mux_fleet::FleetState::Error => WebFleetState::Error,
        mux_fleet::FleetState::Ended => WebFleetState::Ended,
    }
}

const fn map_fleet_need(need: mux_fleet::Need) -> WebFleetNeed {
    match need {
        mux_fleet::Need::Permission => WebFleetNeed::Permission,
        mux_fleet::Need::Question => WebFleetNeed::Question,
        mux_fleet::Need::Auth => WebFleetNeed::Auth,
        mux_fleet::Need::Attention => WebFleetNeed::Attention,
    }
}

fn capability_label(capability: ServerCapability) -> String {
    match capability {
        ServerCapability::GhosttyCheckpoint => "ghostty_checkpoint",
        ServerCapability::VtReplay => "vt_replay",
        ServerCapability::PortForwarding => "port_forwarding",
        ServerCapability::ReversePortForwarding => "reverse_port_forwarding",
        ServerCapability::FileStaging => "file_staging",
        ServerCapability::PaneFiles => "pane_files",
        ServerCapability::ClipboardSync => "clipboard_sync",
        ServerCapability::Fleet => "fleet",
        ServerCapability::Acp => "acp",
    }
    .to_owned()
}

fn parse_session_selector(raw: &str) -> SessionSelector {
    raw.parse::<SessionId>().map_or_else(
        |_| SessionSelector::Name(raw.to_owned()),
        SessionSelector::Id,
    )
}

fn resolve_session_id(state: &DaemonState, raw: &str) -> Result<SessionId, BackendError> {
    if let Ok(id) = raw.parse::<SessionId>() {
        return Ok(id);
    }
    state
        .list_sessions()
        .into_iter()
        .find(|s| s.name == raw)
        .map(|s| s.id)
        .ok_or_else(|| BackendError::NotFound(format!("session not found: {raw}")))
}

fn parse_pane_id(raw: &str) -> Result<PaneId, BackendError> {
    raw.parse::<PaneId>()
        .map_err(|_| BackendError::BadRequest(format!("invalid pane id: {raw}")))
}

fn parse_tab_id(raw: &str) -> Result<TabId, BackendError> {
    raw.parse::<TabId>()
        .map_err(|_| BackendError::BadRequest(format!("invalid tab id: {raw}")))
}

fn map_remote_error(error: RemoteError) -> BackendError {
    match error.code {
        mux_protocol::ErrorCode::NotFound => BackendError::NotFound(error.message),
        mux_protocol::ErrorCode::InvalidRequest | mux_protocol::ErrorCode::Conflict => {
            BackendError::BadRequest(error.message)
        }
        _ => BackendError::Internal(error.message),
    }
}

fn next_default_session_name(state: &DaemonState) -> String {
    let existing: HashSet<String> = state.list_sessions().into_iter().map(|s| s.name).collect();
    for idx in 1_u32.. {
        let candidate = format!("session-{idx}");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    "session".to_owned()
}

fn resolve_create_cwd(requested: Option<&str>) -> Result<PathBuf, BackendError> {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let path = if let Some(rest) = raw.strip_prefix("~/") {
            std::env::var_os("HOME")
                .map_or_else(|| PathBuf::from(raw), |home| PathBuf::from(home).join(rest))
        } else if raw == "~" {
            std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
        } else {
            PathBuf::from(raw)
        };
        if !path.is_dir() {
            return Err(BackendError::BadRequest(format!(
                "working directory does not exist: {}",
                path.display()
            )));
        }
        return Ok(path);
    }
    Ok(std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/")))
}

fn build_spawn_command(command: Option<&str>) -> SpawnCommand {
    if let Some(cmd) = command.map(str::trim).filter(|s| !s.is_empty()) {
        return SpawnCommand {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-lc".to_owned(), cmd.to_owned()],
            environment: Vec::new(),
        };
    }
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| PathBuf::from("/bin/sh"), PathBuf::from);
    SpawnCommand {
        program: shell,
        args: Vec::new(),
        environment: Vec::new(),
    }
}
