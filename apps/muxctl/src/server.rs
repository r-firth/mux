//! `muxctl server status|token`: inspect local daemon network/auth state and
//! create or rotate `<state_dir>/server-token` with mode `0600`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use clap::Subcommand;
use mux_client::Client;
use mux_protocol::{HostInfo, ListeningPort};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// File name inside `state_dir` holding the local daemon TCP bearer token.
pub const SERVER_TOKEN_FILE: &str = "server-token";

/// Optional daemon-written network listener metadata file inside `state_dir`.
const SERVER_INFO_FILE: &str = "server.json";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Subcommand)]
pub enum ServerCommand {
    /// Show local daemon status, host info, token configuration, and network metadata.
    Status,
    /// Print `<state_dir>/server-token` (creating it with mode 0600 if absent),
    /// or rotate it with `--rotate`.
    Token {
        /// Generate a fresh random bearer token and overwrite `<state_dir>/server-token`.
        #[arg(long)]
        rotate: bool,
    },
}

/// Optional network listener metadata persisted by `muxd` in `<state_dir>/server.json`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct DaemonNetworkInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_listen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_listen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_dns: Option<String>,
}

/// Structured status output for `muxctl server status` (never includes raw token).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ServerStatusOutput {
    pub state_dir: PathBuf,
    pub socket_path: PathBuf,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon_pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_info: Option<HostInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<usize>,
    pub listening_ports: Vec<ListeningPort>,
    pub token_path: PathBuf,
    pub token_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<DaemonNetworkInfo>,
}

/// Structured output for `muxctl server token`.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct ServerTokenOutput {
    pub token_path: PathBuf,
    pub token: String,
    pub created: bool,
    pub rotated: bool,
}

impl std::fmt::Debug for ServerTokenOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerTokenOutput")
            .field("token_path", &self.token_path)
            .field("token", &"[REDACTED]")
            .field("created", &self.created)
            .field("rotated", &self.rotated)
            .finish()
    }
}

pub async fn run(
    command: Option<ServerCommand>,
    state_dir: &Path,
    socket_path: &Path,
    json: bool,
) -> Result<()> {
    match command.unwrap_or(ServerCommand::Status) {
        ServerCommand::Status => {
            let status = collect_status(state_dir, socket_path).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print_status(&status);
            }
        }
        ServerCommand::Token { rotate } => {
            let result = ensure_or_rotate_token(state_dir, rotate)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                println!("{}", result.token);
            }
        }
    }
    Ok(())
}

/// Gather local daemon status without leaking any secret token contents.
pub async fn collect_status(state_dir: &Path, socket_path: &Path) -> ServerStatusOutput {
    let token_path = state_dir.join(SERVER_TOKEN_FILE);
    let (token_configured, token_mode) = inspect_token_file(&token_path);
    let network = read_network_info(state_dir);

    match Client::connect(socket_path, "muxctl-server-status").await {
        Ok(mut client) => {
            let daemon_pid = Some(client.daemon_pid());
            let host_info = Some(client.host_info().clone());
            let sessions = client.list_sessions().await.ok().map(|list| list.len());
            let listening_ports = client.list_listening_ports().await.unwrap_or_default();
            ServerStatusOutput {
                state_dir: state_dir.to_path_buf(),
                socket_path: socket_path.to_path_buf(),
                running: true,
                daemon_pid,
                host_info,
                sessions,
                listening_ports,
                token_path,
                token_configured,
                token_mode,
                network,
            }
        }
        Err(_) => ServerStatusOutput {
            state_dir: state_dir.to_path_buf(),
            socket_path: socket_path.to_path_buf(),
            running: false,
            daemon_pid: None,
            host_info: None,
            sessions: None,
            listening_ports: Vec::new(),
            token_path,
            token_configured,
            token_mode,
            network,
        },
    }
}

/// Read `<state_dir>/server-token`, or generate and atomically write a new
/// 256-bit random hex token with mode `0600` when missing or `rotate == true`.
pub fn ensure_or_rotate_token(state_dir: &Path, rotate: bool) -> Result<ServerTokenOutput> {
    let token_path = state_dir.join(SERVER_TOKEN_FILE);
    let existed = token_path.exists();

    if !rotate && existed {
        let existing = fs::read_to_string(&token_path)
            .with_context(|| format!("read {}", token_path.display()))?;
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return Ok(ServerTokenOutput {
                token_path,
                token: trimmed.to_owned(),
                created: false,
                rotated: false,
            });
        }
    }

    fs::create_dir_all(state_dir)
        .with_context(|| format!("create state directory {}", state_dir.display()))?;
    let token = generate_bearer_token();
    let payload = format!("{token}\n");
    write_private_atomic(state_dir, &token_path, payload.as_bytes())?;

    Ok(ServerTokenOutput {
        token_path,
        token,
        created: !existed,
        rotated: rotate && existed,
    })
}

/// Generate a 256-bit random lowercase hex bearer token using OS CSPRNG via UUID v4.
#[must_use]
pub fn generate_bearer_token() -> String {
    let part_a = Uuid::new_v4().simple();
    let part_b = Uuid::new_v4().simple();
    format!("{part_a}{part_b}")
}

fn write_private_atomic(state_dir: &Path, destination: &Path, bytes: &[u8]) -> Result<()> {
    let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = state_dir.join(format!(
        ".{SERVER_TOKEN_FILE}.tmp.{}.{sequence}",
        std::process::id()
    ));

    let write_res = (|| -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    })();

    if let Err(error) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(error)
            .with_context(|| format!("write temporary token {}", temp_path.display()));
    }

    if let Err(error) = fs::rename(&temp_path, destination) {
        let _ = fs::remove_file(&temp_path);
        return Err(error).with_context(|| format!("install token at {}", destination.display()));
    }

    Ok(())
}

