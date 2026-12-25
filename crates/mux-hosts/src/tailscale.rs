//! Tailnet peer discovery via `tailscale status --json`.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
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

/// Returns `true` when `ip` belongs to Tailscale's private address space:
/// IPv4 CGNAT `100.64.0.0/10` (`100.64.0.0`..=`100.127.255.255`) or Tailscale's
/// ULA IPv6 prefix `fd7a:115c:a1e0::/48`.
#[must_use]
pub const fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_tailscale_ipv4(v4),
        IpAddr::V6(v6) => is_tailscale_ipv6(v6),
    }
}

/// Returns `true` when `ip` lies in Tailscale's CGNAT `100.64.0.0/10` range.
#[must_use]
pub const fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (b & 0b1100_0000) == 64
}

/// Returns `true` when `ip` lies in Tailscale's `fd7a:115c:a1e0::/48` ULA range.
#[must_use]
pub const fn is_tailscale_ipv6(ip: Ipv6Addr) -> bool {
    let [a, b, c, ..] = ip.segments();
    a == 0xfd7a && b == 0x115c && c == 0xa1e0
}

/// Fast local Tailscale IPv4 lookup.
///
/// Priority order:
/// 1. Local `UP,RUNNING` tunnel interface carrying BOTH `100.64.0.0/10` IPv4 and
///    Tailscale's unique `fd7a:115c:a1e0::/48` IPv6 (sub-5ms, immune to corporate
///    VPNs like Zscaler/WARP/GlobalProtect that also use `100.64.0.0/10`).
/// 2. Authoritative `tailscale status --json` `Self.TailscaleIPs` IPv4 (handles
///    tailnets where IPv6 is disabled without picking a corporate VPN `utun`).
/// 3. Fallback `UP,RUNNING` tunnel interface with `100.64.0.0/10` if the CLI is
///    unreachable.
#[must_use]
pub fn local_tailscale_ipv4() -> Option<Ipv4Addr> {
    let (confirmed, fallback) = detect_local_tailscale_ipv4_candidates();
    if let Some(ip) = confirmed {
        return Some(ip);
    }
    let discovery = discover_tailscale_peers_with_timeout(Duration::from_secs(2));
    if discovery.available
        && let Some(ip) = discovery
            .self_node
            .and_then(|node| node.ipv4)
            .and_then(|raw| raw.parse::<Ipv4Addr>().ok())
    {
        return Some(ip);
    }
    fallback
}

/// Inspect local network interfaces (`ifconfig` on macOS/BSD, `ip` on Linux)
/// for an active Tailscale tunnel IPv4 address in `100.64.0.0/10`.
#[must_use]
pub fn detect_local_tailscale_ipv4() -> Option<Ipv4Addr> {
    let (confirmed, fallback) = detect_local_tailscale_ipv4_candidates();
    confirmed.or(fallback)
}

fn detect_local_tailscale_ipv4_candidates() -> (Option<Ipv4Addr>, Option<Ipv4Addr>) {
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd"))]
    {
        for bin in ["/sbin/ifconfig", "ifconfig"] {
            if let Ok(output) = Command::new(bin)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                && output.status.success()
                && let Ok(text) = std::str::from_utf8(&output.stdout)
            {
                return parse_ifconfig_tailscale_ipv4_split(text);
            }
        }
        (None, None)
    }

    #[cfg(target_os = "linux")]
    {
        for bin in ["/sbin/ip", "/usr/sbin/ip", "ip"] {
            if let Ok(output) = Command::new(bin)
                .args(["-o", "addr", "show", "up"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                && output.status.success()
                && let Ok(text) = std::str::from_utf8(&output.stdout)
            {
                return parse_ip_addr_tailscale_ipv4_split(text);
            }
        }
        (None, None)
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "linux"
    )))]
    {
        (None, None)
    }
}

/// Parse `ifconfig` output and return the local Tailscale IPv4 address.
///
/// Prefers an `UP` tunnel interface (`utun*` / `tailscale*`) that also carries
/// Tailscale's unique `fd7a:115c:a1e0::/48` IPv6 prefix, falling back to any
/// `UP` tunnel interface with a `100.64.0.0/10` IPv4 address.
#[must_use]
pub fn parse_ifconfig_tailscale_ipv4(output: &str) -> Option<Ipv4Addr> {
    let (confirmed, fallback) = parse_ifconfig_tailscale_ipv4_split(output);
    confirmed.or(fallback)
}

