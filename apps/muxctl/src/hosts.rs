//! `muxctl hosts`: manage saved hosts, discover Tailnet and `~/.ssh/config`
//! hosts, and ping native `muxd` endpoints.

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use mux_client::{Client, ClientError, TransportTarget};
use mux_hosts::{
    CatalogHost, HostCatalog, HostEndpoint, HostEntry, HostRegistry, HostSource, SshConfigHost,
    TailscaleDiscovery, TailscaleMetadata, TailscaleNode, discover_tailscale_peers, parse_endpoint,
    read_default_ssh_config,
};
use mux_protocol::{ErrorCode, HostInfo};
use serde::{Deserialize, Serialize};

use crate::target::{resolve_target, validate_host_flag};

#[derive(Debug, Subcommand)]
pub enum HostsCommand {
    /// List merged hosts from saved registry, Tailscale, and `~/.ssh/config`.
    Ls,
    /// Save or update a host alias in `<state_dir>/hosts.json` (mode 0600).
    Add {
        /// Stable alias / identifier for this host (e.g. `studio`).
        alias: String,
        /// Target URI (`ssh://...`, `mux://...`, `tailscale://...`, or bare host).
        uri: String,
        /// Optional human-friendly display label.
        #[arg(long)]
        label: Option<String>,
        /// Optional bearer authentication token (for `mux://` or `tailscale://`).
        #[arg(long)]
        token: Option<String>,
        /// Optional tab ink index (`0..3`: Peach, Rose, Teal, Gold).
        #[arg(long)]
        ink: Option<u8>,
        /// Prefer interactive SSH Compatibility Mode over native `muxd`.
        #[arg(long)]
        compat_ssh: bool,
    },
    /// Remove a saved host alias from `<state_dir>/hosts.json`.
    Rm {
        /// Alias of the saved host to remove.
        alias: String,
    },
    /// Run Tailscale peer discovery and summarize `~/.ssh/config`.
    Discover,
    /// Connect to a target host, run `health`, and report RTT, `HostInfo`,
    /// session count, and waiting agent count.
    Ping {
        /// Saved alias, Tailscale peer, `~/.ssh/config` alias, or URI.
        target: String,
    },
}

/// Redacted, JSON-safe host view (never exposes `auth_token`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostView {
    pub id: String,
    pub label: String,
    pub uri: String,
    pub source: HostSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ink: Option<u8>,
    pub prefer_compat_ssh: bool,
    pub has_auth_token: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<TailscaleMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_config: Option<SshConfigHost>,
}

impl HostView {
    #[must_use]
    pub fn from_entry(entry: &HostEntry) -> Self {
        Self {
            id: entry.id.clone(),
            label: entry.label.clone(),
            uri: entry.to_uri(),
            source: entry.source,
            ink: entry.ink,
            prefer_compat_ssh: entry.prefer_compat_ssh,
            has_auth_token: endpoint_has_token(&entry.transport),
            tailscale: None,
            ssh_config: None,
        }
    }