fn inspect_token_file(path: &Path) -> (bool, Option<String>) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (false, None);
    };
    let configured = !raw.trim().is_empty();
    #[cfg(unix)]
    let mode = fs::metadata(path).ok().map(|meta| {
        use std::os::unix::fs::PermissionsExt as _;
        format!("{:04o}", meta.permissions().mode() & 0o777)
    });
    #[cfg(not(unix))]
    let mode = None;
    (configured, mode)
}

fn read_network_info(state_dir: &Path) -> Option<DaemonNetworkInfo> {
    let raw = fs::read(state_dir.join(SERVER_INFO_FILE)).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn print_status(status: &ServerStatusOutput) {
    println!(
        "daemon      {}",
        if status.running { "running" } else { "stopped" }
    );
    if let Some(pid) = status.daemon_pid {
        println!("pid         {pid}");
    }
    if let Some(ref info) = status.host_info {
        println!(
            "host        {} ({}/{}, mux {})",
            info.hostname, info.os, info.arch, info.mux_version
        );
    }
    if let Some(sessions) = status.sessions {
        println!("sessions    {sessions}");
    }
    println!("socket      {}", status.socket_path.display());
    println!(
        "token       {} ({}{})",
        if status.token_configured {
            "configured"
        } else {
            "not configured"
        },
        status.token_path.display(),
        status
            .token_mode
            .as_deref()
            .map(|mode| format!(", mode {mode}"))
            .unwrap_or_default()
    );
    if let Some(ref net) = status.network {
        if let Some(ref tcp) = net.tcp_listen {
            println!("tcp         {tcp}");
        }
        if let Some(ref web) = net.web_listen {
            println!("web         {web}");
        }
        if let Some(ref dns) = net.tailscale_dns {
            println!("tailscale   {dns}");
        } else if let Some(ref ip) = net.tailscale_ip {
            println!("tailscale   {ip}");
        }
    }
    if !status.listening_ports.is_empty() {
        let ports: Vec<String> = status
            .listening_ports
            .iter()
            .map(|p| format!("{}:{}", p.bind_addr, p.port))
            .collect();
        println!("ports       {}", ports.join(", "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn token_is_created_with_0600_mode_and_rotated_on_request() {
        let dir = tempdir().expect("tempdir");

        let first = ensure_or_rotate_token(dir.path(), false).expect("create token");
        assert!(first.created);
        assert!(!first.rotated);
        assert_eq!(first.token.len(), 64);
        assert!(first.token.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!format!("{first:?}").contains(&first.token));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&first.token_path)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Reading again returns the exact same token without rotating.
        let second = ensure_or_rotate_token(dir.path(), false).expect("read token");
        assert!(!second.created);
        assert!(!second.rotated);
        assert_eq!(second.token, first.token);

        // Rotating produces a distinct token and keeps mode 0600.
        let rotated = ensure_or_rotate_token(dir.path(), true).expect("rotate token");
        assert!(!rotated.created);
        assert!(rotated.rotated);
        assert_ne!(rotated.token, first.token);
        assert_eq!(rotated.token.len(), 64);
    }

    #[tokio::test]
    async fn status_reports_stopped_daemon_and_never_leaks_token() {
        let dir = tempdir().expect("tempdir");
        let token = ensure_or_rotate_token(dir.path(), false).expect("create token");
        let status = collect_status(dir.path(), &dir.path().join("daemon.sock")).await;

        assert!(!status.running);
        assert!(status.token_configured);
        #[cfg(unix)]
        assert_eq!(status.token_mode.as_deref(), Some("0600"));

        let serialized = serde_json::to_string(&status).expect("serialize");
        assert!(!serialized.contains(&token.token));
    }

    #[test]
    fn reads_daemon_server_metadata_json_schema_exactly() {
        let dir = tempdir().expect("tempdir");
        let daemon_json = r#"{
  "pid": 4242,
  "host_id": "550e8400-e29b-41d4-a716-446655440000",
  "hostname": "studio.local",
  "tcp_listen": "100.64.0.5:4800",
  "web_listen": "100.64.0.5:4801"
}"#;
        fs::write(dir.path().join(SERVER_INFO_FILE), daemon_json).expect("write server.json");
        let parsed = read_network_info(dir.path()).expect("parse server.json");
        assert_eq!(parsed.pid, Some(4242));
        assert_eq!(
            parsed.host_id.as_deref(),
            Some("550e8400-e29b-41d4-a716-446655440000")
        );
        assert_eq!(parsed.hostname.as_deref(), Some("studio.local"));
        assert_eq!(parsed.tcp_listen.as_deref(), Some("100.64.0.5:4800"));
        assert_eq!(parsed.web_listen.as_deref(), Some("100.64.0.5:4801"));

        let null_listeners = r#"{
  "pid": 99,
  "host_id": "h1",
  "hostname": "mac",
  "tcp_listen": null,
  "web_listen": null
}"#;
        fs::write(dir.path().join(SERVER_INFO_FILE), null_listeners).expect("write null listeners");
        let parsed_null = read_network_info(dir.path()).expect("parse null listeners");
        assert_eq!(parsed_null.pid, Some(99));
        assert_eq!(parsed_null.tcp_listen, None);
        assert_eq!(parsed_null.web_listen, None);
    }
}