fn parse_ifconfig_tailscale_ipv4_split(output: &str) -> (Option<Ipv4Addr>, Option<Ipv4Addr>) {
    let mut current_iface = String::new();
    let mut current_up = false;
    let mut current_v4: Option<Ipv4Addr> = None;
    let mut current_has_ts_v6 = false;
    let mut confirmed_v4: Option<Ipv4Addr> = None;
    let mut fallback_v4: Option<Ipv4Addr> = None;

    let finalize = |iface: &str,
                    up: bool,
                    v4: Option<Ipv4Addr>,
                    has_ts_v6: bool,
                    confirmed: &mut Option<Ipv4Addr>,
                    fallback: &mut Option<Ipv4Addr>| {
        let Some(ip) = v4 else {
            return;
        };
        if !up {
            return;
        }
        let is_tunnel = iface.starts_with("utun") || iface.starts_with("tailscale");
        if has_ts_v6 && confirmed.is_none() {
            *confirmed = Some(ip);
        } else if is_tunnel && fallback.is_none() {
            *fallback = Some(ip);
        }
    };

    for line in output.lines() {
        if !line.starts_with(char::is_whitespace) {
            finalize(
                &current_iface,
                current_up,
                current_v4,
                current_has_ts_v6,
                &mut confirmed_v4,
                &mut fallback_v4,
            );
            current_iface.clear();
            current_up = false;
            current_v4 = None;
            current_has_ts_v6 = false;
            if let Some((name, rest)) = line.split_once(':') {
                name.trim().clone_into(&mut current_iface);
                current_up = rest.contains("UP") && rest.contains("RUNNING");
            }
            continue;
        }

        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("inet ") {
            if let Some(token) = rest.split_whitespace().next()
                && let Ok(ip) = token.parse::<Ipv4Addr>()
                && is_tailscale_ipv4(ip)
            {
                current_v4 = Some(ip);
            }
        } else if let Some(rest) = trimmed.strip_prefix("inet6 ")
            && let Some(token) = rest.split_whitespace().next()
        {
            let bare = token.split('%').next().unwrap_or(token);
            if let Ok(ip) = bare.parse::<Ipv6Addr>()
                && is_tailscale_ipv6(ip)
            {
                current_has_ts_v6 = true;
            }
        }
    }

    finalize(
        &current_iface,
        current_up,
        current_v4,
        current_has_ts_v6,
        &mut confirmed_v4,
        &mut fallback_v4,
    );
    (confirmed_v4, fallback_v4)
}

/// Parse `ip -o addr show up` output (Linux) for the local Tailscale IPv4 address.
#[must_use]
pub fn parse_ip_addr_tailscale_ipv4(output: &str) -> Option<Ipv4Addr> {
    let (confirmed, fallback) = parse_ip_addr_tailscale_ipv4_split(output);
    confirmed.or(fallback)
}

fn parse_ip_addr_tailscale_ipv4_split(output: &str) -> (Option<Ipv4Addr>, Option<Ipv4Addr>) {
    let mut iface_v4: BTreeMap<String, Ipv4Addr> = BTreeMap::new();
    let mut iface_ts_v6: BTreeMap<String, bool> = BTreeMap::new();

    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let _idx = parts.next();
        let Some(iface) = parts.next() else {
            continue;
        };
        let Some(family) = parts.next() else {
            continue;
        };
        let Some(addr_cidr) = parts.next() else {
            continue;
        };
        let bare = addr_cidr.split('/').next().unwrap_or(addr_cidr);
        match family {
            "inet" => {
                if let Ok(ip) = bare.parse::<Ipv4Addr>()
                    && is_tailscale_ipv4(ip)
                {
                    iface_v4.entry(iface.to_owned()).or_insert(ip);
                }
            }
            "inet6" => {
                if let Ok(ip) = bare.parse::<Ipv6Addr>()
                    && is_tailscale_ipv6(ip)
                {
                    iface_ts_v6.insert(iface.to_owned(), true);
                }
            }
            _ => {}
        }
    }

    let mut confirmed = None;
    let mut fallback = None;
    for (iface, ip) in &iface_v4 {
        if iface_ts_v6.get(iface).copied().unwrap_or(false) && confirmed.is_none() {
            confirmed = Some(*ip);
        } else if (iface.starts_with("tailscale") || iface.starts_with("utun"))
            && fallback.is_none()
        {
            fallback = Some(*ip);
        }
    }
    (confirmed, fallback)
}