    #[must_use]
    pub fn from_catalog(host: &CatalogHost) -> Self {
        Self {
            id: host.entry.id.clone(),
            label: host.entry.label.clone(),
            uri: host.entry.to_uri(),
            source: host.entry.source,
            ink: host.entry.ink,
            prefer_compat_ssh: host.entry.prefer_compat_ssh,
            has_auth_token: endpoint_has_token(&host.entry.transport),
            tailscale: host.tailscale.clone(),
            ssh_config: host.ssh_config.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostsListOutput {
    pub tailscale_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailnet_domain: Option<String>,
    pub hosts: Vec<HostView>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostDiscoverOutput {
    pub tailscale_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailnet_domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_node: Option<TailscaleNode>,
    pub tailscale_peers: Vec<TailscaleNode>,
    pub ssh_config_hosts: Vec<SshConfigHost>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PingStatus {
    Ok,
    ProtocolMismatch,
    AuthRequired,
    Offline,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostPingOutput {
    pub target: String,
    pub resolved: String,
    pub status: PingStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon_pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_info: Option<HostInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_agents: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_protocol: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_protocol: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub async fn run(
    command: Option<HostsCommand>,
    state_dir: &Path,
    local_socket: &Path,
    auth_token: Option<&str>,
    json: bool,
) -> Result<()> {
    match command.unwrap_or(HostsCommand::Ls) {
        HostsCommand::Ls => {
            let registry = HostRegistry::load(state_dir)
                .with_context(|| format!("load hosts from {}", state_dir.display()))?;
            let (tailscale, ssh_config) = tokio::task::spawn_blocking(|| {
                (discover_tailscale_peers(), read_default_ssh_config())
            })
            .await
            .unwrap_or_else(|_| (TailscaleDiscovery::unavailable(), Vec::new()));

            let output = build_hosts_list(&registry, &tailscale, &ssh_config);
            if json {
                println!("{}", serde_json::to_string_pretty(&output)?);
            } else if output.hosts.is_empty() {
                println!("No hosts found. Add one with `muxctl hosts add <alias> <uri>`.");
            } else {
                print_hosts_table(&output.hosts);
            }
        }
        HostsCommand::Add {
            alias,
            uri,
            label,
            token,
            ink,
            compat_ssh,
        } => {
            let entry = add_host(
                state_dir,
                &alias,
                &uri,
                label.as_deref(),
                token.as_deref(),
                ink,
                compat_ssh,
            )?;
            let view = HostView::from_entry(&entry);
            if json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                println!("saved host {} ({})", view.id, view.uri);
            }
        }
        HostsCommand::Rm { alias } => {
            let removed = remove_host(state_dir, &alias)?;
            let view = HostView::from_entry(&removed);
            if json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                println!("removed host {} ({})", view.id, view.uri);
            }
        }
        HostsCommand::Discover => {
            let (tailscale, ssh_config) = tokio::task::spawn_blocking(|| {
                (discover_tailscale_peers(), read_default_ssh_config())
            })
            .await
            .unwrap_or_else(|_| (TailscaleDiscovery::unavailable(), Vec::new()));

            let output = build_discover_output(&tailscale, &ssh_config);
            if json {
                println!("{}", serde_json::to_string_pretty(&output)?);
            } else {
                print_discover(&output);
            }
        }
        HostsCommand::Ping { target } => {
            let target = validate_host_flag(&target)?;
            let resolved =
                resolve_target(Some(target), auth_token, state_dir, local_socket).await?;
            let result = ping_transport(target, &resolved.display, &resolved.transport).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                print_ping(&result);
            }
            if result.status != PingStatus::Ok {
                bail!(
                    "{}",
                    result
                        .reason
                        .unwrap_or_else(|| format!("host '{target}' is not ready"))
                );
            }
        }
    }
    Ok(())
}

/// Build the merged, redacted host list from registry, Tailscale, and SSH config.
#[must_use]
pub fn build_hosts_list(
    registry: &HostRegistry,
    tailscale: &TailscaleDiscovery,
    ssh_config: &[SshConfigHost],
) -> HostsListOutput {
    let catalog = HostCatalog::merge(registry.hosts(), tailscale, ssh_config);
    let hosts = catalog.hosts.iter().map(HostView::from_catalog).collect();
    HostsListOutput {
        tailscale_available: catalog.tailscale_available,
        tailnet_domain: catalog.tailnet_domain,
        hosts,
    }
}

/// Build the discovery summary payload.
#[must_use]
pub fn build_discover_output(
    tailscale: &TailscaleDiscovery,
    ssh_config: &[SshConfigHost],
) -> HostDiscoverOutput {
    HostDiscoverOutput {
        tailscale_available: tailscale.available,
        backend_state: tailscale.backend_state.clone(),
        tailnet_domain: tailscale.tailnet_domain.clone(),
        self_node: tailscale.self_node.clone(),
        tailscale_peers: tailscale.peers.clone(),
        ssh_config_hosts: ssh_config.to_vec(),
    }
}

/// Validate and persist a host entry in `<state_dir>/hosts.json` (mode 0600).
pub fn add_host(
    state_dir: &Path,
    alias: &str,
    uri: &str,
    label: Option<&str>,
    token: Option<&str>,
    ink: Option<u8>,
    compat_ssh: bool,
) -> Result<HostEntry> {
    let mut endpoint = parse_endpoint(uri).with_context(|| format!("invalid host URI '{uri}'"))?;

    if let Some(token) = token {
        match &mut endpoint {
            HostEndpoint::MuxTcp { auth_token, .. }
            | HostEndpoint::Tailscale { auth_token, .. } => {
                *auth_token = Some(token.to_owned());
            }
            HostEndpoint::Ssh { .. } => {
                bail!("--token is only supported for mux:// and tailscale:// hosts");
            }
        }
    }

    let entry = HostEntry {
        id: alias.to_owned(),
        label: label.unwrap_or(alias).to_owned(),
        transport: endpoint,
        ink,
        source: HostSource::Saved,
        prefer_compat_ssh: compat_ssh,
    };

    let mut registry = HostRegistry::load(state_dir)
        .with_context(|| format!("load hosts from {}", state_dir.display()))?;
    registry
        .upsert(entry.clone())
        .context("validate host entry")?;
    registry
        .save(state_dir)
        .with_context(|| format!("save hosts to {}", state_dir.display()))?;
    Ok(entry)
}

/// Remove a saved host alias from `<state_dir>/hosts.json`.
pub fn remove_host(state_dir: &Path, alias: &str) -> Result<HostEntry> {
    let mut registry = HostRegistry::load(state_dir)
        .with_context(|| format!("load hosts from {}", state_dir.display()))?;
    let removed = registry
        .remove(alias)
        .with_context(|| format!("saved host '{alias}' not found"))?;
    registry
        .save(state_dir)
        .with_context(|| format!("save hosts to {}", state_dir.display()))?;
    Ok(removed)
}

/// Connect to `transport`, call `health()`, and collect host/session/agent metrics.
pub async fn ping_transport(
    target: &str,
    resolved_display: &str,
    transport: &TransportTarget,
) -> HostPingOutput {
    let started = Instant::now();
    let mut client = match Client::connect_target(transport, "muxctl-ping").await {
        Ok(client) => client,
        Err(error) => return ping_error_output(target, resolved_display, error),
    };

    if let Err(error) = client.health().await {
        return ping_error_output(target, resolved_display, error);
    }
    let rtt_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let daemon_pid = Some(client.daemon_pid());
    let host_info = Some(client.host_info().clone());
    let sessions = client.list_sessions().await.ok().map(|list| list.len());
    let waiting_agents = client.list_fleet().await.ok().map(|agents| {
        agents
            .iter()
            .filter(|agent| agent.state.wants_user())
            .count()
    });

    HostPingOutput {
        target: target.to_owned(),
        resolved: resolved_display.to_owned(),
        status: PingStatus::Ok,
        rtt_ms: Some(rtt_ms),
        daemon_pid,
        host_info,
        sessions,
        waiting_agents,
        client_protocol: None,
        server_protocol: None,
        reason: None,
    }
}

fn ping_error_output(target: &str, resolved_display: &str, error: ClientError) -> HostPingOutput {
    match error {
        ClientError::ProtocolMismatch {
            client,
            server,
            daemon_pid,
        } => HostPingOutput {
            target: target.to_owned(),
            resolved: resolved_display.to_owned(),
            status: PingStatus::ProtocolMismatch,
            rtt_ms: None,
            daemon_pid: Some(daemon_pid),
            host_info: None,
            sessions: None,
            waiting_agents: None,
            client_protocol: Some(client),
            server_protocol: Some(server),
            reason: Some(format!(
                "protocol mismatch: client v{client}, server v{server} (pid {daemon_pid})"
            )),
        },
        ClientError::Remote(remote) if remote.code == ErrorCode::Unauthorized => HostPingOutput {
            target: target.to_owned(),
            resolved: resolved_display.to_owned(),
            status: PingStatus::AuthRequired,
            rtt_ms: None,
            daemon_pid: None,
            host_info: None,
            sessions: None,
            waiting_agents: None,
            client_protocol: None,
            server_protocol: None,
            reason: Some(format!(
                "authentication required ({}) — pass --auth-token or set MUX_AUTH_TOKEN",
                remote.message
            )),
        },
        other => HostPingOutput {
            target: target.to_owned(),
            resolved: resolved_display.to_owned(),
            status: PingStatus::Offline,
            rtt_ms: None,
            daemon_pid: None,
            host_info: None,
            sessions: None,
            waiting_agents: None,
            client_protocol: None,
            server_protocol: None,
            reason: Some(other.to_string()),
        },
    }
}

const fn endpoint_has_token(endpoint: &HostEndpoint) -> bool {
    match endpoint {
        HostEndpoint::MuxTcp { auth_token, .. } | HostEndpoint::Tailscale { auth_token, .. } => {
            auth_token.is_some()
        }
        HostEndpoint::Ssh { .. } => false,
    }
}

fn source_label(source: HostSource) -> &'static str {
    match source {
        HostSource::Saved => "saved",
        HostSource::Tailscale => "tailscale",
        HostSource::SshConfig => "ssh-config",
    }
}

fn print_hosts_table(hosts: &[HostView]) {
    println!(
        "{:<18} {:<11} {:<36} {:<10} LABEL",
        "ALIAS", "SOURCE", "URI", "STATUS"
    );
    for host in hosts {
        let status = host
            .tailscale
            .as_ref()
            .map_or("-", |ts| if ts.online { "online" } else { "offline" });
        println!(
            "{:<18} {:<11} {:<36} {:<10} {}",
            host.id,
            source_label(host.source),
            host.uri,
            status,
            host.label
        );
    }
}

fn print_discover(output: &HostDiscoverOutput) {
    println!("Tailscale");
    println!(
        "  status    {}",
        if output.tailscale_available {
            "available"
        } else {
            "unavailable"
        }
    );
    if let Some(ref state) = output.backend_state {
        println!("  backend   {state}");
    }
    if let Some(ref domain) = output.tailnet_domain {
        println!("  tailnet   {domain}");
    }
    if let Some(ref self_node) = output.self_node {
        println!(
            "  self      {} ({})",
            self_node.short_name(),
            self_node.primary_addr().unwrap_or("-")
        );
    }
    if output.tailscale_peers.is_empty() {
        println!("  peers     none");
    } else {
        println!("  peers     {}", output.tailscale_peers.len());
        for peer in &output.tailscale_peers {
            let state = if peer.online { "online" } else { "offline" };
            let addr = peer.primary_addr().unwrap_or("-");
            let os = if peer.os.is_empty() { "-" } else { &peer.os };
            println!(
                "    {:<18} {:<8} {:<10} {}",
                peer.short_name(),
                state,
                os,
                addr
            );
        }
    }

    println!();
    println!("SSH config (~/.ssh/config)");
    if output.ssh_config_hosts.is_empty() {
        println!("  hosts     none");
    } else {
        println!("  hosts     {}", output.ssh_config_hosts.len());
        for host in &output.ssh_config_hosts {
            let target = host.hostname.as_deref().unwrap_or(&host.alias);
            let user = host
                .user
                .as_deref()
                .map(|u| format!("{u}@"))
                .unwrap_or_default();
            let port = host.port.map(|p| format!(":{p}")).unwrap_or_default();
            println!("    {:<18} {user}{target}{port}", host.alias);
        }
    }
}

fn print_ping(result: &HostPingOutput) {
    match result.status {
        PingStatus::Ok => {
            let rtt = result.rtt_ms.unwrap_or(0);
            println!("{} ({}) — ok in {rtt}ms", result.target, result.resolved);
            if let Some(ref info) = result.host_info {
                println!(
                    "  host      {} ({}/{}, mux {})",
                    info.hostname, info.os, info.arch, info.mux_version
                );
            }
            if let Some(pid) = result.daemon_pid {
                println!("  pid       {pid}");
            }
            if let Some(sessions) = result.sessions {
                println!("  sessions  {sessions}");
            }
            if let Some(waiting) = result.waiting_agents {
                println!("  waiting   {waiting} agents");
            }
        }
        PingStatus::ProtocolMismatch => {
            println!(
                "{} ({}) — protocol mismatch (client v{}, server v{})",
                result.target,
                result.resolved,
                result.client_protocol.unwrap_or(0),
                result.server_protocol.unwrap_or(0)
            );
        }
        PingStatus::AuthRequired => {
            println!(
                "{} ({}) — authentication required",
                result.target, result.resolved
            );
            if let Some(ref reason) = result.reason {
                println!("  detail    {reason}");
            }
        }
        PingStatus::Offline => {
            println!("{} ({}) — offline", result.target, result.resolved);
            if let Some(ref reason) = result.reason {
                println!("  detail    {reason}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_fleet::{AgentKind, FleetAgent, FleetState, Project, Signal};
    use mux_protocol::{
        ClientMessage, PROTOCOL_VERSION, RemoteError, Request, Response, ServerHello,
        ServerMessage, SessionSummary, read_frame, write_frame,
    };
    use mux_workspace::{PaneId, SessionId};
    use std::path::PathBuf;
    use tempfile::tempdir;
    use tokio::net::TcpListener;

    #[test]
    fn host_crud_validates_persists_0600_and_redacts_json_output() {
        let dir = tempdir().expect("tempdir");

        // Reject invalid ink (> 3)
        let bad_ink = add_host(
            dir.path(),
            "bad",
            "mux://10.0.0.1:7878",
            None,
            None,
            Some(4),
            false,
        );
        assert!(bad_ink.is_err());

        // Reject --token on SSH endpoint
        let bad_tok = add_host(
            dir.path(),
            "badssh",
            "ssh://alice@example.com",
            None,
            Some("secret"),
            None,
            false,
        );
        assert!(bad_tok.is_err());

        // Add valid MuxTcp host with token and ink
        let added = add_host(
            dir.path(),
            "studio",
            "mux://100.64.0.2:7878",
            Some("Mac Studio"),
            Some("top-secret-token"),
            Some(2),
            true,
        )
        .expect("add host");
        assert_eq!(added.id, "studio");
        assert_eq!(added.label, "Mac Studio");
        assert_eq!(added.ink, Some(2));
        assert!(added.prefer_compat_ssh);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(HostRegistry::file_path(dir.path()))
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Listing must NEVER leak auth_token in JSON
        let registry = HostRegistry::load(dir.path()).expect("load");
        let list = build_hosts_list(&registry, &TailscaleDiscovery::unavailable(), &[]);
        assert_eq!(list.hosts.len(), 1);
        assert!(list.hosts[0].has_auth_token);
        let serialized = serde_json::to_string(&list).expect("serialize");
        assert!(!serialized.contains("top-secret-token"));

        // Remove host
        let removed = remove_host(dir.path(), "studio").expect("remove");
        assert_eq!(removed.id, "studio");
        assert!(remove_host(dir.path(), "studio").is_err());
    }

    #[tokio::test]
    async fn ping_reports_ok_metrics_over_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.expect("accept");
            let hello: ClientMessage = read_frame(&mut conn).await.expect("hello");
            let ClientMessage::Hello(hello) = hello else {
                panic!("expected hello");
            };
            assert_eq!(hello.auth_token.as_deref(), Some("tok"));
            write_frame(
                &mut conn,
                &ServerMessage::Hello(ServerHello::new(
                    777,
                    HostInfo::local("h-1", "studio", Vec::new()),
                )),
            )
            .await
            .expect("write hello");

            for _ in 0..3 {
                let req: ClientMessage = read_frame(&mut conn).await.expect("req");
                let ClientMessage::Request {
                    request_id,
                    request,
                } = req
                else {
                    panic!("expected request");
                };
                let response = match request {
                    Request::Health => Ok(Response::Pong),
                    Request::ListSessions => Ok(Response::Sessions(vec![SessionSummary {
                        id: SessionId::new(),
                        name: "main".to_owned(),
                        pane_count: 2,
                    }])),
                    Request::ListFleet => Ok(Response::Fleet(vec![FleetAgent {
                        pane_id: PaneId::new(),
                        session_id: SessionId::new(),
                        kind: AgentKind::Claude,
                        state: FleetState::Blocked,
                        need: None,
                        task: None,
                        activity: None,
                        message: None,
                        project: Project {
                            name: "mux".to_owned(),
                            root: PathBuf::from("/tmp"),
                            branch: None,
                            worktree: false,
                        },
                        cwd: PathBuf::from("/tmp"),
                        agent_session: None,
                        transcript: None,
                        since_ms: 0,
                        started_ms: 0,
                        turns: 1,
                        signal: Signal::Hooks,
                    }])),
                    other => panic!("unexpected request: {other:?}"),
                };
                write_frame(
                    &mut conn,
                    &ServerMessage::Response {
                        request_id,
                        response,
                    },
                )
                .await
                .expect("write resp");
            }
        });

        let target = TransportTarget::Tcp {
            addr: addr.to_string(),
            auth_token: Some("tok".to_owned()),
        };
        let out = ping_transport("studio", &addr.to_string(), &target).await;
        assert_eq!(out.status, PingStatus::Ok, "ping failed: {:?}", out.reason);
        server.await.expect("server");
        assert_eq!(out.daemon_pid, Some(777));
        assert_eq!(out.sessions, Some(1));
        assert_eq!(out.waiting_agents, Some(1));
        assert_eq!(
            out.host_info.as_ref().map(|h| h.hostname.as_str()),
            Some("studio")
        );
    }

    #[tokio::test]
    async fn ping_handles_protocol_mismatch_and_auth_required_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.expect("accept");
            let _: ClientMessage = read_frame(&mut conn).await.expect("hello");
            write_frame(
                &mut conn,
                &ServerMessage::Hello(ServerHello {
                    protocol_version: PROTOCOL_VERSION + 1,
                    daemon_pid: 55,
                    host_info: HostInfo::default(),
                }),
            )
            .await
            .expect("write mismatch");
        });
        let mismatch = ping_transport(
            "old",
            &addr.to_string(),
            &TransportTarget::Tcp {
                addr: addr.to_string(),
                auth_token: None,
            },
        )
        .await;
        assert_eq!(
            mismatch.status,
            PingStatus::ProtocolMismatch,
            "unexpected status: {:?}",
            mismatch.reason
        );
        server.await.expect("server");
        assert_eq!(mismatch.client_protocol, Some(PROTOCOL_VERSION));
        assert_eq!(mismatch.server_protocol, Some(PROTOCOL_VERSION + 1));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.expect("accept");
            let _: ClientMessage = read_frame(&mut conn).await.expect("hello");
            write_frame(
                &mut conn,
                &ServerMessage::Response {
                    request_id: 0,
                    response: Err(RemoteError::new(
                        ErrorCode::Unauthorized,
                        "missing bearer token",
                    )),
                },
            )
            .await
            .expect("write unauth");
        });
        let unauth = ping_transport(
            "locked",
            &addr.to_string(),
            &TransportTarget::Tcp {
                addr: addr.to_string(),
                auth_token: None,
            },
        )
        .await;
        assert_eq!(
            unauth.status,
            PingStatus::AuthRequired,
            "unexpected status: {:?}",
            unauth.reason
        );
        server.await.expect("server");
    }
}
