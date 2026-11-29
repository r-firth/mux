use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mux_client::{Client, ClientError, TransportTarget};
use mux_daemon::{DaemonState, DaemonWebBackend, ServerMetadata};
use mux_fleet::{AgentKind, AgentReport, Need, ReportEvent};
use mux_protocol::{
    AttachMode, ClientHello, ClientMessage, CreateSession, ErrorCode, Request, ServerCapability,
    ServerEvent, ServerMessage, SessionSelector, SpawnCommand, read_frame, write_frame,
};
use mux_terminal::TerminalSize;
use mux_web::api::{
    ActionResponse, ApproveRequest, CreateSessionRequest, FleetResponse, HealthResponse,
    HostInfoResponse, HostsResponse, PaneTextResponse, PromptRequest, SessionsResponse,
    WsClientMessage, WsServerMessage,
};
use mux_web::crypto::{base64_decode, base64_encode};
use mux_web::ws::{WsMessage, WsRole, WsStream};
use mux_web::{WebServer, WebServerConfig};
use mux_workspace::PaneId;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn spawn_networked_muxd(state_dir: &Path, auth_token: Option<&str>) -> ChildGuard {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_muxd"));
    cmd.arg("--state-dir")
        .arg(state_dir)
        .arg("--listen")
        .arg("127.0.0.1:0")
        .arg("--web-listen")
        .arg("127.0.0.1:0")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(token) = auth_token {
        cmd.arg("--auth-token").arg(token);
    }
    ChildGuard(cmd.spawn().expect("spawn muxd"))
}

async fn wait_for_metadata(state_dir: &Path) -> ServerMetadata {
    let meta_path = state_dir.join("server.json");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(meta) = serde_json::from_str::<ServerMetadata>(&raw)
            && meta.tcp_listen.is_some()
            && meta.web_listen.is_some()
        {
            return meta;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for server.json at {}",
            meta_path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn connect_unix_with_retry(socket_path: &Path) -> Client {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match Client::connect(socket_path, "test-unix").await {
            Ok(client) => return client,
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(err) => panic!("unix daemon did not become ready: {err}"),
        }
    }
}

async fn spawn_echo_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
    let port = listener.local_addr().expect("local addr").port();
    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0_u8; 4096];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    (port, handle)
}

async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect web");
    let body_bytes = body.unwrap_or("").as_bytes();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(tok) = token {
        let _ = write!(req, "Authorization: Bearer {tok}\r\n");
    }
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        let _ = write!(req, "Content-Length: {}\r\n", body_bytes.len());
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write head");
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).await.expect("write body");
    }
    stream.flush().await.expect("flush");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read response");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, resp_body) = text.split_once("\r\n\r\n").expect("http separator");
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("http status code");
    (status, resp_body.to_owned())
}

