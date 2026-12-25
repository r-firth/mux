use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use mux_acp::{AgentConfigValueSelection, AgentPrompt, AgentSpec};
use mux_client::{Client, ClientError, TransportTarget, default_state_dir, socket_path};
use mux_hosts::{HostCatalog, HostEntry, HostProbeState};
use mux_protocol::{
    AttachMode, CreateSession, ErrorCode, ServerCapability, ServerEvent, SessionAttachment,
    SessionSelector, SpawnCommand,
};
use mux_terminal::TerminalSize;
use mux_workspace::{
    AgentSessionId, Direction, PaneId, Session, SessionId, TabId, WorkspaceCommand,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::UserEvent;
use crate::hosts::{
    ActiveHostState, ConnectionMode, ConnectionPlan, HostOrigin, HostTarget, LOCAL_HOST_ID,
    build_compat_spawn_command, compact_error_reason, compat_session_name, decide_connection_plan,
    discover_catalog_blocking, probe_catalog, reconnect_backoff, remove_host_entry,
    resolve_cli_host, save_host_entry, should_fallback_to_compat_ssh,
    transport_target_for_endpoint,
};
use crate::ports::{PortForwardManager, TunnelIoEvent, rewrite_localhost_url};

type EventSender = async_channel::Sender<UserEvent>;
const MAX_AGENT_REFERENCE_BYTES: u64 = 256 * 1024;
const MAX_AGENT_REFERENCES_BYTES: u64 = 1024 * 1024;
const MAX_REMOTE_DROP_BYTES: u64 = 50 * 1024 * 1024;
const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REMOTE_DIRECTORY_FILES: u32 = 30_000;

#[derive(Debug)]
pub enum CommandMessage {
    WriteFocused {
        bytes: Vec<u8>,
    },
    Write {
        pane_id: PaneId,
        bytes: Vec<u8>,
    },
    Resize {
        pane_id: PaneId,
        size: TerminalSize,
    },
    Workspace {
        session_id: SessionId,
        command: WorkspaceCommand,
    },
    ListSessions,
    AttachSession(SessionId),
    CreateSessionForPane {
        name: String,
        pane_id: PaneId,
    },
    RenameSession {
        session_id: SessionId,
        name: String,
    },
    KillSession(SessionId),
    ListAgents,
    StartAgent {
        spec: AgentSpec,
        pane_id: PaneId,
        cwd_override: Option<PathBuf>,
    },
    PromptAgent {
        session_id: AgentSessionId,
        pane_id: Option<PaneId>,
        cwd: Option<PathBuf>,
        prompt: AgentPrompt,
    },
    AuthenticateAgent {
        session_id: AgentSessionId,
        method_id: String,
    },
    ResolveAgentPermission {
        session_id: AgentSessionId,
        request_id: String,
        option_id: Option<String>,
    },
    CancelAgent(AgentSessionId),
    CloseAgent(AgentSessionId),
    SetAgentMode {
        session_id: AgentSessionId,
        mode_id: String,
    },
    SetAgentConfig {
        session_id: AgentSessionId,
        config_id: String,
        value: AgentConfigValueSelection,
    },
    RefreshAgentFiles {
        pane_id: PaneId,
    },
    /// Find a path written in a pane's output from the pane's working
    /// directory and show it in Finder.
    RevealPath {
        pane_id: PaneId,
        written: String,
    },
    /// Clear a pane's screen and history, as the palette's clear does.
    ClearPane {
        pane_id: PaneId,
    },
    /// Reset a pane's terminal.
    ResetPane {
        pane_id: PaneId,
    },
    /// Ask what these panes are running before closing `target`.
    CheckRunning {
        target: CloseTarget,
        pane_ids: Vec<PaneId>,
    },
    /// Ask for every agent in a terminal pane afresh.
    ListFleet,
    /// The agent that finished in this pane has been looked at.
    FleetSeen {
        pane_id: PaneId,
    },
    /// Let go of the ended agent session kept for a pane.
    ForgetFleetAgent {
        pane_id: PaneId,
    },
    /// Ask for the last lines a pane of another session shows.
    PaneText {
        pane_id: PaneId,
        lines: u32,
    },
    /// Refresh saved hosts, `~/.ssh/config`, Tailscale peers, and live probes.
    DiscoverHosts,
    /// Save a host entry to `hosts.json` and refresh discovery.
    SaveHost(HostEntry),
    /// Remove a saved host entry by id from `hosts.json` and refresh discovery.
    RemoveHost {
        id: String,
    },
    /// Dynamically teleport this window to Local or a remote host.
    Teleport {
        target: HostTarget,
        session_id: Option<SessionId>,
    },
    /// Retry a reconnecting remote host immediately without waiting for backoff.
    RetryReconnect,
    /// Forward a remote TCP port to localhost and optionally open a rewritten URL.
    ForwardPort {
        remote_port: u16,
        open_url: Option<String>,
    },
    /// Stop a single active port forward.
    StopForwardPort {
        remote_port: u16,
    },
    /// Stop all active port forwards on this window.
    StopAllPortForwards,
    /// Upload dropped local Finder files to the active remote native `muxd` host.
    UploadDroppedFiles {
        pane_id: PaneId,
        paths: Vec<PathBuf>,
    },
}

/// What a close is for: the focused pane, a tab, or every tab but one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseTarget {
    Pane(PaneId),
    Tab(TabId),
    OtherTabs(TabId),
}

#[derive(Clone)]
pub struct BackendHandle {
    sender: mpsc::UnboundedSender<CommandMessage>,
}

impl BackendHandle {
    pub fn send(&self, command: CommandMessage) {
        let _ = self.sender.send(command);
    }
}

pub fn spawn(
    events: EventSender,
    state_dir: Option<PathBuf>,
    initial_host: Option<String>,
) -> BackendHandle {
    let (sender, receiver) = mpsc::unbounded_channel();
    thread::Builder::new()
        .name("mux-backend".to_owned())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("mux-backend-io")
                .build()
                .expect("create backend runtime");
            if let Err(error) = runtime.block_on(run(receiver, &events, state_dir, initial_host)) {
                let _ = events.send_blocking(UserEvent::BackendError(error.to_string()));
            }
        })
        .expect("spawn backend thread");
    BackendHandle { sender }
}

/// Internal events from background discovery tasks back to the backend loop.
enum InternalEvent {
    CatalogDiscovered(HostCatalog),
    CatalogProbed(HostCatalog),
}

