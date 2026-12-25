//! Multi-host targets, transport selection, SSH Compatibility Mode planning,
//! background discovery/probing, and reconnect backoff for Mux Everywhere.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use mux_client::{Client, ClientError, TransportTarget};
use mux_hosts::{
    CatalogHost, DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_REMOTE_STDIO_COMMAND,
    DEFAULT_SERVER_ALIVE_COUNT_MAX, DEFAULT_SERVER_ALIVE_INTERVAL, HostCatalog, HostEndpoint,
    HostEntry, HostError, HostProbeState, HostRegistry, HostSource, SshCompatOptions,
    build_compat_pty_for_endpoint, discover_tailscale_peers, parse_endpoint, parse_host_uri,
    read_default_ssh_config,
};
use mux_protocol::{ErrorCode, HostInfo, SpawnCommand};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

/// Maximum concurrent host probes during background discovery.
const MAX_CONCURRENT_PROBES: usize = 6;
/// Timeout for direct TCP `muxd` probes.
const TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(2_500);
/// Timeout for SSH stdio `muxctl stdio` probes.
const SSH_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
/// Timeout for quick TCP port-22 reachability check during SSH compat probing.
const SSH_PORT_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Backoff steps for sleep/wake and network-drop reconnects: 500ms -> 1s -> 2s -> 5s.
const RECONNECT_BACKOFF_MS: [u64; 4] = [500, 1_000, 2_000, 5_000];
/// Sentinel host id used when watching the local daemon while attached to a remote host.
pub const LOCAL_HOST_ID: &str = "local";

/// Which machine a window is currently attached to.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum HostTarget {
    #[default]
    Local,
    Remote(HostEntry),
}

impl HostTarget {
    #[must_use]
    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Remote(_))
    }

    #[must_use]
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Remote(entry) => Some(entry.id.as_str()),
        }
    }

    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Local => "This Mac",
            Self::Remote(entry) => entry.label.as_str(),
        }
    }

    #[must_use]
    pub const fn ink(&self) -> Option<u8> {
        match self {
            Self::Local => None,
            Self::Remote(entry) => entry.ink,
        }
    }

    #[must_use]
    pub fn origin(&self) -> HostOrigin {
        match self {
            Self::Local => HostOrigin::Local,
            Self::Remote(entry) => HostOrigin::Remote {
                host_id: entry.id.clone(),
                host_label: entry.label.clone(),
                ink: entry.ink,
            },
        }
    }
}

/// How the active window is talking to its host.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ConnectionMode {
    /// Local Unix socket `daemon.sock`.
    #[default]
    Local,
    /// Native remote `muxd` protocol over TCP or SSH stdio.
    NativeMuxd,
    /// Dedicated local session whose panes spawn `ssh -o ControlMaster=auto`.
    CompatSsh,
}

/// Reconnect status while recovering from sleep/wake or a dropped remote link.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconnectStatus {
    pub host_label: String,
    pub attempt: u32,
    pub reason: String,
}

/// Full active host state published to the GPUI window.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActiveHostState {
    pub target: HostTarget,
    pub mode: ConnectionMode,
    pub rtt_ms: Option<u32>,
    pub host_info: Option<HostInfo>,
    pub reconnecting: Option<ReconnectStatus>,
}

impl ActiveHostState {
    #[must_use]
    pub fn local(host_info: Option<HostInfo>) -> Self {
        Self {
            target: HostTarget::Local,
            mode: ConnectionMode::Local,
            rtt_ms: None,
            host_info,
            reconnecting: None,
        }
    }

    #[must_use]
    pub fn is_remote_native(&self) -> bool {
        self.target.is_remote() && self.mode == ConnectionMode::NativeMuxd
    }

    #[must_use]
    pub fn is_compat_ssh(&self) -> bool {
        self.target.is_remote() && self.mode == ConnectionMode::CompatSsh
    }
}

/// Origin of a coding agent in the Tailnet-wide Fleet.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum HostOrigin {
    #[default]
    Local,
    Remote {
        host_id: String,
        host_label: String,
        ink: Option<u8>,
    },
}

