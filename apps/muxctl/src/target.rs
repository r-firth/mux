//! Remote host resolution (`-H` / `--host` / `MUX_HOST`) and bearer token
//! precedence (`--auth-token` / `MUX_AUTH_TOKEN` / saved host / local `server-token`).

use std::ffi::OsStr;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use mux_client::{TransportTarget, default_state_dir, socket_path};
use mux_hosts::{
    DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_SERVER_ALIVE_COUNT_MAX, DEFAULT_SERVER_ALIVE_INTERVAL,
    HostCatalog, HostEndpoint, HostRegistry, HostSource, SshConfigHost, TailscaleDiscovery,
    discover_tailscale_peers, parse_endpoint, read_default_ssh_config,
};

use crate::server::SERVER_TOKEN_FILE;

/// Where a resolved transport target originated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetSource {
    Local,
    SavedHost,
    Tailscale,
    SshConfig,
    DirectUri,
    BareSsh,
}

/// A resolved connection target ready for [`mux_client::Client::connect_target`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedTarget {
    pub transport: TransportTarget,
    /// Human-safe display string (never contains authentication tokens).
    pub display: String,
    pub source: TargetSource,
}

/// Resolve both local `state_dir` and local `daemon.sock` path, honoring
/// `--state-dir` first, then `MUX_SOCKET`, then platform default.
pub fn resolve_local_paths(
    explicit_state_dir: Option<&Path>,
    mux_socket_env: Option<&OsStr>,
) -> Result<(PathBuf, PathBuf)> {
    match (explicit_state_dir, mux_socket_env) {
        (Some(state_dir), _) => Ok((state_dir.to_path_buf(), socket_path(state_dir))),
        (None, Some(socket)) if !socket.is_empty() => {
            let socket_buf = PathBuf::from(socket);
            let state_dir = socket_buf
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .or_else(default_state_dir)
                .context("could not determine a per-user state directory")?;
            Ok((state_dir, socket_buf))
        }
        (None, _) => {
            let state_dir =
                default_state_dir().context("could not determine a per-user state directory")?;
            let socket = socket_path(&state_dir);
            Ok((state_dir, socket))
        }
    }
}

/// Resolve the effective `-H` / `--host` target, falling back to `MUX_HOST`.
#[must_use]
pub fn effective_host_arg(cli_host: Option<&str>) -> Option<String> {
    non_empty_str(cli_host).map(str::to_owned).or_else(|| {
        std::env::var("MUX_HOST")
            .ok()
            .and_then(|value| non_empty_str(Some(&value)).map(str::to_owned))
    })
}

/// Resolve the effective `--auth-token`, falling back to `MUX_AUTH_TOKEN`.
#[must_use]
pub fn effective_auth_token(cli_token: Option<&str>) -> Option<String> {
    non_empty_str(cli_token).map(str::to_owned).or_else(|| {
        std::env::var("MUX_AUTH_TOKEN")
            .ok()
            .and_then(|value| non_empty_str(Some(&value)).map(str::to_owned))
    })
}