#[allow(clippy::cognitive_complexity, clippy::too_many_lines)]
async fn run(
    mut commands: mpsc::UnboundedReceiver<CommandMessage>,
    events: &EventSender,
    state_dir: Option<PathBuf>,
    initial_host: Option<String>,
) -> Result<()> {
    let state_dir = state_dir
        .or_else(default_state_dir)
        .ok_or_else(|| anyhow!("no application data directory"))?;
    let local_socket = socket_path(&state_dir);

    let (internal_tx, mut internal_rx) = mpsc::unbounded_channel::<InternalEvent>();
    let (tunnel_io_tx, mut tunnel_io_rx) = mpsc::unbounded_channel::<TunnelIoEvent>();
    let mut port_forwards = PortForwardManager::default();
    let mut fleet_watchers = FleetWatcherManager::default();

    // Load initial host catalog immediately so `--host <alias>` works at startup.
    let initial_dir = state_dir.clone();
    let mut catalog = tokio::task::spawn_blocking(move || discover_catalog_blocking(&initial_dir))
        .await
        .unwrap_or_default();
    send_event(events, UserEvent::HostCatalogUpdated(catalog.clone()))?;
    spawn_probe_pass(catalog.clone(), internal_tx.clone());

    // Connect to the initial target (either `--host <alias|uri>` or Local).
    let mut connection = if let Some(host_spec) = initial_host {
        match resolve_cli_host(&host_spec, &catalog) {
            Ok(entry) => {
                let probe = catalog_probe(&catalog, &entry.id);
                match connect_target_host(
                    HostTarget::Remote(entry.clone()),
                    None,
                    probe,
                    &state_dir,
                    &local_socket,
                )
                .await
                {
                    Ok(conn) => conn,
                    Err(error) => {
                        let _ = send_event(
                            events,
                            UserEvent::StripProblem(format!(
                                "couldn't reach {}: {} · opened This Mac",
                                entry.label,
                                compact_error_reason(&error)
                            )),
                        );
                        connect_target_host(
                            HostTarget::Local,
                            None,
                            None,
                            &state_dir,
                            &local_socket,
                        )
                        .await?
                    }
                }
            }
            Err(error) => {
                let _ = send_event(
                    events,
                    UserEvent::StripProblem(format!("invalid --host '{host_spec}': {error}")),
                );
                connect_target_host(HostTarget::Local, None, None, &state_dir, &local_socket)
                    .await?
            }
        }
    } else {
        connect_target_host(HostTarget::Local, None, None, &state_dir, &local_socket).await?
    };

    let mut local_daemon_host_id: Option<String> = (!connection.active_host.target.is_remote())
        .then(|| {
            connection
                .active_host
                .host_info
                .as_ref()
                .map(|info| info.host_id.clone())
        })
        .flatten()
        .or_else(|| {
            mux_daemon::read_server_metadata(&state_dir)
                .ok()
                .flatten()
                .map(|meta| meta.host_id)
        });

    connection.publish_initial_state(events).await?;
    fleet_watchers.reconcile(
        &connection.active_host,
        local_daemon_host_id.as_deref(),
        &catalog,
        &local_socket,
        events,
    );

    loop {
        let mut disconnect_reason: Option<String> = None;

        tokio::select! {
            maybe_command = commands.recv() => {
                let Some(command) = maybe_command else {
                    port_forwards.stop_all();
                    fleet_watchers.stop_all();
                    return Ok(());
                };
                match command {
                    CommandMessage::DiscoverHosts => {
                        spawn_discovery_and_probe(state_dir.clone(), internal_tx.clone());
                    }
                    CommandMessage::SaveHost(entry) => {
                        let dir = state_dir.clone();
                        match tokio::task::spawn_blocking(move || save_host_entry(&dir, entry)).await {
                            Ok(Ok(saved)) => {
                                let _ = send_event(
                                    events,
                                    UserEvent::StripNotice(format!("saved host {}", saved.label)),
                                );
                                spawn_discovery_and_probe(state_dir.clone(), internal_tx.clone());
                            }
                            Ok(Err(error)) => {
                                let _ = send_event(
                                    events,
                                    UserEvent::StripProblem(format!("couldn't save host: {error}")),
                                );
                            }
                            Err(error) => report_backend_error(events, error),
                        }
                    }
                    CommandMessage::RemoveHost { id } => {
                        let dir = state_dir.clone();
                        let remove_id = id.clone();
                        match tokio::task::spawn_blocking(move || remove_host_entry(&dir, &remove_id)).await {
                            Ok(Ok(Some(removed))) => {
                                let _ = send_event(
                                    events,
                                    UserEvent::StripNotice(format!("removed host {}", removed.label)),
                                );
                                spawn_discovery_and_probe(state_dir.clone(), internal_tx.clone());
                            }
                            Ok(Ok(None)) => {
                                let _ = send_event(
                                    events,
                                    UserEvent::StripProblem(format!("{id} is not a saved host")),
                                );
                            }
                            Ok(Err(error)) => {
                                let _ = send_event(
                                    events,
                                    UserEvent::StripProblem(format!("couldn't remove host: {error}")),
                                );
                            }
                            Err(error) => report_backend_error(events, error),
                        }
                    }
                    CommandMessage::Teleport { target, session_id } => {
                        let probe = target
                            .id()
                            .and_then(|id| catalog_probe(&catalog, id));
                        match connect_target_host(
                            target.clone(),
                            session_id,
                            probe,
                            &state_dir,
                            &local_socket,
                        )
                        .await
                        {
                            Ok(mut next_conn) => {
                                port_forwards.stop_all();
                                send_event(events, UserEvent::ForwardedPorts(Vec::new()))?;
                                send_event(events, UserEvent::ListeningPorts(Vec::new()))?;
                                next_conn.publish_initial_state(events).await?;
                                connection = next_conn;
                                if !connection.active_host.target.is_remote()
                                    && let Some(info) = connection.active_host.host_info.as_ref()
                                {
                                    local_daemon_host_id = Some(info.host_id.clone());
                                }
                                fleet_watchers.reconcile(
                                    &connection.active_host,
                                    local_daemon_host_id.as_deref(),
                                    &catalog,
                                    &local_socket,
                                    events,
                                );
                            }
                            Err(error) => {
                                let _ = send_event(
                                    events,
                                    UserEvent::StripProblem(format!(
                                        "couldn't teleport to {}: {}",
                                        target.label(),
                                        compact_error_reason(&error)
                                    )),
                                );
                            }
                        }
                    }
                    CommandMessage::RetryReconnect => {}
                    CommandMessage::ForwardPort { remote_port, open_url } => {
                        if !connection.active_host.is_remote_native() {
                            if let Some(url) = open_url {
                                let _ = send_event(
                                    events,
                                    UserEvent::PortForwardOpened {
                                        forward: crate::ports::ForwardedPort {
                                            forward_id: 0,
                                            host_label: connection.active_host.target.label().to_owned(),
                                            remote_host: "127.0.0.1".to_owned(),
                                            remote_port,
                                            local_port: remote_port,
                                        },
                                        rewritten_url: Some(url),
                                    },
                                );
                            } else {
                                let _ = send_event(
                                    events,
                                    UserEvent::StripProblem(
                                        "port forwarding requires a remote native muxd host".to_owned(),
                                    ),
                                );
                            }
                            continue;
                        }
                        let host_label = connection.active_host.target.label().to_owned();
                        match port_forwards
                            .ensure_forward(remote_port, host_label.clone(), tunnel_io_tx.clone())
                            .await
                        {
                            Ok(forward) => {
                                let rewritten_url = open_url.map(|url| {
                                    rewrite_localhost_url(&url, forward.local_port)
                                        .unwrap_or(url)
                                });
                                send_event(events, UserEvent::ForwardedPorts(port_forwards.list()))?;
                                send_event(
                                    events,
                                    UserEvent::PortForwardOpened {
                                        forward,
                                        rewritten_url,
                                    },
                                )?;
                            }
                            Err(error) => {
                                let _ = send_event(
                                    events,
                                    UserEvent::StripProblem(format!(
                                        "couldn't forward :{remote_port}: {error}"
                                    )),
                                );
                            }
                        }
                    }
                    CommandMessage::StopForwardPort { remote_port } => {
                        if let Some(stopped) = port_forwards.stop_forward(remote_port) {
                            send_event(events, UserEvent::ForwardedPorts(port_forwards.list()))?;
                            let _ = send_event(
                                events,
                                UserEvent::StripNotice(format!(
                                    "stopped forwarding {}:{}",
                                    stopped.host_label, stopped.remote_port
                                )),
                            );
                        }
                    }
                    CommandMessage::StopAllPortForwards => {
                        let count = port_forwards.list().len();
                        port_forwards.stop_all();
                        send_event(events, UserEvent::ForwardedPorts(Vec::new()))?;
                        if count > 0 {
                            let _ = send_event(
                                events,
                                UserEvent::StripNotice(format!("stopped {count} port forward(s)")),
                            );
                        }
                    }
                    other => {
                        if let Err(error) = connection.handle_command(other, events).await {
                            if connection.active_host.is_remote_native()
                                && is_disconnect_anyhow(&error)
                            {
                                disconnect_reason = Some(compact_error_reason(&error));
                            } else {
                                return Err(error);
                            }
                        }
                    }
                }
            }
            Some(internal) = internal_rx.recv() => {
                match internal {
                    InternalEvent::CatalogDiscovered(discovered) => {
                        catalog = discovered;
                        send_event(events, UserEvent::HostCatalogUpdated(catalog.clone()))?;
                    }
                    InternalEvent::CatalogProbed(probed) => {
                        catalog = probed;
                        if let Some(host_id) = connection.active_host.target.id()
                            && let Some(probe) = catalog_probe(&catalog, host_id)
                            && let Some(rtt) = probe.rtt_ms()
                            && connection.active_host.rtt_ms != Some(rtt)
                        {
                            connection.active_host.rtt_ms = Some(rtt);
                            send_event(events, UserEvent::HostChanged(connection.active_host.clone()))?;
                        }
                        send_event(events, UserEvent::HostCatalogUpdated(catalog.clone()))?;
                        fleet_watchers.reconcile(
                            &connection.active_host,
                            local_daemon_host_id.as_deref(),
                            &catalog,
                            &local_socket,
                            events,
                        );
                    }
                }
            }
            Some(io_event) = tunnel_io_rx.recv() => {
                if let Err(error) = handle_tunnel_io_event(
                    &mut connection,
                    &mut port_forwards,
                    io_event,
                )
                .await
                    && connection.active_host.is_remote_native()
                    && is_disconnect_client_error(&error)
                {
                    disconnect_reason = Some(error.to_string());
                }
            }
            event = connection.client.next_event() => {
                match event {
                    Ok(server_event) => {
                        if let Err(error) = connection
                            .handle_server_event(server_event, &mut port_forwards, events)
                            .await
                        {
                            if connection.active_host.is_remote_native()
                                && is_disconnect_anyhow(&error)
                            {
                                disconnect_reason = Some(compact_error_reason(&error));
                            } else {
                                return Err(error);
                            }
                        }
                    }
                    Err(error) => {
                        if is_stale_pane_error(&error) {
                            // Benign NotFound race from an unacknowledged WriteInput
                            // or TunnelData after a pane or tunnel already closed.
                        } else if is_disconnect_client_error(&error) {
                            disconnect_reason = Some(error.to_string());
                        } else {
                            report_backend_error(events, error);
                        }
                    }
                }
            }
        }

        if let Some(reason) = disconnect_reason {
            port_forwards.stop_all();
            let _ = send_event(events, UserEvent::ForwardedPorts(Vec::new()));
            let Some(recovered) = reconnect_loop(
                &connection,
                reason,
                &mut commands,
                &mut internal_rx,
                &internal_tx,
                &mut catalog,
                &state_dir,
                &local_socket,
                events,
            )
            .await?
            else {
                fleet_watchers.stop_all();
                return Ok(());
            };
            connection = recovered;
            connection.publish_initial_state(events).await?;
            fleet_watchers.reconcile(
                &connection.active_host,
                local_daemon_host_id.as_deref(),
                &catalog,
                &local_socket,
                events,
            );
        }
    }
}