impl HostOrigin {
    #[must_use]
    pub fn label(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Remote { host_label, .. } => Some(host_label.as_str()),
        }
    }

    #[must_use]
    pub const fn ink(&self) -> Option<u8> {
        match self {
            Self::Local => None,
            Self::Remote { ink, .. } => *ink,
        }
    }
}

/// How to connect to a remote host entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectionPlan {
    /// Attempt native `muxd` over `primary`, optionally retrying `ssh_fallback`
    /// (for Tailscale hosts whose direct TCP port is closed), and optionally
    /// falling back to interactive SSH Compatibility Mode if `muxd` is absent.
    NativeMuxd {
        primary: TransportTarget,
        ssh_fallback: Option<TransportTarget>,
        allow_compat_ssh: bool,
    },
    /// Open directly in interactive SSH Compatibility Mode (local daemon
    /// session whose panes spawn `ssh -o ControlMaster=auto`).
    CompatSshOnly,
}

/// Compute the reconnect backoff duration for 1-based `attempt`:
/// `500ms -> 1s -> 2s -> 5s` (capped at 5s).
#[must_use]
pub const fn reconnect_backoff(attempt: u32) -> Duration {
    let index = attempt.saturating_sub(1) as usize;
    let ms = if index < RECONNECT_BACKOFF_MS.len() {
        RECONNECT_BACKOFF_MS[index]
    } else {
        RECONNECT_BACKOFF_MS[RECONNECT_BACKOFF_MS.len() - 1]
    };
    Duration::from_millis(ms)
}

/// Decide whether to connect via native `muxd`, try native with SSH compat
/// fallback, or go straight to SSH Compatibility Mode.
pub fn decide_connection_plan(
    entry: &HostEntry,
    probe: Option<&HostProbeState>,
) -> Result<ConnectionPlan, HostError> {
    entry.validate()?;

    let supports_ssh_compat = matches!(
        entry.transport,
        HostEndpoint::Ssh { .. } | HostEndpoint::Tailscale { .. }
    );
    if entry.prefer_compat_ssh && supports_ssh_compat {
        return Ok(ConnectionPlan::CompatSshOnly);
    }
    if matches!(probe, Some(HostProbeState::CompatSsh { .. })) && supports_ssh_compat {
        return Ok(ConnectionPlan::CompatSshOnly);
    }

    match &entry.transport {
        HostEndpoint::MuxTcp { addr, auth_token } => Ok(ConnectionPlan::NativeMuxd {
            primary: TransportTarget::Tcp {
                addr: addr.clone(),
                auth_token: auth_token.clone(),
            },
            ssh_fallback: None,
            allow_compat_ssh: false,
        }),
        HostEndpoint::Tailscale {
            dns_name,
            ip,
            port,
            auth_token,
        } => {
            let host = ip
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| dns_name.trim_end_matches('.'));
            let addr = format_socket_addr(host, *port);
            let ssh_dest = dns_name.trim_end_matches('.').to_owned();
            let ssh_fallback = TransportTarget::SshStdio {
                destination: ssh_dest,
                ssh_args: base_stdio_ssh_args(),
                remote_command: Some(DEFAULT_REMOTE_STDIO_COMMAND.to_owned()),
            };
            Ok(ConnectionPlan::NativeMuxd {
                primary: TransportTarget::Tcp {
                    addr,
                    auth_token: auth_token.clone(),
                },
                ssh_fallback: Some(ssh_fallback),
                allow_compat_ssh: true,
            })
        }
        HostEndpoint::Ssh { .. } => {
            let primary = transport_target_for_endpoint(&entry.transport)?;
            Ok(ConnectionPlan::NativeMuxd {
                primary,
                ssh_fallback: None,
                allow_compat_ssh: true,
            })
        }
    }
}

/// Whether a failed native `muxd` connection attempt should fall back to
/// SSH Compatibility Mode instead of surfacing an error.
#[must_use]
pub fn should_fallback_to_compat_ssh(entry: &HostEntry, error: &ClientError) -> bool {
    let supports_ssh = matches!(
        entry.transport,
        HostEndpoint::Ssh { .. } | HostEndpoint::Tailscale { .. }
    );
    if !supports_ssh {
        return false;
    }
    !(matches!(error, ClientError::ProtocolMismatch { .. })
        || matches!(error, ClientError::Remote(remote) if remote.code == ErrorCode::Unauthorized))
}

