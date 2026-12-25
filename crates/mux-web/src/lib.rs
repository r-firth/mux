//! Android-first Tailnet Mobile PWA and versioned HTTP/1.1 + RFC 6455 WebSocket
//! API server for Mux (`mux-web`).
//!
//! Zero `unsafe` code, zero external web-framework dependencies, and 100% offline
//! self-contained PWA assets embedded directly into the binary.

pub mod api;
pub mod assets;
pub mod crypto;
pub mod http;
pub mod mock;
pub mod ws;

use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tracing::{debug, warn};

use crate::api::{
    API_VERSION, ActionResponse, ApproveRequest, AttachedPane, CreateSessionRequest,
    FleetEventKind, FleetResponse, HealthResponse, HostInfoResponse, HostsResponse,
    ListeningPortView, PaneReplayResponse, PaneTextResponse, PortsResponse, PromptRequest,
    SessionSummary, SessionsResponse, WorkspaceActionKind, WsClientMessage, WsServerMessage,
};
use crate::crypto::{base64_decode, base64_encode, constant_time_eq};
use crate::http::{HttpError, HttpMethod, HttpRequest, HttpResponse, read_http_request};
use crate::ws::{WsError, WsMessage, WsRole, WsStream, validate_upgrade_request};

/// Boxed `Send` future returned by [`WebBackend`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors returned by [`WebBackend`] implementations.
#[derive(Clone, Debug, Error)]
pub enum BackendError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Internal(String),
}

/// Real-time events broadcast from a [`WebBackend`] to connected WebSocket clients.
#[derive(Clone, Debug)]
pub enum BackendEvent {
    PaneOutput {
        pane_id: String,
        seq: u64,
        data: Vec<u8>,
    },
    PaneExited {
        pane_id: String,
        exit_code: Option<i32>,
    },
    FleetEvent(FleetEventKind),
    SessionsChanged(Vec<SessionSummary>),
    ListeningPortsChanged(Vec<ListeningPortView>),
}

/// Backend contract implemented by `mux-daemon` (in Wave 2) or [`mock::MockBackend`].
pub trait WebBackend: Send + Sync + 'static {
    fn host_info(&self, auth_required: bool) -> BoxFuture<'_, HostInfoResponse>;
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionSummary>, BackendError>>;
    fn create_session(
        &self,
        req: CreateSessionRequest,
    ) -> BoxFuture<'_, Result<SessionSummary, BackendError>>;
    fn attach_session(
        &self,
        session_id: &str,
    ) -> BoxFuture<'_, Result<(SessionSummary, Vec<AttachedPane>), BackendError>>;
    fn attach_pane(
        &self,
        pane_id: &str,
    ) -> BoxFuture<'_, Result<(SessionSummary, Vec<AttachedPane>), BackendError>>;
    fn write_input(&self, pane_id: &str, bytes: &[u8]) -> BoxFuture<'_, Result<(), BackendError>>;
    fn resize_pane(
        &self,
        pane_id: &str,
        cols: u16,
        rows: u16,
    ) -> BoxFuture<'_, Result<(), BackendError>>;
    /// Called when a mobile WebSocket stops viewing or disconnects from a pane
    /// it previously resized, so the daemon can restore the desktop PTY size.
    fn detach_pane(&self, _pane_id: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Ok(()) })
    }
    fn workspace_action(
        &self,
        session_id: &str,
        action: WorkspaceActionKind,
    ) -> BoxFuture<'_, Result<SessionSummary, BackendError>>;
    fn list_fleet(&self) -> BoxFuture<'_, Result<FleetResponse, BackendError>>;
    fn prompt_agent(
        &self,
        pane_id: &str,
        req: PromptRequest,
    ) -> BoxFuture<'_, Result<ActionResponse, BackendError>>;
    fn approve_agent(
        &self,
        pane_id: &str,
        req: ApproveRequest,
    ) -> BoxFuture<'_, Result<ActionResponse, BackendError>>;
    fn pane_text(
        &self,
        pane_id: &str,
        lines: u32,
    ) -> BoxFuture<'_, Result<PaneTextResponse, BackendError>>;
    /// Snapshot a pane's raw VT replay bytes and current dimensions without
    /// attaching or resizing it (used for live Ghostty Fleet Wall previews).
    fn pane_replay(
        &self,
        pane_id: &str,
    ) -> BoxFuture<'_, Result<PaneReplayResponse, BackendError>> {
        let pane_id = pane_id.to_owned();
        Box::pin(async move {
            let (_, panes) = self.attach_pane(&pane_id).await?;
            let attached = panes
                .into_iter()
                .find(|p| p.pane.id == pane_id)
                .ok_or_else(|| BackendError::NotFound(format!("pane not found: {pane_id}")))?;
            Ok(PaneReplayResponse {
                pane_id: attached.pane.id,
                cols: attached.pane.cols,
                rows: attached.pane.rows,
                replay_b64: attached.replay_b64,
            })
        })
    }
    fn list_ports(&self) -> BoxFuture<'_, Result<Vec<ListeningPortView>, BackendError>>;
    fn list_hosts(&self) -> BoxFuture<'_, Result<HostsResponse, BackendError>>;
    fn subscribe(&self) -> broadcast::Receiver<BackendEvent>;
}