/// Sleep/wake & network-drop resilient reconnect loop: keeps the last rendered
/// terminal frames visible on the GUI, displays a warm strip notice, retries
/// with exponential backoff (500ms -> 1s -> 2s -> 5s), and lets the user press
/// `r` to retry immediately or teleport elsewhere.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn reconnect_loop(
    previous: &BackendConnection,
    initial_reason: String,
    commands: &mut mpsc::UnboundedReceiver<CommandMessage>,
    internal_rx: &mut mpsc::UnboundedReceiver<InternalEvent>,
    internal_tx: &mpsc::UnboundedSender<InternalEvent>,
    catalog: &mut HostCatalog,
    state_dir: &Path,
    local_socket: &Path,
    events: &EventSender,
) -> Result<Option<BackendConnection>> {
    let target = previous.active_host.target.clone();
    let host_label = target.label().to_owned();
    let last_session_id = Some(previous.current_session.id);
    let mut attempt: u32 = 1;
    let mut reason = initial_reason;

    loop {
        if target.is_remote() {
            send_event(
                events,
                UserEvent::RemoteReconnecting {
                    host_label: host_label.clone(),
                    attempt,
                    reason: reason.clone(),
                },
            )?;
        }

        let wait = reconnect_backoff(attempt);
        let sleep = tokio::time::sleep(wait);
        tokio::pin!(sleep);

        let mut retry_now = false;
        let mut override_teleport: Option<(HostTarget, Option<SessionId>)> = None;

        loop {
            tokio::select! {
                () = &mut sleep => {
                    retry_now = true;
                    break;
                }
                maybe_command = commands.recv() => {
                    let Some(command) = maybe_command else {
                        return Ok(None);
                    };
                    match command {
                        CommandMessage::RetryReconnect => {
                            retry_now = true;
                            break;
                        }
                        CommandMessage::Teleport { target, session_id } => {
                            override_teleport = Some((target, session_id));
                            break;
                        }
                        CommandMessage::DiscoverHosts => {
                            spawn_discovery_and_probe(state_dir.to_path_buf(), internal_tx.clone());
                        }
                        CommandMessage::SaveHost(entry) => {
                            let dir = state_dir.to_path_buf();
                            if let Ok(Ok(saved)) = tokio::task::spawn_blocking(move || save_host_entry(&dir, entry)).await {
                                let _ = send_event(events, UserEvent::StripNotice(format!("saved host {}", saved.label)));
                                spawn_discovery_and_probe(state_dir.to_path_buf(), internal_tx.clone());
                            }
                        }
                        CommandMessage::RemoveHost { id } => {
                            let dir = state_dir.to_path_buf();
                            if let Ok(Ok(Some(removed))) = tokio::task::spawn_blocking(move || remove_host_entry(&dir, &id)).await {
                                let _ = send_event(events, UserEvent::StripNotice(format!("removed host {}", removed.label)));
                                spawn_discovery_and_probe(state_dir.to_path_buf(), internal_tx.clone());
                            }
                        }
                        // Ignore pane I/O while disconnected so buffered keystrokes
                        // don't tear down the backend.
                        _ => {}
                    }
                }
                Some(internal) = internal_rx.recv() => {
                    match internal {
                        InternalEvent::CatalogDiscovered(next)
                        | InternalEvent::CatalogProbed(next) => {
                            *catalog = next;
                            send_event(events, UserEvent::HostCatalogUpdated(catalog.clone()))?;
                        }
                    }
                }
            }
        }

        if let Some((new_target, new_session)) = override_teleport {
            let probe = new_target.id().and_then(|id| catalog_probe(catalog, id));
            match connect_target_host(
                new_target.clone(),
                new_session,
                probe,
                state_dir,
                local_socket,
            )
            .await
            {
                Ok(conn) => return Ok(Some(conn)),
                Err(error) => {
                    let _ = send_event(
                        events,
                        UserEvent::StripProblem(format!(
                            "couldn't teleport to {}: {}",
                            new_target.label(),
                            compact_error_reason(&error)
                        )),
                    );
                    continue;
                }
            }
        }

        if retry_now {
            let probe = target.id().and_then(|id| catalog_probe(catalog, id));
            match connect_target_host(
                target.clone(),
                last_session_id,
                probe,
                state_dir,
                local_socket,
            )
            .await
            {
                Ok(conn) => {
                    if target.is_remote() {
                        let _ = send_event(
                            events,
                            UserEvent::StripNotice(format!("reconnected to {host_label}")),
                        );
                    }
                    return Ok(Some(conn));
                }
                Err(error) => {
                    reason = compact_error_reason(&error);
                    attempt = attempt.saturating_add(1);
                }
            }
        }
    }
}

async fn handle_tunnel_io_event(
    connection: &mut BackendConnection,
    port_forwards: &mut PortForwardManager,
    io_event: TunnelIoEvent,
) -> Result<(), ClientError> {
    match io_event {
        TunnelIoEvent::Opened {
            tunnel_id,
            target_host,
            target_port,
            to_local,
        } => {
            port_forwards.register_tunnel(tunnel_id, to_local);
            if let Err(error) = connection
                .client
                .open_tunnel(tunnel_id, target_host, target_port)
                .await
            {
                port_forwards.close_local_tunnel(tunnel_id);
                return Err(error);
            }
        }
        TunnelIoEvent::Data { tunnel_id, bytes } => {
            if !port_forwards.has_tunnel(tunnel_id) {
                return Ok(());
            }
            connection.client.send_tunnel_data(tunnel_id, bytes).await?;
        }
        TunnelIoEvent::Closed { tunnel_id } => {
            if !port_forwards.has_tunnel(tunnel_id) {
                return Ok(());
            }
            port_forwards.close_local_tunnel(tunnel_id);
            let _ = connection.client.close_tunnel(tunnel_id).await;
        }
    }
    Ok(())
}

fn catalog_probe(catalog: &HostCatalog, host_id: &str) -> Option<HostProbeState> {
    catalog
        .hosts
        .iter()
        .find(|host| host.entry.id.eq_ignore_ascii_case(host_id))
        .map(|host| host.probe.clone())
}

fn spawn_discovery_and_probe(state_dir: PathBuf, tx: mpsc::UnboundedSender<InternalEvent>) {
    tokio::spawn(async move {
        let dir = state_dir.clone();
        let Ok(catalog) =
            tokio::task::spawn_blocking(move || discover_catalog_blocking(&dir)).await
        else {
            return;
        };
        let _ = tx.send(InternalEvent::CatalogDiscovered(catalog.clone()));
        let probed = probe_catalog(catalog).await;
        let _ = tx.send(InternalEvent::CatalogProbed(probed));
    });
}

fn spawn_probe_pass(catalog: HostCatalog, tx: mpsc::UnboundedSender<InternalEvent>) {
    tokio::spawn(async move {
        let probed = probe_catalog(catalog).await;
        let _ = tx.send(InternalEvent::CatalogProbed(probed));
    });
}

