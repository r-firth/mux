//! Versioned IPC messages, capability negotiation, and framing.

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use mux_acp::{
    AgentConfigValueSelection, AgentEvent, AgentPrompt, AgentSessionSnapshot, AgentSpec,
};
use mux_fleet::{AgentReport, FleetAgent, FleetEvent};
use mux_terminal::{TerminalAttachment, TerminalSize};
use mux_workspace::{AgentSessionId, PaneId, Session, SessionId, WorkspaceCommand};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

// Bump this whenever a serialized IPC type changes incompatibly or daemon
// semantics require a coordinated upgrade. The daemon outlives the GUI, so
// this epoch also prevents a newly installed client from retaining old
// sequencing behavior indefinitely.
/// Version 7 requires daemon-side recovery of orphaned terminal keyboard modes
/// when the shell regains its PTY after a child process exits.
/// Version 8 adds daemon-stamped times, file diffs, tool locations, turn ends
/// and queued prompts to agent snapshots and events, a remembered title on
/// each pane attachment, and a workspace command that sets a split's ratio.
/// Version 9 adds workspace commands that move a tab along the strip and
/// break a pane out into a tab of its own, a request for what is running in
/// a pane besides its shell, an event when such a program finishes, and a
/// request to clear a pane.
/// Version 10 adds a request to reset a pane's terminal.
/// Version 11 moves both sides to libghostty 1.4, whose pane checkpoints an
/// older daemon cannot make, so a new window replaces the old daemon.
/// Version 12 adds the fleet: the coding agents running in terminal panes,
/// with requests to list them, to report what one is doing from its hooks,
/// to mark one seen or let an ended one go, and to read a pane's text, and
/// an event for each change. Panes are started with `MUX_PANE_ID`,
/// `MUX_SOCKET` and `MUX_CTL` in their environment.
/// Version 13 enables distributed remote workspaces: client/server capability
/// negotiation, optional bearer token handshake for network transports,
/// host metadata (`HostInfo`), explicit `AttachMode` (`GhosttyCheckpoint` vs.
/// `VtReplay`), forward/reverse TCP port tunneling, listening-port discovery,
/// chunked file staging, remote pane directory/file reads, and clipboard sync.
pub const PROTOCOL_VERSION: u16 = 13;
/// Request id zero is reserved for latency-sensitive messages whose successful
/// completion does not require a response.
pub const UNACKNOWLEDGED_REQUEST_ID: u64 = 0;
pub const MAX_FRAME_LENGTH: usize = 16 * 1024 * 1024;
const MAX_STAGE_FILENAME_BYTES: usize = 255;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ClientMessage {
    Hello(ClientHello),
    Request { request_id: u64, request: Request },
}

/// Capabilities a client advertises during the protocol handshake.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum ClientCapability {
    /// Can restore panes from opaque libghostty terminal checkpoints.
    GhosttyCheckpoint,
    /// Can reconstruct panes from raw VT byte replay streams.
    VtReplay,
    /// Supports client-initiated forward/reverse TCP port tunneling.
    PortForwarding,
    /// Supports staging local files onto the daemon host.
    FileUpload,
    /// Supports clipboard synchronization events.
    ClipboardSync,
    /// Interested in live agent fleet events.
    FleetEvents,
}

impl ClientCapability {
    /// Default capability set advertised by a full desktop client.
    #[must_use]
    pub fn desktop_defaults() -> Vec<Self> {
        vec![
            Self::GhosttyCheckpoint,
            Self::VtReplay,
            Self::PortForwarding,
            Self::FileUpload,
            Self::ClipboardSync,
            Self::FleetEvents,
        ]
    }
}

/// Capabilities a daemon advertises in [`HostInfo`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum ServerCapability {
    /// Produces opaque libghostty terminal checkpoints on attach.
    GhosttyCheckpoint,
    /// Produces raw VT byte replay streams on attach.
    VtReplay,
    /// Supports opening outbound TCP tunnels and listing listening ports.
    PortForwarding,
    /// Supports binding reverse TCP port forwards on the daemon host.
    ReversePortForwarding,
    /// Supports staging uploaded files into a temporary directory.
    FileStaging,
    /// Supports listing and reading files relative to a pane's working directory.
    PaneFiles,
    /// Emits clipboard synchronization events.
    ClipboardSync,
    /// Tracks coding agents running in terminal panes.
    Fleet,
    /// Hosts ACP agent sessions.
    Acp,
}