/// Resolve a target string (or `None` for local Unix socket) into a
/// [`ResolvedTarget`] using the on-disk [`HostRegistry`], `~/.ssh/config`,
/// and Tailscale discovery when needed.
pub async fn resolve_target(
    host_arg: Option<&str>,
    auth_token_override: Option<&str>,
    state_dir: &Path,
    local_socket: &Path,
) -> Result<ResolvedTarget> {
    let Some(raw_host) = non_empty_str(host_arg) else {
        return Ok(ResolvedTarget {
            transport: TransportTarget::Unix(local_socket.to_path_buf()),
            display: local_socket.display().to_string(),
            source: TargetSource::Local,
        });
    };

    let registry = HostRegistry::load(state_dir)
        .with_context(|| format!("load host registry from {}", state_dir.display()))?;

    // Fast path 1: explicit URI (avoid running Tailscale discovery unless needed
    // to resolve a short `tailscale://<peer>` name).
    if raw_host.contains("://") {
        let endpoint = parse_endpoint(raw_host)
            .with_context(|| format!("invalid host target '{raw_host}'"))?;
        let endpoint = if let HostEndpoint::Tailscale { ref dns_name, .. } = endpoint
            && !dns_name.contains('.')
            && dns_name.parse::<IpAddr>().is_err()
        {
            let discovery = tokio::task::spawn_blocking(discover_tailscale_peers)
                .await
                .unwrap_or_else(|_| TailscaleDiscovery::unavailable());
            enrich_tailscale_endpoint(endpoint, &discovery)
        } else {
            endpoint
        };
        let display = endpoint.to_uri();
        let transport = endpoint_to_transport(&endpoint, auth_token_override, state_dir)?;
        return Ok(ResolvedTarget {
            transport,
            display,
            source: TargetSource::DirectUri,
        });
    }

    // Fast path 2: saved host match (avoids shelling out to `tailscale`).
    if let Some(entry) = find_saved_host(&registry, raw_host) {
        let display = format!("{} ({})", entry.id, entry.to_uri());
        let transport = endpoint_to_transport(&entry.transport, auth_token_override, state_dir)?;
        return Ok(ResolvedTarget {
            transport,
            display,
            source: TargetSource::SavedHost,
        });
    }

    // Full catalog path: Tailscale peers + ~/.ssh/config + bare SSH fallback.
    let (tailscale, ssh_config) =
        tokio::task::spawn_blocking(|| (discover_tailscale_peers(), read_default_ssh_config()))
            .await
            .unwrap_or_else(|_| (TailscaleDiscovery::unavailable(), Vec::new()));

    resolve_target_with_sources(
        Some(raw_host),
        auth_token_override,
        state_dir,
        local_socket,
        &registry,
        &tailscale,
        &ssh_config,
    )
}

/// Deterministic, dependency-injected version of [`resolve_target`] suitable
/// for unit and integration tests.
pub fn resolve_target_with_sources(
    host_arg: Option<&str>,
    auth_token_override: Option<&str>,
    state_dir: &Path,
    local_socket: &Path,
    registry: &HostRegistry,
    tailscale: &TailscaleDiscovery,
    ssh_config: &[SshConfigHost],
) -> Result<ResolvedTarget> {
    let Some(raw_host) = non_empty_str(host_arg) else {
        return Ok(ResolvedTarget {
            transport: TransportTarget::Unix(local_socket.to_path_buf()),
            display: local_socket.display().to_string(),
            source: TargetSource::Local,
        });
    };

    if raw_host.contains("://") {
        let endpoint = parse_endpoint(raw_host)
            .with_context(|| format!("invalid host target '{raw_host}'"))?;
        let endpoint = enrich_tailscale_endpoint(endpoint, tailscale);
        let display = endpoint.to_uri();
        let transport = endpoint_to_transport(&endpoint, auth_token_override, state_dir)?;
        return Ok(ResolvedTarget {
            transport,
            display,
            source: TargetSource::DirectUri,
        });
    }

    if let Some(entry) = find_saved_host(registry, raw_host) {
        let display = format!("{} ({})", entry.id, entry.to_uri());
        let transport = endpoint_to_transport(&entry.transport, auth_token_override, state_dir)?;
        return Ok(ResolvedTarget {
            transport,
            display,
            source: TargetSource::SavedHost,
        });
    }

    let catalog = HostCatalog::merge(registry.hosts(), tailscale, ssh_config);
    if let Some(host) = find_catalog_host(&catalog, raw_host) {
        let source = match host.entry.source {
            HostSource::Saved => TargetSource::SavedHost,
            HostSource::Tailscale => TargetSource::Tailscale,
            HostSource::SshConfig => TargetSource::SshConfig,
        };
        let display = format!("{} ({})", host.entry.id, host.entry.to_uri());
        let transport =
            endpoint_to_transport(&host.entry.transport, auth_token_override, state_dir)?;
        return Ok(ResolvedTarget {
            transport,
            display,
            source,
        });
    }

    let endpoint = parse_endpoint(raw_host)
        .with_context(|| format!("could not resolve host target '{raw_host}'"))?;
    let display = endpoint.to_uri();
    let transport = endpoint_to_transport(&endpoint, auth_token_override, state_dir)?;
    Ok(ResolvedTarget {
        transport,
        display,
        source: TargetSource::BareSsh,
    })
}

