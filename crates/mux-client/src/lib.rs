//! Transport-agnostic client for local and remote Mux daemons.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};

pub mod hook;
pub mod transport;

pub use transport::TransportTarget;

use directories::ProjectDirs;
use mux_acp::{AgentConfigValueSelection, AgentPrompt, AgentSessionSnapshot, AgentSpec};
use mux_protocol::{
    AttachMode, ClientCapability, ClientHello, ClientMessage, CodecError, CreateSession,
    FrameReader, HostInfo, ListeningPort, PROTOCOL_VERSION, RemoteError, Request, Response,
    RunningProgram, ServerEvent, ServerMessage, SessionAttachment, SessionSelector, SessionSummary,
    UNACKNOWLEDGED_REQUEST_ID, read_frame, validate_relative_pane_path, validate_stage_filename,
    write_frame,
};
use mux_terminal::{TerminalError, TerminalSize};
use mux_workspace::{AgentSessionId, PaneId, SessionId, WorkspaceCommand};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::process::Command;

use crate::transport::{
    BoxedWriter, ChildGuard, TransportConnection, connect_child_command, connect_transport,
};

/// Chunk size used by [`Client::stage_file_from_path`], kept well below
/// [`mux_protocol::MAX_FRAME_LENGTH`] so uploads never starve interactive frames.
pub const STAGE_FILE_CHUNK_SIZE: usize = 256 * 1024;

pub struct Client {
    reader: FrameReader<ServerMessage>,
    writer: BoxedWriter,
    _child: Option<ChildGuard>,
    next_request_id: u64,
    next_upload_id: u64,
    pending_events: VecDeque<ServerEvent>,
    next_output_sequence: HashMap<PaneId, u64>,
    desynced_session: Option<SessionId>,
    daemon_pid: u32,
    host_info: HostInfo,
}

impl Client {
    /// Connect to a local daemon over its Unix domain socket using default
    /// desktop capabilities.
    pub async fn connect(socket_path: &Path, client_name: &str) -> Result<Self, ClientError> {
        Self::connect_target(
            &TransportTarget::Unix(socket_path.to_path_buf()),
            client_name,
        )
        .await
    }

    /// Connect to a local or remote daemon described by [`TransportTarget`]
    /// using default desktop capabilities.
    pub async fn connect_target(
        target: &TransportTarget,
        client_name: &str,
    ) -> Result<Self, ClientError> {
        Self::connect_target_with_capabilities(
            target,
            client_name,
            ClientCapability::desktop_defaults(),
        )
        .await
    }

    /// Connect to a [`TransportTarget`] with an explicit capability list.
    pub async fn connect_target_with_capabilities(
        target: &TransportTarget,
        client_name: &str,
        capabilities: Vec<ClientCapability>,
    ) -> Result<Self, ClientError> {
        let connection = connect_transport(target).await?;
        let hello = ClientHello::new(client_name)
            .with_capabilities(capabilities)
            .with_auth_token(target.auth_token().map(str::to_owned));
        Self::handshake(connection, hello).await
    }

