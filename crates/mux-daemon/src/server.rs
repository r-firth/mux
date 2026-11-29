use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mux_protocol::{
    AttachMode, ClientHello, ClientMessage, CodecError, ErrorCode, FrameReader, PROTOCOL_VERSION,
    RemoteError, Request, Response, ServerEvent, ServerHello, ServerMessage,
    UNACKNOWLEDGED_REQUEST_ID, read_frame, write_frame,
};
use mux_web::{WebServer, WebServerConfig};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};

use crate::auth::{
    ServerMetadata, load_or_create_auth_token, load_or_create_host_id, local_host_info,
    system_hostname, verify_token, write_server_metadata,
};
use crate::staging::UploadManager;
use crate::state::DaemonState;
use crate::tunnels::TunnelManager;
use crate::web::DaemonWebBackend;

/// How often panes are looked at for programs that have finished.
const FINISHED_COMMAND_POLL: Duration = Duration::from_secs(1);
const SECRET_INPUT_POLL: Duration = Duration::from_millis(200);
/// How often listening TCP ports owned by pane child processes are polled.
const LISTENING_PORTS_POLL: Duration = Duration::from_secs(3);
/// Maximum staleness before `Request::ListListeningPorts` triggers an immediate refresh.
const LISTENING_PORTS_STALE_AFTER: Duration = Duration::from_secs(1);

/// How many of those looks go by between writing the workspace down, to
/// catch panes that have changed directory.
const SAVE_EVERY_POLLS: u32 = 5;

/// Bounded per-connection channel for tunnel events (`TunnelOpened`,
/// `TunnelData`, `TunnelClosed`).
const TUNNEL_EVENT_QUEUE_CAPACITY: usize = 512;

#[derive(Clone)]
pub struct DaemonConfig {
    pub state_dir: PathBuf,
    pub socket_path: PathBuf,
    pub replay_bytes_per_pane: usize,
    pub tcp_listen: Option<SocketAddr>,
    pub web_listen: Option<SocketAddr>,
    pub auth_token: Option<String>,
}

impl std::fmt::Debug for DaemonConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonConfig")
            .field("state_dir", &self.state_dir)
            .field("socket_path", &self.socket_path)
            .field("replay_bytes_per_pane", &self.replay_bytes_per_pane)
            .field("tcp_listen", &self.tcp_listen)
            .field("web_listen", &self.web_listen)
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl DaemonConfig {
    #[must_use]
    pub fn in_state_dir(state_dir: PathBuf) -> Self {
        Self {
            socket_path: default_socket_path(&state_dir),
            state_dir,
            replay_bytes_per_pane: 4 * 1024 * 1024,
            tcp_listen: None,
            web_listen: None,
            auth_token: None,
        }
    }
}

#[must_use]
pub fn default_socket_path(state_dir: &Path) -> PathBuf {
    state_dir.join("daemon.sock")
}

pub struct DaemonServer {
    config: DaemonConfig,
    state: Arc<DaemonState>,
}