async fn connect_ws(addr: SocketAddr, token: Option<&str>) -> WsStream<TcpStream> {
    let mut stream = TcpStream::connect(addr).await.expect("connect ws");
    let mut req = format!(
        "GET /api/v1/ws HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n"
    );
    if let Some(tok) = token {
        let _ = write!(req, "Authorization: Bearer {tok}\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("ws upgrade");
    stream.flush().await.expect("flush upgrade");

    let mut buf = Vec::new();
    let mut tmp = [0_u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.expect("read upgrade");
        assert!(n > 0, "eof during ws upgrade");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]);
    assert!(
        head.starts_with("HTTP/1.1 101"),
        "expected 101 Switching Protocols, got: {head}"
    );
    let leftover = buf.split_off(header_end);
    WsStream::new(stream, leftover, WsRole::Client)
}

async fn next_ws_json(ws: &mut WsStream<TcpStream>) -> WsServerMessage {
    let deadline = Duration::from_secs(5);
    tokio::time::timeout(deadline, async {
        loop {
            match ws.read_message().await.expect("ws read") {
                Some(WsMessage::Text(text)) => {
                    return serde_json::from_str::<WsServerMessage>(&text).expect("parse ws json");
                }
                Some(WsMessage::Ping(p)) => {
                    ws.send_pong(&p).await.expect("pong");
                }
                Some(_) => {}
                None => panic!("websocket closed unexpectedly"),
            }
        }
    })
    .await
    .expect("timed out waiting for ws message")
}

#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcp_auth_host_info_and_vt_replay_work_end_to_end() {
    let state_dir = TempDir::new().expect("state dir");
    let _daemon = spawn_networked_muxd(state_dir.path(), None);
    let meta = wait_for_metadata(state_dir.path()).await;
    let tcp_addr = meta.tcp_listen.expect("tcp listen");

    // Verify metadata file has no raw token and private 0600 permissions.
    let meta_raw =
        std::fs::read_to_string(state_dir.path().join("server.json")).expect("read server.json");
    assert!(!meta_raw.contains("token"));
    let persisted_token = std::fs::read_to_string(state_dir.path().join("server-token"))
        .expect("read server-token")
        .trim()
        .to_owned();
    assert_eq!(persisted_token.len(), 64);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for file in ["daemon.sock", "host-id", "server-token", "server.json"] {
            let mode = std::fs::metadata(state_dir.path().join(file))
                .expect(file)
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{file} must be mode 0600");
        }
    }

    // 1. Missing token over TCP is cleanly rejected with Unauthorized.
    let missing_err = Client::connect_target(
        &TransportTarget::Tcp {
            addr: tcp_addr.to_string(),
            auth_token: None,
        },
        "no-auth",
    )
    .await
    .err()
    .expect("missing token must fail");
    assert!(
        matches!(
            missing_err,
            ClientError::Remote(ref remote) if remote.code == ErrorCode::Unauthorized
        ),
        "expected Unauthorized, got {missing_err:?}"
    );

    // 2. Wrong token over TCP is cleanly rejected with Unauthorized.
    let wrong_err = Client::connect_target(
        &TransportTarget::Tcp {
            addr: tcp_addr.to_string(),
            auth_token: Some("deadbeef".to_owned()),
        },
        "bad-auth",
    )
    .await
    .err()
    .expect("wrong token must fail");
    assert!(
        matches!(
            wrong_err,
            ClientError::Remote(ref remote) if remote.code == ErrorCode::Unauthorized
        ),
        "expected Unauthorized, got {wrong_err:?}"
    );

    // 3. Local Unix socket connects without any token.
    let mut unix_client = connect_unix_with_retry(&state_dir.path().join("daemon.sock")).await;
    assert_eq!(unix_client.host_info().host_id, meta.host_id);
    assert!(
        unix_client
            .host_info()
            .has_capability(ServerCapability::VtReplay)
    );
    assert!(
        unix_client
            .host_info()
            .has_capability(ServerCapability::PortForwarding)
    );

    // 4. Valid token over TCP succeeds and reports matching HostInfo.
    let mut tcp_client = Client::connect_target(
        &TransportTarget::Tcp {
            addr: tcp_addr.to_string(),
            auth_token: Some(persisted_token),
        },
        "authed-tcp",
    )
    .await
    .expect("authed tcp connect");
    let refreshed = tcp_client.refresh_host_info().await.expect("host info");
    assert_eq!(refreshed.host_id, meta.host_id);
    assert_eq!(refreshed.os, std::env::consts::OS);
    assert_eq!(refreshed.arch, std::env::consts::ARCH);

    // 5. Create session, generate output, and attach with AttachMode::VtReplay.
    let summary = tcp_client
        .create_session(CreateSession {
            name: "vt-replay-session".to_owned(),
            cwd: state_dir.path().to_path_buf(),
            command: SpawnCommand {
                program: "/bin/sh".into(),
                args: vec![
                    "-c".to_owned(),
                    "echo __VT_REPLAY_READY__; while IFS= read -r line; do echo \"GOT:$line\"; done"
                        .to_owned(),
                ],
                environment: Vec::new(),
            },
            initial_panes: 1,
            initial_size: TerminalSize::default(),
        })
        .await
        .expect("create session");

    let initial = unix_client
        .attach_with_mode(SessionSelector::Id(summary.id), AttachMode::VtReplay)
        .await
        .expect("initial vt replay attach");
    let pane_id = initial.panes[0].pane_id;
    assert_eq!(initial.panes[0].attach_mode(), AttachMode::VtReplay);
    assert!(initial.panes[0].terminal.checkpoint.is_none());

    // Wait for initial output to be observed before reattaching via TCP in VtReplay mode.
    let mut seen_ready = initial.panes[0]
        .terminal
        .replay
        .iter()
        .flat_map(|c| c.bytes.iter().copied())
        .collect::<Vec<_>>()
        .windows(b"__VT_REPLAY_READY__".len())
        .any(|w| w == b"__VT_REPLAY_READY__");
    if !seen_ready {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut acc = Vec::new();
            while !seen_ready {
                if let ServerEvent::PaneOutput {
                    pane_id: pid,
                    bytes,
                    ..
                } = unix_client.next_event().await.expect("event")
                    && pid == pane_id
                {
                    acc.extend_from_slice(&bytes);
                    seen_ready = acc
                        .windows(b"__VT_REPLAY_READY__".len())
                        .any(|w| w == b"__VT_REPLAY_READY__");
                }
            }
        })
        .await
        .expect("ready marker");
    }

    let vt_attachment = tcp_client
        .attach_with_mode(SessionSelector::Id(summary.id), AttachMode::VtReplay)
        .await
        .expect("tcp vt replay attach");
    assert_eq!(vt_attachment.panes[0].attach_mode(), AttachMode::VtReplay);
    assert!(vt_attachment.panes[0].terminal.checkpoint.is_none());
    let replayed: Vec<u8> = vt_attachment.panes[0]
        .terminal
        .replay
        .iter()
        .flat_map(|chunk| chunk.bytes.iter().copied())
        .collect();
    assert!(
        replayed
            .windows(b"__VT_REPLAY_READY__".len())
            .any(|w| w == b"__VT_REPLAY_READY__"),
        "VtReplay attachment should carry prior raw VT bytes"
    );

    // Live input/output after VtReplay attach works smoothly.
    tcp_client
        .write_input(pane_id, b"hello-vt\n".to_vec())
        .await
        .expect("write input");
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut acc = Vec::new();
        loop {
            if let ServerEvent::PaneOutput {
                pane_id: pid,
                bytes,
                ..
            } = tcp_client.next_event().await.expect("live event")
                && pid == pane_id
            {
                acc.extend_from_slice(&bytes);
                if acc
                    .windows(b"GOT:hello-vt".len())
                    .any(|w| w == b"GOT:hello-vt")
                {
                    break;
                }
            }
        }
    })
    .await
    .expect("live output after VtReplay attach");

    // Standalone muxd (ReplayEngine) must also return stripped plain-text lines
    // for `pane_text` (`muxctl capture`, `fleet read`, and Mobile PWA Fleet tail).
    let captured = tcp_client
        .pane_text(pane_id, 20)
        .await
        .expect("standalone pane_text");
    assert!(
        captured.contains("GOT:hello-vt"),
        "expected standalone pane_text to contain live output, got: {captured:?}"
    );
}