/// Identity and capabilities of the host running a Mux daemon.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostInfo {
    pub host_id: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub mux_version: String,
    pub capabilities: Vec<ServerCapability>,
}

impl HostInfo {
    #[must_use]
    pub fn local(
        host_id: impl Into<String>,
        hostname: impl Into<String>,
        capabilities: Vec<ServerCapability>,
    ) -> Self {
        Self {
            host_id: host_id.into(),
            hostname: hostname.into(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            mux_version: env!("CARGO_PKG_VERSION").to_owned(),
            capabilities,
        }
    }

    #[must_use]
    pub fn has_capability(&self, capability: ServerCapability) -> bool {
        self.capabilities.contains(&capability)
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct ClientHello {
    pub protocol_version: u16,
    pub client_name: String,
    pub capabilities: Vec<ClientCapability>,
    /// Optional bearer token for network transports (TCP/WebSocket). Ignored
    /// on local Unix sockets.
    pub auth_token: Option<String>,
}

impl ClientHello {
    #[must_use]
    pub fn new(client_name: impl Into<String>) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            client_name: client_name.into(),
            capabilities: ClientCapability::desktop_defaults(),
            auth_token: None,
        }
    }

    #[must_use]
    pub fn with_capabilities(mut self, capabilities: Vec<ClientCapability>) -> Self {
        self.capabilities = capabilities;
        self
    }

    #[must_use]
    pub fn with_auth_token(mut self, auth_token: Option<String>) -> Self {
        self.auth_token = auth_token;
        self
    }

    #[must_use]
    pub fn has_capability(&self, capability: ClientCapability) -> bool {
        self.capabilities.contains(&capability)
    }
}

impl fmt::Debug for ClientHello {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientHello")
            .field("protocol_version", &self.protocol_version)
            .field("client_name", &self.client_name)
            .field("capabilities", &self.capabilities)
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ServerMessage {
    Hello(ServerHello),
    Response {
        request_id: u64,
        response: Result<Response, RemoteError>,
    },
    Event(ServerEvent),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ServerHello {
    pub protocol_version: u16,
    pub daemon_pid: u32,
    pub host_info: HostInfo,
}

impl ServerHello {
    #[must_use]
    pub const fn new(daemon_pid: u32, host_info: HostInfo) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            daemon_pid,
            host_info,
        }
    }
}

/// How a client wants pane terminal state delivered when attaching to a session.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum AttachMode {
    /// Deliver an opaque Ghostty engine checkpoint when the daemon supports it
    /// (the default for matching desktop builds).
    #[default]
    GhosttyCheckpoint,
    /// Deliver raw VT byte replay chunks without an opaque checkpoint so
    /// mobile PWAs, headless clients, or mismatched/non-Ghostty daemons can
    /// attach cleanly.
    VtReplay,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Request {
    Health,
    ListSessions,
    CreateSession(CreateSession),
    AttachSession {
        session: SessionSelector,
        mode: AttachMode,
    },
    WriteInput {
        pane_id: PaneId,
        // As one run of bytes rather than a byte at a time: the same on the
        // wire, and much the quicker to read and write.
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    ResizePane {
        pane_id: PaneId,
        size: TerminalSize,
    },
    WorkspaceCommand {
        session_id: SessionId,
        command: WorkspaceCommand,
    },
    ListAgentSessions,
    StartAgent {
        spec: AgentSpec,
        cwd: PathBuf,
    },
    PromptAgent {
        session_id: AgentSessionId,
        prompt: AgentPrompt,
    },
    ResolveAgentPermission {
        session_id: AgentSessionId,
        request_id: String,
        option_id: Option<String>,
    },
    CancelAgent {
        session_id: AgentSessionId,
    },
    CloseAgent {
        session_id: AgentSessionId,
    },
    StartAgentForPane {
        spec: AgentSpec,
        pane_id: PaneId,
        cwd_override: Option<PathBuf>,
    },
    SetAgentMode {
        session_id: AgentSessionId,
        mode_id: String,
    },
    SetAgentConfig {
        session_id: AgentSessionId,
        config_id: String,
        value: AgentConfigValueSelection,
    },
    // Keep new protocol variants appended so live development daemons reject
    // unsupported requests cleanly instead of decoding older discriminants as
    // a different operation.
    CreateSessionForPane {
        name: String,
        pane_id: PaneId,
    },
    RenameSession {
        session_id: SessionId,
        name: String,
    },
    KillSession {
        session_id: SessionId,
    },
    AuthenticateAgent {
        session_id: AgentSessionId,
        method_id: String,
    },
    PaneWorkingDirectory {
        pane_id: PaneId,
    },
    /// What each of these panes is running in front of its shell, for panes
    /// that are running something.
    RunningPrograms {
        pane_ids: Vec<PaneId>,
    },
    /// Clear a pane's screen and history, as Cmd+K does.
    ClearPane {
        pane_id: PaneId,
    },
    /// Reset a pane's terminal, as Ghostty's `reset` does, for a program
    /// that left it in a broken state.
    ResetPane {
        pane_id: PaneId,
    },
    /// Every coding agent running in a terminal pane, in any session.
    ListFleet,
    /// What an agent's hook says the agent in this pane has just done.
    ReportAgent {
        pane_id: PaneId,
        report: AgentReport,
    },
    /// The user has looked at this pane: what its agent finished is no
    /// longer news.
    FleetSeen {
        pane_id: PaneId,
    },
    /// Let go of an ended agent session kept for this pane.
    ForgetFleetAgent {
        pane_id: PaneId,
    },
    /// The last `lines` lines a pane shows, history first, as plain text.
    PaneText {
        pane_id: PaneId,
        lines: u32,
    },
    /// Query metadata and capabilities of the host running the daemon.
    HostInfo,
    /// List TCP sockets currently listening on the daemon host.
    ListListeningPorts,
    /// Open an outbound TCP tunnel from the daemon host to `target_host:target_port`.
    OpenTunnel {
        tunnel_id: u64,
        target_host: String,
        target_port: u16,
    },
    /// Send raw bytes into an open tunnel. May be sent with
    /// [`UNACKNOWLEDGED_REQUEST_ID`] for low-latency streaming.
    TunnelData {
        tunnel_id: u64,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    /// Close an open tunnel.
    CloseTunnel {
        tunnel_id: u64,
    },
    /// Bind a reverse TCP forward listener on the daemon host.
    StartReverseForward {
        forward_id: u64,
        bind_addr: String,
        bind_port: u16,
    },
    /// Stop an active reverse TCP forward listener on the daemon host.
    StopReverseForward {
        forward_id: u64,
    },
    /// Upload a chunk of a file to be staged on the daemon host. Intermediate
    /// chunks return [`Response::Ack`]; the final chunk (`done: true`) returns
    /// [`Response::StagedFile`].
    StageFile {
        upload_id: u64,
        filename: String,
        #[serde(with = "serde_bytes")]
        chunk: Vec<u8>,
        done: bool,
    },
    /// List relative file paths under a pane's working directory (for remote
    /// `@` file completion).
    ListDirectoryFiles {
        pane_id: PaneId,
        max_files: u32,
    },
    /// Read up to `max_bytes` from a file relative to a pane's working
    /// directory.
    ReadPaneFile {
        pane_id: PaneId,
        relative_path: String,
        max_bytes: u64,
    },
}

/// A listening TCP socket detected on the daemon host.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ListeningPort {
    pub port: u16,
    pub bind_addr: String,
    pub pid: Option<u32>,
    pub process_name: Option<String>,
    pub pane_id: Option<PaneId>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateSession {
    pub name: String,
    pub cwd: PathBuf,
    pub command: SpawnCommand,
    pub initial_panes: u16,
    pub initial_size: TerminalSize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SpawnCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub environment: Vec<(String, String)>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum SessionSelector {
    Id(SessionId),
    Name(String),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Response {
    Pong,
    Sessions(Vec<SessionSummary>),
    SessionCreated(SessionSummary),
    Attached(SessionAttachment),
    AgentSessions(Vec<AgentSessionSnapshot>),
    AgentStarted(Box<AgentSessionSnapshot>),
    WorkingDirectory(PathBuf),
    Ack,
    RunningPrograms(Vec<RunningProgram>),
    Fleet(Vec<FleetAgent>),
    PaneText(String),
    HostInfo(HostInfo),
    ListeningPorts(Vec<ListeningPort>),
    ReverseForwardStarted { bound_port: u16 },
    StagedFile { path: PathBuf },
    DirectoryFiles(Vec<String>),
    FileBytes(#[serde(with = "serde_bytes")] Vec<u8>),
}

/// A program a pane is running in front of its shell, by its process name.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunningProgram {
    pub pane_id: PaneId,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionSummary {
    pub id: SessionId,
    pub name: String,
    pub pane_count: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionAttachment {
    pub session: Session,
    pub panes: Vec<PaneAttachment>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaneAttachment {
    pub pane_id: PaneId,
    pub terminal: TerminalAttachment,
    pub exit_status: Option<ProcessExit>,
    /// The last window title the pane's program set, if any.
    pub title: Option<String>,
    /// The program in front of the pane's shell, if one is.
    pub program: Option<String>,
    /// How the commands run at the pane's prompts ended, oldest first, as
    /// far back as the daemon has seen; a window opened later can't learn
    /// them from the output it is sent.
    pub command_endings: Vec<mux_terminal::CommandEnding>,
}

impl PaneAttachment {
    /// Whether this attachment carries a Ghostty checkpoint or raw VT replay
    /// chunks.
    #[must_use]
    pub const fn attach_mode(&self) -> AttachMode {
        if self.terminal.checkpoint.is_some() {
            AttachMode::GhosttyCheckpoint
        } else {
            AttachMode::VtReplay
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ServerEvent {
    PaneOutput {
        session_id: SessionId,
        pane_id: PaneId,
        sequence: u64,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    PaneExited {
        session_id: SessionId,
        pane_id: PaneId,
        status: ProcessExit,
    },
    ResyncRequired {
        session_id: SessionId,
    },
    WorkspaceChanged {
        session_id: SessionId,
    },
    Agent(AgentEvent),
    AgentResyncRequired,
    /// A program a pane's shell ran has finished and given the terminal
    /// back to the shell, after running for `seconds`.
    PaneCommandFinished {
        session_id: SessionId,
        pane_id: PaneId,
        program: String,
        seconds: u64,
    },
    /// A pane's shell has handed the terminal to a program.
    PaneCommandStarted {
        session_id: SessionId,
        pane_id: PaneId,
        program: String,
    },
    /// A pane's terminal has stopped or started showing what is typed, as
    /// a password prompt does while it reads a password.
    PaneSecretInput {
        session_id: SessionId,
        pane_id: PaneId,
        secret: bool,
    },
    /// An agent in a terminal pane has changed, or gone. Sent to every
    /// client, whichever session it is attached to.
    Fleet(FleetEvent),
    /// A peer connected to an active reverse port forward on the daemon host.
    TunnelOpened {
        tunnel_id: u64,
        forward_id: u64,
        peer: String,
    },
    /// Raw bytes received from the remote side of an open tunnel.
    TunnelData {
        tunnel_id: u64,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    /// An open tunnel closed on the daemon side.
    TunnelClosed {
        tunnel_id: u64,
        reason: Option<String>,
    },
    /// The set of listening TCP ports detected on the daemon host changed.
    ListeningPortsChanged {
        ports: Vec<ListeningPort>,
    },
    /// A pane requested setting the client clipboard (e.g. via OSC 52).
    ClipboardSet {
        pane_id: PaneId,
        text: String,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProcessExit {
    pub code: Option<u32>,
    pub success: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ErrorCode {
    InvalidRequest,
    NotFound,
    Conflict,
    Internal,
    ProtocolMismatch,
    Unauthorized,
    Unsupported,
}

#[derive(Clone, Debug, Deserialize, Eq, Error, PartialEq, Serialize)]
#[error("{code:?}: {message}")]
pub struct RemoteError {
    pub code: ErrorCode,
    pub message: String,
}

impl RemoteError {
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

pub async fn write_frame<T, W>(writer: &mut W, value: &T) -> Result<(), CodecError>
where
    T: Serialize,
    W: AsyncWrite + Unpin,
{
    let payload = postcard::to_allocvec(value)?;
    if payload.len() > MAX_FRAME_LENGTH {
        return Err(CodecError::FrameTooLarge(payload.len()));
    }
    let length =
        u32::try_from(payload.len()).map_err(|_| CodecError::FrameTooLarge(payload.len()))?;
    writer.write_u32(length).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_frame<T, R>(reader: &mut R) -> Result<T, CodecError>
where
    T: DeserializeOwned,
    R: AsyncRead + Unpin,
{
    let length = reader.read_u32().await? as usize;
    if length > MAX_FRAME_LENGTH {
        return Err(CodecError::FrameTooLarge(length));
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload).await?;
    Ok(postcard::from_bytes(&payload)?)
}

/// Owns an uninterrupted framed read loop and exposes complete messages over
/// a cancellation-safe channel. Calling `read_frame` directly inside
/// `tokio::select!` can discard a partially read length or payload when another
/// branch wins, permanently desynchronizing the byte stream.
pub struct FrameReader<T> {
    receiver: mpsc::UnboundedReceiver<Result<T, CodecError>>,
    task: JoinHandle<()>,
}

impl<T> FrameReader<T>
where
    T: DeserializeOwned + Send + 'static,
{
    pub fn spawn<R>(mut reader: R) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let (sender, receiver) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            loop {
                let message = read_frame(&mut reader).await;
                let failed = message.is_err();
                if sender.send(message).is_err() || failed {
                    break;
                }
            }
        });
        Self { receiver, task }
    }

    pub async fn next(&mut self) -> Option<Result<T, CodecError>> {
        self.receiver.recv().await
    }
}

impl<T> Drop for FrameReader<T> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid protocol payload: {0}")]
    Postcard(#[from] postcard::Error),
    #[error("protocol frame is too large: {0} bytes")]
    FrameTooLarge(usize),
}

/// Validate that a staged upload filename is a single safe basename with no
/// directory separators, traversal segments, or control characters.
pub fn validate_stage_filename(filename: &str) -> Result<&str, RemoteError> {
    if filename.is_empty() || filename.len() > MAX_STAGE_FILENAME_BYTES {
        return Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "staged filename must be between 1 and 255 bytes",
        ));
    }
    if filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || filename.chars().any(char::is_control)
    {
        return Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "staged filename must be a plain file name without path separators or control characters",
        ));
    }
    let mut components = Path::new(filename).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(filename),
        _ => Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "staged filename must be a single normal path component",
        )),
    }
}

/// Validate that a pane-relative file path cannot escape the pane's working
/// directory via absolute roots, prefixes, backslashes, or `..` traversal.
pub fn validate_relative_pane_path(relative_path: &str) -> Result<&Path, RemoteError> {
    if relative_path.is_empty()
        || relative_path.contains('\\')
        || relative_path.chars().any(char::is_control)
    {
        return Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "pane file path must be a non-empty relative path without backslashes or control characters",
        ));
    }
    let path = Path::new(relative_path);
    if path.is_absolute() {
        return Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "pane file path must be relative",
        ));
    }
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RemoteError::new(
                    ErrorCode::InvalidRequest,
                    "pane file path must not contain parent-directory traversal or root prefixes",
                ));
            }
        }
    }
    if !has_normal {
        return Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "pane file path must name a file",
        ));
    }
    Ok(path)
}