impl DaemonServer {
    #[must_use]
    pub fn new(config: DaemonConfig) -> Self {
        let host_id = load_or_create_host_id(&config.state_dir)
            .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());
        let hostname = system_hostname();
        let host_info = local_host_info(host_id, hostname);
        let state = Arc::new(DaemonState::with_host_info(
            config.state_dir.clone(),
            config.replay_bytes_per_pane,
            host_info,
        ));
        Self { config, state }
    }

    #[must_use]
    pub fn state(&self) -> Arc<DaemonState> {
        Arc::clone(&self.state)
    }

    pub async fn run(self) -> Result<(), ServerError> {
        std::fs::create_dir_all(&self.config.state_dir)?;
        // Ensure `<state_dir>/host-id` is persisted with mode 0600 even if the
        // directory did not exist yet when `DaemonServer::new` ran.
        let _ = load_or_create_host_id(&self.config.state_dir)?;

        reject_live_or_remove_stale_socket(&self.config.socket_path).await?;
        let unix_listener = UnixListener::bind(&self.config.socket_path)?;
        set_private_socket_permissions(&self.config.socket_path)?;

        let needs_network_auth =
            self.config.tcp_listen.is_some() || self.config.web_listen.is_some();
        let network_token: Option<Arc<str>> = if needs_network_auth {
            let token = load_or_create_auth_token(
                &self.config.state_dir,
                self.config.auth_token.as_deref(),
            )?;
            Some(Arc::from(token))
        } else {
            None
        };

        let (tcp_listener, bound_tcp_addr) = if let Some(addr) = self.config.tcp_listen {
            let listener = TcpListener::bind(addr).await?;
            let local_addr = listener.local_addr()?;
            (Some(listener), Some(local_addr))
        } else {
            (None, None)
        };

        let (web_server, bound_web_addr) = if let Some(addr) = self.config.web_listen {
            let web_config = WebServerConfig {
                bind_addr: addr,
                auth_token: network_token.as_deref().map(str::to_owned),
            };
            let backend = Arc::new(DaemonWebBackend::new(
                Arc::clone(&self.state),
                Some(addr.port()),
            ));
            let server = WebServer::bind(
                web_config,
                Arc::clone(&backend) as Arc<dyn mux_web::WebBackend>,
            )
            .await?;
            let local_addr = server.local_addr();
            backend.set_web_port(local_addr.port());
            (Some(server), Some(local_addr))
        } else {
            (None, None)
        };

        let host_info = self.state.host_info();
        write_server_metadata(
            &self.config.state_dir,
            &ServerMetadata {
                pid: std::process::id(),
                host_id: host_info.host_id,
                hostname: host_info.hostname,
                tcp_listen: bound_tcp_addr,
                web_listen: bound_web_addr,
            },
        )?;

        crate::shell_integration::install(&self.config.state_dir);
        crate::pane_environment::install(&self.config.socket_path);
        self.state.restore_workspace();
        self.state.restore_fleet();

        info!(
            socket = %self.config.socket_path.display(),
            tcp = ?bound_tcp_addr,
            web = ?bound_web_addr,
            "workspace daemon listening"
        );

        spawn_background_pollers(Arc::clone(&self.state));
        spawn_network_servers(
            web_server,
            tcp_listener,
            Arc::clone(&self.state),
            network_token,
        );

        loop {
            let (stream, _) = unix_listener.accept().await?;
            let state = Arc::clone(&self.state);
            tokio::spawn(async move {
                // Local Unix socket (mode 0600) is always trusted without a bearer token.
                if let Err(error) = handle_connection(stream, state, None).await {
                    debug!(%error, "client connection ended");
                }
            });
        }
    }
}

fn spawn_network_servers(
    web_server: Option<WebServer>,
    tcp_listener: Option<TcpListener>,
    state: Arc<DaemonState>,
    network_token: Option<Arc<str>>,
) {
    if let Some(web_server) = web_server {
        tokio::spawn(async move {
            if let Err(error) = web_server.serve().await {
                warn!(%error, "embedded web gateway stopped");
            }
        });
    }

    if let Some(tcp_listener) = tcp_listener {
        tokio::spawn(async move {
            loop {
                match tcp_listener.accept().await {
                    Ok((stream, peer_addr)) => {
                        let _ = stream.set_nodelay(true);
                        let state = Arc::clone(&state);
                        let token = network_token.clone();
                        tokio::spawn(async move {
                            if let Err(error) = handle_connection(stream, state, token).await {
                                debug!(%peer_addr, %error, "TCP client connection ended");
                            }
                        });
                    }
                    Err(error) => {
                        warn!(%error, "TCP listener accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        });
    }
}

fn spawn_background_pollers(state: Arc<DaemonState>) {
    // Programs finishing in a pane are noticed by looking, once a second:
    // one that prints nothing as it ends says nothing to the output.
    let watched = Arc::clone(&state);
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(FINISHED_COMMAND_POLL);
        let mut polls = 0_u32;
        loop {
            ticks.tick().await;
            watched.announce_finished_commands();
            polls = (polls + 1) % SAVE_EVERY_POLLS;
            if polls == 0 {
                watched.save_workspace();
                watched.save_pane_text();
                watched.save_fleet();
            }
        }
    });

    // A password prompt is looked for more often, so the pane says so
    // before the first key of the password.
    let watched = Arc::clone(&state);
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(SECRET_INPUT_POLL);
        loop {
            ticks.tick().await;
            watched.announce_secret_input();
            watched.announce_fleet();
        }
    });

    // Listening TCP ports owned by pane child processes are polled every 3s
    // off the main daemon lock on a blocking thread.
    let watched = state;
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(LISTENING_PORTS_POLL);
        loop {
            ticks.tick().await;
            let state_for_poll = Arc::clone(&watched);
            let _ = tokio::task::spawn_blocking(move || {
                let _ = state_for_poll.refresh_listening_ports();
            })
            .await;
        }
    });
}

