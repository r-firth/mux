//! Rex-parity scriptable pane controls: `capture`, `split`, `run`, and `upload`.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use mux_client::Client;
use mux_protocol::{ProcessExit, ServerEvent, SessionAttachment, SessionSelector};
use mux_workspace::{PaneId, SessionId, SplitAxis, WorkspaceCommand};
use serde::{Deserialize, Serialize};

/// Split direction for `muxctl split --axis`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum SplitDirection {
    /// Split horizontally, placing the new pane to the right.
    Right,
    /// Split vertically, placing the new pane below.
    Down,
}

impl SplitDirection {
    #[must_use]
    pub const fn axis(self) -> SplitAxis {
        match self {
            Self::Right => SplitAxis::Horizontal,
            Self::Down => SplitAxis::Vertical,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Down => "down",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CaptureOutput {
    pub session_id: SessionId,
    pub pane_id: PaneId,
    pub lines: u32,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SplitOutput {
    pub session_id: SessionId,
    pub pane_id: PaneId,
    pub axis: String,
    pub pane_count: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunOutput {
    pub session_id: SessionId,
    pub pane_id: PaneId,
    pub command: String,
    pub waited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit: Option<ProcessExit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UploadOutput {
    pub local_path: PathBuf,
    pub remote_path: PathBuf,
}

/// Resolve an optional `--pane` identifier (full UUID or unambiguous prefix)
/// against an attached session, defaulting to the active tab's focused pane.
pub fn resolve_pane_id(attachment: &SessionAttachment, requested: Option<&str>) -> Result<PaneId> {
    let Some(raw) = requested else {
        return Ok(attachment
            .session
            .active_tab()
            .context("attached session has no active tab")?
            .focused_pane);
    };

    if let Ok(exact) = PaneId::from_str(raw) {
        if attachment.panes.iter().any(|pane| pane.pane_id == exact) {
            return Ok(exact);
        }
        bail!("pane {exact} is not in session {}", attachment.session.name);
    }

    let lowered = raw.to_ascii_lowercase();
    let mut matches = attachment
        .panes
        .iter()
        .map(|pane| pane.pane_id)
        .filter(|id| id.to_string().starts_with(&lowered));
    match (matches.next(), matches.next()) {
        (Some(pane_id), None) => Ok(pane_id),
        (None, _) => bail!(
            "pane '{raw}' not found in session {}",
            attachment.session.name
        ),
        (Some(_), Some(_)) => {
            bail!("pane prefix '{raw}' matches more than one pane; provide more characters")
        }
    }
}

/// Execute `muxctl capture <session> [--pane <id>] [--lines <n>]`.
pub async fn capture(
    client: &mut Client,
    selector: SessionSelector,
    pane: Option<&str>,
    lines: u32,
) -> Result<CaptureOutput> {
    let attachment = client.attach(selector).await?;
    let pane_id = resolve_pane_id(&attachment, pane)?;
    let text = client.pane_text(pane_id, lines).await?;
    Ok(CaptureOutput {
        session_id: attachment.session.id,
        pane_id,
        lines,
        text,
    })
}

pub async fn run_capture(
    client: &mut Client,
    selector: SessionSelector,
    pane: Option<&str>,
    lines: u32,
    json: bool,
) -> Result<()> {
    let out = capture(client, selector, pane, lines).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("{}", out.text);
    }
    Ok(())
}

/// Execute `muxctl split <session> [--pane <id>] [--axis right|down]`.
pub async fn split(
    client: &mut Client,
    selector: SessionSelector,
    pane: Option<&str>,
    direction: SplitDirection,
) -> Result<SplitOutput> {
    let attachment = client.attach(selector).await?;
    let session_id = attachment.session.id;
    let existing: HashSet<PaneId> = attachment.panes.iter().map(|p| p.pane_id).collect();
    let focused = attachment
        .session
        .active_tab()
        .context("attached session has no active tab")?
        .focused_pane;
    let target_pane = resolve_pane_id(&attachment, pane)?;

    if target_pane != focused {
        client
            .workspace_command(session_id, WorkspaceCommand::SetFocusedPane(target_pane))
            .await?;
    }

    let updated = client
        .workspace_command(session_id, WorkspaceCommand::SplitPane(direction.axis()))
        .await?;

    let new_pane = updated
        .panes
        .iter()
        .map(|p| p.pane_id)
        .find(|id| !existing.contains(id))
        .or_else(|| updated.session.active_tab().map(|tab| tab.focused_pane))
        .context("split completed without returning a pane id")?;

    Ok(SplitOutput {
        session_id,
        pane_id: new_pane,
        axis: direction.as_str().to_owned(),
        pane_count: updated.panes.len(),
    })
}

pub async fn run_split(
    client: &mut Client,
    selector: SessionSelector,
    pane: Option<&str>,
    direction: SplitDirection,
    json: bool,
) -> Result<()> {
    let out = split(client, selector, pane, direction).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("{}", out.pane_id);
    }
    Ok(())
}

fn flush_stdout_slice(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    out.write_all(bytes)?;
    out.flush()?;
    Ok(())
}

/// Execute `muxctl run <session> [--pane <id>] [--wait] [--timeout-secs <n>] -- <command...>`.
pub async fn run_command(
    client: &mut Client,
    selector: SessionSelector,
    pane: Option<&str>,
    wait: bool,
    timeout_secs: u64,
    command: &[String],
    stream_output: bool,
) -> Result<RunOutput> {
    if command.is_empty() {
        bail!("command must not be empty");
    }
    let command_line = command.join(" ");
    let attachment = client.attach(selector).await?;
    let session_id = attachment.session.id;
    let pane_id = resolve_pane_id(&attachment, pane)?;

    if !wait {
        let mut payload = command_line.as_bytes().to_vec();
        payload.push(b'\r');
        client.write_input(pane_id, payload).await?;
        client.health().await?;
        return Ok(RunOutput {
            session_id,
            pane_id,
            command: command_line,
            waited: false,
            program: None,
            seconds: None,
            exit: None,
            output: None,
        });
    }

    // Wrap the command with a unique completion sentinel so shell builtins
    // (`echo`, `pwd`, `true`) and sub-poll fast commands finish reliably even
    // when `tcgetpgrp` polling never observes a foreground child process.
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let sentinel_prefix = format!("__MUX_DONE_{nonce}:");
    let wrapped = format!("{command_line}; printf '\\n{sentinel_prefix}%d__\\n' $?\r");
    let started = tokio::time::Instant::now();
    client.write_input(pane_id, wrapped.into_bytes()).await?;

    let deadline = started + Duration::from_secs(timeout_secs);
    let mut collected = Vec::new();
    let mut streamed_up_to = 0_usize;
    loop {
        match tokio::time::timeout_at(deadline, client.next_event()).await {
            Ok(Ok(ServerEvent::PaneOutput {
                pane_id: event_pane,
                bytes,
                ..
            })) if event_pane == pane_id => {
                collected.extend_from_slice(&bytes);
                if let Some((exit_code, cleaned)) = extract_sentinel(&collected, &sentinel_prefix) {
                    if stream_output && cleaned.len() > streamed_up_to {
                        flush_stdout_slice(&cleaned.as_bytes()[streamed_up_to..])?;
                    }
                    return Ok(RunOutput {
                        session_id,
                        pane_id,
                        command: command_line,
                        waited: true,
                        program: None,
                        seconds: Some(started.elapsed().as_secs()),
                        exit: Some(ProcessExit {
                            code: Some(exit_code),
                            success: exit_code == 0,
                        }),
                        output: Some(cleaned),
                    });
                }
                if stream_output {
                    let safe_end = collected.len().saturating_sub(sentinel_prefix.len() + 24);
                    if safe_end > streamed_up_to {
                        flush_stdout_slice(&collected[streamed_up_to..safe_end])?;
                        streamed_up_to = safe_end;
                    }
                }
            }
            Ok(Ok(ServerEvent::PaneExited {
                pane_id: event_pane,
                status,
                ..
            })) if event_pane == pane_id => {
                if stream_output && collected.len() > streamed_up_to {
                    flush_stdout_slice(&collected[streamed_up_to..])?;
                }
                return Ok(RunOutput {
                    session_id,
                    pane_id,
                    command: command_line,
                    waited: true,
                    program: None,
                    seconds: Some(started.elapsed().as_secs()),
                    exit: Some(status),
                    output: Some(String::from_utf8_lossy(&collected).into_owned()),
                });
            }
            Ok(Ok(ServerEvent::ResyncRequired {
                session_id: event_session,
            })) if event_session == session_id => {
                bail!("client fell behind the daemon stream while waiting for command");
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => bail!("command did not finish within {timeout_secs}s"),
        }
    }
}

/// Scan `collected` for a completed sentinel `<prefix><digits>__` (ignoring
/// echoed `printf '...:%d__'` literals where `%d` is not digits). Returns the
/// parsed exit code and the output with the sentinel line stripped.
fn extract_sentinel(collected: &[u8], prefix: &str) -> Option<(u32, String)> {
    let text = String::from_utf8_lossy(collected);
    let mut search_from = 0_usize;
    while let Some(rel_idx) = text[search_from..].find(prefix) {
        let start = search_from + rel_idx;
        let after_prefix = &text[start + prefix.len()..];
        let digit_len = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
        if digit_len > 0 && after_prefix[digit_len..].starts_with("__") {
            let code = after_prefix[..digit_len].parse::<u32>().ok()?;
            let marker_end = start + prefix.len() + digit_len + 2;
            // Strip any surrounding newline(s) belonging to the sentinel line.
            let line_start = if text[..start].ends_with("\r\n") {
                start - 2
            } else if text[..start].ends_with('\n') {
                start - 1
            } else {
                start
            };
            let line_end = if text[marker_end..].starts_with("\r\n") {
                marker_end + 2
            } else if text[marker_end..].starts_with('\n') {
                marker_end + 1
            } else {
                marker_end
            };
            let mut cleaned = String::with_capacity(text.len());
            cleaned.push_str(&text[..line_start]);
            cleaned.push_str(&text[line_end..]);
            return Some((code, cleaned));
        }
        search_from = start + prefix.len();
    }
    None
}

pub async fn run_command_cli(
    client: &mut Client,
    selector: SessionSelector,
    pane: Option<&str>,
    wait: bool,
    timeout_secs: u64,
    command: &[String],
    json: bool,
) -> Result<()> {
    let out = run_command(
        client,
        selector,
        pane,
        wait,
        timeout_secs,
        command,
        wait && !json,
    )
    .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    Ok(())
}

/// Execute `muxctl upload <local_path>`.
pub async fn run_upload(client: &mut Client, local_path: &Path, json: bool) -> Result<()> {
    let remote_path = client
        .stage_file_from_path(local_path)
        .await
        .with_context(|| format!("upload {}", local_path.display()))?;
    let out = UploadOutput {
        local_path: local_path.to_path_buf(),
        remote_path,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("{}", out.remote_path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_protocol::{
        ClientHello, ClientMessage, HostInfo, PaneAttachment, Request, Response, ServerHello,
        ServerMessage, read_frame, write_frame,
    };
    use mux_terminal::{EngineDescriptor, TerminalAttachment};
    use mux_workspace::Session;
    use tempfile::tempdir;

    fn make_attachment(session: Session, panes: &[PaneId]) -> SessionAttachment {
        SessionAttachment {
            session,
            panes: panes
                .iter()
                .map(|&pane_id| PaneAttachment {
                    pane_id,
                    terminal: TerminalAttachment {
                        descriptor: EngineDescriptor {
                            name: "test".to_owned(),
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

    async fn handshake_server(server_stream: &mut tokio::io::DuplexStream) {
        let _: ClientMessage = read_frame(server_stream).await.expect("hello");
        write_frame(
            server_stream,
            &ServerMessage::Hello(ServerHello::new(10, HostInfo::default())),
        )
        .await
        .expect("write hello");
    }

    async fn respond_attach(
        server_stream: &mut tokio::io::DuplexStream,
        attachment: &SessionAttachment,
    ) {
        let msg: ClientMessage = read_frame(server_stream).await.expect("attach");
        let ClientMessage::Request {
            request_id,
            request: Request::AttachSession { .. },
        } = msg
        else {
            panic!("expected attach");
        };
        write_frame(
            server_stream,
            &ServerMessage::Response {
                request_id,
                response: Ok(Response::Attached(attachment.clone())),
            },
        )
        .await
        .expect("write attach");
    }

    #[tokio::test]
    async fn capture_and_split_round_trip() {
        let pane1 = PaneId::new();
        let pane2 = PaneId::new();
        let session = Session::with_panes("dev", &[pane1]).expect("session");
        let initial_attach = make_attachment(session.clone(), &[pane1]);
        let mut split_session = session;
        split_session
            .active_tab_mut()
            .expect("active tab")
            .split_focused(pane2, SplitAxis::Horizontal)
            .expect("split");
        let split_attach = make_attachment(split_session, &[pane1, pane2]);

        let (client_stream, mut server_stream) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            handshake_server(&mut server_stream).await;

            respond_attach(&mut server_stream, &initial_attach).await;
            let msg: ClientMessage = read_frame(&mut server_stream).await.expect("pane_text");
            let ClientMessage::Request {
                request_id,
                request: Request::PaneText { pane_id, lines },
            } = msg
            else {
                panic!("expected PaneText");
            };
            assert_eq!(pane_id, pane1);
            assert_eq!(lines, 50);
            write_frame(
                &mut server_stream,
                &ServerMessage::Response {
                    request_id,
                    response: Ok(Response::PaneText("line1\nline2".to_owned())),
                },
            )
            .await
            .expect("write pane_text");

            respond_attach(&mut server_stream, &initial_attach).await;
            let msg: ClientMessage = read_frame(&mut server_stream).await.expect("split");
            let ClientMessage::Request {
                request_id,
                request:
                    Request::WorkspaceCommand {
                        command: WorkspaceCommand::SplitPane(SplitAxis::Horizontal),
                        ..
                    },
            } = msg
            else {
                panic!("expected SplitPane");
            };
            write_frame(
                &mut server_stream,
                &ServerMessage::Response {
                    request_id,
                    response: Ok(Response::Attached(split_attach)),
                },
            )
            .await
            .expect("write split");
        });

        let mut client = Client::connect_stream_with_hello(client_stream, ClientHello::new("ops"))
            .await
            .expect("connect");

        let cap = capture(
            &mut client,
            SessionSelector::Name("dev".to_owned()),
            None,
            50,
        )
        .await
        .expect("capture");
        assert_eq!(cap.pane_id, pane1);
        assert_eq!(cap.text, "line1\nline2");

        let sp = split(
            &mut client,
            SessionSelector::Name("dev".to_owned()),
            None,
            SplitDirection::Right,
        )
        .await
        .expect("split");
        assert_eq!(sp.pane_id, pane2);
        assert_eq!(sp.pane_count, 2);

        server.await.expect("server");
    }

    #[tokio::test]
    async fn run_wait_and_upload_round_trip() {
        let pane1 = PaneId::new();
        let session = Session::with_panes("dev", &[pane1]).expect("session");
        let session_id = session.id;
        let initial_attach = make_attachment(session, &[pane1]);

        let (client_stream, mut server_stream) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            handshake_server(&mut server_stream).await;

            respond_attach(&mut server_stream, &initial_attach).await;
            let msg: ClientMessage = read_frame(&mut server_stream).await.expect("write input");
            let ClientMessage::Request {
                request: Request::WriteInput { pane_id, bytes },
                ..
            } = msg
            else {
                panic!("expected WriteInput");
            };
            assert_eq!(pane_id, pane1);
            let sent = String::from_utf8(bytes).expect("utf8 command");
            assert!(sent.starts_with("echo hi; printf '\\n__MUX_DONE_"));
            let marker_start = sent.find("__MUX_DONE_").expect("sentinel prefix");
            let colon_rel = sent[marker_start..].find(':').expect("sentinel colon");
            let prefix = &sent[marker_start..=(marker_start + colon_rel)];
            for (seq, bytes) in [
                (1, format!("{sent}\nhi\r\n").into_bytes()),
                (2, format!("\r\n{prefix}0__\r\n").into_bytes()),
            ] {
                write_frame(
                    &mut server_stream,
                    &ServerMessage::Event(ServerEvent::PaneOutput {
                        session_id,
                        pane_id: pane1,
                        sequence: seq,
                        bytes,
                    }),
                )
                .await
                .expect("write output");
            }

            let msg: ClientMessage = read_frame(&mut server_stream).await.expect("stage");
            let ClientMessage::Request {
                request_id,
                request:
                    Request::StageFile {
                        filename,
                        chunk,
                        done,
                        ..
                    },
            } = msg
            else {
                panic!("expected StageFile");
            };
            assert_eq!(filename, "notes.txt");
            assert_eq!(chunk, b"hello remote");
            assert!(done);
            write_frame(
                &mut server_stream,
                &ServerMessage::Response {
                    request_id,
                    response: Ok(Response::StagedFile {
                        path: PathBuf::from("/tmp/mux-staged/notes.txt"),
                    }),
                },
            )
            .await
            .expect("write staged");
        });

        let mut client = Client::connect_stream_with_hello(client_stream, ClientHello::new("ops"))
            .await
            .expect("connect");

        let ran = run_command(
            &mut client,
            SessionSelector::Name("dev".to_owned()),
            None,
            true,
            5,
            &["echo".to_owned(), "hi".to_owned()],
            false,
        )
        .await
        .expect("run");
        assert!(ran.waited);
        assert_eq!(ran.exit.as_ref().and_then(|e| e.code), Some(0));
        assert!(ran.exit.as_ref().is_some_and(|e| e.success));
        assert!(ran.output.as_deref().is_some_and(|s| s.contains("hi\r\n")));
        assert!(ran.output.as_deref().is_some_and(|s| !s.contains(":0__")));

        let dir = tempdir().expect("tempdir");
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, b"hello remote").expect("write file");
        let staged = client.stage_file_from_path(&file).await.expect("upload");
        assert_eq!(staged, PathBuf::from("/tmp/mux-staged/notes.txt"));

        server.await.expect("server");
    }
}
