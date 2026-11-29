//! `muxctl stdio`: raw bidirectional byte proxy between stdin/stdout and the
//! local `muxd` Unix socket, with detached `muxd` auto-start.
//!
//! IMPORTANT: Never write logs, warnings, or status text to stdout — stdout
//! carries framed Mux protocol bytes exclusively.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;

const AUTOSTART_TIMEOUT: Duration = Duration::from_secs(5);
const AUTOSTART_POLL_INTERVAL: Duration = Duration::from_millis(25);
const DRAIN_AFTER_STDIN_EOF: Duration = Duration::from_millis(250);
const BRIDGE_CHUNK_BYTES: usize = 32 * 1024;

/// Run `muxctl stdio`, auto-starting local `muxd` if needed and bridging raw
/// bytes between stdin/stdout and `socket`.
pub async fn run(state_dir: &Path, socket: &Path) -> Result<()> {
    let stream = connect_or_autostart(state_dir, socket).await?;
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    bridge_bidirectional(stdin, stdout, stream).await?;
    Ok(())
}

/// Connect to the local daemon Unix socket, spawning a detached `muxd` (or
/// sibling `Mux --daemon`) and polling up to 5 seconds if not yet listening.
pub async fn connect_or_autostart(state_dir: &Path, socket: &Path) -> Result<UnixStream> {
    if let Ok(stream) = UnixStream::connect(socket).await {
        return Ok(stream);
    }

    spawn_detached_daemon(state_dir)?;

    let deadline = tokio::time::Instant::now() + AUTOSTART_TIMEOUT;
    loop {
        match UnixStream::connect(socket).await {
            Ok(stream) => return Ok(stream),
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(AUTOSTART_POLL_INTERVAL).await;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "local daemon socket {} did not become ready within {}s",
                        socket.display(),
                        AUTOSTART_TIMEOUT.as_secs()
                    )
                });
            }
        }
    }
}

/// Locate a sibling `muxd` or `Mux` binary (or `muxd` on `PATH`) and build the
/// daemon launch command.
#[must_use]
pub fn resolve_daemon_launch(
    current_exe: Option<&Path>,
    state_dir: &Path,
) -> (PathBuf, Vec<String>) {
    let mut candidate_dirs = Vec::new();
    if let Some(exe) = current_exe {
        if let Some(dir) = exe.parent() {
            candidate_dirs.push(dir.to_path_buf());
        }
        if let Ok(resolved) = std::fs::canonicalize(exe)
            && let Some(dir) = resolved.parent()
            && !candidate_dirs.iter().any(|existing| existing == dir)
        {
            candidate_dirs.push(dir.to_path_buf());
        }
    }

    for dir in candidate_dirs {
        let muxd = dir.join("muxd");
        if muxd.is_file() {
            return (
                muxd,
                vec![
                    "--state-dir".to_owned(),
                    state_dir.to_string_lossy().into_owned(),
                ],
            );
        }
        for app_name in ["Mux", "mux"] {
            let app = dir.join(app_name);
            if app.is_file() {
                return (
                    app,
                    vec![
                        "--daemon".to_owned(),
                        "--state-dir".to_owned(),
                        state_dir.to_string_lossy().into_owned(),
                    ],
                );
            }
        }
    }

    (
        PathBuf::from("muxd"),
        vec![
            "--state-dir".to_owned(),
            state_dir.to_string_lossy().into_owned(),
        ],
    )
}

fn spawn_detached_daemon(state_dir: &Path) -> Result<()> {
    let current_exe = std::env::current_exe().ok();
    let (program, args) = resolve_daemon_launch(current_exe.as_deref(), state_dir);

    let mut command = Command::new(&program);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Place the daemon in its own process group so SSH session teardown
        // (SIGHUP/SIGINT) does not kill the persistent daemon.
        command.process_group(0);
    }

    let spawn_result = command.spawn();
    if let Err(error) = spawn_result {
        bail!(
            "failed to auto-start local daemon using {}: {error}",
            program.display()
        );
    }
    Ok(())
}

/// Bridge raw bytes bidirectionally between `(input, output)` and `stream`.
///
/// Flushes after every read chunk so framed RPC requests and keystrokes are
/// never stalled in userspace buffers. Exits cleanly when either side closes
/// EOF without corrupting in-flight frames.
pub async fn bridge_bidirectional<R, W, S>(input: R, output: W, stream: S) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut sock_read, mut sock_write) = tokio::io::split(stream);
    let mut input = input;
    let mut output = output;

    let stdin_to_sock = copy_and_flush(&mut input, &mut sock_write, true);
    let sock_to_stdout = copy_and_flush(&mut sock_read, &mut output, false);

    tokio::pin!(stdin_to_sock);
    tokio::pin!(sock_to_stdout);

    tokio::select! {
        res = &mut sock_to_stdout => {
            // Daemon closed its write half; output is already flushed on EOF.
            ignore_benign_close(res)
        }
        res = &mut stdin_to_sock => {
            // Client closed stdin; sock_write has been flushed and half-closed,
            // so drain any final frames from the daemon briefly before exiting.
            let drain_res = tokio::time::timeout(DRAIN_AFTER_STDIN_EOF, &mut sock_to_stdout).await;
            ignore_benign_close(res)?;
            match drain_res {
                Ok(inner) => ignore_benign_close(inner),
                Err(_) => Ok(()),
            }
        }
    }
}