async fn reject_live_or_remove_stale_socket(path: &Path) -> Result<(), ServerError> {
    if !path.exists() {
        return Ok(());
    }
    if UnixStream::connect(path).await.is_ok() {
        Err(ServerError::AlreadyRunning(path.to_path_buf()))
    } else {
        warn!(socket = %path.display(), "removing stale daemon socket");
        std::fs::remove_file(path)?;
        Ok(())
    }
}

#[cfg(unix)]
fn set_private_socket_permissions(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

struct ConnectionContext {
    state: Arc<DaemonState>,
    subscription: Option<(mux_workspace::SessionId, broadcast::Receiver<ServerEvent>)>,
    attach_mode: AttachMode,
    tunnels: TunnelManager,
    uploads: UploadManager,
}

// One task owns each socket and its subscriptions; keeping the select loop in
// one place makes response/event wire ordering auditable.
#[allow(clippy::cognitive_complexity, clippy::too_many_lines)]
async fn handle_connection<S>(
    stream: S,
    state: Arc<DaemonState>,
    required_auth_token: Option<Arc<str>>,
) -> Result<(), ConnectionError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let hello: ClientMessage = read_frame(&mut reader).await?;
    let ClientMessage::Hello(ClientHello {
        protocol_version,
        client_name,
        auth_token,
        ..
    }) = hello
    else {
        return Err(ConnectionError::ExpectedHello);
    };

    if let Some(expected_token) = required_auth_token.as_deref()
        && !verify_token(expected_token, auth_token.as_deref())
    {
        write_frame(
            &mut writer,
            &ServerMessage::Response {
                request_id: 0,
                response: Err(RemoteError::new(
                    ErrorCode::Unauthorized,
                    "invalid or missing auth token",
                )),
            },
        )
        .await?;
        return Err(ConnectionError::Unauthorized);
    }

    write_frame(
        &mut writer,
        &ServerMessage::Hello(ServerHello::new(std::process::id(), state.host_info())),
    )
    .await?;
    if protocol_version != PROTOCOL_VERSION {
        return Err(ConnectionError::ProtocolMismatch {
            client: protocol_version,
            server: PROTOCOL_VERSION,
        });
    }
    debug!(%client_name, "client attached to daemon transport");

    let mut incoming = FrameReader::<ClientMessage>::spawn(reader);
    let mut agent_events = state.subscribe_agent_events();
    let mut fleet_events = state.subscribe_fleet_events();
    let mut global_events = state.subscribe_global_events();
    let (tunnel_tx, mut tunnel_events) = mpsc::channel(TUNNEL_EVENT_QUEUE_CAPACITY);

    let uploads = UploadManager::new(state.state_dir().to_path_buf());
    let mut ctx = ConnectionContext {
        state,
        subscription: None,
        attach_mode: AttachMode::GhosttyCheckpoint,
        tunnels: TunnelManager::new(tunnel_tx),
        uploads,
    };

    loop {
        if let Some((session_id, receiver)) = ctx.subscription.as_mut() {
            let session_id = *session_id;
            tokio::select! {
                incoming = incoming.next() => {
                    let message = incoming.ok_or(ConnectionError::ClientDisconnected)??;
                    process_message(message, &mut ctx, &mut writer).await?;
                }
                event = receiver.recv() => {
                    match event {
                        Ok(event) => write_frame(&mut writer, &ServerMessage::Event(event)).await?,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            write_frame(
                                &mut writer,
                                &ServerMessage::Event(ServerEvent::ResyncRequired {
                                    session_id,
                                }),
                            ).await?;
                        }
                        Err(broadcast::error::RecvError::Closed) => ctx.subscription = None,
                    }
                }
                Some(event) = tunnel_events.recv() => {
                    write_frame(&mut writer, &ServerMessage::Event(event)).await?;
                }
                event = global_events.recv() => {
                    if let Ok(event) = event {
                        write_frame(&mut writer, &ServerMessage::Event(event)).await?;
                    }
                }
                event = fleet_events.recv() => {
                    match event {
                        Ok(event) => write_frame(&mut writer, &ServerMessage::Event(ServerEvent::Fleet(event))).await?,
                        // A client that fell behind lists the fleet again
                        // when it next shows it; nothing here is lost for
                        // good.
                        Err(broadcast::error::RecvError::Lagged(_) | broadcast::error::RecvError::Closed) => {}
                    }
                }
                event = agent_events.recv() => {
                    match event {
                        Ok(event) => write_frame(&mut writer, &ServerMessage::Event(ServerEvent::Agent(event))).await?,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            write_frame(
                                &mut writer,
                                &ServerMessage::Event(ServerEvent::AgentResyncRequired),
                            ).await?;
                        }
                        Err(broadcast::error::RecvError::Closed) => {}
                    }
                }
            }
        } else {
            tokio::select! {
                incoming = incoming.next() => {
                    let message = incoming.ok_or(ConnectionError::ClientDisconnected)??;
                    process_message(message, &mut ctx, &mut writer).await?;
                }
                Some(event) = tunnel_events.recv() => {
                    write_frame(&mut writer, &ServerMessage::Event(event)).await?;
                }
                event = global_events.recv() => {
                    if let Ok(event) = event {
                        write_frame(&mut writer, &ServerMessage::Event(event)).await?;
                    }
                }
                event = fleet_events.recv() => {
                    match event {
                        Ok(event) => write_frame(&mut writer, &ServerMessage::Event(ServerEvent::Fleet(event))).await?,
                        // A client that fell behind lists the fleet again
                        // when it next shows it; nothing here is lost for
                        // good.
                        Err(broadcast::error::RecvError::Lagged(_) | broadcast::error::RecvError::Closed) => {}
                    }
                }
                event = agent_events.recv() => {
                    match event {
                        Ok(event) => write_frame(&mut writer, &ServerMessage::Event(ServerEvent::Agent(event))).await?,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            write_frame(
                                &mut writer,
                                &ServerMessage::Event(ServerEvent::AgentResyncRequired),
                            ).await?;
                        }
                        Err(broadcast::error::RecvError::Closed) => {}
                    }
                }
            }
        }
    }
}