/// Build the primary [`TransportTarget`] for a [`HostEndpoint`].
pub fn transport_target_for_endpoint(
    endpoint: &HostEndpoint,
) -> Result<TransportTarget, HostError> {
    endpoint.validate()?;
    match endpoint {
        HostEndpoint::MuxTcp { addr, auth_token } => Ok(TransportTarget::Tcp {
            addr: addr.clone(),
            auth_token: auth_token.clone(),
        }),
        HostEndpoint::Tailscale {
            dns_name,
            ip,
            port,
            auth_token,
        } => {
            let host = ip
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| dns_name.trim_end_matches('.'));
            Ok(TransportTarget::Tcp {
                addr: format_socket_addr(host, *port),
                auth_token: auth_token.clone(),
            })
        }
        HostEndpoint::Ssh {
            destination,
            port,
            user,
            identity_file,
            extra_args,
        } => {
            let mut ssh_args = base_stdio_ssh_args();
            if let Some(port) = port {
                ssh_args.push("-p".to_owned());
                ssh_args.push(port.to_string());
            }
            if let Some(user) = user {
                ssh_args.push("-l".to_owned());
                ssh_args.push(user.clone());
            }
            if let Some(identity) = identity_file
                && let Some(path) = identity.to_str()
            {
                ssh_args.push("-i".to_owned());
                ssh_args.push(path.to_owned());
            }
            ssh_args.extend(extra_args.iter().cloned());
            Ok(TransportTarget::SshStdio {
                destination: destination.clone(),
                ssh_args,
                remote_command: Some(DEFAULT_REMOTE_STDIO_COMMAND.to_owned()),
            })
        }
    }
}

fn base_stdio_ssh_args() -> Vec<String> {
    vec![
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        format!("ServerAliveInterval={DEFAULT_SERVER_ALIVE_INTERVAL}"),
        "-o".to_owned(),
        format!("ServerAliveCountMax={DEFAULT_SERVER_ALIVE_COUNT_MAX}"),
        "-o".to_owned(),
        format!("ConnectTimeout={DEFAULT_CONNECT_TIMEOUT_SECS}"),
    ]
}

fn format_socket_addr(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Deterministic local session name for an SSH Compatibility Mode host.
#[must_use]
pub fn compat_session_name(entry: &HostEntry) -> String {
    format!("ssh-{}", entry.id)
}

/// Build the [`SpawnCommand`] for a local daemon session in SSH Compatibility
/// Mode, using OpenSSH `ControlMaster` so splits open with zero re-auth.
pub fn build_compat_spawn_command(entry: &HostEntry, state_dir: &Path) -> Result<SpawnCommand> {
    let spec =
        build_compat_pty_for_endpoint(&entry.transport, state_dir, &SshCompatOptions::default())
            .with_context(|| format!("build SSH compatibility command for {}", entry.label))?;
    Ok(SpawnCommand {
        program: spec.program,
        args: spec.args,
        environment: Vec::new(),
    })
}

/// Parse inline add-host input from the Teleport sheet:
/// - `"alias uri"` (e.g. `studio ssh://ryan@studio`, `box mux://100.64.0.2:4800`)
/// - `"uri"` (e.g. `ssh://ryan@studio`, `ryan@studio`, `box.ts.net`)
pub fn parse_inline_host_input(input: &str) -> Result<HostEntry, HostError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(HostError::InvalidInput(
            "enter alias uri (e.g. studio ssh://ryan@studio)".to_owned(),
        ));
    }
    let parts = trimmed.split_whitespace().collect::<Vec<_>>();
    match parts.as_slice() {
        [single] => parse_host_uri(single),
        [alias, uri] => {
            let endpoint = parse_endpoint(uri)?;
            let entry = HostEntry {
                id: (*alias).to_owned(),
                label: (*alias).to_owned(),
                transport: endpoint,
                ink: None,
                source: HostSource::Saved,
                prefer_compat_ssh: false,
            };
            entry.validate()?;
            Ok(entry)
        }
        _ => Err(HostError::InvalidInput(
            "expected 'alias uri' or a single host URI".to_owned(),
        )),
    }
}