/// Compare two byte slices in constant time with respect to their contents
/// (suitable for checking bearer authentication tokens on network listeners).
#[must_use]
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = left.len() ^ right.len();
    let max_len = left.len().max(right.len());
    for index in 0..max_len {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        diff |= usize::from(a ^ b);
    }
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_acp::{AgentTool, AgentToolKind, ToolStatus};

    #[tokio::test]
    async fn framed_messages_round_trip_binary_terminal_bytes() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        let expected = ClientMessage::Request {
            request_id: UNACKNOWLEDGED_REQUEST_ID,
            request: Request::WriteInput {
                pane_id: PaneId::new(),
                bytes: vec![0, 1, 2, 255],
            },
        };

        write_frame(&mut writer, &expected).await.expect("write");
        let actual: ClientMessage = read_frame(&mut reader).await.expect("read");
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn framed_agent_tools_round_trip_structured_input_and_output() {
        let expected = ServerMessage::Event(ServerEvent::Agent(AgentEvent::ToolActivity {
            session_id: AgentSessionId::new(),
            tool: Box::new(AgentTool {
                id: "tool-1".to_owned(),
                title: "Run tests".to_owned(),
                kind: AgentToolKind::Execute,
                status: ToolStatus::Completed,
                detail: None,
                raw_input: Some(serde_json::json!({"command": "cargo test"})),
                raw_output: Some(serde_json::json!({"exit_code": 0, "output": "ok"})),
                locations: vec![mux_acp::AgentToolLocation {
                    path: PathBuf::from("/repo/Cargo.toml"),
                    line: None,
                }],
                diffs: vec![mux_acp::AgentDiff {
                    path: PathBuf::from("/repo/src/lib.rs"),
                    old_text: None,
                    new_text: "fn main() {}\n".to_owned(),
                }],
                started_at: Some(1_700_000_000_000),
                finished_at: Some(1_700_000_003_400),
            }),
        }));
        let (mut writer, mut reader) = tokio::io::duplex(1024);

        write_frame(&mut writer, &expected).await.expect("write");
        let actual: ServerMessage = read_frame(&mut reader).await.expect("read");

        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn pane_scoped_agent_start_preserves_the_working_directory_override() {
        let expected = ClientMessage::Request {
            request_id: 9,
            request: Request::StartAgentForPane {
                spec: AgentSpec::codex(),
                pane_id: PaneId::new(),
                cwd_override: Some(PathBuf::from("/tmp/project")),
            },
        };
        let (mut writer, mut reader) = tokio::io::duplex(1024);

        write_frame(&mut writer, &expected).await.expect("write");
        let actual: ClientMessage = read_frame(&mut reader).await.expect("read");

        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn framed_reader_survives_cancellation_after_a_partial_header() {
        use std::time::Duration;

        let (mut writer, reader) = tokio::io::duplex(1024);
        let expected = ClientMessage::Request {
            request_id: 11,
            request: Request::Health,
        };
        let payload = postcard::to_allocvec(&expected).expect("serialize message");
        let header = u32::try_from(payload.len())
            .expect("small test payload")
            .to_be_bytes();
        let mut frames = FrameReader::<ClientMessage>::spawn(reader);

        writer
            .write_all(&header[..2])
            .await
            .expect("partial header");
        assert!(
            tokio::time::timeout(Duration::from_millis(5), frames.next())
                .await
                .is_err()
        );
        writer
            .write_all(&header[2..])
            .await
            .expect("rest of header");
        writer.write_all(&payload).await.expect("payload");

        assert_eq!(
            frames.next().await.expect("reader active").expect("frame"),
            expected
        );
    }

    #[tokio::test]
    async fn v13_hello_and_host_info_round_trip_and_redact_auth_token() {
        let client_hello = ClientHello::new("mux-desktop")
            .with_capabilities(vec![
                ClientCapability::GhosttyCheckpoint,
                ClientCapability::VtReplay,
                ClientCapability::PortForwarding,
                ClientCapability::FileUpload,
                ClientCapability::ClipboardSync,
                ClientCapability::FleetEvents,
            ])
            .with_auth_token(Some("super-secret-bearer".to_owned()));
        let debug_repr = format!("{client_hello:?}");
        assert!(!debug_repr.contains("super-secret-bearer"));
        assert!(debug_repr.contains("[REDACTED]"));

        let (mut writer, mut reader) = tokio::io::duplex(4096);
        let client_msg = ClientMessage::Hello(client_hello.clone());
        write_frame(&mut writer, &client_msg).await.expect("write");
        let decoded_client: ClientMessage = read_frame(&mut reader).await.expect("read");
        assert_eq!(decoded_client, client_msg);

        let host_info = HostInfo::local(
            "host-abc",
            "buildbox",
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
        );
        assert!(host_info.has_capability(ServerCapability::VtReplay));
        let server_msg = ServerMessage::Hello(ServerHello::new(1234, host_info));
        write_frame(&mut writer, &server_msg).await.expect("write");
        let decoded_server: ServerMessage = read_frame(&mut reader).await.expect("read");
        assert_eq!(decoded_server, server_msg);
    }

    #[tokio::test]
    async fn v13_requests_and_responses_round_trip() {
        let pane_id = PaneId::new();
        let requests = vec![
            Request::AttachSession {
                session: SessionSelector::Name("dev".to_owned()),
                mode: AttachMode::VtReplay,
            },
            Request::HostInfo,
            Request::ListListeningPorts,
            Request::OpenTunnel {
                tunnel_id: 7,
                target_host: "127.0.0.1".to_owned(),
                target_port: 3000,
            },
            Request::TunnelData {
                tunnel_id: 7,
                bytes: vec![0, 1, 2, 254, 255],
            },
            Request::CloseTunnel { tunnel_id: 7 },
            Request::StartReverseForward {
                forward_id: 9,
                bind_addr: "127.0.0.1".to_owned(),
                bind_port: 0,
            },
            Request::StopReverseForward { forward_id: 9 },
            Request::StageFile {
                upload_id: 11,
                filename: "screenshot.png".to_owned(),
                chunk: vec![0x89, b'P', b'N', b'G'],
                done: true,
            },
            Request::ListDirectoryFiles {
                pane_id,
                max_files: 500,
            },
            Request::ReadPaneFile {
                pane_id,
                relative_path: "src/main.rs".to_owned(),
                max_bytes: 65_536,
            },
        ];

        let (mut writer, mut reader) = tokio::io::duplex(8192);
        for (index, request) in requests.into_iter().enumerate() {
            let msg = ClientMessage::Request {
                request_id: (index as u64) + 1,
                request,
            };
            write_frame(&mut writer, &msg).await.expect("write request");
            let decoded: ClientMessage = read_frame(&mut reader).await.expect("read request");
            assert_eq!(decoded, msg);
        }

        let port = ListeningPort {
            port: 8080,
            bind_addr: "127.0.0.1".to_owned(),
            pid: Some(4242),
            process_name: Some("node".to_owned()),
            pane_id: Some(pane_id),
        };
        let responses = vec![
            Response::HostInfo(HostInfo::local(
                "id-1",
                "mac",
                vec![ServerCapability::Fleet],
            )),
            Response::ListeningPorts(vec![port]),
            Response::ReverseForwardStarted { bound_port: 54_321 },
            Response::StagedFile {
                path: PathBuf::from("/tmp/mux-staged/screenshot.png"),
            },
            Response::DirectoryFiles(vec!["Cargo.toml".to_owned(), "src/lib.rs".to_owned()]),
            Response::FileBytes(b"fn main() {}\n".to_vec()),
        ];
        for (index, response) in responses.into_iter().enumerate() {
            let msg = ServerMessage::Response {
                request_id: (index as u64) + 1,
                response: Ok(response),
            };
            write_frame(&mut writer, &msg)
                .await
                .expect("write response");
            let decoded: ServerMessage = read_frame(&mut reader).await.expect("read response");
            assert_eq!(decoded, msg);
        }
    }

    #[tokio::test]
    async fn v13_events_and_attach_modes_round_trip() {
        let pane_id = PaneId::new();
        let port = ListeningPort {
            port: 8080,
            bind_addr: "127.0.0.1".to_owned(),
            pid: Some(4242),
            process_name: Some("node".to_owned()),
            pane_id: Some(pane_id),
        };
        let events = vec![
            ServerEvent::TunnelOpened {
                tunnel_id: 1,
                forward_id: 9,
                peer: "127.0.0.1:51234".to_owned(),
            },
            ServerEvent::TunnelData {
                tunnel_id: 1,
                bytes: vec![10, 20, 30],
            },
            ServerEvent::TunnelClosed {
                tunnel_id: 1,
                reason: Some("peer closed".to_owned()),
            },
            ServerEvent::ListeningPortsChanged { ports: vec![port] },
            ServerEvent::ClipboardSet {
                pane_id,
                text: "copied text".to_owned(),
            },
        ];

        let (mut writer, mut reader) = tokio::io::duplex(4096);
        for event in events {
            let msg = ServerMessage::Event(event);
            write_frame(&mut writer, &msg).await.expect("write event");
            let decoded: ServerMessage = read_frame(&mut reader).await.expect("read event");
            assert_eq!(decoded, msg);
        }

        let descriptor = mux_terminal::EngineDescriptor {
            name: "mux.raw-replay".to_owned(),
            revision: "0.11.0".to_owned(),
            checkpoint_format: 0,
        };
        let vt_pane = PaneAttachment {
            pane_id,
            terminal: TerminalAttachment {
                descriptor: descriptor.clone(),
                checkpoint: None,
                replay: vec![mux_terminal::OutputChunk {
                    sequence: 1,
                    bytes: b"hello\r\n".to_vec(),
                }],
                retained_from_sequence: 1,
                next_sequence: 2,
            },
            exit_status: None,
            title: None,
            program: None,
            command_endings: Vec::new(),
        };
        assert_eq!(vt_pane.attach_mode(), AttachMode::VtReplay);

        let cp_pane = PaneAttachment {
            terminal: TerminalAttachment {
                checkpoint: Some(mux_terminal::TerminalCheckpoint {
                    descriptor,
                    next_sequence: 2,
                    payload: vec![1, 2, 3],
                }),
                replay: Vec::new(),
                retained_from_sequence: 2,
                next_sequence: 2,
                ..vt_pane.terminal.clone()
            },
            ..vt_pane
        };
        assert_eq!(cp_pane.attach_mode(), AttachMode::GhosttyCheckpoint);
    }

    #[test]
    fn path_validation_rejects_traversal_and_separators() {
        assert_eq!(
            validate_stage_filename("image.png").expect("valid filename"),
            "image.png"
        );
        for bad in [
            "",
            ".",
            "..",
            "../etc/passwd",
            "foo/bar.txt",
            r"foo\bar.txt",
            "bad\0name",
            "line\nbreak",
        ] {
            assert!(
                validate_stage_filename(bad).is_err(),
                "expected stage filename {bad:?} to be rejected"
            );
        }

        assert_eq!(
            validate_relative_pane_path("src/lib.rs").expect("valid relative path"),
            Path::new("src/lib.rs")
        );
        assert_eq!(
            validate_relative_pane_path("./README.md").expect("curdir relative path"),
            Path::new("./README.md")
        );
        for bad in [
            "",
            ".",
            "..",
            "../secret",
            "a/../../secret",
            "/etc/passwd",
            r"a\..\secret",
            "file\0.txt",
        ] {
            assert!(
                validate_relative_pane_path(bad).is_err(),
                "expected relative pane path {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn constant_time_eq_checks_exact_equality() {
        assert!(constant_time_eq(b"token-123", b"token-123"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"token-123", b"token-124"));
        assert!(!constant_time_eq(b"token-123", b"token-12"));
        assert!(!constant_time_eq(b"short", b"longer-slice"));
    }
}

#[cfg(test)]
mod byte_runs {
    use super::*;

    /// Output and input carry their bytes as one run. A daemon and a window
    /// of the same protocol version must still agree, whichever was built
    /// before the bytes were written that way.
    #[test]
    fn bytes_written_as_a_run_read_as_the_sequence_they_were() {
        #[derive(Serialize)]
        struct AsSequence {
            sequence: u64,
            bytes: Vec<u8>,
        }
        #[derive(Deserialize)]
        struct AsRun {
            sequence: u64,
            #[serde(with = "serde_bytes")]
            bytes: Vec<u8>,
        }
        let bytes = (0..=255).cycle().take(1000).collect::<Vec<u8>>();
        let old = postcard::to_allocvec(&AsSequence {
            sequence: 7,
            bytes: bytes.clone(),
        })
        .expect("encode");
        let new: AsRun = postcard::from_bytes(&old).expect("decode");
        assert_eq!((new.sequence, new.bytes), (7, bytes));
    }
}
