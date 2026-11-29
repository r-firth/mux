//! Live TCP integration tests for `mux-web` HTTP/1.1 API, static PWA assets,
//! bearer/cookie auth, RFC 6455 WebSocket streaming, and JavaScript syntax verification.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use mux_web::api::{
    ActionResponse, FleetResponse, HealthResponse, HostInfoResponse, HostsResponse,
    PaneTextResponse, PortsResponse, SessionSummary, SessionsResponse, WorkspaceActionKind,
    WsClientMessage, WsServerMessage,
};
use mux_web::assets::ALL_PATHS;
use mux_web::crypto::{base64_decode, base64_encode};
use mux_web::ws::{WsMessage, WsRole, WsStream, compute_accept_key};
use mux_web::{WebServer, WebServerConfig, mock::MockBackend};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

const TEST_TOKEN: &str = "mux-test-secret-token-2026";

struct RawHttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RawHttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

async fn send_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> RawHttpResponse {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (k, v) in extra_headers {
        let _ = write!(req, "{k}: {v}\r\n");
    }
    if !body.is_empty() {
        let _ = write!(req, "Content-Length: {}\r\n", body.len());
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write head");
    if !body.is_empty() {
        stream.write_all(body).await.expect("write body");
    }
    stream.flush().await.expect("flush");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read response");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http header separator");
    let head_str = std::str::from_utf8(&raw[..split]).expect("utf8 headers");
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_ascii_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("u16 status");
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    let body = raw[split + 4..].to_vec();
    RawHttpResponse {
        status,
        headers,
        body,
    }
}

async fn connect_ws(
    addr: SocketAddr,
    path: &str,
    extra_headers: &[(&str, &str)],
) -> Result<WsStream<TcpStream>, (u16, String)> {
    let mut stream = TcpStream::connect(addr).await.expect("connect ws");
    let key = "dGhlIHNhbXBsZSBub25jZQ==";
    let mut req = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n"
    );
    for (k, v) in extra_headers {
        let _ = write!(req, "{k}: {v}\r\n");
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .expect("write ws req");
    stream.flush().await.expect("flush ws req");

    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    let split = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).await.expect("read ws handshake");
        assert!(n > 0, "unexpected EOF in ws handshake");
        buf.extend_from_slice(&tmp[..n]);
    };

    let head = std::str::from_utf8(&buf[..split])
        .expect("utf8 head")
        .to_owned();
    let leftover = buf[split + 4..].to_vec();
    let status: u16 = head
        .lines()
        .next()
        .expect("status line")
        .split_ascii_whitespace()
        .nth(1)
        .expect("status")
        .parse()
        .expect("u16");

    if status != 101 {
        return Err((status, head));
    }

    let expected_accept = compute_accept_key(key);
    assert!(
        head.contains(&format!("Sec-WebSocket-Accept: {expected_accept}")),
        "missing or wrong Sec-WebSocket-Accept in: {head}"
    );
    Ok(WsStream::new(stream, leftover, WsRole::Client))
}