    /// Connect over any bidirectional async stream (useful for tests and
    /// WebSocket adapters) using default desktop capabilities.
    pub async fn connect_stream<S>(stream: S, client_name: &str) -> Result<Self, ClientError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        Self::connect_stream_with_hello(stream, ClientHello::new(client_name)).await
    }

    /// Connect over any bidirectional async stream with a custom [`ClientHello`].
    pub async fn connect_stream_with_hello<S>(
        stream: S,
        hello: ClientHello,
    ) -> Result<Self, ClientError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (reader, writer) = tokio::io::split(stream);
        Self::connect_parts(reader, writer, hello).await
    }

    /// Connect over arbitrary separate read and write halves (such as pipe
    /// pairs or split WebSocket byte streams).
    pub async fn connect_parts<R, W>(
        reader: R,
        writer: W,
        hello: ClientHello,
    ) -> Result<Self, ClientError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let connection = TransportConnection {
            reader: Box::pin(reader),
            writer: Box::pin(writer),
            child: None,
        };
        Self::handshake(connection, hello).await
    }

    /// Spawn a child process whose stdin/stdout speak the framed Mux protocol
    /// and complete the handshake. The child is killed when the client drops.
    pub async fn connect_stdio_command(
        command: Command,
        hello: ClientHello,
    ) -> Result<Self, ClientError> {
        let connection = connect_child_command(command)?;
        Self::handshake(connection, hello).await
    }

    async fn handshake(
        mut connection: TransportConnection,
        hello: ClientHello,
    ) -> Result<Self, ClientError> {
        if let Err(error) = write_frame(&mut connection.writer, &ClientMessage::Hello(hello)).await
        {
            return Err(enrich_handshake_error(error, connection.child.as_mut()).await);
        }
        let message: ServerMessage = match read_frame(&mut connection.reader).await {
            Ok(message) => message,
            Err(error) => {
                return Err(enrich_handshake_error(error, connection.child.as_mut()).await);
            }
        };
        let hello = match message {
            ServerMessage::Hello(hello) => hello,
            ServerMessage::Response {
                response: Err(remote),
                ..
            } => return Err(ClientError::Remote(remote)),
            ServerMessage::Response { .. } | ServerMessage::Event(_) => {
                return Err(ClientError::ExpectedHello);
            }
        };
        if hello.protocol_version != PROTOCOL_VERSION {
            return Err(ClientError::ProtocolMismatch {
                client: PROTOCOL_VERSION,
                server: hello.protocol_version,
                daemon_pid: hello.daemon_pid,
            });
        }

        Ok(Self {
            reader: FrameReader::spawn(connection.reader),
            writer: connection.writer,
            _child: connection.child,
            next_request_id: 1,
            next_upload_id: 1,
            pending_events: VecDeque::new(),
            next_output_sequence: HashMap::new(),
            desynced_session: None,
            daemon_pid: hello.daemon_pid,
            host_info: hello.host_info,
        })
    }

    #[must_use]
    pub const fn daemon_pid(&self) -> u32 {
        self.daemon_pid
    }

    /// Host metadata and capabilities received in the daemon's [`mux_protocol::ServerHello`].
    #[must_use]
    pub const fn host_info(&self) -> &HostInfo {
        &self.host_info
    }

    /// Re-query the daemon's [`HostInfo`] over the wire and update the cached copy.
    pub async fn refresh_host_info(&mut self) -> Result<HostInfo, ClientError> {
        match self.request(Request::HostInfo).await? {
            Response::HostInfo(info) => {
                self.host_info = info.clone();
                Ok(info)
            }
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn health(&mut self) -> Result<(), ClientError> {
        expect_acknowledgement(self.request(Request::Health).await?, &Response::Pong)
    }

    pub async fn list_sessions(&mut self) -> Result<Vec<SessionSummary>, ClientError> {
        match self.request(Request::ListSessions).await? {
            Response::Sessions(sessions) => Ok(sessions),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn create_session(
        &mut self,
        request: CreateSession,
    ) -> Result<SessionSummary, ClientError> {
        match self.request(Request::CreateSession(request)).await? {
            Response::SessionCreated(session) => Ok(session),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn create_session_for_pane(
        &mut self,
        name: String,
        pane_id: PaneId,
    ) -> Result<SessionSummary, ClientError> {
        match self
            .request(Request::CreateSessionForPane { name, pane_id })
            .await?
        {
            Response::SessionCreated(session) => Ok(session),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn rename_session(
        &mut self,
        session_id: SessionId,
        name: String,
    ) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::RenameSession { session_id, name })
                .await?,
            &Response::Ack,
        )
    }

    pub async fn kill_session(&mut self, session_id: SessionId) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::KillSession { session_id }).await?,
            &Response::Ack,
        )
    }

    pub async fn attach(
        &mut self,
        session: SessionSelector,
    ) -> Result<SessionAttachment, ClientError> {
        self.attach_with_mode(session, AttachMode::GhosttyCheckpoint)
            .await
    }

    pub async fn attach_with_mode(
        &mut self,
        session: SessionSelector,
        mode: AttachMode,
    ) -> Result<SessionAttachment, ClientError> {
        match self
            .request(Request::AttachSession { session, mode })
            .await?
        {
            Response::Attached(attachment) => {
                let next_output_sequence = attachment_output_sequences(&attachment)?;
                self.pending_events.clear();
                self.next_output_sequence = next_output_sequence;
                self.desynced_session = None;
                Ok(attachment)
            }
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn write_input(
        &mut self,
        pane_id: PaneId,
        bytes: Vec<u8>,
    ) -> Result<(), ClientError> {
        write_frame(
            &mut self.writer,
            &ClientMessage::Request {
                request_id: UNACKNOWLEDGED_REQUEST_ID,
                request: Request::WriteInput { pane_id, bytes },
            },
        )
        .await?;
        Ok(())
    }

    pub async fn resize_pane(
        &mut self,
        pane_id: PaneId,
        size: TerminalSize,
    ) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::ResizePane { pane_id, size }).await?,
            &Response::Ack,
        )
    }

    pub async fn workspace_command(
        &mut self,
        session_id: SessionId,
        command: WorkspaceCommand,
    ) -> Result<SessionAttachment, ClientError> {
        match self
            .request(Request::WorkspaceCommand {
                session_id,
                command,
            })
            .await?
        {
            Response::Attached(attachment) => {
                let attached = attachment_output_sequences(&attachment)?;
                self.follow_workspace_update(attachment.session.id, attached);
                Ok(attachment)
            }
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    /// A workspace update snapshots every pane, but a pane this client was
    /// already following keeps its output stream: what was queued before the
    /// response and what the daemon sends after it still arrive, in order and
    /// without a gap, so a caller can bring its own copy of the pane up to
    /// date instead of starting again from the snapshot (and losing whatever
    /// history it held beyond it). A pane new to the update starts at its
    /// snapshot, and a session whose stream had already broken starts over.
    fn follow_workspace_update(&mut self, session_id: SessionId, attached: HashMap<PaneId, u64>) {
        let continuing = self.desynced_session != Some(session_id);
        let followed = &self.next_output_sequence;
        let cursors = attached
            .into_iter()
            .map(|(pane_id, next)| match followed.get(&pane_id) {
                Some(&cursor) if continuing => (pane_id, cursor),
                _ => (pane_id, next),
            })
            .collect::<HashMap<_, _>>();
        self.pending_events.retain(|event| match event {
            ServerEvent::PaneOutput {
                session_id: event_session,
                pane_id,
                ..
            } if *event_session == session_id => {
                continuing && followed.contains_key(pane_id) && cursors.contains_key(pane_id)
            }
            event => !attachment_supersedes_event(event, session_id),
        });
        self.next_output_sequence = cursors;
        self.desynced_session = None;
    }

    pub async fn list_agent_sessions(&mut self) -> Result<Vec<AgentSessionSnapshot>, ClientError> {
        match self.request(Request::ListAgentSessions).await? {
            Response::AgentSessions(sessions) => Ok(sessions),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn start_agent(
        &mut self,
        spec: AgentSpec,
        cwd: PathBuf,
    ) -> Result<AgentSessionSnapshot, ClientError> {
        match self.request(Request::StartAgent { spec, cwd }).await? {
            Response::AgentStarted(session) => Ok(*session),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn start_agent_for_pane(
        &mut self,
        spec: AgentSpec,
        pane_id: PaneId,
        cwd_override: Option<PathBuf>,
    ) -> Result<AgentSessionSnapshot, ClientError> {
        match self
            .request(Request::StartAgentForPane {
                spec,
                pane_id,
                cwd_override,
            })
            .await?
        {
            Response::AgentStarted(session) => Ok(*session),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn pane_working_directory(
        &mut self,
        pane_id: PaneId,
    ) -> Result<PathBuf, ClientError> {
        match self
            .request(Request::PaneWorkingDirectory { pane_id })
            .await?
        {
            Response::WorkingDirectory(cwd) => Ok(cwd),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn clear_pane(&mut self, pane_id: PaneId) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::ClearPane { pane_id }).await?,
            &Response::Ack,
        )
    }

    pub async fn reset_pane(&mut self, pane_id: PaneId) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::ResetPane { pane_id }).await?,
            &Response::Ack,
        )
    }

    /// What these panes are running in front of their shells, for those
    /// that are running something.
    pub async fn running_programs(
        &mut self,
        pane_ids: Vec<PaneId>,
    ) -> Result<Vec<RunningProgram>, ClientError> {
        match self.request(Request::RunningPrograms { pane_ids }).await? {
            Response::RunningPrograms(programs) => Ok(programs),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    /// Every coding agent running in a terminal pane, the most pressing
    /// first.
    pub async fn list_fleet(&mut self) -> Result<Vec<mux_fleet::FleetAgent>, ClientError> {
        match self.request(Request::ListFleet).await? {
            Response::Fleet(agents) => Ok(agents),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    /// Pass on what an agent's hook said the agent in a pane has done.
    pub async fn report_agent(
        &mut self,
        pane_id: PaneId,
        report: mux_fleet::AgentReport,
    ) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::ReportAgent { pane_id, report })
                .await?,
            &Response::Ack,
        )
    }

    /// Say the user has looked at a pane whose agent had finished.
    pub async fn fleet_seen(&mut self, pane_id: PaneId) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::FleetSeen { pane_id }).await?,
            &Response::Ack,
        )
    }

    /// Let go of the ended agent session kept for a pane.
    pub async fn forget_fleet_agent(&mut self, pane_id: PaneId) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::ForgetFleetAgent { pane_id }).await?,
            &Response::Ack,
        )
    }

    /// The last `lines` lines a pane shows, as plain text.
    pub async fn pane_text(&mut self, pane_id: PaneId, lines: u32) -> Result<String, ClientError> {
        match self.request(Request::PaneText { pane_id, lines }).await? {
            Response::PaneText(text) => Ok(text),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    /// List listening TCP ports detected on the daemon host.
    pub async fn list_listening_ports(&mut self) -> Result<Vec<ListeningPort>, ClientError> {
        match self.request(Request::ListListeningPorts).await? {
            Response::ListeningPorts(ports) => Ok(ports),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    /// Open a forward TCP tunnel from the daemon host to `target_host:target_port`.
    pub async fn open_tunnel(
        &mut self,
        tunnel_id: u64,
        target_host: String,
        target_port: u16,
    ) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::OpenTunnel {
                tunnel_id,
                target_host,
                target_port,
            })
            .await?,
            &Response::Ack,
        )
    }

    /// Stream raw bytes into an open tunnel without waiting for a response.
    pub async fn send_tunnel_data(
        &mut self,
        tunnel_id: u64,
        bytes: Vec<u8>,
    ) -> Result<(), ClientError> {
        write_frame(
            &mut self.writer,
            &ClientMessage::Request {
                request_id: UNACKNOWLEDGED_REQUEST_ID,
                request: Request::TunnelData { tunnel_id, bytes },
            },
        )
        .await?;
        Ok(())
    }

    /// Close an open tunnel.
    pub async fn close_tunnel(&mut self, tunnel_id: u64) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::CloseTunnel { tunnel_id }).await?,
            &Response::Ack,
        )
    }

    /// Start a reverse TCP forward listener on the daemon host and return the
    /// actual bound port.
    pub async fn start_reverse_forward(
        &mut self,
        forward_id: u64,
        bind_addr: String,
        bind_port: u16,
    ) -> Result<u16, ClientError> {
        match self
            .request(Request::StartReverseForward {
                forward_id,
                bind_addr,
                bind_port,
            })
            .await?
        {
            Response::ReverseForwardStarted { bound_port } => Ok(bound_port),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    /// Stop an active reverse TCP forward listener on the daemon host.
    pub async fn stop_reverse_forward(&mut self, forward_id: u64) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::StopReverseForward { forward_id })
                .await?,
            &Response::Ack,
        )
    }

    /// Upload a single chunk of a staged file. Returns `Ok(None)` when
    /// `done == false` and `Ok(Some(staged_path))` when `done == true`.
    pub async fn stage_file(
        &mut self,
        upload_id: u64,
        filename: String,
        chunk: Vec<u8>,
        done: bool,
    ) -> Result<Option<PathBuf>, ClientError> {
        validate_stage_filename(&filename).map_err(ClientError::Remote)?;
        let response = self
            .request(Request::StageFile {
                upload_id,
                filename,
                chunk,
                done,
            })
            .await?;
        if done {
            match response {
                Response::StagedFile { path } => Ok(Some(path)),
                other => Err(ClientError::UnexpectedResponse(Box::new(other))),
            }
        } else {
            expect_acknowledgement(response, &Response::Ack)?;
            Ok(None)
        }
    }

    /// Stream a local regular file to the daemon in safe chunks bounded by
    /// [`STAGE_FILE_CHUNK_SIZE`], returning the remote staged file path.
    pub async fn stage_file_from_path(&mut self, path: &Path) -> Result<PathBuf, ClientError> {
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "staged file path must end in a valid UTF-8 filename",
                )
            })?
            .to_owned();
        validate_stage_filename(&filename).map_err(ClientError::Remote)?;

        let mut file = tokio::fs::File::open(path).await?;
        let metadata = file.metadata().await?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "staged path must be a regular file",
            )
            .into());
        }

        let upload_id = self.next_upload_id;
        self.next_upload_id += 1;

        let mut current = read_chunk(&mut file, STAGE_FILE_CHUNK_SIZE).await?;
        if current.is_empty() {
            return self
                .stage_file(upload_id, filename, Vec::new(), true)
                .await?
                .ok_or_else(|| ClientError::UnexpectedResponse(Box::new(Response::Ack)));
        }

        loop {
            let next = read_chunk(&mut file, STAGE_FILE_CHUNK_SIZE).await?;
            if next.is_empty() {
                return self
                    .stage_file(upload_id, filename, current, true)
                    .await?
                    .ok_or_else(|| ClientError::UnexpectedResponse(Box::new(Response::Ack)));
            }
            let _ = self
                .stage_file(upload_id, filename.clone(), current, false)
                .await?;
            current = next;
        }
    }

    /// List up to `max_files` relative paths under a pane's working directory.
    pub async fn list_directory_files(
        &mut self,
        pane_id: PaneId,
        max_files: u32,
    ) -> Result<Vec<String>, ClientError> {
        match self
            .request(Request::ListDirectoryFiles { pane_id, max_files })
            .await?
        {
            Response::DirectoryFiles(files) => Ok(files),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    /// Read up to `max_bytes` from a file relative to a pane's working directory.
    pub async fn read_pane_file(
        &mut self,
        pane_id: PaneId,
        relative_path: String,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ClientError> {
        validate_relative_pane_path(&relative_path).map_err(ClientError::Remote)?;
        match self
            .request(Request::ReadPaneFile {
                pane_id,
                relative_path,
                max_bytes,
            })
            .await?
        {
            Response::FileBytes(bytes) => Ok(bytes),
            response => Err(ClientError::UnexpectedResponse(Box::new(response))),
        }
    }

    pub async fn prompt_agent(
        &mut self,
        session_id: AgentSessionId,
        text: String,
    ) -> Result<(), ClientError> {
        self.prompt_agent_with_context(session_id, text.into())
            .await
    }

    pub async fn prompt_agent_with_context(
        &mut self,
        session_id: AgentSessionId,
        prompt: AgentPrompt,
    ) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::PromptAgent { session_id, prompt })
                .await?,
            &Response::Ack,
        )
    }

    pub async fn authenticate_agent(
        &mut self,
        session_id: AgentSessionId,
        method_id: String,
    ) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::AuthenticateAgent {
                session_id,
                method_id,
            })
            .await?,
            &Response::Ack,
        )
    }

    pub async fn set_agent_mode(
        &mut self,
        session_id: AgentSessionId,
        mode_id: String,
    ) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::SetAgentMode {
                session_id,
                mode_id,
            })
            .await?,
            &Response::Ack,
        )
    }

    pub async fn set_agent_config(
        &mut self,
        session_id: AgentSessionId,
        config_id: String,
        value: AgentConfigValueSelection,
    ) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::SetAgentConfig {
                session_id,
                config_id,
                value,
            })
            .await?,
            &Response::Ack,
        )
    }

    pub async fn resolve_agent_permission(
        &mut self,
        session_id: AgentSessionId,
        request_id: String,
        option_id: Option<String>,
    ) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::ResolveAgentPermission {
                session_id,
                request_id,
                option_id,
            })
            .await?,
            &Response::Ack,
        )
    }

    pub async fn cancel_agent(&mut self, session_id: AgentSessionId) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::CancelAgent { session_id }).await?,
            &Response::Ack,
        )
    }

    pub async fn close_agent(&mut self, session_id: AgentSessionId) -> Result<(), ClientError> {
        expect_acknowledgement(
            self.request(Request::CloseAgent { session_id }).await?,
            &Response::Ack,
        )
    }

    pub async fn next_event(&mut self) -> Result<ServerEvent, ClientError> {
        if let Some(event) = self.pending_events.pop_front() {
            return Ok(event);
        }
        loop {
            match self.receive_message().await? {
                ServerMessage::Event(event) => {
                    if let Some(event) = self.normalize_event(event) {
                        return Ok(event);
                    }
                }
                ServerMessage::Response {
                    request_id: UNACKNOWLEDGED_REQUEST_ID,
                    response,
                } => handle_unacknowledged_response(response)?,
                ServerMessage::Response { request_id, .. } => {
                    return Err(ClientError::UnexpectedResponseId(request_id));
                }
                ServerMessage::Hello(_) => return Err(ClientError::UnexpectedHello),
            }
        }
    }

    async fn request(&mut self, request: Request) -> Result<Response, ClientError> {
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        write_frame(
            &mut self.writer,
            &ClientMessage::Request {
                request_id,
                request,
            },
        )
        .await?;

        loop {
            match self.receive_message().await? {
                ServerMessage::Response {
                    request_id: actual,
                    response,
                } if actual == request_id => return response.map_err(ClientError::Remote),
                ServerMessage::Response {
                    request_id: UNACKNOWLEDGED_REQUEST_ID,
                    response,
                } => handle_unacknowledged_response(response)?,
                ServerMessage::Response {
                    request_id: actual, ..
                } => return Err(ClientError::UnexpectedResponseId(actual)),
                ServerMessage::Event(event) => {
                    if let Some(event) = self.normalize_event(event) {
                        self.pending_events.push_back(event);
                    }
                }
                ServerMessage::Hello(_) => return Err(ClientError::UnexpectedHello),
            }
        }
    }

    fn normalize_event(&mut self, event: ServerEvent) -> Option<ServerEvent> {
        match event {
            ServerEvent::PaneOutput {
                session_id,
                pane_id,
                sequence,
                bytes,
            } => {
                if self.desynced_session == Some(session_id) {
                    return None;
                }
                let Some(expected) = self.next_output_sequence.get_mut(&pane_id) else {
                    return Some(ServerEvent::PaneOutput {
                        session_id,
                        pane_id,
                        sequence,
                        bytes,
                    });
                };
                if sequence < *expected {
                    return None;
                }
                if sequence > *expected {
                    self.desynced_session = Some(session_id);
                    return Some(ServerEvent::ResyncRequired { session_id });
                }
                *expected += 1;
                Some(ServerEvent::PaneOutput {
                    session_id,
                    pane_id,
                    sequence,
                    bytes,
                })
            }
            ServerEvent::ResyncRequired { session_id } => {
                if self.desynced_session.replace(session_id) == Some(session_id) {
                    None
                } else {
                    Some(ServerEvent::ResyncRequired { session_id })
                }
            }
            event @ (ServerEvent::PaneExited { .. }
            | ServerEvent::WorkspaceChanged { .. }
            | ServerEvent::Agent(_)
            | ServerEvent::AgentResyncRequired
            | ServerEvent::PaneCommandFinished { .. }
            | ServerEvent::PaneCommandStarted { .. }
            | ServerEvent::PaneSecretInput { .. }
            | ServerEvent::Fleet(_)
            | ServerEvent::TunnelOpened { .. }
            | ServerEvent::TunnelData { .. }
            | ServerEvent::TunnelClosed { .. }
            | ServerEvent::ListeningPortsChanged { .. }
            | ServerEvent::ClipboardSet { .. }) => Some(event),
        }
    }

    async fn receive_message(&mut self) -> Result<ServerMessage, ClientError> {
        self.reader
            .next()
            .await
            .ok_or(ClientError::ConnectionClosed)?
            .map_err(Into::into)
    }
}