#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_and_reverse_tcp_tunnels_work_and_cleanup_on_disconnect() {
    let state_dir = TempDir::new().expect("state dir");
    let token = "tunnel-test-secret-token";
    let _daemon = spawn_networked_muxd(state_dir.path(), Some(token));
    let meta = wait_for_metadata(state_dir.path()).await;
    let tcp_addr = meta.tcp_listen.expect("tcp listen");

    let (echo_port, echo_task) = spawn_echo_server().await;

    let mut client = Client::connect_target(
        &TransportTarget::Tcp {
            addr: tcp_addr.to_string(),
            auth_token: Some(token.to_owned()),
        },
        "tunnel-client",
    )
    .await
    .expect("connect tcp");

    // 1. Forward tunnel to live echo server (using UNACKNOWLEDGED TunnelData).
    client
        .open_tunnel(10, "127.0.0.1".to_owned(), echo_port)
        .await
        .expect("open forward tunnel");
    client
        .send_tunnel_data(10, b"echo-over-mux-tunnel".to_vec())
        .await
        .expect("send tunnel data");

    tokio::time::timeout(Duration::from_secs(5), async {
        let mut received = Vec::new();
        loop {
            if let ServerEvent::TunnelData {
                tunnel_id: 10,
                bytes,
            } = client.next_event().await.expect("tunnel event")
            {
                received.extend_from_slice(&bytes);
                if received == b"echo-over-mux-tunnel" {
                    break;
                }
            }
        }
    })
    .await
    .expect("forward tunnel echo");

    client.close_tunnel(10).await.expect("close forward tunnel");

    // 2. Reverse forward listener.
    let bound_port = client
        .start_reverse_forward(99, "127.0.0.1".to_owned(), 0)
        .await
        .expect("start reverse forward");
    assert!(bound_port > 0);

    let mut peer = TcpStream::connect(("127.0.0.1", bound_port))
        .await
        .expect("peer connect reverse");
    peer.write_all(b"hello-reverse").await.expect("peer write");

    let reverse_tunnel_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let ServerEvent::TunnelOpened {
                tunnel_id,
                forward_id: 99,
                ..
            } = client.next_event().await.expect("opened event")
            {
                return tunnel_id;
            }
        }
    })
    .await
    .expect("TunnelOpened");

    tokio::time::timeout(Duration::from_secs(5), async {
        let mut received = Vec::new();
        loop {
            if let ServerEvent::TunnelData { tunnel_id, bytes } =
                client.next_event().await.expect("reverse data")
                && tunnel_id == reverse_tunnel_id
            {
                received.extend_from_slice(&bytes);
                if received == b"hello-reverse" {
                    break;
                }
            }
        }
    })
    .await
    .expect("reverse TunnelData");

    client
        .send_tunnel_data(reverse_tunnel_id, b"ack-reverse".to_vec())
        .await
        .expect("send reverse reply");
    let mut reply = [0_u8; 11];
    peer.read_exact(&mut reply).await.expect("read peer reply");
    assert_eq!(&reply, b"ack-reverse");

    // 3. Dropping the client must unbind the reverse listener automatically.
    drop(peer);
    drop(client);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if TcpStream::connect(("127.0.0.1", bound_port)).await.is_err() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "reverse listener remained bound after client disconnect"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    echo_task.abort();
}

