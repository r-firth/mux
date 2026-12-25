//! Versioned HTTP JSON and WebSocket API schema (`v1`) for the Mux Mobile PWA
//! and future native Android/mobile clients.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Current HTTP/WebSocket API version string.
pub const API_VERSION: &str = "v1";

/// Warm tab ink matching Mux's desktop "slabs" palette.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TabInk {
    #[default]
    Peach,
    Rose,
    Teal,
    Gold,
}

/// Coding agent kind known to Mux Fleet.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    #[default]
    Claude,
    Codex,
    Copilot,
    Gemini,
    OpenCode,
    Cursor,
    Amp,
    Aider,
    Goose,
    Droid,
    Agy,
}

impl AgentKind {
    /// Human-readable display label for the agent.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Copilot => "Copilot",
            Self::Gemini => "Gemini",
            Self::OpenCode => "OpenCode",
            Self::Cursor => "Cursor Agent",
            Self::Amp => "Amp",
            Self::Aider => "Aider",
            Self::Goose => "Goose",
            Self::Droid => "Droid",
            Self::Agy => "Antigravity",
        }
    }
}

/// Operational state of a coding agent in a pane.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FleetState {
    #[default]
    Unknown,
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Ended,
}

impl FleetState {
    /// Whether the agent requires user attention (`Blocked` or `Error`).
    #[must_use]
    pub const fn wants_user(self) -> bool {
        matches!(self, Self::Blocked | Self::Error)
    }

    /// Sort priority for fleet views, most urgent first.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::Blocked => 0,
            Self::Error => 1,
            Self::Done => 2,
            Self::Working => 3,
            Self::Unknown => 4,
            Self::Idle => 5,
            Self::Ended => 6,
        }
    }
}

/// What a blocked agent is waiting on from the user.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FleetNeed {
    Permission,
    Question,
    Auth,
    Attention,
}

/// `GET /api/v1/health`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HealthResponse {
    pub status: String,
    pub api_version: String,
    pub uptime_secs: u64,
    pub auth_required: bool,
}

/// `GET /api/v1/info`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostInfoResponse {
    pub host_id: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub mux_version: String,
    pub api_version: String,
    pub auth_required: bool,
    pub capabilities: Vec<String>,
}

/// Summary of a terminal pane inside a tab.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaneSummary {
    pub id: String,
    pub session_id: String,
    pub tab_id: String,
    pub title: String,
    pub cwd: String,
    pub program: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub active: bool,
    pub agent_state: Option<FleetState>,
}

/// Summary of a tab inside a session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TabSummary {
    pub id: String,
    pub title: String,
    pub ink: TabInk,
    pub active: bool,
    pub panes: Vec<PaneSummary>,
}

/// Summary of a Mux session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub name: String,
    pub active_tab_id: Option<String>,
    pub tabs: Vec<TabSummary>,
    pub created_ms: u64,
}

/// `GET /api/v1/sessions`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionsResponse {
    pub sessions: Vec<SessionSummary>,
}

/// `POST /api/v1/sessions`
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateSessionRequest {
    pub name: Option<String>,
    pub cwd: Option<String>,
    pub command: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

/// View of a single coding agent in the fleet.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FleetAgentView {
    pub pane_id: String,
    pub session_id: String,
    pub session_name: String,
    pub host_id: String,
    pub host_name: String,
    pub project: String,
    pub cwd: String,
    pub kind: AgentKind,
    pub kind_label: String,
    pub state: FleetState,
    pub need: Option<FleetNeed>,
    pub task: Option<String>,
    pub activity: Option<String>,
    pub message: Option<String>,
    pub tail: Vec<String>,
    pub since_ms: u64,
    pub started_ms: u64,
    pub turns: u32,
}

/// `GET /api/v1/fleet`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FleetResponse {
    pub agents: Vec<FleetAgentView>,
    pub waiting_count: usize,
}

/// `POST /api/v1/fleet/{pane_id}/prompt`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PromptRequest {
    pub text: String,
    #[serde(default = "default_true")]
    pub submit: bool,
}