/// Parse `ifconfig` output and return the local Tailscale IPv6 address
/// (`fd7a:115c:a1e0::/48`) on an `UP,RUNNING` interface, if present.
#[must_use]
pub fn parse_ifconfig_tailscale_ipv6(output: &str) -> Option<Ipv6Addr> {
    let mut current_up = false;
    for line in output.lines() {
        if !line.starts_with(char::is_whitespace) {
            current_up = line
                .split_once(':')
                .is_some_and(|(_, rest)| rest.contains("UP") && rest.contains("RUNNING"));
            continue;
        }
        if !current_up {
            continue;
        }
        if let Some(rest) = line.trim().strip_prefix("inet6 ")
            && let Some(token) = rest.split_whitespace().next()
        {
            let bare = token.split('%').next().unwrap_or(token);
            if let Ok(ip) = bare.parse::<Ipv6Addr>()
                && is_tailscale_ipv6(ip)
            {
                return Some(ip);
            }
        }
    }
    None
}

/// Fast local Tailscale IPv6 (`fd7a:115c:a1e0::/48`) lookup from local interfaces.
#[must_use]
pub fn detect_local_tailscale_ipv6() -> Option<Ipv6Addr> {
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd"))]
    {
        for bin in ["/sbin/ifconfig", "ifconfig"] {
            if let Ok(output) = Command::new(bin)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                && output.status.success()
                && let Ok(text) = std::str::from_utf8(&output.stdout)
                && let Some(ip) = parse_ifconfig_tailscale_ipv6(text)
            {
                return Some(ip);
            }
        }
        None
    }

    #[cfg(target_os = "linux")]
    {
        for bin in ["/sbin/ip", "/usr/sbin/ip", "ip"] {
            if let Ok(output) = Command::new(bin)
                .args(["-6", "-o", "addr", "show", "up"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                && output.status.success()
                && let Ok(text) = std::str::from_utf8(&output.stdout)
            {
                for line in text.lines() {
                    let mut parts = line.split_whitespace();
                    let _idx = parts.next();
                    let _iface = parts.next();
                    let Some(family) = parts.next() else {
                        continue;
                    };
                    let Some(addr_cidr) = parts.next() else {
                        continue;
                    };
                    if family == "inet6" {
                        let bare = addr_cidr.split('/').next().unwrap_or(addr_cidr);
                        if let Ok(ip) = bare.parse::<Ipv6Addr>()
                            && is_tailscale_ipv6(ip)
                        {
                            return Some(ip);
                        }
                    }
                }
            }
        }
        None
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "linux"
    )))]
    {
        None
    }
}

/// Discover Tailscale peers with a custom command timeout.
#[must_use]
pub fn discover_tailscale_peers_with_timeout(timeout: Duration) -> TailscaleDiscovery {
    let mut last_parsed: Option<TailscaleDiscovery> = None;
    for candidate in candidate_tailscale_binaries() {
        if let Some(discovery) = try_run_tailscale_binary(&candidate, timeout) {
            if discovery.available {
                return discovery;
            }
            if discovery.backend_state.is_some() {
                last_parsed = Some(discovery);
            }
        }
    }
    if let Some(parsed) = last_parsed {
        return parsed;
    }
    // Fall back to local tunnel interface detection so local Tailscale IP
    // binding & Mobile PWA URLs still work even if the CLI is unreachable.
    if let Some(ip) = detect_local_tailscale_ipv4() {
        let ip_str = ip.to_string();
        return TailscaleDiscovery {
            self_node: Some(TailscaleNode {
                id: "local-tailscale".to_owned(),
                host_name: ip_str.clone(),
                dns_name: String::new(),
                os: std::env::consts::OS.to_owned(),
                tailscale_ips: vec![ip_str.clone()],
                ipv4: Some(ip_str),
                ipv6: None,
                online: true,
                active: true,
                is_self: true,
                tags: Vec::new(),
                exit_node: false,
                exit_node_option: false,
                last_seen: None,
            }),
            peers: Vec::new(),
            tailnet_domain: None,
            backend_state: Some("Running".to_owned()),
            available: true,
        };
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
    #[serde(
        rename = "Online",
        default,
        deserialize_with = "deserialize_bool_or_null"
    )]
    online: bool,
    #[serde(
        rename = "Active",
        default,
        deserialize_with = "deserialize_bool_or_null"
    )]
    active: bool,
    #[serde(rename = "Tags", default)]
    tags: Option<Vec<String>>,
    #[serde(
        rename = "ExitNode",
        default,
        deserialize_with = "deserialize_bool_or_null"
    )]
    exit_node: bool,
    #[serde(
        rename = "ExitNodeOption",
        default,
        deserialize_with = "deserialize_bool_or_null"
    )]
    exit_node_option: bool,
    #[serde(rename = "LastSeen", default)]
    last_seen: Option<String>,
}