/// Configuration for [`WebServer`].
#[derive(Clone)]
pub struct WebServerConfig {
    /// Address to bind (`127.0.0.1:0` for ephemeral port, or tailnet IP + port).
    pub bind_addr: SocketAddr,
    /// Optional shared bearer token. When `Some`, every `/api/v1/*` endpoint
    /// (except `/api/v1/health`) and `/api/v1/ws` enforces constant-time token verification.
    pub auth_token: Option<String>,
}

impl fmt::Debug for WebServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebServerConfig")
            .field("bind_addr", &self.bind_addr)
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl Default for WebServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 4801)),
            auth_token: None,
        }
    }
}

struct ServerState {
    backend: Arc<dyn WebBackend>,
    auth_token: Option<String>,
    started_at: Instant,
}

impl ServerState {
    const fn auth_required(&self) -> bool {
        self.auth_token.is_some()
    }

    fn verify_token(&self, candidate: &str) -> bool {
        match &self.auth_token {
            None => true,
            Some(expected) => constant_time_eq(candidate.as_bytes(), expected.as_bytes()),
        }
    }
}

/// Running HTTP/1.1 + WebSocket server hosting the embedded Mux Mobile PWA and JSON API.
pub struct WebServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    state: Arc<ServerState>,
}

impl WebServer {
    /// Bind the TCP listener with the given configuration and backend.
    pub async fn bind(config: WebServerConfig, backend: Arc<dyn WebBackend>) -> io::Result<Self> {
        let listener = TcpListener::bind(config.bind_addr).await?;
        let local_addr = listener.local_addr()?;
        let state = Arc::new(ServerState {
            backend,
            auth_token: config.auth_token.filter(|t| !t.is_empty()),
            started_at: Instant::now(),
        });
        Ok(Self {
            listener,
            local_addr,
            state,
        })
    }

    /// The bound socket address (useful when binding port `0`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Serve incoming connections until `shutdown` resolves.
    pub async fn serve_until<F>(self, shutdown: F) -> io::Result<()>
    where
        F: Future<Output = ()>,
    {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                accepted = self.listener.accept() => {
                    let (stream, peer_addr) = accepted?;
                    let _ = stream.set_nodelay(true);
                    let state = Arc::clone(&self.state);
                    tokio::spawn(async move {
                        if let Err(err) = handle_connection(stream, state).await {
                            debug!(%peer_addr, error = %err, "connection closed with error");
                        }
                    });
                }
            }
        }
        Ok(())
    }

    /// Serve incoming connections indefinitely.
    pub async fn serve(self) -> io::Result<()> {
        self.serve_until(std::future::pending()).await
    }
}

/// Serve a single HTTP/1.1 or WebSocket connection over any Tokio async stream
/// (useful for Unix sockets, tunnels, or in-memory `tokio::io::duplex` tests).
pub async fn serve_stream<S>(
    stream: S,
    auth_token: Option<String>,
    backend: Arc<dyn WebBackend>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let state = Arc::new(ServerState {
        backend,
        auth_token: auth_token.filter(|t| !t.is_empty()),
        started_at: Instant::now(),
    });
    handle_connection(stream, state).await
}