/// Resolve a `--host <alias|uri>` CLI argument against the discovered catalog,
/// falling back to parsing a direct host URI or bare SSH destination.
pub fn resolve_cli_host(spec: &str, catalog: &HostCatalog) -> Result<HostEntry, HostError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(HostError::InvalidInput(
            "--host value must not be empty".to_owned(),
        ));
    }
    if let Some(found) = catalog.hosts.iter().find(|host| {
        host.entry.id.eq_ignore_ascii_case(trimmed)
            || host.entry.label.eq_ignore_ascii_case(trimmed)
            || host.tailscale.as_ref().is_some_and(|ts| {
                ts.host_name.eq_ignore_ascii_case(trimmed)
                    || ts
                        .dns_name
                        .trim_end_matches('.')
                        .eq_ignore_ascii_case(trimmed.trim_end_matches('.'))
            })
    }) {
        return Ok(found.entry.clone());
    }
    parse_host_uri(trimmed)
}

/// Spawn a new Mux window targeting `host_spec` (`--host <alias|uri>`).
pub fn spawn_window_for_host(host_spec: &str, state_dir: Option<&Path>) -> Result<()> {
    let executable = std::env::current_exe().context("resolve mux executable")?;
    let mut command = Command::new(executable);
    command.arg("--host").arg(host_spec);
    if let Some(dir) = state_dir {
        command.arg("--state-dir").arg(dir);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("open new Mux window for {host_spec}"))?;
    Ok(())
}

/// Load saved hosts, `~/.ssh/config`, and `tailscale status --json` into a
/// merged [`HostCatalog`]. Blocking I/O; call on a blocking thread.
#[must_use]
pub fn discover_catalog_blocking(state_dir: &Path) -> HostCatalog {
    let saved = HostRegistry::load(state_dir)
        .map(|registry| registry.hosts)
        .unwrap_or_default();
    let ssh_config = read_default_ssh_config();
    let tailscale = discover_tailscale_peers();
    HostCatalog::merge(&saved, &tailscale, &ssh_config)
}

/// Probe every host in `catalog` concurrently with bounded concurrency and
/// short timeouts, updating probe states and re-sorting by priority.
pub async fn probe_catalog(mut catalog: HostCatalog) -> HostCatalog {
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_PROBES));
    let mut handles = Vec::with_capacity(catalog.hosts.len());

    for host in &catalog.hosts {
        let permit_sem = Arc::clone(&semaphore);
        let host_clone = host.clone();
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = permit_sem.acquire_owned().await else {
                return (host_clone.entry.id, HostProbeState::Unknown);
            };
            let state = probe_single_host(&host_clone).await;
            (host_clone.entry.id, state)
        }));
    }

    for handle in handles {
        if let Ok((host_id, state)) = handle.await {
            catalog.update_probe(&host_id, state);
        }
    }
    catalog.sort();
    catalog
}

/// Probe a single host for native `muxd`, SSH Compatibility Mode, auth/version
/// status, or offline state.
async fn probe_single_host(host: &CatalogHost) -> HostProbeState {
    if let Some(ts) = &host.tailscale
        && !ts.online
        && host.entry.source == HostSource::Tailscale
    {
        return HostProbeState::Offline {
            reason: "tailscale peer offline".to_owned(),
        };
    }

    if host.entry.prefer_compat_ssh {
        return probe_compat_ssh_reachability(host).await;
    }

    match &host.entry.transport {
        HostEndpoint::MuxTcp { .. } => {
            let Ok(target) = transport_target_for_endpoint(&host.entry.transport) else {
                return HostProbeState::Offline {
                    reason: "invalid TCP endpoint".to_owned(),
                };
            };
            probe_native_target(&target, TCP_PROBE_TIMEOUT).await
        }
        HostEndpoint::Tailscale { .. } => {
            let Ok(target) = transport_target_for_endpoint(&host.entry.transport) else {
                return HostProbeState::Offline {
                    reason: "invalid Tailscale endpoint".to_owned(),
                };
            };
            let primary = probe_native_target(&target, TCP_PROBE_TIMEOUT).await;
            if primary.is_reachable() {
                return primary;
            }
            // Fall back to SSH compat reachability check on Tailnet peer port 22.
            probe_compat_ssh_reachability(host).await
        }
        HostEndpoint::Ssh { .. } => {
            let Ok(target) = transport_target_for_endpoint(&host.entry.transport) else {
                return HostProbeState::Offline {
                    reason: "invalid SSH endpoint".to_owned(),
                };
            };
            let primary = probe_native_target(&target, SSH_PROBE_TIMEOUT).await;
            if primary.is_reachable() {
                return primary;
            }
            probe_compat_ssh_reachability(host).await
        }
    }
}