fn attachment_supersedes_event(event: &ServerEvent, session_id: SessionId) -> bool {
    match event {
        ServerEvent::PaneOutput {
            session_id: event_session,
            ..
        }
        | ServerEvent::PaneExited {
            session_id: event_session,
            ..
        }
        | ServerEvent::ResyncRequired {
            session_id: event_session,
        }
        | ServerEvent::WorkspaceChanged {
            session_id: event_session,
        } => *event_session == session_id,
        // An attachment says nothing of programs that finished, and a
        // program's start is news to an attachment made just before it.
        ServerEvent::Agent(_)
        | ServerEvent::AgentResyncRequired
        | ServerEvent::PaneCommandFinished { .. }
        | ServerEvent::PaneCommandStarted { .. }
        | ServerEvent::PaneSecretInput { .. }
        | ServerEvent::Fleet(_)
        | ServerEvent::TunnelOpened { .. }
        | ServerEvent::TunnelData { .. }
        | ServerEvent::TunnelClosed { .. }
        | ServerEvent::ListeningPortsChanged { .. }
        | ServerEvent::ClipboardSet { .. } => false,
    }
}

fn attachment_output_sequences(
    attachment: &SessionAttachment,
) -> Result<HashMap<PaneId, u64>, ClientError> {
    attachment
        .panes
        .iter()
        .map(|pane| {
            pane.terminal
                .validate_sequence_contract()
                .map_err(|source| ClientError::InvalidTerminalAttachment {
                    pane_id: pane.pane_id,
                    source,
                })?;
            Ok((pane.pane_id, pane.terminal.next_sequence))
        })
        .collect()
}