async fn handle_connection<S>(mut stream: S, state: Arc<ServerState>) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut read_buf = Vec::new();

    loop {
        let req = match read_http_request(&mut stream, &mut read_buf).await {
            Ok(Some(req)) => req,
            Ok(None) => return Ok(()),
            Err(HttpError::HeadersTooLarge) => {
                let resp = HttpResponse::error_json(
                    431,
                    "Request Header Fields Too Large",
                    "headers_too_large",
                    "request headers exceed size limit",
                );
                resp.write_to(&mut stream, false, false).await?;
                return Ok(());
            }
            Err(HttpError::BodyTooLarge) => {
                let resp = HttpResponse::error_json(
                    413,
                    "Payload Too Large",
                    "body_too_large",
                    "request body exceeds size limit",
                );
                resp.write_to(&mut stream, false, false).await?;
                return Ok(());
            }
            Err(HttpError::Io(err)) => return Err(err),
            Err(err) => {
                let resp =
                    HttpResponse::error_json(400, "Bad Request", "bad_request", err.to_string());
                resp.write_to(&mut stream, false, false).await?;
                return Ok(());
            }
        };

        if req.path == "/api/v1/ws" && req.wants_websocket_upgrade() {
            return handle_websocket_upgrade(stream, read_buf, req, state).await;
        }

        let head_only = req.method == HttpMethod::Head;
        let keep_alive = req.keep_alive();
        let response = route_http_request(&req, &state).await;
        response
            .write_to(&mut stream, head_only, keep_alive)
            .await?;

        if !keep_alive {
            return Ok(());
        }
    }
}

async fn route_http_request(req: &HttpRequest, state: &ServerState) -> HttpResponse {
    if req.path == "/api/v1/health" {
        if !matches!(req.method, HttpMethod::Get | HttpMethod::Head) {
            return method_not_allowed();
        }
        return HttpResponse::ok_json(&HealthResponse {
            status: "ok".to_owned(),
            api_version: API_VERSION.to_owned(),
            uptime_secs: state.started_at.elapsed().as_secs(),
            auth_required: state.auth_required(),
        });
    }

    if req.path.starts_with("/api/") {
        if let Some(expected) = &state.auth_token
            && !req.is_authorized(expected, false)
        {
            return HttpResponse::unauthorized("valid bearer token required");
        }
        return route_api_request(req, state).await;
    }

    if !matches!(req.method, HttpMethod::Get | HttpMethod::Head) {
        return method_not_allowed();
    }

    if let Some(asset) = assets::lookup(&req.path) {
        HttpResponse::static_asset(asset.content_type, asset.cache_control, asset.bytes)
    } else {
        HttpResponse::error_json(404, "Not Found", "not_found", "resource not found")
    }
}

async fn route_api_request(req: &HttpRequest, state: &ServerState) -> HttpResponse {
    match (&req.method, req.path.as_str()) {
        (HttpMethod::Get | HttpMethod::Head, "/api/v1/info") => {
            let info = state.backend.host_info(state.auth_required()).await;
            HttpResponse::ok_json(&info)
        }
        (HttpMethod::Get | HttpMethod::Head, "/api/v1/sessions") => {
            match state.backend.list_sessions().await {
                Ok(sessions) => HttpResponse::ok_json(&SessionsResponse { sessions }),
                Err(err) => backend_error_response(&err),
            }
        }
        (HttpMethod::Post, "/api/v1/sessions") => {
            let payload: CreateSessionRequest = if req.body.is_empty() {
                CreateSessionRequest::default()
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(err) => {
                        return HttpResponse::error_json(
                            400,
                            "Bad Request",
                            "invalid_json",
                            format!("invalid request body: {err}"),
                        );
                    }
                }
            };
            match state.backend.create_session(payload).await {
                Ok(session) => HttpResponse::created_json(&session),
                Err(err) => backend_error_response(&err),
            }
        }
        (HttpMethod::Get | HttpMethod::Head, "/api/v1/fleet") => {
            match state.backend.list_fleet().await {
                Ok(fleet) => HttpResponse::ok_json(&fleet),
                Err(err) => backend_error_response(&err),
            }
        }
        (HttpMethod::Get | HttpMethod::Head, "/api/v1/ports") => {
            match state.backend.list_ports().await {
                Ok(ports) => HttpResponse::ok_json(&PortsResponse { ports }),
                Err(err) => backend_error_response(&err),
            }
        }
        (HttpMethod::Get | HttpMethod::Head, "/api/v1/hosts") => {
            match state.backend.list_hosts().await {
                Ok(hosts) => HttpResponse::ok_json(&hosts),
                Err(err) => backend_error_response(&err),
            }
        }
        (HttpMethod::Get, "/api/v1/ws") => HttpResponse::error_json(
            426,
            "Upgrade Required",
            "upgrade_required",
            "WebSocket upgrade required",
        )
        .with_header("Upgrade", "websocket"),
        _ => route_dynamic_api_request(req, state).await,
    }
}

