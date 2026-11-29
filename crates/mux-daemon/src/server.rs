use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mux_protocol::{
    ClientHello, ClientMessage, CodecError, ErrorCode, FrameReader, HostInfo, PROTOCOL_VERSION,
    RemoteError, Request, Response, ServerEvent, ServerHello, ServerMessage,
    UNACKNOWLEDGED_REQUEST_ID, read_frame, write_frame,
};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::state::DaemonState;

/// How often panes are looked at for programs that have finished.
const FINISHED_COMMAND_POLL: Duration = Duration::from_secs(1);
const SECRET_INPUT_POLL: Duration = Duration::from_millis(200);

/// How many of those looks go by between writing the workspace down, to
/// catch panes that have changed directory.
const SAVE_EVERY_POLLS: u32 = 5;

#[derive(Clone, Debug)]
pub struct DaemonConfig {
    pub state_dir: PathBuf,
    pub socket_path: PathBuf,
    pub replay_bytes_per_pane: usize,
}

impl DaemonConfig {
    #[must_use]
    pub fn in_state_dir(state_dir: PathBuf) -> Self {
        Self {
            socket_path: default_socket_path(&state_dir),
            state_dir,
            replay_bytes_per_pane: 4 * 1024 * 1024,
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
        let state = Arc::new(DaemonState::new(
            config.state_dir.clone(),
            config.replay_bytes_per_pane,
        ));
        Self { config, state }
    }

    pub async fn run(self) -> Result<(), ServerError> {
        std::fs::create_dir_all(&self.config.state_dir)?;
        reject_live_or_remove_stale_socket(&self.config.socket_path).await?;
        let listener = UnixListener::bind(&self.config.socket_path)?;
        set_private_socket_permissions(&self.config.socket_path)?;
        crate::shell_integration::install(&self.config.state_dir);
        crate::pane_environment::install(&self.config.socket_path);
        self.state.restore_workspace();
        self.state.restore_fleet();
        info!(socket = %self.config.socket_path.display(), "workspace daemon listening");

        // Programs finishing in a pane are noticed by looking, once a second:
        // one that prints nothing as it ends says nothing to the output.
        let watched = Arc::clone(&self.state);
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
        let watched = Arc::clone(&self.state);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(SECRET_INPUT_POLL);
            loop {
                ticks.tick().await;
                watched.announce_secret_input();
                watched.announce_fleet();
            }
        });

        loop {
            let (stream, _) = listener.accept().await?;
            let state = Arc::clone(&self.state);
            tokio::spawn(async move {
                if let Err(error) = handle_connection(stream, state).await {
                    debug!(%error, "client connection ended");
                }
            });
        }
    }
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

// One task owns each socket and its subscriptions; keeping the select loop in
// one place makes response/event wire ordering auditable.
#[allow(clippy::cognitive_complexity)]
async fn handle_connection(
    stream: UnixStream,
    state: Arc<DaemonState>,
) -> Result<(), ConnectionError> {
    let (mut reader, mut writer) = stream.into_split();
    let hello: ClientMessage = read_frame(&mut reader).await?;
    let ClientMessage::Hello(ClientHello {
        protocol_version,
        client_name,
        ..
    }) = hello
    else {
        return Err(ConnectionError::ExpectedHello);
    };

    write_frame(
        &mut writer,
        &ServerMessage::Hello(ServerHello {
            protocol_version: PROTOCOL_VERSION,
            daemon_pid: std::process::id(),
            host_info: HostInfo::local("local", "localhost", Vec::new()),
        }),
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
    let mut subscription: Option<(mux_workspace::SessionId, broadcast::Receiver<ServerEvent>)> =
        None;

    loop {
        if let Some((session_id, receiver)) = subscription.as_mut() {
            tokio::select! {
                incoming = incoming.next() => {
                    let message = incoming.ok_or(ConnectionError::ClientDisconnected)??;
                    process_message(message, &state, &mut writer, &mut subscription).await?;
                }
                event = receiver.recv() => {
                    match event {
                        Ok(event) => write_frame(&mut writer, &ServerMessage::Event(event)).await?,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            write_frame(
                                &mut writer,
                                &ServerMessage::Event(ServerEvent::ResyncRequired {
                                    session_id: *session_id,
                                }),
                            ).await?;
                        }
                        Err(broadcast::error::RecvError::Closed) => subscription = None,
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
                    process_message(message, &state, &mut writer, &mut subscription).await?;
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
    state: &DaemonState,
    writer: &mut W,
    subscription: &mut Option<(mux_workspace::SessionId, broadcast::Receiver<ServerEvent>)>,
) -> Result<(), ConnectionError>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let ClientMessage::Request {
        request_id,
        request,
    } = message
    else {
        return Err(ConnectionError::UnexpectedHello);
    };
    let unacknowledged_input =
        request_id == UNACKNOWLEDGED_REQUEST_ID && matches!(&request, Request::WriteInput { .. });

    let response = match request {
        Request::Health => Ok(Response::Pong),
        Request::ListSessions => Ok(Response::Sessions(state.list_sessions())),
        Request::CreateSession(request) => {
            state.create_session(request).map(Response::SessionCreated)
        }
        Request::AttachSession { session, .. } => match state.prepare_attach(&session) {
            Ok((attachment, receiver)) => {
                let session_id = attachment.session.id;
                *subscription = Some((session_id, receiver));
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
            .workspace_command(session_id, command)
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
        Request::HostInfo => Ok(Response::HostInfo(HostInfo::local(
            "local",
            "localhost",
            Vec::new(),
        ))),
        Request::ListListeningPorts
        | Request::OpenTunnel { .. }
        | Request::TunnelData { .. }
        | Request::CloseTunnel { .. }
        | Request::StartReverseForward { .. }
        | Request::StopReverseForward { .. }
        | Request::StageFile { .. }
        | Request::ListDirectoryFiles { .. }
        | Request::ReadPaneFile { .. } => Err(RemoteError::new(
            ErrorCode::Unsupported,
            "request is not yet implemented by this daemon",
        )),
    };

    if unacknowledged_input && response == Ok(Response::Ack) {
        return Ok(());
    }

    write_response(writer, request_id, response).await
}

async fn write_response<W>(
    writer: &mut W,
    request_id: u64,
    response: Result<Response, mux_protocol::RemoteError>,
) -> Result<(), ConnectionError>
where
    W: tokio::io::AsyncWrite + Unpin,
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
    #[error("protocol mismatch: client={client}, server={server}")]
    ProtocolMismatch { client: u16, server: u16 },
}