const fn default_true() -> bool {
    true
}

/// `POST /api/v1/fleet/{pane_id}/approve`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ApproveRequest {
    pub approved: bool,
    #[serde(default)]
    pub input: Option<String>,
}

/// Standard acknowledgment for mutating pane/fleet actions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ActionResponse {
    pub ok: bool,
    pub pane_id: String,
    pub message: String,
}

/// `GET /api/v1/panes/{pane_id}/text`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaneTextResponse {
    pub pane_id: String,
    pub lines: Vec<String>,
    pub text: String,
}

/// `GET /api/v1/panes/{pane_id}/replay`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaneReplayResponse {
    pub pane_id: String,
    pub cols: u16,
    pub rows: u16,
    pub replay_b64: String,
}

/// A listening TCP port detected on the host.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ListeningPortView {
    pub port: u16,
    pub bind_addr: String,
    pub pid: Option<u32>,
    pub process_name: Option<String>,
    pub pane_id: Option<String>,
    pub url: String,
}

/// `GET /api/v1/ports`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PortsResponse {
    pub ports: Vec<ListeningPortView>,
}

/// A discovered Tailnet / SSH peer host.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostPeerView {
    pub host_id: String,
    pub name: String,
    pub hostname: String,
    pub tailnet_ip: Option<String>,
    pub dns_name: Option<String>,
    pub pwa_url: Option<String>,
    pub online: bool,
    pub is_self: bool,
    pub os: Option<String>,
    pub waiting_agents: usize,
    pub sessions_count: usize,
}

/// `GET /api/v1/hosts`
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostsResponse {
    pub self_host_id: String,
    pub hosts: Vec<HostPeerView>,
}

/// Standard JSON error payload.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ApiErrorResponse {
    pub code: String,
    pub error: String,
}

/// Pane attachment payload containing initial VT replay bytes (base64).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AttachedPane {
    pub pane: PaneSummary,
    pub replay_b64: String,
    pub seq: u64,
}

/// Workspace manipulation actions initiated over WebSocket.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceActionKind {
    NewTab { title: Option<String> },
    SplitRight { pane_id: String },
    SplitDown { pane_id: String },
    ClosePane { pane_id: String },
    FocusPane { pane_id: String },
    RenameTab { tab_id: String, title: String },
}

/// Incremental fleet update delivered over WebSocket.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FleetEventKind {
    Updated { agent: Box<FleetAgentView> },
    Removed { pane_id: String },
}

/// Client-to-server JSON message over `/api/v1/ws`.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMessage {
    Auth {
        token: String,
    },
    AttachSession {
        session_id: String,
    },
    AttachPane {
        pane_id: String,
    },
    /// Detach a mobile terminal view from one pane (or all attached panes when
    /// `pane_id` is `None`), allowing the daemon to restore the desktop pane's
    /// original terminal size.
    DetachPane {
        #[serde(default)]
        pane_id: Option<String>,
    },
    Input {
        pane_id: String,
        data_b64: String,
    },
    Resize {
        pane_id: String,
        cols: u16,
        rows: u16,
    },
    SubscribeFleet,
    WorkspaceAction {
        session_id: String,
        action: WorkspaceActionKind,
    },
    Ping {
        #[serde(default)]
        ts: Option<u64>,
    },
}

impl fmt::Debug for WsClientMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth { .. } => f
                .debug_struct("Auth")
                .field("token", &"[REDACTED]")
                .finish(),
            Self::AttachSession { session_id } => f
                .debug_struct("AttachSession")
                .field("session_id", session_id)
                .finish(),
            Self::AttachPane { pane_id } => f
                .debug_struct("AttachPane")
                .field("pane_id", pane_id)
                .finish(),
            Self::DetachPane { pane_id } => f
                .debug_struct("DetachPane")
                .field("pane_id", pane_id)
                .finish(),
            Self::Input { pane_id, data_b64 } => f
                .debug_struct("Input")
                .field("pane_id", pane_id)
                .field("data_b64_len", &data_b64.len())
                .finish(),
            Self::Resize {
                pane_id,
                cols,
                rows,
            } => f
                .debug_struct("Resize")
                .field("pane_id", pane_id)
                .field("cols", cols)
                .field("rows", rows)
                .finish(),
            Self::SubscribeFleet => f.write_str("SubscribeFleet"),
            Self::WorkspaceAction { session_id, action } => f
                .debug_struct("WorkspaceAction")
                .field("session_id", session_id)
                .field("action", action)
                .finish(),
            Self::Ping { ts } => f.debug_struct("Ping").field("ts", ts).finish(),
        }
    }
}