async fn spawn_test_server(auth_token: Option<&str>) -> (SocketAddr, oneshot::Sender<()>) {
    let config = WebServerConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        auth_token: auth_token.map(ToOwned::to_owned),
    };
    let backend = Arc::new(MockBackend::new());
    let server = WebServer::bind(config, backend).await.expect("bind");
    let addr = server.local_addr();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let _ = server
            .serve_until(async {
                let _ = rx.await;
            })
            .await;
    });
    (addr, tx)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn serves_pwa_assets_and_enforces_http_api_and_auth() {
    let (addr, shutdown) = spawn_test_server(Some(TEST_TOKEN)).await;

    // 1. All static PWA assets serve without auth + security headers
    for path in ALL_PATHS {
        let resp = send_http(addr, "GET", path, &[], b"").await;
        assert_eq!(resp.status, 200, "asset {path} should return 200");
        assert!(!resp.body.is_empty(), "asset {path} body empty");
        assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));
    }

    // Traversal attempts must return 404
    for bad in ["/../Cargo.toml", "/%2e%2e/Cargo.toml", "/../../etc/passwd"] {
        let resp = send_http(addr, "GET", bad, &[], b"").await;
        assert_eq!(resp.status, 404, "traversal {bad} must 404");
    }

    // 2. Health is public and reports auth_required: true
    let health_resp = send_http(addr, "GET", "/api/v1/health", &[], b"").await;
    assert_eq!(health_resp.status, 200);
    let health: HealthResponse = serde_json::from_slice(&health_resp.body).expect("health json");
    assert_eq!(health.status, "ok");
    assert_eq!(health.api_version, "v1");
    assert!(health.auth_required);

    // 3. Protected routes reject missing or wrong auth
    for route in [
        "/api/v1/info",
        "/api/v1/sessions",
        "/api/v1/fleet",
        "/api/v1/ports",
        "/api/v1/hosts",
        "/api/v1/panes/pane-1/text",
    ] {
        let unauth = send_http(addr, "GET", route, &[], b"").await;
        assert_eq!(unauth.status, 401, "{route} must reject unauthenticated");
        let wrong = send_http(
            addr,
            "GET",
            route,
            &[("Authorization", "Bearer wrong-token")],
            b"",
        )
        .await;
        assert_eq!(wrong.status, 401, "{route} must reject wrong token");
    }

    let auth_header = format!("Bearer {TEST_TOKEN}");
    let auth = [("Authorization", auth_header.as_str())];

    // 4. Valid bearer + cookie auth exercise all v1 HTTP endpoints
    let info_resp = send_http(
        addr,
        "GET",
        "/api/v1/info",
        &[("Cookie", &format!("mux_token={TEST_TOKEN}"))],
        b"",
    )
    .await;
    assert_eq!(info_resp.status, 200);
    let info: HostInfoResponse = serde_json::from_slice(&info_resp.body).expect("info");
    assert_eq!(info.api_version, "v1");
    assert!(info.auth_required);

    let sessions_resp = send_http(addr, "GET", "/api/v1/sessions", &auth, b"").await;
    assert_eq!(sessions_resp.status, 200);
    let initial_sessions: SessionsResponse =
        serde_json::from_slice(&sessions_resp.body).expect("sessions");
    assert!(!initial_sessions.sessions.is_empty());

    let create_resp = send_http(
        addr,
        "POST",
        "/api/v1/sessions",
        &auth,
        br#"{"name":"mobile-qa","cwd":"~/src/mux"}"#,
    )
    .await;
    assert_eq!(create_resp.status, 201);
    let created: SessionSummary = serde_json::from_slice(&create_resp.body).expect("created");
    assert_eq!(created.name, "mobile-qa");

    let fleet_resp = send_http(addr, "GET", "/api/v1/fleet", &auth, b"").await;
    assert_eq!(fleet_resp.status, 200);
    let fleet: FleetResponse = serde_json::from_slice(&fleet_resp.body).expect("fleet");
    assert!(fleet.waiting_count >= 1);
    assert!(fleet.agents[0].state.wants_user());

    let approve_resp = send_http(
        addr,
        "POST",
        "/api/v1/fleet/pane-1/approve",
        &auth,
        br#"{"approved":true}"#,
    )
    .await;
    assert_eq!(approve_resp.status, 200);
    let approve_ack: ActionResponse = serde_json::from_slice(&approve_resp.body).expect("approve");
    assert!(approve_ack.ok);

    let prompt_resp = send_http(
        addr,
        "POST",
        "/api/v1/fleet/pane-2/prompt",
        &auth,
        br#"{"text":"summarize test coverage"}"#,
    )
    .await;
    assert_eq!(prompt_resp.status, 200);
    let prompt_ack: ActionResponse = serde_json::from_slice(&prompt_resp.body).expect("prompt");
    assert!(prompt_ack.ok);

    let text_resp = send_http(
        addr,
        "GET",
        "/api/v1/panes/pane-1/text?lines=20",
        &auth,
        b"",
    )
    .await;
    assert_eq!(text_resp.status, 200);
    let pane_text: PaneTextResponse = serde_json::from_slice(&text_resp.body).expect("pane text");
    assert!(pane_text.text.contains("Approved"));

    let ports_resp = send_http(addr, "GET", "/api/v1/ports", &auth, b"").await;
    assert_eq!(ports_resp.status, 200);
    let ports: PortsResponse = serde_json::from_slice(&ports_resp.body).expect("ports");
    assert!(!ports.ports.is_empty());

    let hosts_resp = send_http(addr, "GET", "/api/v1/hosts", &auth, b"").await;
    assert_eq!(hosts_resp.status, 200);
    let hosts: HostsResponse = serde_json::from_slice(&hosts_resp.body).expect("hosts");
    assert!(hosts.hosts.iter().any(|h| h.is_self));

    let _ = shutdown.send(());
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn websocket_auth_rejection_and_live_terminal_round_trip() {
    let (addr, shutdown) = spawn_test_server(Some(TEST_TOKEN)).await;

    // 1. Wrong token on HTTP upgrade is immediately rejected with 401
    let bad_upgrade = connect_ws(addr, "/api/v1/ws?token=wrong", &[]).await;
    assert!(matches!(bad_upgrade, Err((401, _))));

    // 2. Unauthenticated upgrade requires Auth message and closes on bad token
    {
        let mut ws = connect_ws(addr, "/api/v1/ws", &[]).await.expect("upgrade");
        let Some(WsMessage::Text(hello_raw)) = ws.read_message().await.expect("hello") else {
            panic!("expected hello text");
        };
        let hello: WsServerMessage = serde_json::from_str(&hello_raw).expect("parse hello");
        assert!(matches!(
            hello,
            WsServerMessage::Hello {
                host: None,
                authenticated: false,
                ..
            }
        ));

        ws.send_json(&WsClientMessage::SubscribeFleet)
            .await
            .expect("send unauth");
        let Some(WsMessage::Text(err_raw)) = ws.read_message().await.expect("err") else {
            panic!("expected error text");
        };
        let err: WsServerMessage = serde_json::from_str(&err_raw).expect("parse err");
        assert!(matches!(err, WsServerMessage::Error { code, .. } if code == "unauthorized"));

        ws.send_json(&WsClientMessage::Auth {
            token: "wrong-again".to_owned(),
        })
        .await
        .expect("send bad auth");
        let Some(WsMessage::Text(rejected_raw)) = ws.read_message().await.expect("rejected") else {
            panic!("expected rejected error");
        };
        let rejected: WsServerMessage = serde_json::from_str(&rejected_raw).expect("parse err");
        assert!(matches!(rejected, WsServerMessage::Error { code, .. } if code == "unauthorized"));
        let close = ws.read_message().await.expect("close");
        assert!(matches!(close, Some(WsMessage::Close(Some((1008, _))))));
    }

    // 3. Full authenticated WS flow: Auth -> SubscribeFleet -> AttachPane -> Input -> PaneOutput -> Ping -> WorkspaceAction
    let mut ws = connect_ws(addr, "/api/v1/ws", &[]).await.expect("upgrade");
    let _ = ws.read_message().await.expect("initial hello");

    ws.send_json(&WsClientMessage::Auth {
        token: TEST_TOKEN.to_owned(),
    })
    .await
    .expect("auth");

    // Expect authenticated Hello + Sessions
    let Some(WsMessage::Text(raw_h)) = ws.read_message().await.expect("auth hello") else {
        panic!("expected hello");
    };
    let h: WsServerMessage = serde_json::from_str(&raw_h).expect("parse hello");
    assert!(matches!(
        h,
        WsServerMessage::Hello {
            host: Some(_),
            authenticated: true,
            ..
        }
    ));

    let Some(WsMessage::Text(raw_s)) = ws.read_message().await.expect("sessions") else {
        panic!("expected sessions");
    };
    let s: WsServerMessage = serde_json::from_str(&raw_s).expect("parse sessions");
    assert!(matches!(s, WsServerMessage::Sessions { .. }));

    // Subscribe to fleet
    ws.send_json(&WsClientMessage::SubscribeFleet)
        .await
        .expect("sub fleet");
    let Some(WsMessage::Text(raw_f)) = ws.read_message().await.expect("fleet") else {
        panic!("expected fleet");
    };
    assert!(matches!(
        serde_json::from_str::<WsServerMessage>(&raw_f).expect("fleet"),
        WsServerMessage::FleetSnapshot { .. }
    ));
    let Some(WsMessage::Text(raw_p)) = ws.read_message().await.expect("ports") else {
        panic!("expected ports");
    };
    assert!(matches!(
        serde_json::from_str::<WsServerMessage>(&raw_p).expect("ports"),
        WsServerMessage::ListeningPorts { .. }
    ));

    // Attach to pane-3 and run "ls\r"
    ws.send_json(&WsClientMessage::AttachPane {
        pane_id: "pane-3".to_owned(),
    })
    .await
    .expect("attach");
    let Some(WsMessage::Text(raw_a)) = ws.read_message().await.expect("attached") else {
        panic!("expected attached");
    };
    let attached: WsServerMessage = serde_json::from_str(&raw_a).expect("parse attached");
    assert!(matches!(attached, WsServerMessage::Attached { ref panes, .. } if panes.len() == 1));

    ws.send_json(&WsClientMessage::Resize {
        pane_id: "pane-3".to_owned(),
        cols: 60,
        rows: 20,
    })
    .await
    .expect("resize");

    ws.send_json(&WsClientMessage::Input {
        pane_id: "pane-3".to_owned(),
        data_b64: base64_encode(b"ls\r"),
    })
    .await
    .expect("input");

    let Some(WsMessage::Text(raw_o)) = ws.read_message().await.expect("pane output") else {
        panic!("expected pane output");
    };
    let out_msg: WsServerMessage = serde_json::from_str(&raw_o).expect("parse output");
    let WsServerMessage::PaneOutput {
        pane_id, data_b64, ..
    } = out_msg
    else {
        panic!("expected PaneOutput, got {out_msg:?}");
    };
    assert_eq!(pane_id, "pane-3");
    let decoded_out = String::from_utf8(base64_decode(&data_b64).expect("b64")).expect("utf8");
    assert!(
        decoded_out.contains("crates/mux-web"),
        "expected mock ls output, got: {decoded_out:?}"
    );

    // RFC 6455 Ping/Pong control frame + JSON Ping/Pong
    ws.send_ping(b"ping-payload").await.expect("ws ping");
    assert_eq!(
        ws.read_message().await.expect("ws pong"),
        Some(WsMessage::Pong(b"ping-payload".to_vec()))
    );

    ws.send_json(&WsClientMessage::Ping { ts: Some(12345) })
        .await
        .expect("json ping");
    let Some(WsMessage::Text(raw_pong)) = ws.read_message().await.expect("json pong") else {
        panic!("expected json pong");
    };
    assert_eq!(
        serde_json::from_str::<WsServerMessage>(&raw_pong).expect("pong"),
        WsServerMessage::Pong { ts: Some(12345) }
    );

    // WorkspaceAction split
    ws.send_json(&WsClientMessage::WorkspaceAction {
        session_id: "sess-1".to_owned(),
        action: WorkspaceActionKind::SplitRight {
            pane_id: "pane-3".to_owned(),
        },
    })
    .await
    .expect("split");
    let Some(WsMessage::Text(raw_s2)) = ws.read_message().await.expect("sessions after split")
    else {
        panic!("expected sessions");
    };
    assert!(matches!(
        serde_json::from_str::<WsServerMessage>(&raw_s2).expect("sessions"),
        WsServerMessage::Sessions { .. }
    ));

    ws.send_close(1000, "done").await.expect("close");
    let _ = shutdown.send(());
}

#[test]
fn pwa_javascript_passes_node_syntax_check() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let Ok(node_check) = Command::new("node").arg("--version").output() else {
        return; // node not installed in environment
    };
    if !node_check.status.success() {
        return;
    }
    for file in ["assets/terminal.js", "assets/app.js", "assets/sw.js"] {
        let path = manifest_dir.join(file);
        let out = Command::new("node")
            .arg("--check")
            .arg(&path)
            .output()
            .expect("run node --check");
        assert!(
            out.status.success(),
            "node --check failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
