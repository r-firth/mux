//! Tailnet peer discovery via `tailscale status --json`.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::HostError;
use crate::registry::{HostEndpoint, HostEntry, HostSource, slugify_host_id};

/// Default timeout when invoking `tailscale status --json`.
pub const DEFAULT_TAILSCALE_TIMEOUT: Duration = Duration::from_secs(3);

/// macOS app-bundle CLI path for Tailscale.
pub const MACOS_TAILSCALE_APP_BIN: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

/// Result of querying local Tailscale status and peers.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TailscaleDiscovery {
    /// Information about the local node, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_node: Option<TailscaleNode>,
    /// Discovered remote peers in the tailnet, sorted online-first.
    #[serde(default)]
    pub peers: Vec<TailscaleNode>,
    /// `MagicDNS` suffix for the tailnet (e.g. `tail1a2b3.ts.net`), if enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet_domain: Option<String>,
    /// Raw Tailscale `BackendState` (e.g. `"Running"`, `"Stopped"`, `"NeedsLogin"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_state: Option<String>,
    /// Whether Tailscale is installed, reachable, and currently running.
    #[serde(default)]
    pub available: bool,
}

impl TailscaleDiscovery {
    /// Construct an empty unavailable discovery result.
    #[must_use]
    pub fn unavailable() -> Self {
        Self::default()
    }
}

/// A single node (local or peer) returned by `tailscale status --json`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct TailscaleNode {
    /// Stable Tailscale node ID (or public key fallback).
    pub id: String,
    /// Node hostname reported by Tailscale.
    pub host_name: String,
    /// `MagicDNS` FQDN with any trailing `.` removed (may be empty if `MagicDNS` is off).
    pub dns_name: String,
    /// First Tailscale IPv4 address (`100.x.y.z`), if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4: Option<String>,
    /// First Tailscale IPv6 address (`fd7a:...`), if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
    /// All Tailscale IPs assigned to this node.
    #[serde(default)]
    pub tailscale_ips: Vec<String>,
    /// Operating system reported by Tailscale (`macOS`, `linux`, `windows`, `android`, `iOS`, ...).
    #[serde(default)]
    pub os: String,
    /// Whether the peer is currently online according to the control plane.
    #[serde(default)]
    pub online: bool,
    /// Whether this node has active recent traffic with the local node.
    #[serde(default)]
    pub active: bool,
    /// Whether this node represents the local machine (`Self`).
    #[serde(default)]
    pub is_self: bool,
    /// ACL tags attached to this node (e.g. `tag:server`).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Whether this peer is currently used as an exit node.
    #[serde(default)]
    pub exit_node: bool,
    /// Whether this peer advertises itself as an exit node option.
    #[serde(default)]
    pub exit_node_option: bool,
    /// RFC3339 timestamp of when this node was last seen, if non-zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
}

impl TailscaleNode {
    /// Short display name derived from the first `MagicDNS` label or `host_name`.
    #[must_use]
    pub fn short_name(&self) -> &str {
        if let Some(first_label) = self
            .dns_name
            .split('.')
            .next()
            .filter(|label| !label.is_empty())
        {
            return first_label;
        }
        if !self.host_name.is_empty() {
            return &self.host_name;
        }
        self.ipv4
            .as_deref()
            .or(self.ipv6.as_deref())
            .unwrap_or(&self.id)
    }

    /// Best dialable address for this node (`dns_name`, then `ipv4`, then `ipv6`).
    #[must_use]
    pub fn primary_addr(&self) -> Option<&str> {
        if self.dns_name.is_empty() {
            self.ipv4.as_deref().or(self.ipv6.as_deref())
        } else {
            Some(&self.dns_name)
        }
    }

    /// Convert this peer into a [`HostEntry`] using [`HostEndpoint::Tailscale`].
    #[must_use]
    pub fn to_host_entry(&self, port: u16) -> Option<HostEntry> {
        let dial_name = self.primary_addr()?;
        let id = slugify_host_id(self.short_name())
            .or_else(|_| slugify_host_id(dial_name))
            .ok()?;
        let entry = HostEntry {
            id,
            label: self.short_name().to_owned(),
            transport: HostEndpoint::Tailscale {
                dns_name: dial_name.to_owned(),
                ip: self.ipv4.clone().or_else(|| self.ipv6.clone()),
                port,
                auth_token: None,
            },
            ink: None,
            source: HostSource::Tailscale,
            prefer_compat_ssh: false,
        };
        entry.validate().ok()?;
        Some(entry)
    }
}

