//! Async client transports (Unix domain socket, TCP, SSH stdio, and generic
//! `AsyncRead + AsyncWrite` streams).

use std::fmt;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use crate::ClientError;

const DEFAULT_SSH_REMOTE_COMMAND: &str = "muxctl stdio";
const MAX_CAPTURED_STDERR_BYTES: usize = 4096;

pub(crate) type BoxedReader = Pin<Box<dyn AsyncRead + Send>>;
pub(crate) type BoxedWriter = Pin<Box<dyn AsyncWrite + Send>>;

/// Where a [`crate::Client`] connects to reach a Mux daemon.
#[derive(Clone, Eq, PartialEq)]
pub enum TransportTarget {
    /// Local Unix domain socket (default for same-host `muxd`).
    Unix(PathBuf),
    /// Direct TCP connection (e.g. Tailnet or loopback) with an optional
    /// bearer token sent in [`mux_protocol::ClientHello::auth_token`].
    Tcp {
        addr: String,
        auth_token: Option<String>,
    },
    /// Framed protocol tunneled over an SSH child process's stdin and stdout
    /// (`ssh -T -e none [ssh_args...] -- <destination> <remote_command>`).
    SshStdio {
        destination: String,
        ssh_args: Vec<String>,
        remote_command: Option<String>,
    },
}

impl TransportTarget {
    /// Optional bearer token associated with this transport target.
    #[must_use]
    pub fn auth_token(&self) -> Option<&str> {
        match self {
            Self::Tcp { auth_token, .. } => auth_token.as_deref(),
            Self::Unix(_) | Self::SshStdio { .. } => None,
        }
    }
}

impl fmt::Debug for TransportTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unix(path) => f.debug_tuple("Unix").field(path).finish(),
            Self::Tcp { addr, auth_token } => f
                .debug_struct("Tcp")
                .field("addr", addr)
                .field("auth_token", &auth_token.as_ref().map(|_| "[REDACTED]"))
                .finish(),
            Self::SshStdio {
                destination,
                ssh_args,
                remote_command,
            } => f
                .debug_struct("SshStdio")
                .field("destination", destination)
                .field("ssh_args", ssh_args)
                .field("remote_command", remote_command)
                .finish(),
        }
    }
}

/// Owns a spawned stdio transport child process (e.g. `ssh`) and kills it when
/// the client disconnects or drops.
pub(crate) struct ChildGuard {
    _child: Child,
    stderr_buffer: Arc<Mutex<Vec<u8>>>,
    stderr_task: Option<JoinHandle<()>>,
}

impl ChildGuard {
    pub(crate) async fn finish_stderr(&mut self) -> String {
        if let Some(task) = self.stderr_task.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(50), task).await;
        }
        let guard = self
            .stderr_buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        String::from_utf8_lossy(&guard).trim().to_owned()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

pub(crate) struct TransportConnection {
    pub(crate) reader: BoxedReader,
    pub(crate) writer: BoxedWriter,
    pub(crate) child: Option<ChildGuard>,
}

/// Validate SSH destination, extra arguments, and remote command to prevent
/// SSH flag injection (such as `-oProxyCommand=...` passed as a destination)
/// and NUL/newline injection.
pub fn validate_ssh_target(
    destination: &str,
    ssh_args: &[String],
    remote_command: Option<&str>,
) -> Result<(), ClientError> {
    if destination.is_empty() {
        return Err(ClientError::InvalidTransport(
            "SSH destination must not be empty".to_owned(),
        ));
    }
    if destination.starts_with('-') {
        return Err(ClientError::InvalidTransport(
            "SSH destination must not begin with '-'".to_owned(),
        ));
    }
    if destination
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(ClientError::InvalidTransport(
            "SSH destination must not contain whitespace or control characters".to_owned(),
        ));
    }
    for arg in ssh_args {
        if arg == "--" {
            return Err(ClientError::InvalidTransport(
                "ssh_args must not contain '--'".to_owned(),
            ));
        }
        if arg.chars().any(char::is_control) {
            return Err(ClientError::InvalidTransport(
                "ssh_args must not contain control characters".to_owned(),
            ));
        }
    }
    if let Some(command) = remote_command {
        if command.trim().is_empty() {
            return Err(ClientError::InvalidTransport(
                "SSH remote command must not be blank".to_owned(),
            ));
        }
        if command.chars().any(char::is_control) {
            return Err(ClientError::InvalidTransport(
                "SSH remote command must not contain control characters".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Build the `ssh` command for an [`TransportTarget::SshStdio`] target after
/// validating against option/control-character injection.
pub fn build_ssh_command(
    destination: &str,
    ssh_args: &[String],
    remote_command: Option<&str>,
) -> Result<Command, ClientError> {
    validate_ssh_target(destination, ssh_args, remote_command)?;
    let remote_cmd = remote_command.unwrap_or(DEFAULT_SSH_REMOTE_COMMAND);
    let mut command = Command::new("ssh");
    command
        .arg("-T")
        .arg("-e")
        .arg("none")
        .args(ssh_args)
        .arg("--")
        .arg(destination)
        .arg(remote_cmd);
    Ok(command)
}

pub(crate) async fn connect_transport(
    target: &TransportTarget,
) -> Result<TransportConnection, ClientError> {
    match target {
        TransportTarget::Unix(path) => {
            let stream = UnixStream::connect(path).await?;
            let (reader, writer) = stream.into_split();
            Ok(TransportConnection {
                reader: Box::pin(reader),
                writer: Box::pin(writer),
                child: None,
            })
        }
        TransportTarget::Tcp { addr, .. } => {
            if addr.trim().is_empty() {
                return Err(ClientError::InvalidTransport(
                    "TCP address must not be empty".to_owned(),
                ));
            }
            let stream = TcpStream::connect(addr).await?;
            // Interactive terminal keystrokes and tunnel packets should not
            // stall behind Nagle buffering.
            let _ = stream.set_nodelay(true);
            let (reader, writer) = stream.into_split();
            Ok(TransportConnection {
                reader: Box::pin(reader),
                writer: Box::pin(writer),
                child: None,
            })
        }
        TransportTarget::SshStdio {
            destination,
            ssh_args,
            remote_command,
        } => {
            let command = build_ssh_command(destination, ssh_args, remote_command.as_deref())?;
            connect_child_command(command)
        }
    }
}

pub(crate) fn connect_child_command(
    mut command: Command,
) -> Result<TransportConnection, ClientError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let stdin = child.stdin.take().ok_or_else(|| {
        ClientError::Transport("spawned stdio transport did not expose stdin".to_owned())
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        ClientError::Transport("spawned stdio transport did not expose stdout".to_owned())
    })?;
    let stderr_buffer = Arc::new(Mutex::new(Vec::new()));
    let stderr_task = child.stderr.take().map(|mut stderr| {
        let buffer = Arc::clone(&stderr_buffer);
        tokio::spawn(async move {
            let mut scratch = [0_u8; 512];
            loop {
                match stderr.read(&mut scratch).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let mut guard = buffer
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let remaining = MAX_CAPTURED_STDERR_BYTES.saturating_sub(guard.len());
                        if remaining > 0 {
                            let take = count.min(remaining);
                            guard.extend_from_slice(&scratch[..take]);
                        }
                    }
                }
            }
        })
    });

    Ok(TransportConnection {
        reader: Box::pin(stdout),
        writer: Box::pin(stdin),
        child: Some(ChildGuard {
            _child: child,
            stderr_buffer,
            stderr_task,
        }),
    })
}
