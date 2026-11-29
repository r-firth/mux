//! End-to-end integration tests driving the compiled `muxctl` binary against
//! live mock Unix and TCP daemons.

use std::path::{Path, PathBuf};
use std::process::Command;

use mux_client::Client;
use mux_protocol::{
    ClientHello, ClientMessage, ErrorCode, HostInfo, ListeningPort, PaneAttachment, RemoteError,
    Request, Response, ServerEvent, ServerHello, ServerMessage, SessionAttachment, SessionSummary,
    constant_time_eq, read_frame, write_frame,
};
use mux_terminal::{EngineDescriptor, TerminalAttachment};
use mux_workspace::{PaneId, Session, SplitAxis, WorkspaceCommand};
use serde_json::Value;
use tempfile::tempdir;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, UnixListener};

fn muxctl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_muxctl")
}

fn make_attachment(session: Session, panes: &[PaneId]) -> SessionAttachment {
    SessionAttachment {
        session,
        panes: panes
            .iter()
            .map(|&pane_id| PaneAttachment {
                pane_id,
                terminal: TerminalAttachment {
                    descriptor: EngineDescriptor {
                        name: "mock".to_owned(),
                        revision: "1".to_owned(),
                        checkpoint_format: 0,
                    },
                    checkpoint: None,
                    replay: Vec::new(),
                    retained_from_sequence: 1,
                    next_sequence: 1,
                },
                exit_status: None,
                title: None,
                program: None,
                command_endings: Vec::new(),
            })
            .collect(),
    }
}

struct MockFixtures {
    session_id: mux_workspace::SessionId,
    pane1: PaneId,
    initial_attach: SessionAttachment,
    split_attach: SessionAttachment,
}

impl MockFixtures {
    fn new(pane1: PaneId, pane2: PaneId) -> Self {
        let base_session = Session::with_panes("dev", &[pane1]).expect("session");
        let session_id = base_session.id;
        let initial_attach = make_attachment(base_session.clone(), &[pane1]);
        let mut split_session = base_session;
        split_session
            .active_tab_mut()
            .expect("tab")
            .split_focused(pane2, SplitAxis::Vertical)
            .expect("split");
        let split_attach = make_attachment(split_session, &[pane1, pane2]);
        Self {
            session_id,
            pane1,
            initial_attach,
            split_attach,
        }
    }
}

async fn handle_mock_connection<S>(
    mut stream: S,
    expected_token: Option<String>,
    pane1: PaneId,
    pane2: PaneId,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let Ok(ClientMessage::Hello(hello)) = read_frame(&mut stream).await else {
        return;
    };
    if let Some(ref required) = expected_token {
        let valid = hello
            .auth_token
            .as_deref()
            .is_some_and(|provided| constant_time_eq(provided.as_bytes(), required.as_bytes()));
        if !valid {
            let _ = write_frame(
                &mut stream,
                &ServerMessage::Response {
                    request_id: 0,
                    response: Err(RemoteError::new(
                        ErrorCode::Unauthorized,
                        "invalid or missing auth token",
                    )),
                },
            )
            .await;
            return;
        }
    }

    let info = HostInfo::local("host-mock", "mock-studio", Vec::new());
    if write_frame(
        &mut stream,
        &ServerMessage::Hello(ServerHello::new(4242, info)),
    )
    .await
    .is_err()
    {
        return;
    }

    let fixtures = MockFixtures::new(pane1, pane2);
    while let Ok(ClientMessage::Request {
        request_id,
        request,
    }) = read_frame::<ClientMessage, _>(&mut stream).await
    {
        dispatch_mock_request(&mut stream, request_id, request, &fixtures).await;
    }
}