/// Convert a validated [`HostEndpoint`] into a [`TransportTarget`], applying
/// auth-token precedence (`token_override` -> saved token -> local `server-token`
/// for loopback TCP addresses).
pub fn endpoint_to_transport(
    endpoint: &HostEndpoint,
    token_override: Option<&str>,
    state_dir: &Path,
) -> Result<TransportTarget> {
    endpoint.validate()?;
    match endpoint {
        HostEndpoint::Ssh {
            destination,
            port,
            user,
            identity_file,
            extra_args,
        } => {
            let mut ssh_args = vec![
                "-o".to_owned(),
                "BatchMode=yes".to_owned(),
                "-o".to_owned(),
                format!("ServerAliveInterval={DEFAULT_SERVER_ALIVE_INTERVAL}"),
                "-o".to_owned(),
                format!("ServerAliveCountMax={DEFAULT_SERVER_ALIVE_COUNT_MAX}"),
                "-o".to_owned(),
                format!("ConnectTimeout={DEFAULT_CONNECT_TIMEOUT_SECS}"),
            ];
            if let Some(port) = *port {
                ssh_args.push("-p".to_owned());
                ssh_args.push(port.to_string());
            }
            if let Some(user) = user {
                ssh_args.push("-l".to_owned());
                ssh_args.push(user.clone());
            }
            if let Some(identity) = identity_file {
                let path_str = identity
                    .to_str()
                    .context("SSH identity file path must be valid UTF-8")?;
                ssh_args.push("-i".to_owned());
                ssh_args.push(path_str.to_owned());
            }
            ssh_args.extend(extra_args.iter().cloned());

            mux_client::transport::validate_ssh_target(destination, &ssh_args, None)?;
            Ok(TransportTarget::SshStdio {
                destination: destination.clone(),
                ssh_args,
                remote_command: None,
            })
        }
        HostEndpoint::MuxTcp { addr, auth_token } => {
            let resolved_token =
                resolve_tcp_auth_token(token_override, auth_token.as_deref(), addr, state_dir);
            Ok(TransportTarget::Tcp {
                addr: addr.clone(),
                auth_token: resolved_token,
            })
        }
        HostEndpoint::Tailscale {
            dns_name,
            ip,
            port,
            auth_token,
        } => {
            let host = if dns_name.trim_end_matches('.').is_empty() {
                ip.as_deref()
                    .context("Tailscale endpoint has neither dns_name nor IP address")?
            } else {
                dns_name.trim_end_matches('.')
            };
            let addr = format_host_port(host, *port);
            let resolved_token =
                resolve_tcp_auth_token(token_override, auth_token.as_deref(), &addr, state_dir);
            Ok(TransportTarget::Tcp {
                addr,
                auth_token: resolved_token,
            })
        }
    }
}