async fn connect_target_host(
    target: HostTarget,
    preferred_session: Option<SessionId>,
    probe: Option<HostProbeState>,
    state_dir: &Path,
    local_socket: &Path,
) -> Result<BackendConnection> {
    match target {
        HostTarget::Local => {
            let mut client = connect_or_start_daemon(state_dir, local_socket).await?;
            let host_info = client.host_info().clone();
            let attachment = attach_or_create_session(&mut client, preferred_session).await?;
            let active_host = ActiveHostState::local(Some(host_info));
            Ok(BackendConnection::new(client, &attachment, active_host))
        }
        HostTarget::Remote(entry) => {
            let plan = decide_connection_plan(&entry, probe.as_ref())
                .map_err(|error| anyhow!("invalid host {}: {error}", entry.label))?;
            match plan {
                ConnectionPlan::CompatSshOnly => {
                    connect_compat_ssh(entry, state_dir, local_socket).await
                }
                ConnectionPlan::NativeMuxd {
                    primary,
                    ssh_fallback,
                    allow_compat_ssh,
                } => {
                    let started = Instant::now();
                    let native_result = connect_native_with_timeout(&primary).await;
                    let native_result = match native_result {
                        Ok(client) => Ok(client),
                        Err(primary_err) => {
                            if let Some(fallback) = ssh_fallback {
                                match connect_native_with_timeout(&fallback).await {
                                    Ok(client) => Ok(client),
                                    Err(_) => Err(primary_err),
                                }
                            } else {
                                Err(primary_err)
                            }
                        }
                    };
                    match native_result {
                        Ok(mut client) => {
                            let rtt_ms =
                                u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
                            let host_info = client.host_info().clone();
                            let attachment =
                                attach_or_create_session(&mut client, preferred_session).await?;
                            let active_host = ActiveHostState {
                                target: HostTarget::Remote(entry),
                                mode: ConnectionMode::NativeMuxd,
                                rtt_ms: Some(rtt_ms),
                                host_info: Some(host_info),
                                reconnecting: None,
                            };
                            Ok(BackendConnection::new(client, &attachment, active_host))
                        }
                        Err(error)
                            if allow_compat_ssh
                                && should_fallback_to_compat_ssh(&entry, &error) =>
                        {
                            info!(
                                host = %entry.id,
                                %error,
                                "native muxd unavailable; opening host in SSH Compatibility Mode"
                            );
                            connect_compat_ssh(entry, state_dir, local_socket).await
                        }
                        Err(error) => Err(error.into()),
                    }
                }
            }
        }
    }
}

async fn connect_native_with_timeout(target: &TransportTarget) -> Result<Client, ClientError> {
    tokio::time::timeout(
        REMOTE_CONNECT_TIMEOUT,
        Client::connect_target(target, "mux-gui"),
    )
    .await
    .map_err(|_| ClientError::Transport("connection timed out".to_owned()))?
}

/// SSH Compatibility Mode: attach or create a dedicated session on the local
/// daemon whose initial pane and every subsequent split/new tab spawn
/// `ssh -o ControlMaster=auto ...` via `mux-hosts`.
async fn connect_compat_ssh(
    entry: HostEntry,
    state_dir: &Path,
    local_socket: &Path,
) -> Result<BackendConnection> {
    let mut client = connect_or_start_daemon(state_dir, local_socket).await?;
    let session_name = compat_session_name(&entry);
    let sessions = client.list_sessions().await?;
    let session_id =
        if let Some(existing) = sessions.iter().find(|session| session.name == session_name) {
            existing.id
        } else {
            let spawn_command = build_compat_spawn_command(&entry, state_dir)?;
            client
                .create_session(CreateSession {
                    name: session_name,
                    cwd: default_shell_cwd()?,
                    command: spawn_command,
                    initial_panes: 1,
                    initial_size: TerminalSize::default(),
                })
                .await?
                .id
        };
    let attachment = attach_with_best_mode(&mut client, SessionSelector::Id(session_id)).await?;
    let active_host = ActiveHostState {
        target: HostTarget::Remote(entry),
        mode: ConnectionMode::CompatSsh,
        rtt_ms: None,
        host_info: Some(client.host_info().clone()),
        reconnecting: None,
    };
    Ok(BackendConnection::new(client, &attachment, active_host))
}

async fn attach_or_create_session(
    client: &mut Client,
    preferred: Option<SessionId>,
) -> Result<SessionAttachment> {
    let sessions = client.list_sessions().await?;
    let session_id = preferred
        .filter(|wanted| sessions.iter().any(|session| session.id == *wanted))
        .or_else(|| sessions.first().map(|session| session.id));
    let session_id = match session_id {
        Some(id) => id,
        None => create_default_session(client).await?.id,
    };
    attach_with_best_mode(client, SessionSelector::Id(session_id)).await
}

async fn attach_with_best_mode(
    client: &mut Client,
    selector: SessionSelector,
) -> Result<SessionAttachment> {
    let mode = if client
        .host_info()
        .has_capability(ServerCapability::GhosttyCheckpoint)
    {
        AttachMode::GhosttyCheckpoint
    } else {
        AttachMode::VtReplay
    };
    client
        .attach_with_mode(selector, mode)
        .await
        .map_err(Into::into)
}

/// Manages lightweight background fleet watcher tasks for online Tailnet peers
/// (and for the local daemon whenever the window is teleported to a remote host).
#[derive(Default)]
struct FleetWatcherManager {
    watchers: HashMap<String, JoinHandle<()>>,
}

impl FleetWatcherManager {
    fn reconcile(
        &mut self,
        active_host: &ActiveHostState,
        local_daemon_host_id: Option<&str>,
        catalog: &HostCatalog,
        local_socket: &Path,
        events: &EventSender,
    ) {
        let active_target = &active_host.target;
        let mut excluded_remote_daemon_ids: Vec<String> = Vec::new();
        if let Some(id) = local_daemon_host_id.filter(|s| !s.is_empty()) {
            excluded_remote_daemon_ids.push(id.to_owned());
        }
        if let Some(active_daemon_id) = active_host
            .host_info
            .as_ref()
            .map(|info| info.host_id.as_str())
            .filter(|s| !s.is_empty())
            && !excluded_remote_daemon_ids
                .iter()
                .any(|known| known.eq_ignore_ascii_case(active_daemon_id))
        {
            excluded_remote_daemon_ids.push(active_daemon_id.to_owned());
        }

        let mut desired: HashMap<String, (HostOrigin, TransportTarget, Vec<String>)> =
            HashMap::new();

        if active_target.is_remote() {
            desired.insert(
                LOCAL_HOST_ID.to_owned(),
                (
                    HostOrigin::Local,
                    TransportTarget::Unix(local_socket.to_path_buf()),
                    Vec::new(),
                ),
            );
        }

        for host in &catalog.hosts {
            let HostProbeState::NativeMuxd {
                host_id: ref probed_daemon_id,
                ..
            } = host.probe
            else {
                continue;
            };
            if active_target
                .id()
                .is_some_and(|active_id| active_id.eq_ignore_ascii_case(&host.entry.id))
            {
                continue;
            }
            if !probed_daemon_id.is_empty()
                && excluded_remote_daemon_ids
                    .iter()
                    .any(|excluded| excluded.eq_ignore_ascii_case(probed_daemon_id))
            {
                continue;
            }
            if let Ok(target) = transport_target_for_endpoint(&host.entry.transport) {
                desired.insert(
                    host.entry.id.clone(),
                    (
                        HostOrigin::Remote {
                            host_id: host.entry.id.clone(),
                            host_label: host.entry.label.clone(),
                            ink: host.entry.ink,
                        },
                        target,
                        excluded_remote_daemon_ids.clone(),
                    ),
                );
            }
        }

        let active_id = active_target.id().map(str::to_owned);
        let desired_keys: HashSet<String> = desired.keys().cloned().collect();
        self.watchers.retain(|host_id, handle| {
            if desired_keys.contains(host_id) {
                true
            } else {
                handle.abort();
                // Do not clear fleet for the host that just became active;
                // active connection takes ownership of it.
                if active_id.as_deref() != Some(host_id.as_str()) {
                    let _ = events.send_blocking(UserEvent::RemoteFleetDisconnected {
                        host_id: host_id.clone(),
                    });
                }
                false
            }
        });

        for (host_id, (origin, target, excluded_ids)) in desired {
            if self.watchers.contains_key(&host_id) {
                continue;
            }
            let watcher_events = events.clone();
            let watcher_host_id = host_id.clone();
            let handle = tokio::spawn(async move {
                run_peer_fleet_watcher(
                    watcher_host_id,
                    origin,
                    target,
                    excluded_ids,
                    watcher_events,
                )
                .await;
            });
            self.watchers.insert(host_id, handle);
        }
    }

    fn stop_all(&mut self) {
        for (_, handle) in self.watchers.drain() {
            handle.abort();
        }
    }
}