/// Discover Tailscale peers using the default 3-second timeout.
///
/// Gracefully returns [`TailscaleDiscovery::unavailable()`] if Tailscale is not
/// installed, not running, or times out.
#[must_use]
pub fn discover_tailscale_peers() -> TailscaleDiscovery {
    discover_tailscale_peers_with_timeout(DEFAULT_TAILSCALE_TIMEOUT)
}

/// Discover Tailscale peers with a custom command timeout.
#[must_use]
pub fn discover_tailscale_peers_with_timeout(timeout: Duration) -> TailscaleDiscovery {
    for candidate in candidate_tailscale_binaries() {
        if let Some(discovery) = try_run_tailscale_binary(&candidate, timeout) {
            return discovery;
        }
    }
    TailscaleDiscovery::unavailable()
}

/// Execute a specific `tailscale` binary with `status --json` and a bounded timeout.
///
/// Never errors fatally: returns `available: false` if execution fails, times out,
/// or produces unparseable JSON.
#[must_use]
pub fn run_tailscale_command(binary: &Path, timeout: Duration) -> TailscaleDiscovery {
    try_run_tailscale_binary(binary, timeout).unwrap_or_else(TailscaleDiscovery::unavailable)
}

fn candidate_tailscale_binaries() -> Vec<PathBuf> {
    let mut candidates = vec![PathBuf::from("tailscale")];
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from(MACOS_TAILSCALE_APP_BIN));
        candidates.push(PathBuf::from("/opt/homebrew/bin/tailscale"));
        candidates.push(PathBuf::from("/usr/local/bin/tailscale"));
    }
    candidates
}