async fn route_dynamic_api_request(req: &HttpRequest, state: &ServerState) -> HttpResponse {
    let segments: Vec<&str> = req.path.trim_start_matches('/').split('/').collect();
    match (req.method.clone(), segments.as_slice()) {
        (HttpMethod::Post, ["api", "v1", "fleet", pane_id, "prompt"]) if !pane_id.is_empty() => {
            let payload: PromptRequest = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(err) => {
                    return HttpResponse::error_json(
                        400,
                        "Bad Request",
                        "invalid_json",
                        format!("invalid prompt payload: {err}"),
                    );
                }
            };
            match state.backend.prompt_agent(pane_id, payload).await {
                Ok(resp) => HttpResponse::ok_json(&resp),
                Err(err) => backend_error_response(&err),
            }
        }
        (HttpMethod::Post, ["api", "v1", "fleet", pane_id, "approve"]) if !pane_id.is_empty() => {
            let payload: ApproveRequest = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(err) => {
                    return HttpResponse::error_json(
                        400,
                        "Bad Request",
                        "invalid_json",
                        format!("invalid approve payload: {err}"),
                    );
                }
            };
            match state.backend.approve_agent(pane_id, payload).await {
                Ok(resp) => HttpResponse::ok_json(&resp),
                Err(err) => backend_error_response(&err),
            }
        }
        (HttpMethod::Get | HttpMethod::Head, ["api", "v1", "panes", pane_id, "text"])
            if !pane_id.is_empty() =>
        {
            let lines = req
                .query_param("lines")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(200)
                .clamp(1, 2000);
            match state.backend.pane_text(pane_id, lines).await {
                Ok(resp) => HttpResponse::ok_json(&resp),
                Err(err) => backend_error_response(&err),
            }
        }
        (HttpMethod::Get | HttpMethod::Head, ["api", "v1", "panes", pane_id, "replay"])
            if !pane_id.is_empty() =>
        {
            match state.backend.pane_replay(pane_id).await {
                Ok(resp) => HttpResponse::ok_json(&resp),
                Err(err) => backend_error_response(&err),
            }
        }
        _ => HttpResponse::error_json(404, "Not Found", "not_found", "API route not found"),
    }
}

async fn handle_websocket_upgrade<S>(
    mut stream: S,
    read_buf: Vec<u8>,
    req: HttpRequest,
    state: Arc<ServerState>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    // If auth is enabled and the caller passed a token on upgrade, validate it immediately.
    let mut authenticated = !state.auth_required();
    if let Some(expected) = &state.auth_token
        && let Some(provided) = req.extract_auth_token(true)
    {
        if constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
            authenticated = true;
        } else {
            let resp = HttpResponse::unauthorized("invalid authentication token");
            resp.write_to(&mut stream, false, false).await?;
            return Ok(());
        }
    }

    let accept_key = match validate_upgrade_request(&req) {
        Ok(key) => key,
        Err(err) => {
            let resp = HttpResponse::error_json(
                400,
                "Bad Request",
                "invalid_websocket_upgrade",
                err.to_string(),
            );
            resp.write_to(&mut stream, false, false).await?;
            return Ok(());
        }
    };

    HttpResponse::switching_protocols(&accept_key)
        .write_to(&mut stream, false, false)
        .await?;

    let mut ws = WsStream::new(stream, read_buf, WsRole::Server);
    if let Err(err) = run_websocket_session(&mut ws, &state, authenticated).await {
        match err {
            WsError::UnmaskedClientFrame | WsError::Protocol(_) | WsError::InvalidUtf8 => {
                let _ = ws.send_close(1002, "protocol error").await;
            }
            WsError::MessageTooLarge(_) => {
                let _ = ws.send_close(1009, "message too large").await;
            }
            WsError::Io(_)
            | WsError::UnexpectedEof
            | WsError::InvalidUpgrade(_)
            | WsError::MaskedServerFrame => {}
        }
        warn!(error = %err, "WebSocket session terminated");
    }
    Ok(())
}

struct WsSessionState {
    authenticated: bool,
    subscribed_fleet: bool,
    attached_panes: HashSet<String>,
    resized_panes: HashSet<String>,
}