/// Read `<state_dir>/server-token` if present and non-empty.
#[must_use]
pub fn read_local_server_token(state_dir: &Path) -> Option<String> {
    let path = state_dir.join(SERVER_TOKEN_FILE);
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Whether a `host:port` TCP address refers to the local loopback interface.
#[must_use]
pub fn is_loopback_tcp_addr(addr: &str) -> bool {
    let Some(host) = extract_host_from_addr(addr) else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Format `host` and `port` as a dialable `host:port` (bracketing IPv6 literals).
#[must_use]
pub fn format_host_port(host: &str, port: u16) -> String {
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if bare.contains(':') {
        format!("[{bare}]:{port}")
    } else {
        format!("{bare}:{port}")
    }
}

fn resolve_tcp_auth_token(
    token_override: Option<&str>,
    saved_token: Option<&str>,
    addr: &str,
    state_dir: &Path,
) -> Option<String> {
    if let Some(token) = non_empty_str(token_override) {
        return Some(token.to_owned());
    }
    if let Some(token) = non_empty_str(saved_token) {
        return Some(token.to_owned());
    }
    if is_loopback_tcp_addr(addr) {
        return read_local_server_token(state_dir);
    }
    None
}

fn extract_host_from_addr(addr: &str) -> Option<&str> {
    if let Some(rest) = addr.strip_prefix('[') {
        let (host, _) = rest.split_once(']')?;
        return Some(host);
    }
    let (host, _) = addr.rsplit_once(':')?;
    Some(host)
}

fn find_saved_host<'a>(
    registry: &'a HostRegistry,
    query: &str,
) -> Option<&'a mux_hosts::HostEntry> {
    registry.get(query).or_else(|| {
        registry
            .hosts()
            .iter()
            .find(|entry| entry.label.eq_ignore_ascii_case(query))
    })
}

fn find_catalog_host<'a>(
    catalog: &'a HostCatalog,
    query: &str,
) -> Option<&'a mux_hosts::CatalogHost> {
    let trimmed = query.trim_end_matches('.');
    catalog.get(trimmed).or_else(|| {
        catalog.hosts.iter().find(|host| {
            host.entry.label.eq_ignore_ascii_case(trimmed)
                || host.ssh_config.as_ref().is_some_and(|ssh| {
                    ssh.alias.eq_ignore_ascii_case(trimmed)
                        || ssh
                            .hostname
                            .as_deref()
                            .is_some_and(|name| name.eq_ignore_ascii_case(trimmed))
                })
                || host.tailscale.as_ref().is_some_and(|ts| {
                    ts.host_name.eq_ignore_ascii_case(trimmed)
                        || ts
                            .dns_name
                            .trim_end_matches('.')
                            .eq_ignore_ascii_case(trimmed)
                        || ts
                            .dns_name
                            .split('.')
                            .next()
                            .is_some_and(|short| short.eq_ignore_ascii_case(trimmed))
                        || ts.ipv4.as_deref() == Some(trimmed)
                        || ts.ipv6.as_deref() == Some(trimmed)
                })
        })
    })
}

fn enrich_tailscale_endpoint(
    endpoint: HostEndpoint,
    discovery: &TailscaleDiscovery,
) -> HostEndpoint {
    let HostEndpoint::Tailscale {
        dns_name,
        ip,
        port,
        auth_token,
    } = endpoint
    else {
        return endpoint;
    };

    let needle = dns_name.trim_end_matches('.');
    if let Some(peer) = discovery.peers.iter().find(|peer| {
        !peer.is_self
            && (peer.short_name().eq_ignore_ascii_case(needle)
                || peer.host_name.eq_ignore_ascii_case(needle)
                || peer
                    .dns_name
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(needle)
                || peer.ipv4.as_deref() == Some(needle)
                || peer.ipv6.as_deref() == Some(needle))
    }) {
        let resolved_dns = peer
            .primary_addr()
            .map_or_else(|| dns_name.clone(), str::to_owned);
        let resolved_ip = ip.or_else(|| peer.ipv4.clone().or_else(|| peer.ipv6.clone()));
        return HostEndpoint::Tailscale {
            dns_name: resolved_dns,
            ip: resolved_ip,
            port,
            auth_token,
        };
    }

    HostEndpoint::Tailscale {
        dns_name,
        ip,
        port,
        auth_token,
    }
}