fn try_run_tailscale_binary(binary: &Path, timeout: Duration) -> Option<TailscaleDiscovery> {
    let mut child = match Command::new(binary)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            debug!(binary = %binary.display(), %error, "tailscale binary unavailable");
            return None;
        }
    };

    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    debug!(binary = %binary.display(), "tailscale status timed out");
                    break None;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                debug!(binary = %binary.display(), %error, "error waiting for tailscale");
                break None;
            }
        }
    };

    // Return immediately on timeout without blocking on any orphaned grandchild holding stdout.
    let status = status?;
    let output_bytes = reader.join().unwrap_or_default();
    if !status.success() {
        // Tailscale may still emit JSON describing BackendState="Stopped" with non-zero exit.
        if let Ok(text) = std::str::from_utf8(&output_bytes)
            && let Ok(mut parsed) = parse_tailscale_status_json(text)
        {
            parsed.available = false;
            return Some(parsed);
        }
        return Some(TailscaleDiscovery::unavailable());
    }

    let text = std::str::from_utf8(&output_bytes).ok()?;
    match parse_tailscale_status_json(text) {
        Ok(discovery) => Some(discovery),
        Err(error) => {
            debug!(binary = %binary.display(), %error, "failed to parse tailscale status json");
            Some(TailscaleDiscovery::unavailable())
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawTailscaleStatus {
    #[serde(rename = "BackendState", default)]
    backend_state: Option<String>,
    #[serde(rename = "MagicDNSSuffix", default)]
    magic_dns_suffix: Option<String>,
    #[serde(rename = "CurrentTailnet", default)]
    current_tailnet: Option<RawTailnet>,
    #[serde(rename = "Self", default)]
    self_node: Option<RawTailscalePeer>,
    #[serde(rename = "Peer", default)]
    peer: Option<BTreeMap<String, RawTailscalePeer>>,
}

#[derive(Debug, Deserialize)]
struct RawTailnet {
    #[serde(rename = "MagicDNSSuffix", default)]
    magic_dns_suffix: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
struct RawTailscalePeer {
    #[serde(rename = "ID", default)]
    id: Option<String>,
    #[serde(rename = "PublicKey", default)]
    public_key: Option<String>,
    #[serde(rename = "HostName", default)]
    host_name: Option<String>,
    #[serde(rename = "DNSName", default)]
    dns_name: Option<String>,
    #[serde(rename = "OS", default)]
    os: Option<String>,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Option<Vec<String>>,
    #[serde(rename = "Online", default)]
    online: bool,
    #[serde(rename = "Active", default)]
    active: bool,
    #[serde(rename = "Tags", default)]
    tags: Option<Vec<String>>,
    #[serde(rename = "ExitNode", default)]
    exit_node: bool,
    #[serde(rename = "ExitNodeOption", default)]
    exit_node_option: bool,
    #[serde(rename = "LastSeen", default)]
    last_seen: Option<String>,
}

/// Pure parser for the JSON output of `tailscale status --json`.
pub fn parse_tailscale_status_json(json: &str) -> Result<TailscaleDiscovery, HostError> {
    let raw: RawTailscaleStatus = serde_json::from_str(json)?;
    let backend_state = raw
        .backend_state
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let available = backend_state
        .as_deref()
        .is_some_and(|state| state.eq_ignore_ascii_case("Running"));

    let tailnet_domain = raw
        .magic_dns_suffix
        .or_else(|| raw.current_tailnet.and_then(|t| t.magic_dns_suffix))
        .map(|suffix| suffix.trim().trim_end_matches('.').to_owned())
        .filter(|suffix| !suffix.is_empty());

    let self_node = raw.self_node.map(|node| convert_raw_peer(node, None, true));

    let mut peers: Vec<TailscaleNode> = raw
        .peer
        .unwrap_or_default()
        .into_iter()
        .map(|(map_key, node)| convert_raw_peer(node, Some(map_key), false))
        .collect();

    peers.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| {
                a.short_name()
                    .to_ascii_lowercase()
                    .cmp(&b.short_name().to_ascii_lowercase())
            })
            .then_with(|| a.dns_name.cmp(&b.dns_name))
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(TailscaleDiscovery {
        self_node,
        peers,
        tailnet_domain,
        backend_state,
        available,
    })
}

fn convert_raw_peer(
    raw: RawTailscalePeer,
    map_key: Option<String>,
    is_self: bool,
) -> TailscaleNode {
    let tailscale_ips = raw.tailscale_ips.unwrap_or_default();
    let mut ipv4 = None;
    let mut ipv6 = None;
    for ip in &tailscale_ips {
        if let Ok(parsed) = ip.parse::<IpAddr>() {
            match parsed {
                IpAddr::V4(_) if ipv4.is_none() => ipv4 = Some(ip.clone()),
                IpAddr::V6(_) if ipv6.is_none() => ipv6 = Some(ip.clone()),
                _ => {}
            }
        }
    }

    let id = raw
        .id
        .filter(|s| !s.is_empty())
        .or_else(|| raw.public_key.filter(|s| !s.is_empty()))
        .or(map_key)
        .unwrap_or_default();

    let dns_name = raw
        .dns_name
        .unwrap_or_default()
        .trim()
        .trim_end_matches('.')
        .to_owned();

    let last_seen = raw
        .last_seen
        .filter(|ts| !ts.is_empty() && !ts.starts_with("0001-01-01"));

    TailscaleNode {
        id,
        host_name: raw.host_name.unwrap_or_default().trim().to_owned(),
        dns_name,
        ipv4,
        ipv6,
        tailscale_ips,
        os: raw.os.unwrap_or_default().trim().to_owned(),
        online: raw.online,
        active: raw.active,
        is_self,
        tags: raw.tags.unwrap_or_default(),
        exit_node: raw.exit_node,
        exit_node_option: raw.exit_node_option,
        last_seen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIXED_FLEET_FIXTURE: &str = r#"{
        "Version": "1.76.1-t42",
        "TUN": true,
        "BackendState": "Running",
        "HaveNodeKey": true,
        "MagicDNSSuffix": "tail9f3a1.ts.net",
        "CurrentTailnet": {
            "Name": "ryan@example.com",
            "MagicDNSSuffix": "tail9f3a1.ts.net",
            "MagicDNSEnabled": true
        },
        "Self": {
            "ID": "n1000SELF",
            "PublicKey": "nodekey:self0001",
            "HostName": "macbook-pro",
            "DNSName": "macbook-pro.tail9f3a1.ts.net.",
            "OS": "macOS",
            "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::10"],
            "Online": true,
            "Active": false,
            "Tags": null,
            "ExitNode": false,
            "ExitNodeOption": false,
            "LastSeen": "0001-01-01T00:00:00Z"
        },
        "Peer": {
            "nodekey:win0003": {
                "ID": "n3000WIN",
                "PublicKey": "nodekey:win0003",
                "HostName": "WIN-WORKSTATION",
                "DNSName": "win-workstation.tail9f3a1.ts.net.",
                "OS": "windows",
                "TailscaleIPs": ["100.64.0.30", "fd7a:115c:a1e0::30"],
                "Online": true,
                "Active": false,
                "Tags": [],
                "ExitNode": false,
                "ExitNodeOption": false,
                "LastSeen": "2026-11-29T03:10:00Z"
            },
            "nodekey:linux0002": {
                "ID": "n2000LNX",
                "PublicKey": "nodekey:linux0002",
                "HostName": "gpu-box",
                "DNSName": "gpu-box.tail9f3a1.ts.net.",
                "OS": "linux",
                "TailscaleIPs": ["100.64.0.20", "fd7a:115c:a1e0::20"],
                "Online": true,
                "Active": true,
                "Tags": ["tag:gpu", "tag:mux"],
                "ExitNode": false,
                "ExitNodeOption": true,
                "LastSeen": "2026-11-29T03:20:00Z"
            },
            "nodekey:android0004": {
                "ID": "n4000AND",
                "PublicKey": "nodekey:android0004",
                "HostName": "pixel-9-pro",
                "DNSName": "pixel-9-pro.tail9f3a1.ts.net.",
                "OS": "android",
                "TailscaleIPs": ["100.64.0.40", "fd7a:115c:a1e0::40"],
                "Online": false,
                "Active": false,
                "Tags": null,
                "ExitNode": false,
                "ExitNodeOption": false,
                "LastSeen": "2026-11-28T19:00:00Z"
            }
        }
    }"#;

    #[test]
    fn parses_realistic_mixed_os_tailscale_status_json() {
        let discovery = parse_tailscale_status_json(MIXED_FLEET_FIXTURE).expect("parse fixture");
        assert!(discovery.available);
        assert_eq!(discovery.backend_state.as_deref(), Some("Running"));
        assert_eq!(
            discovery.tailnet_domain.as_deref(),
            Some("tail9f3a1.ts.net")
        );

        let self_node = discovery.self_node.expect("self node");
        assert!(self_node.is_self);
        assert_eq!(self_node.os, "macOS");
        assert_eq!(self_node.dns_name, "macbook-pro.tail9f3a1.ts.net");
        assert_eq!(self_node.ipv4.as_deref(), Some("100.64.0.10"));
        assert_eq!(self_node.ipv6.as_deref(), Some("fd7a:115c:a1e0::10"));
        assert_eq!(self_node.last_seen, None);

        assert_eq!(discovery.peers.len(), 3);
        let peer_summary: Vec<(&str, &str, bool)> = discovery
            .peers
            .iter()
            .map(|p| (p.short_name(), p.os.as_str(), p.online))
            .collect();
        assert_eq!(
            peer_summary,
            vec![
                ("gpu-box", "linux", true),
                ("win-workstation", "windows", true),
                ("pixel-9-pro", "android", false),
            ]
        );
        assert!(discovery.peers[0].active);
        assert_eq!(discovery.peers[0].tags, vec!["tag:gpu", "tag:mux"]);
        assert!(discovery.peers[0].exit_node_option);
        assert_eq!(
            discovery.peers[2].last_seen.as_deref(),
            Some("2026-11-28T19:00:00Z")
        );
    }

    #[test]
    fn converts_tailscale_peer_to_host_entry() {
        let discovery = parse_tailscale_status_json(MIXED_FLEET_FIXTURE).expect("parse fixture");
        let entry = discovery.peers[0]
            .to_host_entry(7878)
            .expect("peer converts to host entry");
        assert_eq!(entry.id, "gpu-box");
        assert_eq!(entry.source, HostSource::Tailscale);
        assert_eq!(
            entry.transport,
            HostEndpoint::Tailscale {
                dns_name: "gpu-box.tail9f3a1.ts.net".to_owned(),
                ip: Some("100.64.0.20".to_owned()),
                port: 7878,
                auth_token: None,
            }
        );
    }

    #[test]
    fn handles_stopped_backend_and_null_peers_gracefully() {
        let stopped_json = r#"{
            "BackendState": "Stopped",
            "CurrentTailnet": {
                "MagicDNSSuffix": "tail-fallback.ts.net."
            },
            "Self": null,
            "Peer": null
        }"#;
        let discovery = parse_tailscale_status_json(stopped_json).expect("parse stopped");
        assert!(!discovery.available);
        assert_eq!(discovery.backend_state.as_deref(), Some("Stopped"));
        assert_eq!(
            discovery.tailnet_domain.as_deref(),
            Some("tail-fallback.ts.net")
        );
        assert!(discovery.self_node.is_none());
        assert!(discovery.peers.is_empty());
    }

    #[test]
    fn missing_binary_returns_unavailable_never_panics() {
        let discovery = run_tailscale_command(
            Path::new("/nonexistent/path/to/tailscale-binary"),
            Duration::from_millis(200),
        );
        assert!(!discovery.available);
        assert!(discovery.peers.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn hanging_binary_is_killed_after_timeout() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("temp dir");
        let script = dir.path().join("fake-tailscale");
        std::fs::write(&script, "#!/bin/sh\nsleep 10\n").expect("write fake script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod +x");

        let started = Instant::now();
        let discovery = run_tailscale_command(&script, Duration::from_millis(120));
        assert!(!discovery.available);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "command should be killed shortly after timeout"
        );
    }

    #[cfg(unix)]
    #[test]
    fn mock_binary_outputs_parsed_discovery() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("temp dir");
        let json_path = dir.path().join("status.json");
        std::fs::write(&json_path, MIXED_FLEET_FIXTURE).expect("write fixture");
        let script = dir.path().join("fake-tailscale");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ncat \"{}\"\n", json_path.display()),
        )
        .expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod +x");

        let discovery = run_tailscale_command(&script, Duration::from_secs(2));
        assert!(discovery.available);
        assert_eq!(discovery.peers.len(), 3);
    }

    #[test]
    fn handles_magic_dns_disabled_and_needs_login_states() {
        let json = r#"{
            "BackendState": "Running",
            "Peer": {
                "nodekey:bare01": {
                    "ID": "n555",
                    "HostName": "bare-linux",
                    "DNSName": "",
                    "OS": "linux",
                    "TailscaleIPs": ["100.100.1.5"],
                    "Online": true
                }
            }
        }"#;
        let discovery = parse_tailscale_status_json(json).expect("parse no-magicdns");
        assert!(discovery.available);
        assert_eq!(discovery.tailnet_domain, None);
        assert_eq!(discovery.peers.len(), 1);
        assert_eq!(discovery.peers[0].short_name(), "bare-linux");
        assert_eq!(discovery.peers[0].primary_addr(), Some("100.100.1.5"));

        let entry = discovery.peers[0].to_host_entry(7878).expect("entry");
        assert_eq!(entry.id, "bare-linux");
        assert_eq!(
            entry.transport,
            HostEndpoint::Tailscale {
                dns_name: "100.100.1.5".to_owned(),
                ip: Some("100.100.1.5".to_owned()),
                port: 7878,
                auth_token: None,
            }
        );

        let needs_login = parse_tailscale_status_json(r#"{"BackendState":"NeedsLogin"}"#)
            .expect("parse needs login");
        assert!(!needs_login.available);
        assert_eq!(needs_login.backend_state.as_deref(), Some("NeedsLogin"));

        assert!(parse_tailscale_status_json("{not valid json").is_err());
    }
}