async fn run_websocket_session<S>(
    ws: &mut WsStream<S>,
    state: &ServerState,
    authenticated: bool,
) -> Result<(), WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let host = if authenticated {
        Some(state.backend.host_info(state.auth_required()).await)
    } else {
        None
    };
    ws.send_json(&WsServerMessage::Hello {
        api_version: API_VERSION.to_owned(),
        host,
        authenticated,
    })
    .await?;

    let mut events = state.backend.subscribe();
    let mut session = WsSessionState {
        authenticated,
        subscribed_fleet: false,
        attached_panes: HashSet::new(),
        resized_panes: HashSet::new(),
    };

    if session.authenticated
        && let Ok(sessions) = state.backend.list_sessions().await
    {
        ws.send_json(&WsServerMessage::Sessions { sessions })
            .await?;
    }

    let loop_result: Result<(), WsError> = loop {
        tokio::select! {
            incoming = ws.read_message() => {
                match incoming {
                    Ok(Some(msg)) => {
                        match handle_ws_frame(ws, state, msg, &mut session).await {
                            Ok(true) => break Ok(()),
                            Ok(false) => {}
                            Err(err) => break Err(err),
                        }
                    }
                    Ok(None) => break Ok(()),
                    Err(err) => break Err(err),
                }
            }
            ev = events.recv() => {
                match handle_backend_event(ws, state, ev, &session).await {
                    Ok(true) => break Ok(()),
                    Ok(false) => {}
                    Err(err) => break Err(err),
                }
            }
        }
    };

    for pane_id in session.resized_panes.drain() {
        let _ = state.backend.detach_pane(&pane_id).await;
    }
    loop_result
}

async fn handle_ws_frame<S>(
    ws: &mut WsStream<S>,
    state: &ServerState,
    msg: WsMessage,
    session: &mut WsSessionState,
) -> Result<bool, WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match msg {
        WsMessage::Ping(payload) => {
            ws.send_pong(&payload).await?;
            Ok(false)
        }
        WsMessage::Pong(_) => Ok(false),
        WsMessage::Close(info) => {
            let code = info.map_or(1000, |(c, _)| c);
            let _ = ws.send_close(code, "closing").await;
            Ok(true)
        }
        WsMessage::Binary(_) => {
            ws.send_json(&WsServerMessage::Error {
                code: "unsupported_frame".to_owned(),
                message: "binary WebSocket frames are not supported; send JSON text".to_owned(),
            })
            .await?;
            Ok(false)
        }
        WsMessage::Text(text) => match serde_json::from_str::<WsClientMessage>(&text) {
            Ok(client_msg) => handle_ws_client_message(ws, state, client_msg, session).await,
            Err(err) => {
                ws.send_json(&WsServerMessage::Error {
                    code: "invalid_message".to_owned(),
                    message: format!("invalid JSON message: {err}"),
                })
                .await?;
                Ok(false)
            }
        },
    }
}

async fn handle_backend_event<S>(
    ws: &mut WsStream<S>,
    state: &ServerState,
    ev: Result<BackendEvent, broadcast::error::RecvError>,
    session: &WsSessionState,
) -> Result<bool, WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if !session.authenticated {
        return Ok(matches!(ev, Err(broadcast::error::RecvError::Closed)));
    }
    match ev {
        Ok(BackendEvent::PaneOutput { pane_id, seq, data }) => {
            if session.attached_panes.contains(&pane_id) {
                ws.send_json(&WsServerMessage::PaneOutput {
                    pane_id,
                    seq,
                    data_b64: base64_encode(&data),
                })
                .await?;
            }
        }
        Ok(BackendEvent::PaneExited { pane_id, exit_code }) => {
            if session.attached_panes.contains(&pane_id) {
                ws.send_json(&WsServerMessage::PaneExited { pane_id, exit_code })
                    .await?;
            }
        }
        Ok(BackendEvent::FleetEvent(event)) => {
            if session.subscribed_fleet {
                ws.send_json(&WsServerMessage::FleetEvent { event }).await?;
            }
        }
        Ok(BackendEvent::SessionsChanged(sessions)) => {
            ws.send_json(&WsServerMessage::Sessions { sessions })
                .await?;
        }
        Ok(BackendEvent::ListeningPortsChanged(ports)) => {
            ws.send_json(&WsServerMessage::ListeningPorts { ports })
                .await?;
        }
        Err(broadcast::error::RecvError::Lagged(_)) => {
            if session.subscribed_fleet
                && let Ok(fleet) = state.backend.list_fleet().await
            {
                ws.send_json(&WsServerMessage::FleetSnapshot {
                    agents: fleet.agents,
                    waiting_count: fleet.waiting_count,
                })
                .await?;
            }
        }
        Err(broadcast::error::RecvError::Closed) => return Ok(true),
    }
    Ok(false)
}