#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stage_file_pane_files_and_osc52_work_over_live_daemon() {
    let state_dir = TempDir::new().expect("state dir");
    let work_dir = TempDir::new().expect("work dir");
    let outside_dir = TempDir::new().expect("outside dir");

    std::fs::create_dir_all(work_dir.path().join("src")).expect("src");
    std::fs::create_dir_all(work_dir.path().join(".git")).expect("git");
    std::fs::create_dir_all(work_dir.path().join("node_modules/a")).expect("nm");
    std::fs::write(work_dir.path().join("src/app.rs"), b"fn app() {}").expect("app.rs");
    std::fs::write(work_dir.path().join(".git/HEAD"), b"ref: refs/heads/main").expect("git head");
    std::fs::write(work_dir.path().join("node_modules/a/index.js"), b"module").expect("nm js");

    let secret_file = outside_dir.path().join("secret.txt");
    std::fs::write(&secret_file, b"do-not-leak").expect("secret");
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&secret_file, work_dir.path().join("leak.txt")).expect("symlink leak");
    }

    let _daemon = spawn_networked_muxd(state_dir.path(), Some("file-test-token"));
    let _meta = wait_for_metadata(state_dir.path()).await;
    let socket_path = state_dir.path().join("daemon.sock");

    let mut client = connect_unix_with_retry(&socket_path).await;

    // 1. Chunked StageFile + disconnect cleanup of partial upload.
    assert_eq!(
        client
            .stage_file(1, "report.txt".to_owned(), b"part1-".to_vec(), false)
            .await
            .expect("chunk 1"),
        None
    );
    let staged_path = client
        .stage_file(1, "report.txt".to_owned(), b"part2".to_vec(), true)
        .await
        .expect("chunk 2")
        .expect("staged path");
    assert_eq!(
        staged_path,
        state_dir.path().join("drops").join("1-report.txt")
    );
    assert_eq!(
        std::fs::read(&staged_path).expect("read staged"),
        b"part1-part2"
    );

    // Verify server-side traversal rejection directly on the wire (bypassing client pre-check).
    {
        let mut raw_stream = tokio::net::UnixStream::connect(&socket_path)
            .await
            .expect("raw unix");
        write_frame(
            &mut raw_stream,
            &ClientMessage::Hello(ClientHello::new("raw")),
        )
        .await
        .expect("hello");
        let _hello: ServerMessage = read_frame(&mut raw_stream).await.expect("server hello");
        write_frame(
            &mut raw_stream,
            &ClientMessage::Request {
                request_id: 1,
                request: Request::StageFile {
                    upload_id: 99,
                    filename: "../escape.txt".to_owned(),
                    chunk: b"bad".to_vec(),
                    done: true,
                },
            },
        )
        .await
        .expect("bad stage");
        let reply: ServerMessage = read_frame(&mut raw_stream).await.expect("reply");
        assert!(matches!(
            reply,
            ServerMessage::Response {
                request_id: 1,
                response: Err(ref err),
            } if err.code == ErrorCode::InvalidRequest
        ));
    }

    // Start an incomplete upload on a second client, then disconnect it and verify cleanup.
    {
        let mut temp_client = Client::connect(&socket_path, "temp-uploader")
            .await
            .expect("temp client");
        assert_eq!(
            temp_client
                .stage_file(55, "aborted.bin".to_owned(), b"half".to_vec(), false)
                .await
                .expect("start aborted upload"),
            None
        );
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let part_files: Vec<_> = std::fs::read_dir(state_dir.path().join("drops"))
            .expect("read drops")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        if part_files.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "incomplete .part files were not cleaned up on disconnect: {part_files:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 2. Pane directory listing, file reading, symlink traversal guard, and live OSC 52.
    let summary = client
        .create_session(CreateSession {
            name: "files-and-osc52".to_owned(),
            cwd: work_dir.path().to_path_buf(),
            command: SpawnCommand {
                program: "/bin/sh".into(),
                args: Vec::new(),
                environment: Vec::new(),
            },
            initial_panes: 1,
            initial_size: TerminalSize::default(),
        })
        .await
        .expect("create session");
    let attached = client
        .attach(SessionSelector::Id(summary.id))
        .await
        .expect("attach");
    let pane_id = attached.panes[0].pane_id;

    let files = client
        .list_directory_files(pane_id, 50)
        .await
        .expect("list files");
    assert_eq!(files, vec!["src/app.rs".to_owned()]);

    let contents = client
        .read_pane_file(pane_id, "src/app.rs".to_owned(), 1024)
        .await
        .expect("read pane file");
    assert_eq!(contents, b"fn app() {}");

    #[cfg(unix)]
    {
        let err = client
            .read_pane_file(pane_id, "leak.txt".to_owned(), 1024)
            .await
            .expect_err("symlink escape must fail");
        assert!(matches!(
            err,
            ClientError::Remote(ref remote) if remote.code == ErrorCode::InvalidRequest
        ));
    }

    // Emit an OSC 52 query (ignored) followed by an OSC 52 clipboard write (broadcast).
    let b64 = base64_encode(b"copied-from-pty");
    let cmd = format!("printf '\\033]52;c;?\\007\\033]52;c;{b64}\\033\\\\'\n");
    client
        .write_input(pane_id, cmd.into_bytes())
        .await
        .expect("emit osc52");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let ServerEvent::ClipboardSet {
                pane_id: event_pane,
                text,
            } = client.next_event().await.expect("clipboard event")
                && event_pane == pane_id
            {
                assert_eq!(text, "copied-from-pty");
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for ServerEvent::ClipboardSet");
}

#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_web_backend_http_and_websocket_against_real_daemon_state() {
    let state_dir = TempDir::new().expect("state dir");
    let work_dir = TempDir::new().expect("work dir");
    let state = Arc::new(DaemonState::new(state_dir.path().to_path_buf(), 256 * 1024));
    let backend = Arc::new(DaemonWebBackend::new(Arc::clone(&state), None));
    let token = "web-live-secret-token";

    let server = WebServer::bind(
        WebServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            auth_token: Some(token.to_owned()),
        },
        Arc::clone(&backend) as Arc<dyn mux_web::WebBackend>,
    )
    .await
    .expect("bind web server");
    let web_addr = server.local_addr();
    backend.set_web_port(web_addr.port());
    let server_task = tokio::spawn(async move {
        let _ = server.serve().await;
    });

    // 1. Health endpoint is open without auth; API endpoints enforce Bearer auth.
    let (status, health_body) = http_request(web_addr, "GET", "/api/v1/health", None, None).await;
    assert_eq!(status, 200);
    let health: HealthResponse = serde_json::from_str(&health_body).expect("health json");
    assert!(health.auth_required);

    let (unauth_status, _) = http_request(web_addr, "GET", "/api/v1/sessions", None, None).await;
    assert_eq!(unauth_status, 401);

    let (info_status, info_body) =
        http_request(web_addr, "GET", "/api/v1/info", Some(token), None).await;
    assert_eq!(info_status, 200);
    let info: HostInfoResponse = serde_json::from_str(&info_body).expect("info json");
    assert_eq!(info.host_id, state.host_info().host_id);
    assert!(info.capabilities.contains(&"vt_replay".to_owned()));

    // 2. Create a live session via HTTP POST /api/v1/sessions.
    let create_payload = serde_json::to_string(&CreateSessionRequest {
        name: Some("mobile-live".to_owned()),
        cwd: Some(work_dir.path().display().to_string()),
        command: Some("while IFS= read -r line; do echo \"WEB_GOT:$line\"; done".to_owned()),
        cols: Some(90),
        rows: Some(28),
    })
    .expect("create payload");
    let (create_status, create_body) = http_request(
        web_addr,
        "POST",
        "/api/v1/sessions",
        Some(token),
        Some(&create_payload),
    )
    .await;
    assert_eq!(create_status, 201, "create body: {create_body}");
    let created: mux_web::api::SessionSummary =
        serde_json::from_str(&create_body).expect("created session");
    assert_eq!(created.name, "mobile-live");
    let pane_id_str = created.tabs[0].panes[0].id.clone();
    let pane_id: PaneId = pane_id_str.parse().expect("pane uuid");

    let (list_status, list_body) =
        http_request(web_addr, "GET", "/api/v1/sessions", Some(token), None).await;
    assert_eq!(list_status, 200);
    let listed: SessionsResponse = serde_json::from_str(&list_body).expect("sessions json");
    assert_eq!(listed.sessions.len(), 1);

    // 3. Connect WebSocket, subscribe to fleet, and attach live pane.
    let mut ws = connect_ws(web_addr, Some(token)).await;
    let hello = next_ws_json(&mut ws).await;
    assert!(matches!(
        hello,
        WsServerMessage::Hello {
            authenticated: true,
            ..
        }
    ));
    let _initial_sessions = next_ws_json(&mut ws).await;

    ws.send_json(&WsClientMessage::SubscribeFleet)
        .await
        .expect("subscribe fleet");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                next_ws_json(&mut ws).await,
                WsServerMessage::FleetSnapshot { .. }
            ) {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for FleetSnapshot");

    // Trigger a live fleet event and assert it streams over WebSocket!
    state
        .report_agent(
            pane_id,
            AgentReport {
                kind: AgentKind::Claude,
                event: ReportEvent::Blocked {
                    need: Need::Permission,
                    message: Some("Run cargo test?".to_owned()),
                },
                agent_session: Some("sess-42".to_owned()),
                transcript: None,
                cwd: Some(work_dir.path().to_path_buf()),
                at_ms: now_ms(),
            },
        )
        .expect("report agent");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                next_ws_json(&mut ws).await,
                WsServerMessage::FleetEvent { .. }
            ) {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for FleetEvent");

    let (fleet_status, fleet_body) =
        http_request(web_addr, "GET", "/api/v1/fleet", Some(token), None).await;
    assert_eq!(fleet_status, 200);
    let fleet: FleetResponse = serde_json::from_str(&fleet_body).expect("fleet json");
    assert_eq!(fleet.waiting_count, 1);
    assert_eq!(fleet.agents[0].pane_id, pane_id_str);

    // 4. Attach pane over WS, test resize, approve (`y\r`), prompt, and WS input -> live PaneOutput!
    ws.send_json(&WsClientMessage::AttachPane {
        pane_id: pane_id_str.clone(),
    })
    .await
    .expect("attach pane");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                next_ws_json(&mut ws).await,
                WsServerMessage::Attached { .. }
            ) {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for Attached");

    ws.send_json(&WsClientMessage::Resize {
        pane_id: pane_id_str.clone(),
        cols: 110,
        rows: 34,
    })
    .await
    .expect("resize");

    let approve_body = serde_json::to_string(&ApproveRequest {
        approved: true,
        input: None,
    })
    .expect("approve");
    let (app_status, app_resp) = http_request(
        web_addr,
        "POST",
        &format!("/api/v1/fleet/{pane_id_str}/approve"),
        Some(token),
        Some(&approve_body),
    )
    .await;
    assert_eq!(app_status, 200);
    let action: ActionResponse = serde_json::from_str(&app_resp).expect("action");
    assert!(action.ok);

    let prompt_body = serde_json::to_string(&PromptRequest {
        text: "ship-it".to_owned(),
        submit: true,
    })
    .expect("prompt");
    let (prompt_status, _) = http_request(
        web_addr,
        "POST",
        &format!("/api/v1/fleet/{pane_id_str}/prompt"),
        Some(token),
        Some(&prompt_body),
    )
    .await;
    assert_eq!(prompt_status, 200);

    ws.send_json(&WsClientMessage::Input {
        pane_id: pane_id_str.clone(),
        data_b64: base64_encode(b"ws-keystroke\r"),
    })
    .await
    .expect("ws input");

    // Collect live PaneOutput over WebSocket until all three inputs are echoed back!
    let mut collected = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let WsServerMessage::PaneOutput {
                pane_id: pid,
                data_b64,
                ..
            } = next_ws_json(&mut ws).await
                && pid == pane_id_str
            {
                let chunk = base64_decode(&data_b64).expect("decode output");
                collected.extend_from_slice(&chunk);
                let text = String::from_utf8_lossy(&collected);
                if text.contains("WEB_GOT:y")
                    && text.contains("WEB_GOT:ship-it")
                    && text.contains("WEB_GOT:ws-keystroke")
                {
                    break;
                }
            }
        }
    })
    .await
    .expect("live pane output over WS");

    // 5. Verify pane_text, ports, and hosts endpoints respond cleanly.
    let (text_status, text_body) = http_request(
        web_addr,
        "GET",
        &format!("/api/v1/panes/{pane_id_str}/text?lines=50"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(text_status, 200);
    let pane_text: PaneTextResponse = serde_json::from_str(&text_body).expect("pane text");
    assert_eq!(pane_text.pane_id, pane_id_str);

    let (ports_status, _) = http_request(web_addr, "GET", "/api/v1/ports", Some(token), None).await;
    assert_eq!(ports_status, 200);

    let (hosts_status, hosts_body) =
        http_request(web_addr, "GET", "/api/v1/hosts", Some(token), None).await;
    assert_eq!(hosts_status, 200);
    let hosts: HostsResponse = serde_json::from_str(&hosts_body).expect("hosts json");
    assert_eq!(hosts.self_host_id, state.host_info().host_id);
    assert!(hosts.hosts.iter().any(|h| h.is_self));

    // Clean up background tasks and PTY sessions.
    let _ = state.kill_session(created.id.parse().expect("session id"));
    server_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listening_ports_broadcasts_only_when_changed_and_rpc_succeeds() {
    let state_dir = TempDir::new().expect("state dir");
    let state = DaemonState::new(state_dir.path().to_path_buf(), 64 * 1024);
    let mut global_rx = state.subscribe_global_events();

    let port_entry = mux_protocol::ListeningPort {
        port: 3000,
        bind_addr: "127.0.0.1".to_owned(),
        pid: Some(4242),
        process_name: Some("node".to_owned()),
        pane_id: Some(PaneId::new()),
    };

    // First update changes state and emits ListeningPortsChanged.
    assert!(state.update_listening_ports(vec![port_entry.clone()]));
    let ev = global_rx
        .try_recv()
        .expect("expected ListeningPortsChanged");
    assert_eq!(
        ev,
        ServerEvent::ListeningPortsChanged {
            ports: vec![port_entry.clone()],
        }
    );

    // Identical update must NOT re-broadcast.
    assert!(!state.update_listening_ports(vec![port_entry]));
    assert!(global_rx.try_recv().is_err());

    // Live daemon RPC returns cleanly (even with no pane listeners).
    let daemon_dir = TempDir::new().expect("daemon dir");
    let _daemon = spawn_networked_muxd(daemon_dir.path(), Some("ports-token"));
    let _meta = wait_for_metadata(daemon_dir.path()).await;
    let mut client = connect_unix_with_retry(&daemon_dir.path().join("daemon.sock")).await;
    let ports = client.list_listening_ports().await.expect("list ports");
    assert!(ports.is_empty());
}