async fn run_peer_fleet_watcher(
    host_id: String,
    origin: HostOrigin,
    target: TransportTarget,
    excluded_daemon_ids: Vec<String>,
    events: EventSender,
) {
    let mut retry_delay = Duration::from_secs(5);
    loop {
        if let Ok(Ok(mut client)) = tokio::time::timeout(
            Duration::from_secs(6),
            Client::connect_target(&target, "mux-fleet-watch"),
        )
        .await
        {
            let remote_daemon_id = client.host_info().host_id.as_str();
            if !remote_daemon_id.is_empty()
                && excluded_daemon_ids
                    .iter()
                    .any(|excluded| excluded.eq_ignore_ascii_case(remote_daemon_id))
            {
                let _ = events.send_blocking(UserEvent::RemoteFleetDisconnected {
                    host_id: host_id.clone(),
                });
                return;
            }
            retry_delay = Duration::from_secs(5);
            if let Ok(agents) = client.list_fleet().await {
                let _ = events.send_blocking(UserEvent::RemoteFleet {
                    host_id: host_id.clone(),
                    origin: origin.clone(),
                    agents,
                });
            }
            loop {
                match client.next_event().await {
                    Ok(ServerEvent::Fleet(event)) => {
                        let _ = events.send_blocking(UserEvent::RemoteFleetEvent {
                            host_id: host_id.clone(),
                            origin: origin.clone(),
                            event,
                        });
                    }
                    Ok(ServerEvent::ResyncRequired { .. } | ServerEvent::AgentResyncRequired) => {
                        if let Ok(agents) = client.list_fleet().await {
                            let _ = events.send_blocking(UserEvent::RemoteFleet {
                                host_id: host_id.clone(),
                                origin: origin.clone(),
                                agents,
                            });
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        warn!(%host_id, %error, "peer fleet watcher disconnected");
                        break;
                    }
                }
            }
            let _ = events.send_blocking(UserEvent::RemoteFleetDisconnected {
                host_id: host_id.clone(),
            });
        }

        tokio::time::sleep(retry_delay).await;
        retry_delay = (retry_delay * 2).min(Duration::from_secs(30));
    }
}

struct BackendConnection {
    client: Client,
    current_session: Session,
    focused_pane: Option<PaneId>,
    active_host: ActiveHostState,
    initial_attachment: Option<SessionAttachment>,
    /// Workspace commands this window made whose echo, the daemon telling
    /// every client the workspace changed, has yet to arrive. The command's
    /// own response already carried the change, so the echo is passed over
    /// rather than answered with a second snapshot of every pane.
    unechoed_commands: HashMap<SessionId, usize>,
}

impl BackendConnection {
    fn new(client: Client, attachment: &SessionAttachment, active_host: ActiveHostState) -> Self {
        Self {
            client,
            current_session: attachment.session.clone(),
            focused_pane: attachment.session.active_tab().map(|tab| tab.focused_pane),
            active_host,
            initial_attachment: Some(attachment.clone()),
            unechoed_commands: HashMap::new(),
        }
    }

    async fn publish_initial_state(&mut self, events: &EventSender) -> Result<()> {
        send_event(events, UserEvent::HostChanged(self.active_host.clone()))?;
        self.publish_sessions(events).await?;
        if let Some(attachment) = self.initial_attachment.take() {
            self.publish_attachment(events, attachment)?;
        }
        self.publish_fleet(events).await?;
        if self.active_host.is_remote_native() {
            if let Ok(ports) = self.client.list_listening_ports().await {
                send_event(events, UserEvent::ListeningPorts(ports))?;
            }
        } else {
            send_event(events, UserEvent::ListeningPorts(Vec::new()))?;
        }
        Ok(())
    }

    fn publish_attachment(
        &mut self,
        events: &EventSender,
        attachment: SessionAttachment,
    ) -> Result<()> {
        self.unechoed_commands.clear();
        self.current_session = attachment.session.clone();
        self.focused_pane = attachment.session.active_tab().map(|tab| tab.focused_pane);
        send_event(events, UserEvent::Attached(attachment))
    }

    fn publish_workspace_update(
        &mut self,
        events: &EventSender,
        attachment: SessionAttachment,
        output_continues: bool,
    ) -> Result<()> {
        self.current_session = attachment.session.clone();
        self.focused_pane = attachment.session.active_tab().map(|tab| tab.focused_pane);
        send_event(
            events,
            UserEvent::WorkspaceUpdated {
                attachment,
                output_continues,
            },
        )
    }

    fn take_echo(&mut self, session_id: SessionId) -> bool {
        match self.unechoed_commands.get_mut(&session_id) {
            Some(owed) if *owed > 0 => {
                *owed -= 1;
                true
            }
            _ => false,
        }
    }

    async fn publish_sessions(&mut self, events: &EventSender) -> Result<()> {
        match self.client.list_sessions().await {
            Ok(sessions) => send_event(events, UserEvent::Sessions(sessions)),
            Err(error) => {
                if self.active_host.is_remote_native() && is_disconnect_client_error(&error) {
                    return Err(error.into());
                }
                report_backend_error(events, error);
                Ok(())
            }
        }
    }

    async fn publish_fleet(&mut self, events: &EventSender) -> Result<()> {
        match self.client.list_fleet().await {
            Ok(agents) => send_event(events, UserEvent::Fleet(agents)),
            Err(error) => {
                if self.active_host.is_remote_native() && is_disconnect_client_error(&error) {
                    return Err(error.into());
                }
                report_backend_error(events, error);
                Ok(())
            }
        }
    }

    async fn attach_session(&mut self, events: &EventSender, session_id: SessionId) -> Result<()> {
        match attach_with_best_mode(&mut self.client, SessionSelector::Id(session_id)).await {
            Ok(attachment) => self.publish_attachment(events, attachment),
            Err(error) => {
                report_backend_error(events, error);
                Ok(())
            }
        }
    }

    async fn apply_workspace_command(
        &mut self,
        events: &EventSender,
        session_id: SessionId,
        command: WorkspaceCommand,
    ) -> Result<()> {
        let command = translate_workspace_command(&self.current_session, command);
        match self.client.workspace_command(session_id, command).await {
            Ok(attachment) => {
                *self.unechoed_commands.entry(session_id).or_default() += 1;
                self.publish_workspace_update(events, attachment, true)
            }
            Err(error) => {
                if self.active_host.is_remote_native() && is_disconnect_client_error(&error) {
                    return Err(error.into());
                }
                report_backend_error(events, error);
                Ok(())
            }
        }
    }

    async fn create_session_for_pane(
        &mut self,
        events: &EventSender,
        name: String,
        pane_id: PaneId,
    ) -> Result<()> {
        match self.client.create_session_for_pane(name, pane_id).await {
            Ok(session) => {
                self.attach_session(events, session.id).await?;
                self.publish_sessions(events).await
            }
            Err(error) => {
                report_backend_error(events, error);
                Ok(())
            }
        }
    }

    async fn rename_session(
        &mut self,
        events: &EventSender,
        session_id: SessionId,
        name: String,
    ) -> Result<()> {
        match self.client.rename_session(session_id, name).await {
            Ok(()) => self.publish_sessions(events).await,
            Err(error) => {
                report_backend_error(events, error);
                Ok(())
            }
        }
    }

    async fn kill_session(&mut self, events: &EventSender, session_id: SessionId) -> Result<()> {
        if let Err(error) = self.client.kill_session(session_id).await {
            report_backend_error(events, error);
            return Ok(());
        }
        if self.current_session.id == session_id {
            let sessions = self.client.list_sessions().await?;
            let next = if let Some(session) = sessions.first() {
                session.clone()
            } else {
                create_default_session(&mut self.client).await?
            };
            let attachment =
                attach_with_best_mode(&mut self.client, SessionSelector::Id(next.id)).await?;
            self.publish_attachment(events, attachment)?;
        }
        self.publish_sessions(events).await
    }

    /// Index the files under a pane's working directory for an agent's `@`.
    /// On a remote native `muxd` host, queries the daemon over the wire via
    /// `list_directory_files` instead of scanning local `std::fs`.
    async fn refresh_agent_files(&mut self, events: &EventSender, pane_id: PaneId) -> Result<()> {
        if self.active_host.is_remote_native() {
            let cwd = self
                .client
                .pane_working_directory(pane_id)
                .await
                .unwrap_or_else(|_| PathBuf::from("."));
            match self
                .client
                .list_directory_files(pane_id, MAX_REMOTE_DIRECTORY_FILES)
                .await
            {
                Ok(relative_paths) => {
                    let files = crate::agent_completion::index_relative_paths(relative_paths);
                    send_event(
                        events,
                        UserEvent::AgentFiles {
                            pane_id,
                            cwd,
                            files,
                        },
                    )
                }
                Err(error) => {
                    report_backend_error(events, error);
                    Ok(())
                }
            }
        } else {
            match self.client.pane_working_directory(pane_id).await {
                Ok(cwd) => {
                    let scan_root = cwd.clone();
                    let files = tokio::task::spawn_blocking(move || {
                        crate::agent_completion::index_files(&scan_root)
                    })
                    .await
                    .context("index agent reference files")?;
                    send_event(
                        events,
                        UserEvent::AgentFiles {
                            pane_id,
                            cwd,
                            files,
                        },
                    )
                }
                Err(error) => {
                    report_backend_error(events, error);
                    Ok(())
                }
            }
        }
    }

    /// Hydrate `@`-referenced files on a remote native `muxd` host using
    /// `Client::read_pane_file` instead of reading local `std::fs`.
    async fn hydrate_remote_agent_references(
        &mut self,
        pane_id: PaneId,
        cwd: Option<&Path>,
        prompt: &mut AgentPrompt,
    ) -> Result<()> {
        let mut total = 0_u64;
        for reference in &mut prompt.files {
            let relative = remote_relative_path(&reference.path, cwd);
            let bytes = self
                .client
                .read_pane_file(pane_id, relative.clone(), MAX_AGENT_REFERENCE_BYTES + 1)
                .await
                .with_context(|| format!("read remote referenced file {relative}"))?;
            let len = bytes.len() as u64;
            if len > MAX_AGENT_REFERENCE_BYTES {
                return Err(anyhow!(
                    "referenced file is larger than 256 KiB: {relative}"
                ));
            }
            total = total.saturating_add(len);
            if total > MAX_AGENT_REFERENCES_BYTES {
                return Err(anyhow!("referenced files exceed the 1 MiB prompt limit"));
            }
            if bytes.contains(&0) {
                return Err(anyhow!(
                    "binary files cannot be attached to an agent prompt: {relative}"
                ));
            }
            reference.text = String::from_utf8_lossy(&bytes).into_owned();
        }
        Ok(())
    }

    async fn upload_dropped_files(
        &mut self,
        events: &EventSender,
        pane_id: PaneId,
        paths: Vec<PathBuf>,
    ) -> Result<()> {
        if !self.active_host.is_remote_native() {
            return Ok(());
        }
        let host_label = self.active_host.target.label().to_owned();
        let mut staged = Vec::new();
        let mut skipped = 0usize;

        for path in paths {
            match tokio::fs::metadata(&path).await {
                Ok(meta) if meta.is_file() && meta.len() <= MAX_REMOTE_DROP_BYTES => {
                    match self.client.stage_file_from_path(&path).await {
                        Ok(remote_path) => staged.push(remote_path),
                        Err(error) => {
                            if is_disconnect_client_error(&error) {
                                return Err(error.into());
                            }
                            skipped += 1;
                            let _ = send_event(
                                events,
                                UserEvent::StripProblem(format!(
                                    "couldn't upload {}: {error}",
                                    path.file_name()
                                        .and_then(|name| name.to_str())
                                        .unwrap_or("file")
                                )),
                            );
                        }
                    }
                }
                Ok(meta) if !meta.is_file() => {
                    skipped += 1;
                    let _ = send_event(
                        events,
                        UserEvent::StripProblem(
                            "only regular files can be uploaded to a remote host".to_owned(),
                        ),
                    );
                }
                Ok(_) => {
                    skipped += 1;
                    let _ = send_event(
                        events,
                        UserEvent::StripProblem("skipped file larger than 50 MiB".to_owned()),
                    );
                }
                Err(error) => {
                    skipped += 1;
                    let _ = send_event(
                        events,
                        UserEvent::StripProblem(format!("couldn't read dropped file: {error}")),
                    );
                }
            }
        }

        if !staged.is_empty() {
            let count = staged.len();
            let noun = if count == 1 { "file" } else { "files" };
            let notice = if skipped > 0 {
                format!("staged {count} {noun} on {host_label} ({skipped} skipped)")
            } else {
                format!("staged {count} {noun} on {host_label}")
            };
            send_event(
                events,
                UserEvent::StagedFilesReady {
                    pane_id,
                    paths: staged,
                    notice,
                },
            )?;
        }
        Ok(())
    }

    async fn reveal_path(&mut self, events: &EventSender, pane_id: PaneId, written: &str) {
        if self.active_host.is_remote_native() {
            let _ = events.send_blocking(UserEvent::StripNotice(format!(
                "{written} is on {}",
                self.active_host.target.label()
            )));
            return;
        }
        let cwd = match self.client.pane_working_directory(pane_id).await {
            Ok(cwd) => cwd,
            Err(error) => {
                report_backend_error(events, error);
                return;
            }
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let path = crate::links::resolve_written_path(written, &cwd, home.as_deref());
        let said = if !path.exists() {
            Some(format!("nothing at {written}"))
        } else if let Err(error) = crate::links::reveal_path(&path) {
            Some(format!("couldn't show {written}: {error}"))
        } else {
            None
        };
        if let Some(said) = said {
            let _ = events.send_blocking(UserEvent::StripProblem(said));
        }
    }

    async fn check_running(
        &mut self,
        events: &EventSender,
        target: CloseTarget,
        pane_ids: Vec<PaneId>,
    ) -> Result<()> {
        match self.client.running_programs(pane_ids).await {
            Ok(running) => send_event(
                events,
                UserEvent::RunningChecked {
                    target,
                    running: running.into_iter().map(|program| program.name).collect(),
                },
            ),
            Err(error) => {
                report_backend_error(events, error);
                Ok(())
            }
        }
    }

    #[allow(clippy::cognitive_complexity, clippy::too_many_lines)]
    async fn handle_command(
        &mut self,
        command: CommandMessage,
        events: &EventSender,
    ) -> Result<()> {
        match command {
            CommandMessage::WriteFocused { bytes } => {
                let Some(pane_id) = self.focused_pane else {
                    return Ok(());
                };
                if let Err(error) = self.client.write_input(pane_id, bytes).await {
                    if self.active_host.is_remote_native() && is_disconnect_client_error(&error) {
                        return Err(error.into());
                    }
                    report_pane_result(events, Err(error));
                }
            }
            CommandMessage::Write { pane_id, bytes } => {
                if let Err(error) = self.client.write_input(pane_id, bytes).await {
                    if self.active_host.is_remote_native() && is_disconnect_client_error(&error) {
                        return Err(error.into());
                    }
                    report_pane_result(events, Err(error));
                }
            }
            CommandMessage::Resize { pane_id, size } => {
                if let Err(error) = self.client.resize_pane(pane_id, size).await {
                    if self.active_host.is_remote_native() && is_disconnect_client_error(&error) {
                        return Err(error.into());
                    }
                    report_pane_result(events, Err(error));
                }
            }
            CommandMessage::Workspace {
                session_id,
                command,
            } => {
                self.apply_workspace_command(events, session_id, command)
                    .await?;
            }
            CommandMessage::ListSessions => self.publish_sessions(events).await?,
            CommandMessage::AttachSession(session_id) => {
                self.attach_session(events, session_id).await?;
            }
            CommandMessage::CreateSessionForPane { name, pane_id } => {
                self.create_session_for_pane(events, name, pane_id).await?;
            }
            CommandMessage::RenameSession { session_id, name } => {
                self.rename_session(events, session_id, name).await?;
            }
            CommandMessage::KillSession(session_id) => {
                self.kill_session(events, session_id).await?;
            }
            CommandMessage::ListAgents => match self.client.list_agent_sessions().await {
                Ok(agents) => send_event(events, UserEvent::Agents(agents))?,
                Err(error) => report_backend_error(events, error),
            },
            CommandMessage::StartAgent {
                spec,
                pane_id,
                cwd_override,
            } => {
                let spec = if self.active_host.is_remote_native() {
                    spec
                } else {
                    spec.resolve_runtime_environment()
                };
                match self
                    .client
                    .start_agent_for_pane(spec, pane_id, cwd_override)
                    .await
                {
                    Ok(agent) => send_event(events, UserEvent::AgentStarted(agent))?,
                    Err(error) => report_backend_error(events, error),
                }
            }
            CommandMessage::PromptAgent {
                session_id,
                pane_id,
                cwd,
                mut prompt,
            } => {
                let hydrate_result = if self.active_host.is_remote_native() {
                    if let Some(target_pane) = pane_id.or(self.focused_pane) {
                        self.hydrate_remote_agent_references(
                            target_pane,
                            cwd.as_deref(),
                            &mut prompt,
                        )
                        .await
                    } else {
                        Ok(())
                    }
                } else {
                    hydrate_agent_references(&mut prompt).await
                };
                if let Err(error) = hydrate_result {
                    report_backend_error(events, error);
                    return Ok(());
                }
                report_client_result(
                    events,
                    self.client
                        .prompt_agent_with_context(session_id, prompt)
                        .await,
                );
            }
            CommandMessage::AuthenticateAgent {
                session_id,
                method_id,
            } => {
                report_client_result(
                    events,
                    self.client.authenticate_agent(session_id, method_id).await,
                );
            }
            CommandMessage::ResolveAgentPermission {
                session_id,
                request_id,
                option_id,
            } => {
                report_client_result(
                    events,
                    self.client
                        .resolve_agent_permission(session_id, request_id, option_id)
                        .await,
                );
            }
            CommandMessage::CancelAgent(session_id) => {
                report_client_result(events, self.client.cancel_agent(session_id).await);
            }
            CommandMessage::CloseAgent(session_id) => {
                report_client_result(events, self.client.close_agent(session_id).await);
            }
            CommandMessage::SetAgentMode {
                session_id,
                mode_id,
            } => {
                report_client_result(
                    events,
                    self.client.set_agent_mode(session_id, mode_id).await,
                );
            }
            CommandMessage::SetAgentConfig {
                session_id,
                config_id,
                value,
            } => {
                report_client_result(
                    events,
                    self.client
                        .set_agent_config(session_id, config_id, value)
                        .await,
                );
            }
            CommandMessage::UploadDroppedFiles { pane_id, paths } => {
                self.upload_dropped_files(events, pane_id, paths).await?;
            }
            command @ (CommandMessage::RefreshAgentFiles { .. }
            | CommandMessage::RevealPath { .. }
            | CommandMessage::ClearPane { .. }
            | CommandMessage::ResetPane { .. }
            | CommandMessage::CheckRunning { .. }
            | CommandMessage::ListFleet
            | CommandMessage::FleetSeen { .. }
            | CommandMessage::ForgetFleetAgent { .. }
            | CommandMessage::PaneText { .. }) => {
                self.handle_pane_question(command, events).await?;
            }
            CommandMessage::DiscoverHosts
            | CommandMessage::SaveHost(_)
            | CommandMessage::RemoveHost { .. }
            | CommandMessage::Teleport { .. }
            | CommandMessage::RetryReconnect
            | CommandMessage::ForwardPort { .. }
            | CommandMessage::StopForwardPort { .. }
            | CommandMessage::StopAllPortForwards => {}
        }
        Ok(())
    }

    async fn handle_pane_question(
        &mut self,
        command: CommandMessage,
        events: &EventSender,
    ) -> Result<()> {
        match command {
            CommandMessage::RefreshAgentFiles { pane_id } => {
                self.refresh_agent_files(events, pane_id).await?;
            }
            CommandMessage::RevealPath { pane_id, written } => {
                self.reveal_path(events, pane_id, &written).await;
            }
            CommandMessage::ClearPane { pane_id } => {
                report_client_result(events, self.client.clear_pane(pane_id).await);
            }
            CommandMessage::ResetPane { pane_id } => {
                report_client_result(events, self.client.reset_pane(pane_id).await);
            }
            CommandMessage::CheckRunning { target, pane_ids } => {
                self.check_running(events, target, pane_ids).await?;
            }
            CommandMessage::ListFleet => self.publish_fleet(events).await?,
            CommandMessage::FleetSeen { pane_id } => {
                report_pane_result(events, self.client.fleet_seen(pane_id).await);
            }
            CommandMessage::ForgetFleetAgent { pane_id } => {
                report_pane_result(events, self.client.forget_fleet_agent(pane_id).await);
            }
            CommandMessage::PaneText { pane_id, lines } => {
                if let Ok(text) = self.client.pane_text(pane_id, lines).await {
                    send_event(events, UserEvent::FleetPaneText { pane_id, text })?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn handle_server_event(
        &mut self,
        event: ServerEvent,
        port_forwards: &mut PortForwardManager,
        events: &EventSender,
    ) -> Result<()> {
        match event {
            event @ (ServerEvent::PaneOutput { .. }
            | ServerEvent::PaneExited { .. }
            | ServerEvent::PaneCommandFinished { .. }
            | ServerEvent::PaneCommandStarted { .. }
            | ServerEvent::PaneSecretInput { .. }
            | ServerEvent::Fleet(_)) => send_event(events, UserEvent::Server(event)),
            ServerEvent::ResyncRequired { session_id } => {
                let attachment =
                    attach_with_best_mode(&mut self.client, SessionSelector::Id(session_id))
                        .await?;
                self.publish_attachment(events, attachment)?;
                self.publish_fleet(events).await
            }
            ServerEvent::WorkspaceChanged { session_id } => {
                if self.take_echo(session_id) {
                    return Ok(());
                }
                let attachment =
                    attach_with_best_mode(&mut self.client, SessionSelector::Id(session_id))
                        .await?;
                self.unechoed_commands.clear();
                self.publish_workspace_update(events, attachment, false)
            }
            ServerEvent::Agent(event) => send_event(events, UserEvent::Agent(event)),
            ServerEvent::AgentResyncRequired => {
                let agents = self.client.list_agent_sessions().await?;
                send_event(events, UserEvent::Agents(agents))?;
                self.publish_fleet(events).await
            }
            ServerEvent::TunnelOpened { .. } => Ok(()),
            ServerEvent::TunnelData { tunnel_id, bytes } => {
                port_forwards.deliver_remote_data(tunnel_id, bytes);
                Ok(())
            }
            ServerEvent::TunnelClosed { tunnel_id, .. } => {
                port_forwards.close_local_tunnel(tunnel_id);
                Ok(())
            }
            ServerEvent::ListeningPortsChanged { ports } => {
                send_event(events, UserEvent::ListeningPorts(ports))
            }
            ServerEvent::ClipboardSet { pane_id, text } => {
                send_event(events, UserEvent::ClipboardSet { pane_id, text })
            }
        }
    }
}

fn remote_relative_path(path: &Path, cwd: Option<&Path>) -> String {
    if let Some(root) = cwd
        && let Ok(stripped) = path.strip_prefix(root)
    {
        return stripped.to_string_lossy().replace('\\', "/");
    }
    path.to_string_lossy().replace('\\', "/")
}

async fn hydrate_agent_references(prompt: &mut AgentPrompt) -> Result<()> {
    let mut total = 0_u64;
    for reference in &mut prompt.files {
        let metadata = tokio::fs::metadata(&reference.path)
            .await
            .with_context(|| format!("read referenced file {}", reference.path.display()))?;
        if !metadata.is_file() {
            return Err(anyhow!(
                "referenced path is not a file: {}",
                reference.path.display()
            ));
        }
        if metadata.len() > MAX_AGENT_REFERENCE_BYTES {
            return Err(anyhow!(
                "referenced file is larger than 256 KiB: {}",
                reference.path.display()
            ));
        }
        total = total.saturating_add(metadata.len());
        if total > MAX_AGENT_REFERENCES_BYTES {
            return Err(anyhow!("referenced files exceed the 1 MiB prompt limit"));
        }
        let bytes = tokio::fs::read(&reference.path)
            .await
            .with_context(|| format!("read referenced file {}", reference.path.display()))?;
        if bytes.contains(&0) {
            return Err(anyhow!(
                "binary files cannot be attached to an agent prompt: {}",
                reference.path.display()
            ));
        }
        reference.text = String::from_utf8_lossy(&bytes).into_owned();
    }
    Ok(())
}

fn is_disconnect_client_error(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::ConnectionClosed
            | ClientError::Io(_)
            | ClientError::Codec(_)
            | ClientError::Transport(_)
            | ClientError::ExpectedHello
    )
}

fn is_disconnect_anyhow(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ClientError>()
        .is_some_and(is_disconnect_client_error)
}

fn translate_workspace_command(session: &Session, command: WorkspaceCommand) -> WorkspaceCommand {
    let WorkspaceCommand::FocusPaneOrTab(direction) = command else {
        return command;
    };
    if session.active_tab().is_none() {
        return WorkspaceCommand::FocusPane(direction);
    }
    let before_tab = session.active_tab;
    let mut projected = session.clone();
    if projected.move_focus_or_tab(direction).is_err() {
        return WorkspaceCommand::FocusPane(direction);
    }
    if projected.active_tab != before_tab {
        return match direction {
            Direction::Left => WorkspaceCommand::PreviousTab,
            Direction::Right => WorkspaceCommand::NextTab,
            Direction::Up | Direction::Down => WorkspaceCommand::FocusPane(direction),
        };
    }
    WorkspaceCommand::FocusPane(direction)
}

fn is_stale_pane_error(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Remote(remote) if remote.code == ErrorCode::NotFound
    )
}

fn send_event(events: &EventSender, event: UserEvent) -> Result<()> {
    events
        .send_blocking(event)
        .map_err(|_| anyhow!("GUI event loop stopped"))
}

fn report_backend_error(events: &EventSender, error: impl std::fmt::Display) {
    let _ = events.send_blocking(UserEvent::BackendError(error.to_string()));
}

fn report_client_result(events: &EventSender, result: Result<(), ClientError>) {
    if let Err(error) = result {
        report_backend_error(events, error);
    }
}

fn report_pane_result(events: &EventSender, result: Result<(), ClientError>) {
    if let Err(error) = result
        && !is_stale_pane_error(&error)
    {
        report_backend_error(events, error);
    }
}

async fn connect_or_start_daemon(
    state_dir: &std::path::Path,
    socket: &std::path::Path,
) -> Result<Client> {
    match Client::connect(socket, "mux-gui").await {
        Ok(client) => return Ok(client),
        Err(ClientError::ProtocolMismatch {
            client,
            server,
            daemon_pid,
        }) => {
            info!(
                client,
                server, daemon_pid, "replacing incompatible workspace daemon"
            );
            stop_incompatible_daemon(daemon_pid).await?;
        }
        Err(_) => {}
    }

    let executable = std::env::current_exe().context("resolve mux executable")?;
    Command::new(executable)
        .arg("--daemon")
        .arg("--state-dir")
        .arg(state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("start persistent workspace daemon")?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        match Client::connect(socket, "mux-gui").await {
            Ok(client) => return Ok(client),
            Err(error) if tokio::time::Instant::now() < deadline => {
                let _ = error;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => return Err(error).context("workspace daemon did not become ready"),
        }
    }
}

async fn stop_incompatible_daemon(daemon_pid: u32) -> Result<()> {
    let status = Command::new("/bin/kill")
        .arg("-TERM")
        .arg(daemon_pid.to_string())
        .status()
        .context("stop incompatible workspace daemon")?;
    if !status.success() {
        return Err(anyhow!(
            "could not stop incompatible workspace daemon {daemon_pid}"
        ));
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while process_is_alive(daemon_pid) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    if !process_is_alive(daemon_pid) {
        return Ok(());
    }

    info!(daemon_pid, "forcing incompatible workspace daemon to stop");
    let status = Command::new("/bin/kill")
        .arg("-KILL")
        .arg(daemon_pid.to_string())
        .status()
        .context("force-stop incompatible workspace daemon")?;
    if !status.success() {
        return Err(anyhow!(
            "could not force-stop incompatible workspace daemon {daemon_pid}"
        ));
    }
    Ok(())
}

fn process_is_alive(pid: u32) -> bool {
    Command::new("/bin/kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .is_ok_and(|status| status.success())
}

async fn create_default_session(client: &mut Client) -> Result<mux_protocol::SessionSummary> {
    let shell = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("/bin/zsh"));
    client
        .create_session(CreateSession {
            name: "main".to_owned(),
            cwd: default_shell_cwd()?,
            command: SpawnCommand {
                program: shell,
                args: vec!["-l".to_owned()],
                environment: Vec::new(),
            },
            initial_panes: 1,
            initial_size: TerminalSize::default(),
        })
        .await
        .map_err(Into::into)
}

fn default_shell_cwd() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|directories| directories.home_dir().to_path_buf())
        .or_else(|| std::env::current_dir().ok())
        .context("resolve home directory")
}

pub fn build_daemon_config(state_dir: PathBuf) -> mux_daemon::DaemonConfig {
    let settings = match crate::settings::AppSettings::load(&state_dir) {
        Ok(settings) => settings,
        Err(error) => {
            warn!(
                state_dir = %state_dir.display(),
                %error,
                "could not read settings.json for embedded daemon; using defaults"
            );
            crate::settings::AppSettings::default()
        }
    };

    let tailscale_ip = if settings.server.enabled
        && settings.server.listen_tailscale
        && settings
            .server
            .bind_addr
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        match mux_daemon::resolve_tailscale_bind_addr(settings.server.tcp_port) {
            Ok(addr) => Some(addr.ip()),
            Err(reason) => {
                warn!(%reason, "Tailscale unavailable for embedded daemon");
                None
            }
        }
    } else {
        None
    };

    let resolved = settings.server.resolve_listeners(tailscale_ip);
    if let Some(warning) = resolved.warning {
        warn!(%warning, "embedded daemon server listener fallback");
    }

    let auth_token = std::env::var("MUX_AUTH_TOKEN")
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty());

    let mut config = mux_daemon::DaemonConfig::in_state_dir(state_dir);
    config.tcp_listen = resolved.tcp_listen;
    config.web_listen = resolved.web_listen;
    config.require_auth_token = resolved.require_auth_token || auth_token.is_some();
    config.auth_token = auth_token;
    config
}

pub async fn run_daemon(state_dir: PathBuf) -> Result<()> {
    let config = build_daemon_config(state_dir.clone());
    let had_network_listeners = config.tcp_listen.is_some() || config.web_listen.is_some();
    match mux_daemon::DaemonServer::new(config).run().await {
        Ok(()) => Ok(()),
        Err(error)
            if had_network_listeners
                && !matches!(error, mux_daemon::ServerError::AlreadyRunning(_)) =>
        {
            warn!(
                %error,
                "embedded daemon network listener failed to bind; falling back to local socket only"
            );
            mux_daemon::DaemonServer::new(mux_daemon::DaemonConfig::in_state_dir(state_dir))
                .run()
                .await
                .map_err(Into::into)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_workspace_starts_in_the_users_home_directory() {
        let expected = directories::BaseDirs::new()
            .expect("platform home directory")
            .home_dir()
            .to_path_buf();
        assert_eq!(default_shell_cwd().expect("default cwd"), expected);
    }

    #[test]
    fn closed_pane_races_do_not_stop_the_backend() {
        let stale = ClientError::Remote(mux_protocol::RemoteError::new(
            ErrorCode::NotFound,
            "pane already closed",
        ));
        let real = ClientError::Remote(mux_protocol::RemoteError::new(
            ErrorCode::Internal,
            "terminal failure",
        ));
        assert!(is_stale_pane_error(&stale));
        assert!(!is_stale_pane_error(&real));
    }

    #[test]
    fn disconnect_classifier_treats_eof_as_disconnect_and_not_found_as_benign() {
        assert!(is_disconnect_client_error(&ClientError::ConnectionClosed));
        assert!(is_disconnect_client_error(&ClientError::Transport(
            "broken pipe".to_owned()
        )));
        let stale = ClientError::Remote(mux_protocol::RemoteError::new(
            ErrorCode::NotFound,
            "unknown tunnel",
        ));
        assert!(!is_disconnect_client_error(&stale));
        assert!(is_stale_pane_error(&stale));
    }

    #[test]
    fn remote_relative_path_strips_cwd_prefix() {
        let cwd = Path::new("/home/ryan/mux");
        assert_eq!(
            remote_relative_path(Path::new("/home/ryan/mux/src/main.rs"), Some(cwd)),
            "src/main.rs"
        );
        assert_eq!(
            remote_relative_path(Path::new("Cargo.toml"), Some(cwd)),
            "Cargo.toml"
        );
    }

    #[test]
    fn focus_or_tab_is_translated_to_stable_daemon_commands() {
        let left = PaneId::new();
        let right = PaneId::new();
        let other = PaneId::new();
        let mut session = Session::with_panes("daily", &[left, right]).expect("session");
        let first_tab = session.active_tab;
        session.add_tab(other).expect("other tab");
        session.select_tab(first_tab).expect("first tab");

        assert_eq!(
            translate_workspace_command(
                &session,
                WorkspaceCommand::FocusPaneOrTab(Direction::Right),
            ),
            WorkspaceCommand::FocusPane(Direction::Right),
        );
        session
            .active_tab_mut()
            .expect("active tab")
            .focus(right)
            .expect("right pane");
        assert_eq!(
            translate_workspace_command(
                &session,
                WorkspaceCommand::FocusPaneOrTab(Direction::Right),
            ),
            WorkspaceCommand::NextTab,
        );
    }

    #[test]
    fn build_daemon_config_reads_server_settings_safely() {
        let dir = tempfile::tempdir().expect("temp state dir");
        // Missing settings.json -> safe local-only defaults.
        let default_cfg = build_daemon_config(dir.path().to_path_buf());
        assert_eq!(default_cfg.tcp_listen, None);
        assert_eq!(default_cfg.web_listen, None);

        // Enabled with explicit loopback bind_addr -> configures both TCP & Web.
        let mut settings = crate::settings::AppSettings::default();
        settings.server.enabled = true;
        settings.server.listen_tailscale = false;
        settings.server.bind_addr = Some("127.0.0.1".to_owned());
        settings.server.tcp_port = 4800;
        settings.server.web_enabled = true;
        settings.server.web_port = 4801;
        settings.save(dir.path()).expect("save settings");

        let enabled_cfg = build_daemon_config(dir.path().to_path_buf());
        assert_eq!(
            enabled_cfg.tcp_listen,
            Some("127.0.0.1:4800".parse().expect("tcp"))
        );
        assert_eq!(
            enabled_cfg.web_listen,
            Some("127.0.0.1:4801".parse().expect("web"))
        );

        // Corrupt settings.json -> never fails daemon startup; falls back to local-only.
        std::fs::write(dir.path().join("settings.json"), b"{not json").expect("corrupt settings");
        let fallback_cfg = build_daemon_config(dir.path().to_path_buf());
        assert_eq!(fallback_cfg.tcp_listen, None);
        assert_eq!(fallback_cfg.web_listen, None);
    }
}