async fn copy_and_flush<R, W>(
    reader: &mut R,
    writer: &mut W,
    shutdown_on_eof: bool,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0_u8; BRIDGE_CHUNK_BYTES];
    loop {
        let count = reader.read(&mut buf).await?;
        if count == 0 {
            writer.flush().await?;
            if shutdown_on_eof {
                let _ = writer.shutdown().await;
            }
            return Ok(());
        }
        writer.write_all(&buf[..count]).await?;
        writer.flush().await?;
    }
}

fn ignore_benign_close(result: io::Result<()>) -> io::Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_client::Client;
    use mux_protocol::{
        ClientHello, ClientMessage, HostInfo, Request, Response, ServerHello, ServerMessage,
        read_frame, write_frame,
    };
    use tempfile::tempdir;
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn bridge_proxies_framed_mux_protocol_over_unix_socket() {
        let dir = tempdir().expect("tempdir");
        let sock_path = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind unix socket");

        // Mock daemon accepting one connection and serving Hello + Health.
        let daemon = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.expect("accept");
            let hello: ClientMessage = read_frame(&mut conn).await.expect("read hello");
            assert!(matches!(hello, ClientMessage::Hello(_)));
            let server_hello =
                ServerHello::new(999, HostInfo::local("host-1", "testbox", Vec::new()));
            write_frame(&mut conn, &ServerMessage::Hello(server_hello))
                .await
                .expect("write hello");

            let req: ClientMessage = read_frame(&mut conn).await.expect("read req");
            let ClientMessage::Request {
                request_id,
                request: Request::Health,
            } = req
            else {
                panic!("expected Health request");
            };
            write_frame(
                &mut conn,
                &ServerMessage::Response {
                    request_id,
                    response: Ok(Response::Pong),
                },
            )
            .await
            .expect("write pong");
        });

        // Pair of duplex pipes representing SSH stdin/stdout -> muxctl stdio -> daemon.sock.
        let (client_in, proxy_in) = tokio::io::duplex(4096);
        let (proxy_out, client_out) = tokio::io::duplex(4096);

        let stream = UnixStream::connect(&sock_path).await.expect("connect sock");
        let proxy = tokio::spawn(async move {
            bridge_bidirectional(proxy_in, proxy_out, stream)
                .await
                .expect("bridge ok");
        });

        let mut client = Client::connect_parts(client_out, client_in, ClientHello::new("test"))
            .await
            .expect("handshake through stdio proxy");
        assert_eq!(client.daemon_pid(), 999);
        assert_eq!(client.host_info().hostname, "testbox");
        client.health().await.expect("health through stdio proxy");
        drop(client);

        daemon.await.expect("daemon done");
        proxy.await.expect("proxy exited cleanly on EOF");
    }

    #[tokio::test]
    async fn bridge_exits_cleanly_when_remote_closes_eof_first() {
        let (mut _client_write, proxy_in) = tokio::io::duplex(1024);
        let (proxy_out, mut client_read) = tokio::io::duplex(1024);
        let (bridge_stream, mut daemon_stream) = tokio::io::duplex(1024);

        let proxy =
            tokio::spawn(
                async move { bridge_bidirectional(proxy_in, proxy_out, bridge_stream).await },
            );

        daemon_stream.write_all(b"goodbye").await.expect("write");
        daemon_stream.shutdown().await.expect("shutdown");
        drop(daemon_stream);

        let mut received = Vec::new();
        client_read.read_to_end(&mut received).await.expect("read");
        assert_eq!(received, b"goodbye");
        proxy.await.expect("join").expect("clean exit");
    }

    #[test]
    fn resolves_sibling_muxd_before_mux_app() {
        let dir = tempdir().expect("tempdir");
        let fake_cli = dir.path().join("muxctl");
        std::fs::write(&fake_cli, b"").expect("create muxctl");
        let fake_app = dir.path().join("Mux");
        std::fs::write(&fake_app, b"").expect("create Mux");
        let state = dir.path().join("state");

        // Only Mux exists -> launches `Mux --daemon --state-dir ...`
        let (prog, args) = resolve_daemon_launch(Some(&fake_cli), &state);
        assert_eq!(prog, fake_app);
        assert_eq!(args[0], "--daemon");
        assert_eq!(args[1], "--state-dir");

        // Once muxd exists -> prefers `muxd --state-dir ...`
        let fake_muxd = dir.path().join("muxd");
        std::fs::write(&fake_muxd, b"").expect("create muxd");
        let (prog, args) = resolve_daemon_launch(Some(&fake_cli), &state);
        assert_eq!(prog, fake_muxd);
        assert_eq!(args[0], "--state-dir");
    }
}