async fn probe_native_target(target: &TransportTarget, timeout: Duration) -> HostProbeState {
    let started = Instant::now();
    let connected =
        tokio::time::timeout(timeout, Client::connect_target(target, "mux-probe")).await;
    let Ok(result) = connected else {
        return HostProbeState::Offline {
            reason: "timed out".to_owned(),
        };
    };
    let mut client = match result {
        Ok(client) => client,
        Err(ClientError::ProtocolMismatch { client, server, .. }) => {
            return HostProbeState::ProtocolMismatch {
                client: u32::from(client),
                server: u32::from(server),
            };
        }
        Err(ClientError::Remote(remote)) if remote.code == ErrorCode::Unauthorized => {
            return HostProbeState::AuthRequired;
        }
        Err(error) => {
            return HostProbeState::Offline {
                reason: error.to_string(),
            };
        }
    };

    let rtt_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
    let host_info = client.host_info().clone();
    let sessions = tokio::time::timeout(timeout, client.list_sessions())
        .await
        .ok()
        .and_then(Result::ok)
        .map_or(0, |list| u32::try_from(list.len()).unwrap_or(u32::MAX));
    let waiting_agents = tokio::time::timeout(timeout, client.list_fleet())
        .await
        .ok()
        .and_then(Result::ok)
        .map_or(0, |fleet| {
            u32::try_from(
                fleet
                    .iter()
                    .filter(|agent| agent.state.wants_user())
                    .count(),
            )
            .unwrap_or(u32::MAX)
        });

    HostProbeState::NativeMuxd {
        rtt_ms,
        sessions,
        waiting_agents,
        host_id: host_info.host_id,
        hostname: host_info.hostname,
        os: host_info.os,
        arch: host_info.arch,
        protocol_version: u32::from(mux_protocol::PROTOCOL_VERSION),
    }
}

async fn probe_compat_ssh_reachability(host: &CatalogHost) -> HostProbeState {
    let (tcp_host, port) = match &host.entry.transport {
        HostEndpoint::Ssh {
            destination, port, ..
        } => {
            let resolved_host = host
                .ssh_config
                .as_ref()
                .and_then(|cfg| cfg.hostname.as_deref())
                .unwrap_or_else(|| {
                    destination
                        .rsplit_once('@')
                        .map_or(destination.as_str(), |(_, h)| h)
                });
            let resolved_port = port
                .or_else(|| host.ssh_config.as_ref().and_then(|cfg| cfg.port))
                .unwrap_or(22);
            (resolved_host.to_owned(), resolved_port)
        }
        HostEndpoint::Tailscale { dns_name, ip, .. } => {
            let target_host = ip
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| dns_name.trim_end_matches('.'));
            (target_host.to_owned(), 22)
        }
        HostEndpoint::MuxTcp { .. } => {
            return HostProbeState::Offline {
                reason: "unreachable".to_owned(),
            };
        }
    };

    let addr = format_socket_addr(&tcp_host, port);
    let started = Instant::now();
    match tokio::time::timeout(SSH_PORT_PROBE_TIMEOUT, TcpStream::connect(&addr)).await {
        Ok(Ok(_stream)) => HostProbeState::CompatSsh {
            rtt_ms: u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX),
        },
        Ok(Err(error)) => HostProbeState::Offline {
            reason: error.to_string(),
        },
        Err(_) => HostProbeState::Offline {
            reason: "timed out".to_owned(),
        },
    }
}

/// Extract a concise error summary for strip/status display.
#[must_use]
pub fn compact_error_reason(error: &anyhow::Error) -> String {
    let text = error.to_string();
    let first_line = text.lines().next().unwrap_or(&text).trim();
    if first_line.chars().count() > 72 {
        let mut cut = first_line.chars().take(71).collect::<String>();
        cut.push('…');
        cut
    } else {
        first_line.to_owned()
    }
}