async fn handle_ws_client_message<S>(
    ws: &mut WsStream<S>,
    state: &ServerState,
    msg: WsClientMessage,
    session: &mut WsSessionState,
) -> Result<bool, WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match msg {
        WsClientMessage::Ping { ts } => {
            ws.send_json(&WsServerMessage::Pong { ts }).await?;
            Ok(false)
        }
        WsClientMessage::Auth { token } => handle_ws_auth(ws, state, &token, session).await,
        _ if !session.authenticated => {
            ws.send_json(&WsServerMessage::Error {
                code: "unauthorized".to_owned(),
                message: "authenticate with an Auth message first".to_owned(),
            })
            .await?;
            Ok(false)
        }
        other => {
            handle_ws_authenticated_command(ws, state, other, session).await?;
            Ok(false)
        }
    }
}

async fn handle_ws_auth<S>(
    ws: &mut WsStream<S>,
    state: &ServerState,
    token: &str,
    session: &mut WsSessionState,
) -> Result<bool, WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if state.verify_token(token) {
        session.authenticated = true;
        let host = state.backend.host_info(state.auth_required()).await;
        ws.send_json(&WsServerMessage::Hello {
            api_version: API_VERSION.to_owned(),
            host: Some(host),
            authenticated: true,
        })
        .await?;
        if let Ok(sessions) = state.backend.list_sessions().await {
            ws.send_json(&WsServerMessage::Sessions { sessions })
                .await?;
        }
        return Ok(false);
    }
    ws.send_json(&WsServerMessage::Error {
        code: "unauthorized".to_owned(),
        message: "invalid authentication token".to_owned(),
    })
    .await?;
    ws.send_close(1008, "unauthorized").await?;
    Ok(true)
}

async fn handle_ws_authenticated_command<S>(
    ws: &mut WsStream<S>,
    state: &ServerState,
    msg: WsClientMessage,
    session: &mut WsSessionState,
) -> Result<(), WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match msg {
        WsClientMessage::AttachSession { session_id } => {
            let res = state.backend.attach_session(&session_id).await;
            send_attached_result(ws, state, res, session).await
        }
        WsClientMessage::AttachPane { pane_id } => {
            let res = state.backend.attach_pane(&pane_id).await;
            send_attached_result(ws, state, res, session).await
        }
        WsClientMessage::DetachPane { pane_id } => {
            let to_detach: Vec<String> = if let Some(id) = pane_id {
                session.attached_panes.remove(&id);
                if session.resized_panes.remove(&id) {
                    vec![id]
                } else {
                    Vec::new()
                }
            } else {
                session.attached_panes.clear();
                session.resized_panes.drain().collect()
            };
            for id in to_detach {
                let _ = state.backend.detach_pane(&id).await;
            }
            Ok(())
        }
        WsClientMessage::Input { pane_id, data_b64 } => {
            handle_ws_input(ws, state, &pane_id, &data_b64).await
        }
        WsClientMessage::Resize {
            pane_id,
            cols,
            rows,
        } => {
            match state.backend.resize_pane(&pane_id, cols, rows).await {
                Ok(()) => {
                    session.resized_panes.insert(pane_id);
                }
                Err(err) => {
                    send_ws_backend_error(ws, &err).await?;
                }
            }
            Ok(())
        }
        WsClientMessage::SubscribeFleet => handle_ws_subscribe_fleet(ws, state, session).await,
        WsClientMessage::WorkspaceAction { session_id, action } => {
            match state.backend.workspace_action(&session_id, action).await {
                Ok(_) => {
                    if let Ok(sessions) = state.backend.list_sessions().await {
                        ws.send_json(&WsServerMessage::Sessions { sessions })
                            .await?;
                    }
                    Ok(())
                }
                Err(err) => send_ws_backend_error(ws, &err).await,
            }
        }
        WsClientMessage::Auth { .. } | WsClientMessage::Ping { .. } => Ok(()),
    }
}