/// Server-to-client JSON message over `/api/v1/ws`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerMessage {
    Hello {
        api_version: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<HostInfoResponse>,
        authenticated: bool,
    },
    Sessions {
        sessions: Vec<SessionSummary>,
    },
    Attached {
        session: SessionSummary,
        panes: Vec<AttachedPane>,
    },
    PaneOutput {
        pane_id: String,
        seq: u64,
        data_b64: String,
    },
    PaneExited {
        pane_id: String,
        exit_code: Option<i32>,
    },
    FleetSnapshot {
        agents: Vec<FleetAgentView>,
        waiting_count: usize,
    },
    FleetEvent {
        event: FleetEventKind,
    },
    ListeningPorts {
        ports: Vec<ListeningPortView>,
    },
    Error {
        code: String,
        message: String,
    },
    Pong {
        #[serde(default)]
        ts: Option<u64>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_client_message_round_trip() {
        let msgs = [
            WsClientMessage::Auth {
                token: "secret-123".to_owned(),
            },
            WsClientMessage::AttachSession {
                session_id: "sess-1".to_owned(),
            },
            WsClientMessage::AttachPane {
                pane_id: "pane-1".to_owned(),
            },
            WsClientMessage::Input {
                pane_id: "pane-1".to_owned(),
                data_b64: "bHMK".to_owned(),
            },
            WsClientMessage::Resize {
                pane_id: "pane-1".to_owned(),
                cols: 80,
                rows: 24,
            },
            WsClientMessage::SubscribeFleet,
            WsClientMessage::WorkspaceAction {
                session_id: "sess-1".to_owned(),
                action: WorkspaceActionKind::SplitRight {
                    pane_id: "pane-1".to_owned(),
                },
            },
            WsClientMessage::Ping { ts: Some(42) },
        ];
        for msg in msgs {
            let json = serde_json::to_string(&msg).expect("serialize");
            let decoded: WsClientMessage = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(msg, decoded);
        }
    }

    #[test]
    fn ws_server_message_round_trip() {
        let msg = WsServerMessage::PaneOutput {
            pane_id: "pane-1".to_owned(),
            seq: 7,
            data_b64: "aGVsbG8=".to_owned(),
        };
        let json = serde_json::to_string(&msg).expect("serialize");
        assert!(json.contains("\"type\":\"pane_output\""));
        let decoded: WsServerMessage = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(msg, decoded);
    }

    #[test]
    fn prompt_request_defaults_submit_to_true() {
        let req: PromptRequest =
            serde_json::from_str(r#"{"text":"run tests"}"#).expect("deserialize");
        assert!(req.submit);
        assert_eq!(req.text, "run tests");
    }

    #[test]
    fn fleet_state_ranks_waiting_first() {
        assert!(FleetState::Blocked.wants_user());
        assert!(FleetState::Error.wants_user());
        assert!(!FleetState::Working.wants_user());
        assert!(FleetState::Blocked.rank() < FleetState::Error.rank());
        assert!(FleetState::Error.rank() < FleetState::Done.rank());
        assert!(FleetState::Done.rank() < FleetState::Working.rank());
    }

    #[test]
    fn ws_auth_debug_redacts_token() {
        let msg = WsClientMessage::Auth {
            token: "super-secret-bearer".to_owned(),
        };
        let rendered = format!("{msg:?}");
        assert!(!rendered.contains("super-secret-bearer"));
        assert!(rendered.contains("[REDACTED]"));
    }
}