#[must_use]
pub fn default_state_dir() -> Option<PathBuf> {
    state_dir_for("Mux")
}

/// Resolve a per-user state directory for a named Mux application profile.
/// Distinct preview/dev bundles can use an isolated daemon without colliding
/// with the installed product's persistent workspace.
#[must_use]
pub fn state_dir_for(application: &str) -> Option<PathBuf> {
    ProjectDirs::from("io", "mux", application).map(|dirs| dirs.data_local_dir().to_path_buf())
}

#[must_use]
pub fn socket_path(state_dir: &Path) -> PathBuf {
    state_dir.join("daemon.sock")
}

fn expect_acknowledgement(actual: Response, expected: &Response) -> Result<(), ClientError> {
    if &actual == expected {
        Ok(())
    } else {
        Err(ClientError::UnexpectedResponse(Box::new(actual)))
    }
}

fn handle_unacknowledged_response(
    response: Result<Response, RemoteError>,
) -> Result<(), ClientError> {
    expect_acknowledgement(response.map_err(ClientError::Remote)?, &Response::Ack)
}

async fn enrich_handshake_error(error: CodecError, child: Option<&mut ChildGuard>) -> ClientError {
    if let Some(child) = child {
        let stderr = child.finish_stderr().await;
        if !stderr.is_empty() {
            return ClientError::Transport(format!("{error} (stderr: {stderr})"));
        }
    }
    ClientError::Codec(error)
}