async fn send_attached_result<S>(
    ws: &mut WsStream<S>,
    state: &ServerState,
    res: Result<(SessionSummary, Vec<AttachedPane>), BackendError>,
    session: &mut WsSessionState,
) -> Result<(), WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match res {
        Ok((sess, panes)) => {
            let next_ids: HashSet<String> = panes.iter().map(|p| p.pane.id.clone()).collect();
            let detached: Vec<String> = session
                .resized_panes
                .iter()
                .filter(|id| !next_ids.contains(*id))
                .cloned()
                .collect();
            for id in detached {
                session.resized_panes.remove(&id);
                let _ = state.backend.detach_pane(&id).await;
            }
            session.attached_panes = next_ids;
            ws.send_json(&WsServerMessage::Attached {
                session: sess,
                panes,
            })
            .await
        }
        Err(err) => send_ws_backend_error(ws, &err).await,
    }
}

async fn handle_ws_input<S>(
    ws: &mut WsStream<S>,
    state: &ServerState,
    pane_id: &str,
    data_b64: &str,
) -> Result<(), WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match base64_decode(data_b64) {
        Ok(bytes) => {
            if let Err(err) = state.backend.write_input(pane_id, &bytes).await {
                send_ws_backend_error(ws, &err).await?;
            }
            Ok(())
        }
        Err(err) => {
            ws.send_json(&WsServerMessage::Error {
                code: "invalid_base64".to_owned(),
                message: err.to_string(),
            })
            .await
        }
    }
}

async fn handle_ws_subscribe_fleet<S>(
    ws: &mut WsStream<S>,
    state: &ServerState,
    session: &mut WsSessionState,
) -> Result<(), WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    session.subscribed_fleet = true;
    match state.backend.list_fleet().await {
        Ok(fleet) => {
            ws.send_json(&WsServerMessage::FleetSnapshot {
                agents: fleet.agents,
                waiting_count: fleet.waiting_count,
            })
            .await?;
        }
        Err(err) => {
            send_ws_backend_error(ws, &err).await?;
            return Ok(());
        }
    }
    if let Ok(ports) = state.backend.list_ports().await {
        ws.send_json(&WsServerMessage::ListeningPorts { ports })
            .await?;
    }
    Ok(())
}

async fn send_ws_backend_error<S>(ws: &mut WsStream<S>, err: &BackendError) -> Result<(), WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let code = match err {
        BackendError::NotFound(_) => "not_found",
        BackendError::BadRequest(_) => "bad_request",
        BackendError::Internal(_) => "internal_error",
    };
    ws.send_json(&WsServerMessage::Error {
        code: code.to_owned(),
        message: err.to_string(),
    })
    .await
}

fn backend_error_response(err: &BackendError) -> HttpResponse {
    match err {
        BackendError::NotFound(msg) => {
            HttpResponse::error_json(404, "Not Found", "not_found", msg.clone())
        }
        BackendError::BadRequest(msg) => {
            HttpResponse::error_json(400, "Bad Request", "bad_request", msg.clone())
        }
        BackendError::Internal(msg) => {
            HttpResponse::error_json(500, "Internal Server Error", "internal_error", msg.clone())
        }
    }
}

fn method_not_allowed() -> HttpResponse {
    HttpResponse::error_json(
        405,
        "Method Not Allowed",
        "method_not_allowed",
        "HTTP method not allowed for this route",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_server_config_debug_redacts_auth_token() {
        let cfg = WebServerConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 4801)),
            auth_token: Some("secret-bearer-token".to_owned()),
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("secret-bearer-token"));
        assert!(rendered.contains("[REDACTED]"));

        let open_cfg = WebServerConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 4801)),
            auth_token: None,
        };
        assert!(format!("{open_cfg:?}").contains("None"));
    }

    #[tokio::test]
    async fn pane_replay_returns_dimensions_and_base64_vt_bytes() {
        let backend = crate::mock::MockBackend::new();
        let replay = backend.pane_replay("pane-1").await.expect("pane replay");
        assert_eq!(replay.pane_id, "pane-1");
        assert!(replay.cols >= 20);
        assert!(replay.rows >= 6);
        let decoded = base64_decode(&replay.replay_b64).expect("valid base64");
        assert!(!decoded.is_empty());

        let missing = backend.pane_replay("pane-does-not-exist").await;
        assert!(matches!(missing, Err(BackendError::NotFound(_))));
    }
}