fn non_empty_str(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Ensure `-H` isn't empty/control characters when passed explicitly.
pub fn validate_host_flag(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--host must not be empty");
    }
    if trimmed.chars().any(char::is_control) {
        bail!("--host must not contain control characters");
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_hosts::{HostEntry, TailscaleNode};
    use tempfile::tempdir;

    fn sample_tailscale_peer() -> TailscaleNode {
        TailscaleNode {
            id: "node-1".to_owned(),
            host_name: "studio".to_owned(),
            dns_name: "studio.tail1234.ts.net".to_owned(),
            ipv4: Some("100.64.0.10".to_owned()),
            ipv6: None,
            tailscale_ips: vec!["100.64.0.10".to_owned()],
            os: "linux".to_owned(),
            online: true,
            active: true,
            is_self: false,
            tags: Vec::new(),
            exit_node: false,
            exit_node_option: false,
            last_seen: None,
        }
    }

    #[test]
    fn resolves_local_unix_socket_when_no_host_specified() {
        let dir = tempdir().expect("tempdir");
        let sock = dir.path().join("daemon.sock");
        let resolved = resolve_target_with_sources(
            None,
            None,
            dir.path(),
            &sock,
            &HostRegistry::default(),
            &TailscaleDiscovery::unavailable(),
            &[],
        )
        .expect("resolve local");
        assert_eq!(resolved.source, TargetSource::Local);
        assert_eq!(resolved.transport, TransportTarget::Unix(sock));
    }

    #[test]
    fn resolves_saved_host_alias_with_token_precedence() {
        let dir = tempdir().expect("tempdir");
        let sock = dir.path().join("daemon.sock");
        let mut registry = HostRegistry::default();
        registry
            .upsert(HostEntry {
                id: "prod".to_owned(),
                label: "Production Box".to_owned(),
                transport: HostEndpoint::MuxTcp {
                    addr: "10.0.0.5:7878".to_owned(),
                    auth_token: Some("saved-secret".to_owned()),
                },
                ink: Some(1),
                source: HostSource::Saved,
                prefer_compat_ssh: false,
            })
            .expect("upsert");

        // Uses saved token when no CLI override is given.
        let resolved = resolve_target_with_sources(
            Some("prod"),
            None,
            dir.path(),
            &sock,
            &registry,
            &TailscaleDiscovery::unavailable(),
            &[],
        )
        .expect("resolve saved");
        assert_eq!(resolved.source, TargetSource::SavedHost);
        assert_eq!(
            resolved.transport,
            TransportTarget::Tcp {
                addr: "10.0.0.5:7878".to_owned(),
                auth_token: Some("saved-secret".to_owned()),
            }
        );
        assert!(!resolved.display.contains("saved-secret"));

        // CLI override beats saved token.
        let overridden = resolve_target_with_sources(
            Some("prod"),
            Some("cli-secret"),
            dir.path(),
            &sock,
            &registry,
            &TailscaleDiscovery::unavailable(),
            &[],
        )
        .expect("resolve override");
        assert_eq!(
            overridden.transport,
            TransportTarget::Tcp {
                addr: "10.0.0.5:7878".to_owned(),
                auth_token: Some("cli-secret".to_owned()),
            }
        );
    }

    #[test]
    fn local_server_token_only_applies_to_loopback_tcp() {
        let dir = tempdir().expect("tempdir");
        let sock = dir.path().join("daemon.sock");
        fs::write(dir.path().join(SERVER_TOKEN_FILE), "local-tok-123\n").expect("write token");

        let loopback = resolve_target_with_sources(
            Some("mux://127.0.0.1:7878"),
            None,
            dir.path(),
            &sock,
            &HostRegistry::default(),
            &TailscaleDiscovery::unavailable(),
            &[],
        )
        .expect("resolve loopback");
        assert_eq!(
            loopback.transport,
            TransportTarget::Tcp {
                addr: "127.0.0.1:7878".to_owned(),
                auth_token: Some("local-tok-123".to_owned()),
            }
        );

        let ipv6_loopback = resolve_target_with_sources(
            Some("mux://[::1]:7878"),
            None,
            dir.path(),
            &sock,
            &HostRegistry::default(),
            &TailscaleDiscovery::unavailable(),
            &[],
        )
        .expect("resolve ipv6 loopback");
        assert_eq!(
            ipv6_loopback.transport,
            TransportTarget::Tcp {
                addr: "[::1]:7878".to_owned(),
                auth_token: Some("local-tok-123".to_owned()),
            }
        );

        let remote = resolve_target_with_sources(
            Some("mux://10.0.0.9:7878"),
            None,
            dir.path(),
            &sock,
            &HostRegistry::default(),
            &TailscaleDiscovery::unavailable(),
            &[],
        )
        .expect("resolve remote");
        assert_eq!(
            remote.transport,
            TransportTarget::Tcp {
                addr: "10.0.0.9:7878".to_owned(),
                auth_token: None,
            }
        );
    }

    #[test]
    fn resolves_tailscale_peer_and_ssh_config_aliases_and_uris() {
        let dir = tempdir().expect("tempdir");
        let sock = dir.path().join("daemon.sock");
        let tailscale = TailscaleDiscovery {
            available: true,
            peers: vec![sample_tailscale_peer()],
            ..TailscaleDiscovery::default()
        };
        let ssh_config = vec![SshConfigHost {
            alias: "buildbox".to_owned(),
            hostname: Some("192.168.1.50".to_owned()),
            user: Some("ci".to_owned()),
            port: Some(2222),
            identity_file: None,
            proxy_jump: Some("bastion".to_owned()),
        }];

        // Tailscale peer short name -> MagicDNS:4800
        let ts = resolve_target_with_sources(
            Some("studio"),
            None,
            dir.path(),
            &sock,
            &HostRegistry::default(),
            &tailscale,
            &ssh_config,
        )
        .expect("resolve tailscale peer");
        assert_eq!(ts.source, TargetSource::Tailscale);
        assert_eq!(
            ts.transport,
            TransportTarget::Tcp {
                addr: "studio.tail1234.ts.net:4800".to_owned(),
                auth_token: None,
            }
        );

        // Explicit tailscale:// short name enriches to MagicDNS
        let ts_uri = resolve_target_with_sources(
            Some("tailscale://studio:9000"),
            None,
            dir.path(),
            &sock,
            &HostRegistry::default(),
            &tailscale,
            &ssh_config,
        )
        .expect("resolve tailscale uri");
        assert_eq!(ts_uri.source, TargetSource::DirectUri);
        assert_eq!(
            ts_uri.transport,
            TransportTarget::Tcp {
                addr: "studio.tail1234.ts.net:9000".to_owned(),
                auth_token: None,
            }
        );

        // ~/.ssh/config alias -> SshStdio with port, user, ProxyJump
        let ssh = resolve_target_with_sources(
            Some("buildbox"),
            None,
            dir.path(),
            &sock,
            &HostRegistry::default(),
            &tailscale,
            &ssh_config,
        )
        .expect("resolve ssh config");
        assert_eq!(ssh.source, TargetSource::SshConfig);
        match ssh.transport {
            TransportTarget::SshStdio {
                destination,
                ssh_args,
                remote_command,
            } => {
                assert_eq!(destination, "buildbox");
                assert!(ssh_args.windows(2).any(|w| w == ["-p", "2222"]));
                assert!(ssh_args.windows(2).any(|w| w == ["-l", "ci"]));
                assert!(ssh_args.windows(2).any(|w| w == ["-J", "bastion"]));
                assert_eq!(remote_command, None);
            }
            other => panic!("expected SshStdio, got {other:?}"),
        }

        // Explicit ssh:// URI
        let ssh_uri = resolve_target_with_sources(
            Some("ssh://alice@dev.example.com:2200"),
            None,
            dir.path(),
            &sock,
            &HostRegistry::default(),
            &tailscale,
            &ssh_config,
        )
        .expect("resolve ssh uri");
        assert_eq!(ssh_uri.source, TargetSource::DirectUri);
        match ssh_uri.transport {
            TransportTarget::SshStdio {
                destination,
                ssh_args,
                ..
            } => {
                assert_eq!(destination, "dev.example.com");
                assert!(ssh_args.windows(2).any(|w| w == ["-p", "2200"]));
                assert!(ssh_args.windows(2).any(|w| w == ["-l", "alice"]));
            }
            other => panic!("expected SshStdio, got {other:?}"),
        }
    }
}