async fn read_chunk<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_len: usize,
) -> Result<Vec<u8>, io::Error> {
    let mut buffer = Vec::new();
    let mut scratch = vec![0_u8; max_len.min(64 * 1024)];
    while buffer.len() < max_len {
        let remaining = max_len - buffer.len();
        let limit = remaining.min(scratch.len());
        let read = reader.read(&mut scratch[..limit]).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&scratch[..read]);
    }
    Ok(buffer)
}

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("daemon connection failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol codec failed: {0}")]
    Codec(#[from] CodecError),
    #[error("daemon rejected the request: {0}")]
    Remote(#[from] RemoteError),
    #[error("invalid transport configuration: {0}")]
    InvalidTransport(String),
    #[error("transport failed: {0}")]
    Transport(String),
    #[error("daemon did not begin with a hello message")]
    ExpectedHello,
    #[error("daemon sent an unexpected hello message")]
    UnexpectedHello,
    #[error("daemon connection closed")]
    ConnectionClosed,
    #[error("protocol mismatch: client={client}, server={server}")]
    ProtocolMismatch {
        client: u16,
        server: u16,
        daemon_pid: u32,
    },
    #[error("daemon returned an invalid terminal attachment for pane {pane_id}: {source}")]
    InvalidTerminalAttachment {
        pane_id: PaneId,
        #[source]
        source: TerminalError,
    },
    #[error("daemon sent an unexpected response id: {0}")]
    UnexpectedResponseId(u64),
    #[error("daemon sent an unexpected response: {0:?}")]
    UnexpectedResponse(Box<Response>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_protocol::{
        ClientMessage, ErrorCode, PaneAttachment, ServerCapability, ServerHello, ServerMessage,
        constant_time_eq, read_frame, write_frame,
    };
    use mux_terminal::{EngineDescriptor, TerminalAttachment};
    use mux_workspace::Session;
    use tokio::net::{TcpListener, UnixListener};

    fn test_host_info() -> HostInfo {
        HostInfo::local(
            "test-host-id",
            "test-host",
            vec![
                ServerCapability::GhosttyCheckpoint,
                ServerCapability::VtReplay,
                ServerCapability::PortForwarding,
                ServerCapability::ReversePortForwarding,
                ServerCapability::FileStaging,
                ServerCapability::PaneFiles,
                ServerCapability::ClipboardSync,
                ServerCapability::Fleet,
                ServerCapability::Acp,
            ],
        )
    }

    fn test_server_hello(protocol_version: u16) -> ServerHello {
        ServerHello {
            protocol_version,
            daemon_pid: 42,
            host_info: test_host_info(),
        }
    }

    fn test_attachment(session: Session, pane_id: PaneId, next_sequence: u64) -> SessionAttachment {
        SessionAttachment {
            session,
            panes: vec![PaneAttachment {
                pane_id,
                terminal: TerminalAttachment {
                    descriptor: EngineDescriptor {
                        name: "test".to_owned(),
                        revision: "1".to_owned(),
                        checkpoint_format: 0,
                    },
                    checkpoint: None,
                    replay: Vec::new(),
                    retained_from_sequence: next_sequence,
                    next_sequence,
                },
                exit_status: None,
                title: None,
                program: None,
                command_endings: Vec::new(),
            }],
        }
    }

    async fn serve_workspace_snapshot_race(
        listener: UnixListener,
        pane_id: PaneId,
        session_id: SessionId,
        tab_id: mux_workspace::TabId,
        initial_attachment: SessionAttachment,
        updated_attachment: SessionAttachment,
    ) {
        let (mut stream, _) = listener.accept().await.expect("accept client");
        let hello: ClientMessage = read_frame(&mut stream).await.expect("read client hello");
        assert!(matches!(hello, ClientMessage::Hello(_)));
        write_frame(
            &mut stream,
            &ServerMessage::Hello(test_server_hello(PROTOCOL_VERSION)),
        )
        .await
        .expect("write server hello");

        let attach: ClientMessage = read_frame(&mut stream).await.expect("read attach");
        let ClientMessage::Request {
            request_id: attach_id,
            request: Request::AttachSession { .. },
        } = attach
        else {
            panic!("expected attach request");
        };
        write_frame(
            &mut stream,
            &ServerMessage::Response {
                request_id: attach_id,
                response: Ok(Response::Attached(initial_attachment)),
            },
        )
        .await
        .expect("write initial attachment");

        let workspace: ClientMessage = read_frame(&mut stream)
            .await
            .expect("read workspace command");
        let ClientMessage::Request {
            request_id: workspace_id,
            request:
                Request::WorkspaceCommand {
                    session_id: requested_session,
                    command: WorkspaceCommand::SelectTab(requested_tab),
                },
        } = workspace
        else {
            panic!("expected select-tab request");
        };
        assert_eq!(requested_session, session_id);
        assert_eq!(requested_tab, tab_id);

        write_frame(
            &mut stream,
            &ServerMessage::Event(ServerEvent::PaneOutput {
                session_id,
                pane_id,
                sequence: 1,
                bytes: b"covered by snapshot".to_vec(),
            }),
        )
        .await
        .expect("write queued output");
        write_frame(
            &mut stream,
            &ServerMessage::Response {
                request_id: workspace_id,
                response: Ok(Response::Attached(updated_attachment)),
            },
        )
        .await
        .expect("write workspace attachment");
        write_frame(
            &mut stream,
            &ServerMessage::Event(ServerEvent::WorkspaceChanged { session_id }),
        )
        .await
        .expect("write workspace event");
        write_frame(
            &mut stream,
            &ServerMessage::Event(ServerEvent::PaneOutput {
                session_id,
                pane_id,
                sequence: 2,
                bytes: b"live output".to_vec(),
            }),
        )
        .await
        .expect("write live output");
    }

    /// A daemon that answers a split: output for the new pane queued ahead
    /// of the response (and held in its snapshot), then live output after.
    async fn serve_split_with_new_pane(
        listener: UnixListener,
        session_id: SessionId,
        new_pane: PaneId,
        initial_attachment: SessionAttachment,
        updated_attachment: SessionAttachment,
    ) {
        let (mut stream, _) = listener.accept().await.expect("accept client");
        let _: ClientMessage = read_frame(&mut stream).await.expect("read client hello");
        write_frame(
            &mut stream,
            &ServerMessage::Hello(test_server_hello(PROTOCOL_VERSION)),
        )
        .await
        .expect("write server hello");
        let ClientMessage::Request { request_id, .. } =
            read_frame(&mut stream).await.expect("read attach")
        else {
            panic!("expected attach request");
        };
        write_frame(
            &mut stream,
            &ServerMessage::Response {
                request_id,
                response: Ok(Response::Attached(initial_attachment)),
            },
        )
        .await
        .expect("write initial attachment");
        let ClientMessage::Request { request_id, .. } = read_frame(&mut stream)
            .await
            .expect("read workspace command")
        else {
            panic!("expected workspace command");
        };
        for (sequence, bytes) in [(1, b"prompt".as_slice()), (2, b" again".as_slice())] {
            write_frame(
                &mut stream,
                &ServerMessage::Event(ServerEvent::PaneOutput {
                    session_id,
                    pane_id: new_pane,
                    sequence,
                    bytes: bytes.to_vec(),
                }),
            )
            .await
            .expect("write output the snapshot holds");
        }
        write_frame(
            &mut stream,
            &ServerMessage::Response {
                request_id,
                response: Ok(Response::Attached(updated_attachment)),
            },
        )
        .await
        .expect("write workspace attachment");
        write_frame(
            &mut stream,
            &ServerMessage::Event(ServerEvent::PaneOutput {
                session_id,
                pane_id: new_pane,
                sequence: 3,
                bytes: b"$ ".to_vec(),
            }),
        )
        .await
        .expect("write live output");
    }

    #[test]
    fn named_application_profiles_have_isolated_state_directories() {
        let product = default_state_dir().expect("product state directory");
        let preview = state_dir_for("MuxPreview").expect("preview state directory");

        assert_ne!(preview, product);
        assert!(
            preview
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("muxpreview")
        );
    }

    #[test]
    fn attachment_cursor_is_validated_before_client_filtering_uses_it() {
        let pane_id = PaneId::new();
        let session = Session::with_panes("invalid", &[pane_id]).expect("session");
        let mut attachment = test_attachment(session, pane_id, 2);
        attachment.panes[0].terminal.retained_from_sequence = 1;

        assert!(matches!(
            attachment_output_sequences(&attachment),
            Err(ClientError::InvalidTerminalAttachment {
                pane_id: invalid_pane,
                source: TerminalError::InvalidAttachment(_),
            }) if invalid_pane == pane_id
        ));
    }

    #[tokio::test]
    async fn incompatible_daemon_is_rejected_during_the_hello_exchange() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let socket = directory.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake daemon");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept client");
            let hello: ClientMessage = read_frame(&mut stream).await.expect("read client hello");
            assert!(matches!(hello, ClientMessage::Hello(_)));
            write_frame(
                &mut stream,
                &ServerMessage::Hello(test_server_hello(PROTOCOL_VERSION - 1)),
            )
            .await
            .expect("write server hello");
        });

        let Err(error) = Client::connect(&socket, "version-test").await else {
            panic!("old daemon must not be decoded by the new client");
        };
        assert!(matches!(
            error,
            ClientError::ProtocolMismatch {
                client: PROTOCOL_VERSION,
                server,
                daemon_pid: 42,
            } if server == PROTOCOL_VERSION - 1
        ));
        server.await.expect("fake daemon task");
    }

    #[tokio::test]
    async fn terminal_input_does_not_wait_for_daemon_acknowledgement() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let socket = directory.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake daemon");
        let pane_id = PaneId::new();
        let (release_ack, wait_for_release) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept client");
            let hello: ClientMessage = read_frame(&mut stream).await.expect("read client hello");
            assert!(matches!(hello, ClientMessage::Hello(_)));
            write_frame(
                &mut stream,
                &ServerMessage::Hello(test_server_hello(PROTOCOL_VERSION)),
            )
            .await
            .expect("write server hello");

            let input: ClientMessage = read_frame(&mut stream).await.expect("read input");
            assert_eq!(
                input,
                ClientMessage::Request {
                    request_id: UNACKNOWLEDGED_REQUEST_ID,
                    request: Request::WriteInput {
                        pane_id,
                        bytes: b"j".to_vec(),
                    },
                }
            );
            wait_for_release
                .await
                .expect("release delayed acknowledgement");
            // An older daemon may still acknowledge request zero. New
            // clients discard that compatibility response without disturbing
            // the event stream.
            write_frame(
                &mut stream,
                &ServerMessage::Response {
                    request_id: UNACKNOWLEDGED_REQUEST_ID,
                    response: Ok(Response::Ack),
                },
            )
            .await
            .expect("write delayed acknowledgement");
            write_frame(
                &mut stream,
                &ServerMessage::Event(ServerEvent::AgentResyncRequired),
            )
            .await
            .expect("write event after acknowledgement");
        });

        let mut client = Client::connect(&socket, "input-latency-test")
            .await
            .expect("connect client");
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client.write_input(pane_id, b"j".to_vec()),
        )
        .await
        .expect("input waited for an acknowledgement")
        .expect("write input");
        release_ack.send(()).expect("release fake daemon");
        assert_eq!(
            client.next_event().await.expect("next event"),
            ServerEvent::AgentResyncRequired
        );
        server.await.expect("fake daemon task");
    }

    #[tokio::test]
    async fn workspace_update_keeps_the_output_stream_of_a_followed_pane() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let socket = directory.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake daemon");
        let pane_id = PaneId::new();
        let session = Session::with_panes("ordering", &[pane_id]).expect("session");
        let session_id = session.id;
        let tab_id = session.active_tab;
        let initial_attachment = test_attachment(session.clone(), pane_id, 1);
        let updated_attachment = test_attachment(session, pane_id, 2);
        let server = tokio::spawn(serve_workspace_snapshot_race(
            listener,
            pane_id,
            session_id,
            tab_id,
            initial_attachment,
            updated_attachment,
        ));

        let mut client = Client::connect(&socket, "workspace-ordering-test")
            .await
            .expect("connect client");
        client
            .attach(SessionSelector::Id(session_id))
            .await
            .expect("initial attachment");
        client
            .workspace_command(session_id, WorkspaceCommand::SelectTab(tab_id))
            .await
            .expect("workspace update");

        // The output queued behind the snapshot still arrives, so a copy of
        // the pane that never saw it can apply it rather than start over.
        assert_eq!(
            client.next_event().await.expect("queued output"),
            ServerEvent::PaneOutput {
                session_id,
                pane_id,
                sequence: 1,
                bytes: b"covered by snapshot".to_vec(),
            }
        );
        assert_eq!(
            client.next_event().await.expect("workspace event"),
            ServerEvent::WorkspaceChanged { session_id }
        );
        assert_eq!(
            client.next_event().await.expect("live output"),
            ServerEvent::PaneOutput {
                session_id,
                pane_id,
                sequence: 2,
                bytes: b"live output".to_vec(),
            }
        );
        assert_eq!(client.next_output_sequence.get(&pane_id), Some(&3));
        server.await.expect("fake daemon task");
    }

    #[tokio::test]
    async fn workspace_update_starts_a_new_pane_at_its_snapshot() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let socket = directory.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake daemon");
        let followed = PaneId::new();
        let new_pane = PaneId::new();
        let session = Session::with_panes("split", &[followed]).expect("session");
        let session_id = session.id;
        let initial_attachment = test_attachment(session.clone(), followed, 1);
        let mut updated_attachment = test_attachment(session, followed, 1);
        updated_attachment.panes.push(
            test_attachment(updated_attachment.session.clone(), new_pane, 3).panes[0].clone(),
        );
        let server = tokio::spawn(serve_split_with_new_pane(
            listener,
            session_id,
            new_pane,
            initial_attachment,
            updated_attachment,
        ));

        let mut client = Client::connect(&socket, "new-pane-test")
            .await
            .expect("connect client");
        client
            .attach(SessionSelector::Id(session_id))
            .await
            .expect("initial attachment");
        client
            .workspace_command(
                session_id,
                WorkspaceCommand::SplitPane(mux_workspace::SplitAxis::Horizontal),
            )
            .await
            .expect("workspace update");

        assert_eq!(
            client.next_event().await.expect("live output"),
            ServerEvent::PaneOutput {
                session_id,
                pane_id: new_pane,
                sequence: 3,
                bytes: b"$ ".to_vec(),
            }
        );
        assert_eq!(client.next_output_sequence.get(&new_pane), Some(&4));
        assert_eq!(client.next_output_sequence.get(&followed), Some(&1));
        server.await.expect("fake daemon task");
    }

    #[test]
    fn transport_target_debug_redacts_auth_token_and_validates_ssh_targets() {
        let tcp = TransportTarget::Tcp {
            addr: "100.64.0.1:4444".to_owned(),
            auth_token: Some("top-secret-token".to_owned()),
        };
        let rendered = format!("{tcp:?}");
        assert!(!rendered.contains("top-secret-token"));
        assert!(rendered.contains("[REDACTED]"));

        // SSH flag injection attempts must be rejected.
        for bad_dest in [
            "",
            "-oProxyCommand=id",
            "-Jjump",
            "host with space",
            "host\nnewline",
            "host\0null",
        ] {
            assert!(
                transport::validate_ssh_target(bad_dest, &[], None).is_err(),
                "expected destination {bad_dest:?} to be rejected"
            );
        }
        assert!(
            transport::validate_ssh_target("dev@box", &["--".to_owned()], None).is_err(),
            "'--' inside ssh_args must be rejected"
        );
        assert!(
            transport::validate_ssh_target("dev@box", &["-p\n22".to_owned()], None).is_err(),
            "control chars in ssh_args must be rejected"
        );
        assert!(
            transport::validate_ssh_target("dev@box", &[], Some("   ")).is_err(),
            "blank remote command must be rejected"
        );

        let command = transport::build_ssh_command(
            "dev@buildbox.ts.net",
            &["-p".to_owned(), "2222".to_owned()],
            None,
        )
        .expect("valid ssh command");
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "-T",
                "-e",
                "none",
                "-p",
                "2222",
                "--",
                "dev@buildbox.ts.net",
                "muxctl stdio",
            ]
        );
    }

    #[tokio::test]
    async fn tcp_transport_enforces_bearer_token_during_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback tcp");
        let addr = listener.local_addr().expect("local addr").to_string();
        let expected_token = "tailnet-bearer-secret";

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.expect("accept tcp");
                let ClientMessage::Hello(hello) =
                    read_frame(&mut stream).await.expect("read hello")
                else {
                    panic!("expected hello");
                };
                let authorized = hello.auth_token.as_deref().is_some_and(|token| {
                    constant_time_eq(token.as_bytes(), expected_token.as_bytes())
                });
                if !authorized {
                    write_frame(
                        &mut stream,
                        &ServerMessage::Response {
                            request_id: UNACKNOWLEDGED_REQUEST_ID,
                            response: Err(RemoteError::new(
                                ErrorCode::Unauthorized,
                                "invalid bearer token",
                            )),
                        },
                    )
                    .await
                    .expect("write auth error");
                    continue;
                }
                write_frame(
                    &mut stream,
                    &ServerMessage::Hello(test_server_hello(PROTOCOL_VERSION)),
                )
                .await
                .expect("write server hello");
                let ClientMessage::Request {
                    request_id,
                    request: Request::HostInfo,
                } = read_frame(&mut stream).await.expect("read host_info")
                else {
                    panic!("expected HostInfo request");
                };
                let mut refreshed = test_host_info();
                refreshed.hostname = "updated-host".to_owned();
                write_frame(
                    &mut stream,
                    &ServerMessage::Response {
                        request_id,
                        response: Ok(Response::HostInfo(refreshed)),
                    },
                )
                .await
                .expect("write refreshed host info");
            }
        });

        let bad_target = TransportTarget::Tcp {
            addr: addr.clone(),
            auth_token: Some("wrong-token".to_owned()),
        };
        let Err(err) = Client::connect_target(&bad_target, "tcp-client").await else {
            panic!("unauthorized tcp client must be rejected");
        };
        assert!(matches!(
            err,
            ClientError::Remote(RemoteError {
                code: ErrorCode::Unauthorized,
                ..
            })
        ));

        let good_target = TransportTarget::Tcp {
            addr,
            auth_token: Some(expected_token.to_owned()),
        };
        let mut client = Client::connect_target(&good_target, "tcp-client")
            .await
            .expect("authorized tcp client");
        assert_eq!(client.host_info().hostname, "test-host");
        let refreshed = client.refresh_host_info().await.expect("refresh host info");
        assert_eq!(refreshed.hostname, "updated-host");
        assert_eq!(client.host_info().hostname, "updated-host");
        server.await.expect("tcp server task");
    }

    #[tokio::test]
    async fn stdio_command_transport_surfaces_child_stderr_on_handshake_failure() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo 'ssh: permission denied' >&2; exit 255"]);
        let Err(err) = Client::connect_stdio_command(command, ClientHello::new("stdio-test")).await
        else {
            panic!("exiting child must fail handshake");
        };
        match err {
            ClientError::Transport(message) => {
                assert!(
                    message.contains("permission denied"),
                    "unexpected transport error: {message}"
                );
            }
            other => panic!("expected ClientError::Transport with stderr, got {other:?}"),
        }
    }

    async fn respond<S: AsyncWrite + Unpin>(stream: &mut S, request_id: u64, response: Response) {
        write_frame(
            stream,
            &ServerMessage::Response {
                request_id,
                response: Ok(response),
            },
        )
        .await
        .expect("write response");
    }

    async fn serve_v13_tunnels_and_ports(
        mut stream: tokio::io::DuplexStream,
        pane_id: PaneId,
        vt_attachment: SessionAttachment,
    ) {
        let ClientMessage::Hello(hello) = read_frame(&mut stream).await.expect("client hello")
        else {
            panic!("expected hello");
        };
        assert!(hello.has_capability(ClientCapability::VtReplay));
        write_frame(
            &mut stream,
            &ServerMessage::Hello(test_server_hello(PROTOCOL_VERSION)),
        )
        .await
        .expect("server hello");

        let ClientMessage::Request {
            request_id,
            request: Request::AttachSession { mode, .. },
        } = read_frame(&mut stream).await.expect("attach")
        else {
            panic!("expected attach");
        };
        assert_eq!(mode, AttachMode::VtReplay);
        respond(&mut stream, request_id, Response::Attached(vt_attachment)).await;

        let ClientMessage::Request {
            request_id,
            request: Request::ListListeningPorts,
        } = read_frame(&mut stream).await.expect("ports")
        else {
            panic!("expected ListListeningPorts");
        };
        respond(
            &mut stream,
            request_id,
            Response::ListeningPorts(vec![ListeningPort {
                port: 3000,
                bind_addr: "127.0.0.1".to_owned(),
                pid: Some(99),
                process_name: Some("vite".to_owned()),
                pane_id: Some(pane_id),
            }]),
        )
        .await;

        let ClientMessage::Request {
            request_id,
            request: Request::OpenTunnel { tunnel_id: 1, .. },
        } = read_frame(&mut stream).await.expect("open tunnel")
        else {
            panic!("expected OpenTunnel");
        };
        respond(&mut stream, request_id, Response::Ack).await;

        let ClientMessage::Request {
            request_id: data_id,
            request:
                Request::TunnelData {
                    tunnel_id: 1,
                    bytes,
                },
        } = read_frame(&mut stream).await.expect("tunnel data")
        else {
            panic!("expected TunnelData");
        };
        assert_eq!(data_id, UNACKNOWLEDGED_REQUEST_ID);
        assert_eq!(bytes, b"GET / HTTP/1.1\r\n");

        let ClientMessage::Request {
            request_id,
            request: Request::CloseTunnel { tunnel_id: 1 },
        } = read_frame(&mut stream).await.expect("close tunnel")
        else {
            panic!("expected CloseTunnel");
        };
        respond(&mut stream, request_id, Response::Ack).await;

        let ClientMessage::Request {
            request_id,
            request: Request::StartReverseForward { forward_id: 5, .. },
        } = read_frame(&mut stream).await.expect("start reverse")
        else {
            panic!("expected StartReverseForward");
        };
        respond(
            &mut stream,
            request_id,
            Response::ReverseForwardStarted { bound_port: 41_234 },
        )
        .await;

        let ClientMessage::Request {
            request_id,
            request: Request::StopReverseForward { forward_id: 5 },
        } = read_frame(&mut stream).await.expect("stop reverse")
        else {
            panic!("expected StopReverseForward");
        };
        respond(&mut stream, request_id, Response::Ack).await;

        serve_v13_files_and_events(&mut stream, pane_id).await;
    }

    async fn serve_v13_files_and_events(stream: &mut tokio::io::DuplexStream, pane_id: PaneId) {
        let ClientMessage::Request {
            request_id,
            request: Request::ListDirectoryFiles { max_files: 50, .. },
        } = read_frame(stream).await.expect("list files")
        else {
            panic!("expected ListDirectoryFiles");
        };
        respond(
            stream,
            request_id,
            Response::DirectoryFiles(vec!["src/lib.rs".to_owned()]),
        )
        .await;

        let ClientMessage::Request {
            request_id,
            request: Request::ReadPaneFile { relative_path, .. },
        } = read_frame(stream).await.expect("read file")
        else {
            panic!("expected ReadPaneFile");
        };
        assert_eq!(relative_path, "src/lib.rs");
        respond(
            stream,
            request_id,
            Response::FileBytes(b"pub fn hi() {}\n".to_vec()),
        )
        .await;

        for event in [
            ServerEvent::TunnelOpened {
                tunnel_id: 10,
                forward_id: 5,
                peer: "127.0.0.1:50000".to_owned(),
            },
            ServerEvent::TunnelData {
                tunnel_id: 10,
                bytes: b"ping".to_vec(),
            },
            ServerEvent::TunnelClosed {
                tunnel_id: 10,
                reason: None,
            },
            ServerEvent::ListeningPortsChanged { ports: Vec::new() },
            ServerEvent::ClipboardSet {
                pane_id,
                text: "hello clipboard".to_owned(),
            },
        ] {
            write_frame(stream, &ServerMessage::Event(event))
                .await
                .expect("write event");
        }
    }

    #[tokio::test]
    async fn duplex_stream_supports_vt_replay_tunnels_ports_and_pane_files() {
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let pane_id = PaneId::new();
        let session = Session::with_panes("remote", &[pane_id]).expect("session");
        let session_id = session.id;
        let vt_attachment = test_attachment(session, pane_id, 1);

        let server = tokio::spawn(serve_v13_tunnels_and_ports(
            server_stream,
            pane_id,
            vt_attachment,
        ));

        let mut client = Client::connect_stream(client_stream, "duplex-test")
            .await
            .expect("connect duplex");
        let attached = client
            .attach_with_mode(SessionSelector::Id(session_id), AttachMode::VtReplay)
            .await
            .expect("attach vt replay");
        assert_eq!(attached.panes[0].attach_mode(), AttachMode::VtReplay);

        let ports = client.list_listening_ports().await.expect("list ports");
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].port, 3000);

        client
            .open_tunnel(1, "127.0.0.1".to_owned(), 3000)
            .await
            .expect("open tunnel");
        client
            .send_tunnel_data(1, b"GET / HTTP/1.1\r\n".to_vec())
            .await
            .expect("send tunnel data");
        client.close_tunnel(1).await.expect("close tunnel");

        let bound = client
            .start_reverse_forward(5, "127.0.0.1".to_owned(), 0)
            .await
            .expect("start reverse");
        assert_eq!(bound, 41_234);
        client.stop_reverse_forward(5).await.expect("stop reverse");

        let files = client
            .list_directory_files(pane_id, 50)
            .await
            .expect("list dir files");
        assert_eq!(files, vec!["src/lib.rs"]);

        assert!(
            client
                .read_pane_file(pane_id, "../secret".to_owned(), 1024)
                .await
                .is_err()
        );
        let bytes = client
            .read_pane_file(pane_id, "src/lib.rs".to_owned(), 1024)
            .await
            .expect("read pane file");
        assert_eq!(bytes, b"pub fn hi() {}\n");

        assert!(matches!(
            client.next_event().await.expect("opened"),
            ServerEvent::TunnelOpened { tunnel_id: 10, .. }
        ));
        assert!(matches!(
            client.next_event().await.expect("data"),
            ServerEvent::TunnelData { tunnel_id: 10, .. }
        ));
        assert!(matches!(
            client.next_event().await.expect("closed"),
            ServerEvent::TunnelClosed { tunnel_id: 10, .. }
        ));
        assert!(matches!(
            client.next_event().await.expect("ports changed"),
            ServerEvent::ListeningPortsChanged { .. }
        ));
        assert_eq!(
            client.next_event().await.expect("clipboard"),
            ServerEvent::ClipboardSet {
                pane_id,
                text: "hello clipboard".to_owned(),
            }
        );

        server.await.expect("duplex server task");
    }

    async fn serve_staged_uploads(mut stream: tokio::io::DuplexStream, expected_multi: Vec<u8>) {
        let _: ClientMessage = read_frame(&mut stream).await.expect("hello");
        write_frame(
            &mut stream,
            &ServerMessage::Hello(test_server_hello(PROTOCOL_VERSION)),
        )
        .await
        .expect("server hello");

        let ClientMessage::Request {
            request_id,
            request:
                Request::StageFile {
                    upload_id: first_id,
                    filename,
                    chunk,
                    done,
                },
        } = read_frame(&mut stream).await.expect("empty chunk")
        else {
            panic!("expected StageFile");
        };
        assert_eq!(filename, "empty.txt");
        assert!(chunk.is_empty());
        assert!(done);
        respond(
            &mut stream,
            request_id,
            Response::StagedFile {
                path: PathBuf::from("/tmp/staged/empty.txt"),
            },
        )
        .await;

        let mut reassembled = Vec::new();
        let mut chunk_count = 0_usize;
        loop {
            let ClientMessage::Request {
                request_id,
                request:
                    Request::StageFile {
                        upload_id,
                        filename,
                        chunk,
                        done,
                    },
            } = read_frame(&mut stream).await.expect("multi chunk")
            else {
                panic!("expected StageFile");
            };
            assert_ne!(upload_id, first_id);
            assert_eq!(filename, "payload.bin");
            assert!(chunk.len() <= STAGE_FILE_CHUNK_SIZE);
            reassembled.extend_from_slice(&chunk);
            chunk_count += 1;
            let response = if done {
                Response::StagedFile {
                    path: PathBuf::from("/tmp/staged/payload.bin"),
                }
            } else {
                Response::Ack
            };
            respond(&mut stream, request_id, response).await;
            if done {
                break;
            }
        }
        assert_eq!(chunk_count, 3);
        assert_eq!(reassembled, expected_multi);
    }

    #[tokio::test]
    async fn stage_file_from_path_chunks_large_and_empty_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let empty_path = dir.path().join("empty.txt");
        tokio::fs::write(&empty_path, b"")
            .await
            .expect("write empty");

        let multi_path = dir.path().join("payload.bin");
        let expected_bytes: Vec<u8> = (0..=(STAGE_FILE_CHUNK_SIZE * 2 + 17))
            .map(|idx| u8::try_from(idx % 251).expect("mod 251 fits in u8"))
            .collect();
        tokio::fs::write(&multi_path, &expected_bytes)
            .await
            .expect("write multi");

        let (client_stream, server_stream) = tokio::io::duplex(1024 * 1024);
        let server = tokio::spawn(serve_staged_uploads(server_stream, expected_bytes));

        let mut client = Client::connect_stream(client_stream, "stage-test")
            .await
            .expect("connect");
        let empty_staged = client
            .stage_file_from_path(&empty_path)
            .await
            .expect("stage empty");
        assert_eq!(empty_staged, PathBuf::from("/tmp/staged/empty.txt"));

        let multi_staged = client
            .stage_file_from_path(&multi_path)
            .await
            .expect("stage multi");
        assert_eq!(multi_staged, PathBuf::from("/tmp/staged/payload.bin"));

        assert!(
            client
                .stage_file(99, "../evil.sh".to_owned(), b"x".to_vec(), true)
                .await
                .is_err()
        );

        server.await.expect("stage server task");
    }
}