async fn dispatch_mock_request<S>(
    stream: &mut S,
    request_id: u64,
    request: Request,
    fixtures: &MockFixtures,
) where
    S: AsyncWrite + Unpin,
{
    if let Request::WriteInput { pane_id, bytes } = request {
        let mut output = b"done\n".to_vec();
        let sent = String::from_utf8_lossy(&bytes);
        if let Some(marker_start) = sent.find("__MUX_DONE_")
            && let Some(colon_rel) = sent[marker_start..].find(':')
        {
            let prefix = &sent[marker_start..=(marker_start + colon_rel)];
            output.extend_from_slice(format!("{prefix}0__\n").as_bytes());
        }
        let _ = write_frame(
            stream,
            &ServerMessage::Event(ServerEvent::PaneOutput {
                session_id: fixtures.session_id,
                pane_id,
                sequence: 1,
                bytes: output,
            }),
        )
        .await;
        return;
    }

    let response = match request {
        Request::Health => Response::Pong,
        Request::ListSessions => Response::Sessions(vec![SessionSummary {
            id: fixtures.session_id,
            name: "dev".to_owned(),
            pane_count: 1,
        }]),
        Request::ListFleet => Response::Fleet(Vec::new()),
        Request::ListListeningPorts => Response::ListeningPorts(vec![ListeningPort {
            port: 3000,
            bind_addr: "127.0.0.1".to_owned(),
            pid: Some(1234),
            process_name: Some("node".to_owned()),
            pane_id: Some(fixtures.pane1),
        }]),
        Request::AttachSession { .. } => Response::Attached(fixtures.initial_attach.clone()),
        Request::PaneText { .. } => Response::PaneText("captured output".to_owned()),
        Request::WorkspaceCommand {
            command: WorkspaceCommand::SplitPane(_),
            ..
        } => Response::Attached(fixtures.split_attach.clone()),
        Request::StageFile {
            filename,
            done: true,
            ..
        } => Response::StagedFile {
            path: PathBuf::from(format!("/remote/drops/{filename}")),
        },
        _ => Response::Ack,
    };

    let _ = write_frame(
        stream,
        &ServerMessage::Response {
            request_id,
            response: Ok(response),
        },
    )
    .await;
}

async fn run_cli(state_dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
    let dir = state_dir.to_path_buf();
    let owned_args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let owned_envs: Vec<(String, String)> = envs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();

    tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(muxctl_bin());
        cmd.arg("--state-dir").arg(&dir).args(&owned_args);
        cmd.env_remove("MUX_HOST")
            .env_remove("MUX_AUTH_TOKEN")
            .env_remove("MUX_SOCKET");
        for (key, value) in &owned_envs {
            cmd.env(key, value);
        }
        let output = cmd.output().expect("spawn muxctl");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    })
    .await
    .expect("join cli")
}

#[tokio::test]
async fn cli_json_commands_and_stdio_proxy_work_against_unix_daemon() {
    let dir = tempdir().expect("tempdir");
    let sock = dir.path().join("daemon.sock");
    let listener = UnixListener::bind(&sock).expect("bind unix");
    let pane1 = PaneId::new();
    let pane2 = PaneId::new();

    let server_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(handle_mock_connection(stream, None, pane1, pane2));
        }
    });

    // health --json
    let (ok, stdout, stderr) = run_cli(dir.path(), &["--json", "health"], &[]).await;
    assert!(ok, "stderr: {stderr}");
    let health: Value = serde_json::from_str(&stdout).expect("health json");
    assert_eq!(health["healthy"], true);
    assert_eq!(health["daemon_pid"], 4242);
    assert_eq!(health["host_info"]["hostname"], "mock-studio");

    // list --json, ports --json, capture --json, split --json, run --wait --json
    let (ok, stdout, _) = run_cli(dir.path(), &["--json", "list"], &[]).await;
    assert!(ok);
    let sessions: Value = serde_json::from_str(&stdout).expect("list json");
    assert_eq!(sessions[0]["name"], "dev");

    let (ok, stdout, _) = run_cli(dir.path(), &["--json", "ports"], &[]).await;
    assert!(ok);
    let ports: Value = serde_json::from_str(&stdout).expect("ports json");
    assert_eq!(ports[0]["port"], 3000);

    let (ok, stdout, _) = run_cli(
        dir.path(),
        &["--json", "capture", "dev", "--lines", "40"],
        &[],
    )
    .await;
    assert!(ok);
    let cap: Value = serde_json::from_str(&stdout).expect("capture json");
    assert_eq!(cap["text"], "captured output");

    let (ok, stdout, _) = run_cli(
        dir.path(),
        &["--json", "split", "dev", "--axis", "down"],
        &[],
    )
    .await;
    assert!(ok);
    let sp: Value = serde_json::from_str(&stdout).expect("split json");
    assert_eq!(sp["pane_id"], pane2.to_string());

    let (ok, stdout, _) = run_cli(
        dir.path(),
        &["--json", "run", "dev", "--wait", "--", "echo", "hi"],
        &[],
    )
    .await;
    assert!(ok);
    let ran: Value = serde_json::from_str(&stdout).expect("run json");
    assert_eq!(ran["waited"], true);
    assert_eq!(ran["exit"]["code"], 0);
    assert_eq!(ran["output"], "done");

    // upload --json
    let upload_file = dir.path().join("report.txt");
    std::fs::write(&upload_file, b"hello").expect("write");
    let (ok, stdout, _) = run_cli(
        dir.path(),
        &["--json", "upload", upload_file.to_str().expect("utf8")],
        &[],
    )
    .await;
    assert!(ok);
    let up: Value = serde_json::from_str(&stdout).expect("upload json");
    assert_eq!(up["remote_path"], "/remote/drops/report.txt");

    // muxctl stdio end-to-end as real child process!
    let mut cmd = tokio::process::Command::new(muxctl_bin());
    cmd.arg("--state-dir").arg(dir.path()).arg("stdio");
    let mut stdio_client = Client::connect_stdio_command(cmd, ClientHello::new("stdio-e2e"))
        .await
        .expect("connect via real muxctl stdio binary");
    assert_eq!(stdio_client.daemon_pid(), 4242);
    stdio_client.health().await.expect("health via stdio");
    drop(stdio_client);

    server_task.abort();
}