fn deserialize_bool_or_null<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(false))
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
        .filter(|node| !is_external_vpn_exit_node(node, tailnet_domain.as_deref()))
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

/// Filter out third-party VPN exit nodes (such as Mullvad VPN add-on exit
/// nodes in `*.mullvad.ts.net` or tagged `tag:mullvad-exit-node`) so only the
/// user's own machines appear in Teleport and Mobile PWA peer lists.
fn is_external_vpn_exit_node(node: &TailscaleNode, tailnet_domain: Option<&str>) -> bool {
    let dns = node.dns_name.trim_end_matches('.').to_ascii_lowercase();
    if dns.ends_with(".mullvad.ts.net") || dns == "mullvad.ts.net" {
        return true;
    }
    if node
        .tags
        .iter()
        .any(|tag| tag.to_ascii_lowercase().contains("mullvad"))
    {
        return true;
    }
    if node.host_name.to_ascii_lowercase().contains(".mullvad.") {
        return true;
    }
    // If we know the user's MagicDNS suffix and this node is an exit-node
    // option living outside the user's tailnet domain (e.g. another VPN exit
    // provider), exclude it while keeping the user's own exit nodes.
    if node.exit_node_option
        && !dns.is_empty()
        && let Some(suffix) = tailnet_domain
    {
        let suffix_lower = suffix.trim_end_matches('.').to_ascii_lowercase();
        if !suffix_lower.is_empty() && !dns.ends_with(&format!(".{suffix_lower}")) {
            return true;
        }
    }
    false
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

    #[test]
    fn tailscale_ip_classification_and_interface_parsers_work() {
        assert!(is_tailscale_ip("100.64.0.1".parse().expect("ip")));
        assert!(is_tailscale_ip("100.100.240.348".parse().expect("ip")));
        assert!(is_tailscale_ip("100.127.255.254".parse().expect("ip")));
        assert!(!is_tailscale_ip("100.63.255.255".parse().expect("ip")));
        assert!(!is_tailscale_ip("100.128.0.1".parse().expect("ip")));
        assert!(!is_tailscale_ip("127.0.0.1".parse().expect("ip")));
        assert!(!is_tailscale_ip("192.168.1.5".parse().expect("ip")));
        assert!(is_tailscale_ip(
            "fd7a:115c:a1e0::f00d:30a".parse().expect("ip6")
        ));
        assert!(!is_tailscale_ip("fe80::1".parse().expect("ip6")));

        let mac_ifconfig = "\
lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384
\tinet 127.0.0.1 netmask 0xff000000
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 192.168.4.33 netmask 0xfffffc00 broadcast 192.168.7.255
utun5: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1500
utun6: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1280
\tinet6 fe80::fc4b:9508:3c5e:a4e7%utun6 prefixlen 64 scopeid 0x18
\tinet 100.100.240.348 --> 100.100.240.348 netmask 0xffffffff
\tinet6 fd7a:115c:a1e0::f00d:30a prefixlen 48
";
        assert_eq!(
            parse_ifconfig_tailscale_ipv4(mac_ifconfig),
            Some(Ipv4Addr::new(100, 76, 152, 69))
        );

        let linux_ip = "\
1: lo    inet 127.0.0.1/8 scope host lo
2: eth0  inet 10.0.0.12/24 brd 10.0.0.255 scope global eth0
3: tailscale0 inet 100.88.12.3/32 scope global tailscale0
3: tailscale0 inet6 fd7a:115c:a1e0::1234/128 scope global
";
        assert_eq!(
            parse_ip_addr_tailscale_ipv4(linux_ip),
            Some(Ipv4Addr::new(100, 88, 12, 3))
        );
    }

    #[test]
    fn null_booleans_in_tailscale_status_json_do_not_fail_parsing() {
        let json = r#"{
            "BackendState": "Running",
            "Self": {
                "ID": "self-1",
                "HostName": "Personal Mac",
                "DNSName": "mac-personal.tail123abc.ts.net.",
                "OS": "macOS",
                "TailscaleIPs": ["100.100.240.348"],
                "Online": null,
                "Active": null,
                "ExitNode": null,
                "ExitNodeOption": null
            }
        }"#;
        let parsed = parse_tailscale_status_json(json).expect("null bools ok");
        assert!(parsed.available);
        assert_eq!(
            parsed.self_node.as_ref().and_then(|n| n.ipv4.as_deref()),
            Some("100.100.240.348")
        );
    }

    #[test]
    fn filters_out_mullvad_vpn_exit_nodes_while_keeping_own_exit_nodes() {
        let json = r#"{
            "BackendState": "Running",
            "MagicDNSSuffix": "tail123abc.ts.net",
            "Self": {
                "ID": "self-1",
                "HostName": "Personal Mac",
                "DNSName": "mac-personal.tail123abc.ts.net.",
                "OS": "macOS",
                "TailscaleIPs": ["100.100.240.348", "fd7a:115c:a1e0::f00d:30a"],
                "Online": true
            },
            "Peer": {
                "nodekey:own-box": {
                    "ID": "own-1",
                    "HostName": "home-server",
                    "DNSName": "home-server.tail123abc.ts.net.",
                    "OS": "linux",
                    "TailscaleIPs": ["100.76.152.70"],
                    "Online": true,
                    "ExitNodeOption": true
                },
                "nodekey:mullvad-1": {
                    "ID": "mv-1",
                    "HostName": "gb-lon-wg-001",
                    "DNSName": "gb-lon-wg-001.mullvad.ts.net.",
                    "OS": "linux",
                    "TailscaleIPs": ["100.64.99.1"],
                    "Online": true,
                    "ExitNodeOption": true,
                    "Tags": ["tag:mullvad-exit-node"]
                },
                "nodekey:mullvad-2": {
                    "ID": "mv-2",
                    "HostName": "us-nyc-wg-301.mullvad.ts.net",
                    "DNSName": "us-nyc-wg-301.mullvad.ts.net.",
                    "OS": "linux",
                    "TailscaleIPs": ["100.64.99.2"],
                    "Online": true,
                    "ExitNodeOption": true
                }
            }
        }"#;
        let parsed = parse_tailscale_status_json(json).expect("parse with mullvad");
        assert_eq!(parsed.peers.len(), 1);
        assert_eq!(parsed.peers[0].host_name, "home-server");
    }

    #[test]
    fn corporate_vpn_cgnat_utun_is_not_treated_as_confirmed_tailscale() {
        let ifconfig_vpn_only = "\
utun3: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1350
\tinet 100.64.1.9 --> 100.64.1.9 netmask 0xffffffff
";
        let (confirmed, fallback) = parse_ifconfig_tailscale_ipv4_split(ifconfig_vpn_only);
        assert_eq!(confirmed, None);
        assert_eq!(fallback, Some(Ipv4Addr::new(100, 64, 1, 9)));

        let ifconfig_vpn_and_ts = "\
utun3: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1350
\tinet 100.64.1.9 --> 100.64.1.9 netmask 0xffffffff
utun6: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1280
\tinet 100.88.2.3 --> 100.88.2.3 netmask 0xffffffff
\tinet6 fd7a:115c:a1e0::2 prefixlen 128
";
        let (confirmed, fallback) = parse_ifconfig_tailscale_ipv4_split(ifconfig_vpn_and_ts);
        assert_eq!(confirmed, Some(Ipv4Addr::new(100, 88, 2, 3)));
        assert_eq!(fallback, Some(Ipv4Addr::new(100, 64, 1, 9)));
    }
}