// One arm per request; splitting the dispatch would only scatter it.
#[allow(clippy::too_many_lines)]
async fn process_message<W>(
    message: ClientMessage,
    ctx: &mut ConnectionContext,
    writer: &mut W,
) -> Result<(), ConnectionError>
where
    W: AsyncWrite + Unpin,
{
    let ClientMessage::Request {
        request_id,
        request,
    } = message
    else {
        return Err(ConnectionError::UnexpectedHello);
    };
    let unacknowledged = request_id == UNACKNOWLEDGED_REQUEST_ID
        && matches!(
            &request,
            Request::WriteInput { .. } | Request::TunnelData { .. }
        );

    let state = &ctx.state;
    let response = match request {
        Request::Health => Ok(Response::Pong),
        Request::ListSessions => Ok(Response::Sessions(state.list_sessions())),
        Request::CreateSession(request) => {
            state.create_session(request).map(Response::SessionCreated)
        }
        Request::AttachSession { session, mode } => match state.prepare_attach(&session, mode) {
            Ok((attachment, receiver)) => {
                let session_id = attachment.session.id;
                ctx.attach_mode = mode;
                ctx.subscription = Some((session_id, receiver));
                Ok(Response::Attached(attachment))
            }
            Err(error) => Err(error),
        },
        Request::WriteInput { pane_id, bytes } => {
            state.write_input(pane_id, &bytes).map(|()| Response::Ack)
        }
        Request::ResizePane { pane_id, size } => {
            state.resize_pane(pane_id, size).map(|()| Response::Ack)
        }
        Request::WorkspaceCommand {
            session_id,
            command,
        } => state
            .workspace_command_with_mode(session_id, command, ctx.attach_mode)
            .map(Response::Attached),
        Request::ListAgentSessions => Ok(Response::AgentSessions(state.list_agents())),
        Request::StartAgent { spec, cwd } => state
            .start_agent(&spec, cwd)
            .map(Box::new)
            .map(Response::AgentStarted),
        Request::PromptAgent { session_id, prompt } => state
            .prompt_agent(session_id, prompt)
            .map(|()| Response::Ack),
        Request::ResolveAgentPermission {
            session_id,
            request_id,
            option_id,
        } => state
            .resolve_agent_permission(session_id, request_id, option_id)
            .map(|()| Response::Ack),
        Request::CancelAgent { session_id } => {
            state.cancel_agent(session_id).map(|()| Response::Ack)
        }
        Request::CloseAgent { session_id } => state.close_agent(session_id).map(|()| Response::Ack),
        Request::StartAgentForPane {
            spec,
            pane_id,
            cwd_override,
        } => state
            .start_agent_for_pane(&spec, pane_id, cwd_override)
            .map(Box::new)
            .map(Response::AgentStarted),
        Request::SetAgentMode {
            session_id,
            mode_id,
        } => state
            .set_agent_mode(session_id, mode_id)
            .map(|()| Response::Ack),
        Request::SetAgentConfig {
            session_id,
            config_id,
            value,
        } => state
            .set_agent_config(session_id, config_id, value)
            .map(|()| Response::Ack),
        Request::CreateSessionForPane { name, pane_id } => state
            .create_session_for_pane(name, pane_id)
            .map(Response::SessionCreated),
        Request::RenameSession { session_id, name } => state
            .rename_session(session_id, &name)
            .map(|()| Response::Ack),
        Request::KillSession { session_id } => {
            state.kill_session(session_id).map(|()| Response::Ack)
        }
        Request::AuthenticateAgent {
            session_id,
            method_id,
        } => state
            .authenticate_agent(session_id, method_id)
            .map(|()| Response::Ack),
        Request::PaneWorkingDirectory { pane_id } => state
            .pane_working_directory(pane_id)
            .map(Response::WorkingDirectory),
        Request::RunningPrograms { pane_ids } => {
            Ok(Response::RunningPrograms(state.running_programs(&pane_ids)))
        }
        Request::ClearPane { pane_id } => state.clear_pane(pane_id).map(|()| Response::Ack),
        Request::ResetPane { pane_id } => state.reset_pane(pane_id).map(|()| Response::Ack),
        Request::ListFleet => Ok(Response::Fleet(state.list_fleet())),
        Request::ReportAgent { pane_id, report } => {
            state.report_agent(pane_id, report).map(|()| Response::Ack)
        }
        Request::FleetSeen { pane_id } => {
            state.fleet_seen(pane_id);
            Ok(Response::Ack)
        }
        Request::ForgetFleetAgent { pane_id } => {
            state.forget_fleet_agent(pane_id);
            Ok(Response::Ack)
        }
        Request::PaneText { pane_id, lines } => {
            state.pane_text(pane_id, lines).map(Response::PaneText)
        }
        Request::HostInfo => Ok(Response::HostInfo(state.host_info())),
        Request::ListListeningPorts => {
            let state_clone = Arc::clone(&ctx.state);
            tokio::task::spawn_blocking(move || {
                state_clone.refresh_listening_ports_if_stale(LISTENING_PORTS_STALE_AFTER)
            })
            .await
            .map(Response::ListeningPorts)
            .map_err(|err| {
                RemoteError::new(ErrorCode::Internal, format!("port poll failed: {err}"))
            })
        }
        Request::OpenTunnel {
            tunnel_id,
            target_host,
            target_port,
        } => ctx
            .tunnels
            .open_tunnel(tunnel_id, &target_host, target_port)
            .await
            .map(|()| Response::Ack),
        Request::TunnelData { tunnel_id, bytes } => ctx
            .tunnels
            .send_data(tunnel_id, bytes)
            .await
            .map(|()| Response::Ack),
        Request::CloseTunnel { tunnel_id } => {
            ctx.tunnels.close_tunnel(tunnel_id);
            Ok(Response::Ack)
        }
        Request::StartReverseForward {
            forward_id,
            bind_addr,
            bind_port,
        } => ctx
            .tunnels
            .start_reverse_forward(forward_id, &bind_addr, bind_port)
            .await
            .map(|bound_port| Response::ReverseForwardStarted { bound_port }),
        Request::StopReverseForward { forward_id } => ctx
            .tunnels
            .stop_reverse_forward(forward_id)
            .map(|()| Response::Ack),
        Request::StageFile {
            upload_id,
            filename,
            chunk,
            done,
        } => ctx.uploads.stage_chunk(upload_id, &filename, &chunk, done),
        Request::ListDirectoryFiles { pane_id, max_files } => {
            let state_clone = Arc::clone(&ctx.state);
            tokio::task::spawn_blocking(move || {
                state_clone.list_directory_files(pane_id, max_files)
            })
            .await
            .map_err(|err| {
                RemoteError::new(ErrorCode::Internal, format!("directory list failed: {err}"))
            })
            .and_then(|res| res.map(Response::DirectoryFiles))
        }
        Request::ReadPaneFile {
            pane_id,
            relative_path,
            max_bytes,
        } => {
            let state_clone = Arc::clone(&ctx.state);
            tokio::task::spawn_blocking(move || {
                state_clone.read_pane_file(pane_id, &relative_path, max_bytes)
            })
            .await
            .map_err(|err| {
                RemoteError::new(ErrorCode::Internal, format!("file read failed: {err}"))
            })
            .and_then(|res| res.map(Response::FileBytes))
        }
    };

    if unacknowledged && response == Ok(Response::Ack) {
        return Ok(());
    }

    write_response(writer, request_id, response).await
}

async fn write_response<W>(
    writer: &mut W,
    request_id: u64,
    response: Result<Response, RemoteError>,
) -> Result<(), ConnectionError>
where
    W: AsyncWrite + Unpin,
{
    write_frame(
        writer,
        &ServerMessage::Response {
            request_id,
            response,
        },
    )
    .await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("daemon is already running at {0}")]
    AlreadyRunning(PathBuf),
    #[error("daemon I/O failed: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, thiserror::Error)]
enum ConnectionError {
    #[error("protocol codec failed: {0}")]
    Codec(#[from] CodecError),
    #[error("client did not begin with a hello message")]
    ExpectedHello,
    #[error("client sent a second hello message")]
    UnexpectedHello,
    #[error("client disconnected")]
    ClientDisconnected,
    #[error("client authentication failed")]
    Unauthorized,
    #[error("protocol mismatch: client={client}, server={server}")]
    ProtocolMismatch { client: u16, server: u16 },
}