#[tokio::test]
async fn cli_remote_host_resolution_auth_token_hosts_crud_and_server_commands() {
    let dir = tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
    let addr = listener.local_addr().expect("addr");
    let pane1 = PaneId::new();
    let pane2 = PaneId::new();

    // Create local server-token with `muxctl server token --json`
    let (ok, stdout, stderr) = run_cli(dir.path(), &["server", "token", "--json"], &[]).await;
    assert!(ok, "stderr: {stderr}");
    let token_json: Value = serde_json::from_str(&stdout).expect("token json");
    let token = token_json["token"].as_str().expect("token").to_owned();
    assert_eq!(token.len(), 64);

    let expected = token.clone();
    let server_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(handle_mock_connection(
                stream,
                Some(expected.clone()),
                pane1,
                pane2,
            ));
        }
    });

    // Loopback TCP automatically falls back to <state_dir>/server-token
    let uri = format!("mux://{addr}");
    let (ok, stdout, stderr) = run_cli(dir.path(), &["-H", &uri, "--json", "health"], &[]).await;
    assert!(ok, "stderr: {stderr}");
    let health: Value = serde_json::from_str(&stdout).expect("health json");
    assert_eq!(health["daemon_pid"], 4242);

    // hosts add, ping, MUX_HOST, and rm
    let (ok, stdout, stderr) = run_cli(
        dir.path(),
        &[
            "hosts", "add", "studio", &uri, "--label", "Studio", "--token", &token, "--ink", "1",
            "--json",
        ],
        &[],
    )
    .await;
    assert!(ok, "stderr: {stderr}");
    assert!(!stdout.contains(&token), "hosts add must redact auth_token");

    let (ok, stdout, stderr) =
        run_cli(dir.path(), &["hosts", "ping", "studio", "--json"], &[]).await;
    assert!(ok, "stderr: {stderr}");
    let ping: Value = serde_json::from_str(&stdout).expect("ping json");
    assert_eq!(ping["status"], "ok");
    assert_eq!(ping["sessions"], 1);
    assert_eq!(ping["waiting_agents"], 0);

    // MUX_HOST env var resolves saved alias
    let (ok, stdout, stderr) =
        run_cli(dir.path(), &["--json", "health"], &[("MUX_HOST", "studio")]).await;
    assert!(ok, "stderr: {stderr}");
    let env_health: Value = serde_json::from_str(&stdout).expect("env health");
    assert_eq!(env_health["healthy"], true);

    // server status redacts token
    let (ok, stdout, stderr) = run_cli(dir.path(), &["server", "status", "--json"], &[]).await;
    assert!(ok, "stderr: {stderr}");
    assert!(!stdout.contains(&token));
    let status: Value = serde_json::from_str(&stdout).expect("status json");
    assert_eq!(status["token_configured"], true);

    // hosts rm
    let (ok, _, stderr) = run_cli(dir.path(), &["hosts", "rm", "studio", "--json"], &[]).await;
    assert!(ok, "stderr: {stderr}");

    server_task.abort();
}