/// Parse `--host <value>` from process arguments if provided.
#[must_use]
pub fn parse_cli_host_arg() -> Option<String> {
    parse_cli_host_from_iter(std::env::args().skip(1))
}

/// Pure helper to parse `--host <value>` or `--host=<value>` from an arg iterator.
#[must_use]
pub fn parse_cli_host_from_iter<I>(mut arguments: I) -> Option<String>
where
    I: Iterator<Item = String>,
{
    while let Some(argument) = arguments.next() {
        if argument == "--host" {
            return arguments.next().filter(|value| !value.trim().is_empty());
        }
        if let Some(value) = argument.strip_prefix("--host=") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Save a host entry to `hosts.json` and return the updated entry.
pub fn save_host_entry(state_dir: &Path, entry: HostEntry) -> Result<HostEntry> {
    let mut registry =
        HostRegistry::load(state_dir).map_err(|error| anyhow!("load host registry: {error}"))?;
    registry
        .upsert(entry.clone())
        .map_err(|error| anyhow!("{error}"))?;
    registry
        .save(state_dir)
        .map_err(|error| anyhow!("save host registry: {error}"))?;
    Ok(entry)
}

/// Remove a saved host entry from `hosts.json`.
pub fn remove_host_entry(state_dir: &Path, id: &str) -> Result<Option<HostEntry>> {
    let mut registry =
        HostRegistry::load(state_dir).map_err(|error| anyhow!("load host registry: {error}"))?;
    let removed = registry.remove(id);
    if removed.is_some() {
        registry
            .save(state_dir)
            .map_err(|error| anyhow!("save host registry: {error}"))?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_hosts::{TailscaleDiscovery, TailscaleNode};
    use mux_protocol::RemoteError;

    fn sample_ssh_entry(prefer_compat_ssh: bool) -> HostEntry {
        HostEntry {
            id: "studio".to_owned(),
            label: "studio".to_owned(),
            transport: HostEndpoint::Ssh {
                destination: "ryan@studio".to_owned(),
                port: Some(2222),
                user: None,
                identity_file: None,
                extra_args: Vec::new(),
            },
            ink: Some(2),
            source: HostSource::Saved,
            prefer_compat_ssh,
        }
    }

    #[test]
    fn ssh_compat_fallback_selection_respects_preference_probe_and_transport() {
        let prefer = sample_ssh_entry(true);
        assert_eq!(
            decide_connection_plan(&prefer, None).expect("plan"),
            ConnectionPlan::CompatSshOnly
        );

        let native_ssh = sample_ssh_entry(false);
        assert_eq!(
            decide_connection_plan(&native_ssh, Some(&HostProbeState::CompatSsh { rtt_ms: 12 }))
                .expect("compat probe plan"),
            ConnectionPlan::CompatSshOnly
        );

        match decide_connection_plan(&native_ssh, None).expect("ssh native plan") {
            ConnectionPlan::NativeMuxd {
                primary,
                ssh_fallback,
                allow_compat_ssh,
            } => {
                assert!(matches!(primary, TransportTarget::SshStdio { .. }));
                assert!(ssh_fallback.is_none());
                assert!(allow_compat_ssh);
            }
            ConnectionPlan::CompatSshOnly => panic!("expected native muxd plan with fallback"),
        }

        let tcp_entry = parse_host_uri("mux://100.64.0.2:4800").expect("tcp entry");
        match decide_connection_plan(&tcp_entry, None).expect("tcp plan") {
            ConnectionPlan::NativeMuxd {
                primary,
                ssh_fallback,
                allow_compat_ssh,
            } => {
                assert!(matches!(primary, TransportTarget::Tcp { .. }));
                assert!(ssh_fallback.is_none());
                assert!(!allow_compat_ssh);
            }
            ConnectionPlan::CompatSshOnly => panic!("mux tcp should never select ssh compat"),
        }
    }

    #[test]
    fn compat_fallback_error_classification_rejects_auth_and_protocol_mismatch() {
        let ssh_entry = sample_ssh_entry(false);
        assert!(should_fallback_to_compat_ssh(
            &ssh_entry,
            &ClientError::ExpectedHello
        ));
        assert!(should_fallback_to_compat_ssh(
            &ssh_entry,
            &ClientError::Transport("muxctl: command not found".to_owned())
        ));
        assert!(!should_fallback_to_compat_ssh(
            &ssh_entry,
            &ClientError::ProtocolMismatch {
                client: 13,
                server: 12,
                daemon_pid: 42,
            }
        ));
        assert!(!should_fallback_to_compat_ssh(
            &ssh_entry,
            &ClientError::Remote(RemoteError::new(ErrorCode::Unauthorized, "bad token"))
        ));

        let tcp_entry = parse_host_uri("mux://100.64.0.2:4800").expect("tcp entry");
        assert!(!should_fallback_to_compat_ssh(
            &tcp_entry,
            &ClientError::ExpectedHello
        ));
    }

    #[test]
    fn inline_host_input_parses_alias_uri_and_single_uri() {
        let entry = parse_inline_host_input("studio ssh://ryan@studio.local").expect("alias uri");
        assert_eq!(entry.id, "studio");
        assert_eq!(entry.label, "studio");
        assert!(matches!(entry.transport, HostEndpoint::Ssh { .. }));

        let tcp = parse_inline_host_input("box mux://100.64.0.2:4800").expect("tcp alias uri");
        assert_eq!(tcp.id, "box");
        assert_eq!(
            tcp.transport,
            HostEndpoint::MuxTcp {
                addr: "100.64.0.2:4800".to_owned(),
                auth_token: None,
            }
        );

        let single = parse_inline_host_input("ssh://ryan@devbox").expect("single uri");
        assert_eq!(single.id, "devbox");

        assert!(parse_inline_host_input("").is_err());
        assert!(parse_inline_host_input("a b c").is_err());
    }

    #[test]
    fn cli_host_arg_and_catalog_resolution_work() {
        assert_eq!(
            parse_cli_host_from_iter(["--host".to_owned(), "studio".to_owned()].into_iter()),
            Some("studio".to_owned())
        );
        assert_eq!(
            parse_cli_host_from_iter(["--host=mux://100.64.0.2:4800".to_owned()].into_iter()),
            Some("mux://100.64.0.2:4800".to_owned())
        );
        assert_eq!(
            parse_cli_host_from_iter(["--state-dir".to_owned(), "/tmp/x".to_owned()].into_iter()),
            None
        );

        let saved = vec![sample_ssh_entry(false)];
        let discovery = TailscaleDiscovery {
            available: true,
            backend_state: Some("Running".to_owned()),
            self_node: None,
            tailnet_domain: Some("tail.ts.net".to_owned()),
            peers: vec![TailscaleNode {
                id: "node-1".to_owned(),
                host_name: "gpu-box".to_owned(),
                dns_name: "gpu-box.tail.ts.net".to_owned(),
                tailscale_ips: vec!["100.64.0.9".to_owned()],
                ipv4: Some("100.64.0.9".to_owned()),
                ipv6: None,
                os: "linux".to_owned(),
                online: true,
                active: true,
                exit_node: false,
                exit_node_option: false,
                is_self: false,
                tags: Vec::new(),
                last_seen: None,
            }],
        };
        let catalog = HostCatalog::merge(&saved, &discovery, &[]);
        assert_eq!(
            resolve_cli_host("studio", &catalog).expect("saved").id,
            "studio"
        );
        assert_eq!(
            resolve_cli_host("gpu-box", &catalog).expect("tailnet").id,
            "gpu-box"
        );
        assert_eq!(
            resolve_cli_host("mux://100.64.0.2:4800", &catalog)
                .expect("uri")
                .to_uri(),
            "mux://100.64.0.2:4800"
        );
    }

    #[test]
    fn reconnect_backoff_follows_500ms_1s_2s_5s_schedule() {
        assert_eq!(reconnect_backoff(1), Duration::from_millis(500));
        assert_eq!(reconnect_backoff(2), Duration::from_secs(1));
        assert_eq!(reconnect_backoff(3), Duration::from_secs(2));
        assert_eq!(reconnect_backoff(4), Duration::from_secs(5));
        assert_eq!(reconnect_backoff(9), Duration::from_secs(5));
    }
}
