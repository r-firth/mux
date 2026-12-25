//! Unified host catalog merging Saved, Tailscale, and SSH config entries, plus
//! live probe state and priority sorting.

use std::cmp::Ordering;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::registry::{DEFAULT_MUX_PORT, HostEndpoint, HostEntry, HostSource};
use crate::ssh_config::SshConfigHost;
use crate::tailscale::{TailscaleDiscovery, TailscaleNode};

/// Live reachability and capability probe state for a host in the catalog.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HostProbeState {
    /// Host has not been probed yet.
    #[default]
    Unknown,
    /// A probe is currently in flight.
    Probing,
    /// Host is reachable and running a compatible native `muxd`.
    NativeMuxd {
        rtt_ms: u32,
        sessions: u32,
        waiting_agents: u32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        host_id: String,
        hostname: String,
        os: String,
        arch: String,
        protocol_version: u32,
    },
    /// Host is reachable over SSH without native `muxd` (Compatibility Mode).
    CompatSsh { rtt_ms: u32 },
    /// Host runs `muxd`, but with an incompatible protocol version.
    ProtocolMismatch { client: u32, server: u32 },
    /// Host requires bearer authentication before attaching.
    AuthRequired,
    /// Host could not be reached.
    Offline { reason: String },
}

impl HostProbeState {
    /// Whether the host is ready to open a native `muxd` or compat SSH session.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::NativeMuxd { .. } | Self::CompatSsh { .. })
    }

    /// Whether the host responded over the network (including auth/protocol errors).
    #[must_use]
    pub const fn is_reachable(&self) -> bool {
        matches!(
            self,
            Self::NativeMuxd { .. }
                | Self::CompatSsh { .. }
                | Self::ProtocolMismatch { .. }
                | Self::AuthRequired
        )
    }

    /// Number of waiting coding agents reported by a native `muxd`, or `0`.
    #[must_use]
    pub const fn waiting_agents(&self) -> u32 {
        match self {
            Self::NativeMuxd { waiting_agents, .. } => *waiting_agents,
            _ => 0,
        }
    }

    /// Measured round-trip latency in milliseconds, if known.
    #[must_use]
    pub const fn rtt_ms(&self) -> Option<u32> {
        match self {
            Self::NativeMuxd { rtt_ms, .. } | Self::CompatSsh { rtt_ms } => Some(*rtt_ms),
            _ => None,
        }
    }
}

/// Tailscale presence and OS metadata attached to a catalog host.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TailscaleMetadata {
    pub node_id: String,
    pub host_name: String,
    pub dns_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
    pub os: String,
    pub online: bool,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
}

impl From<&TailscaleNode> for TailscaleMetadata {
    fn from(node: &TailscaleNode) -> Self {
        Self {
            node_id: node.id.clone(),
            host_name: node.host_name.clone(),
            dns_name: node.dns_name.clone(),
            ipv4: node.ipv4.clone(),
            ipv6: node.ipv6.clone(),
            os: node.os.clone(),
            online: node.online,
            active: node.active,
            tags: node.tags.clone(),
            last_seen: node.last_seen.clone(),
        }
    }
}

/// A merged host entry in the unified catalog, enriched with Tailscale, SSH config,
/// and live probe state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CatalogHost {
    pub entry: HostEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<TailscaleMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_config: Option<SshConfigHost>,
    #[serde(default)]
    pub probe: HostProbeState,
}

impl CatalogHost {
    /// Best known operating system string (live probe OS first, then Tailscale OS).
    #[must_use]
    pub fn os(&self) -> Option<&str> {
        if let HostProbeState::NativeMuxd { ref os, .. } = self.probe
            && !os.is_empty()
        {
            return Some(os.as_str());
        }
        self.tailscale
            .as_ref()
            .map(|ts| ts.os.as_str())
            .filter(|os| !os.is_empty())
    }

    /// Best known Tailscale IP address if attached or embedded in transport.
    #[must_use]
    pub fn effective_tailscale_ip(&self) -> Option<&str> {
        if let Some(ref ts) = self.tailscale
            && let Some(ip) = ts.ipv4.as_deref().or(ts.ipv6.as_deref())
        {
            return Some(ip);
        }
        if let HostEndpoint::Tailscale { ref ip, .. } = self.entry.transport {
            return ip.as_deref();
        }
        None
    }

    fn tailscale_online(&self) -> bool {
        self.tailscale.as_ref().is_some_and(|ts| ts.online)
    }
}

/// Unified host catalog combining saved hosts, Tailnet peers, and `~/.ssh/config`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostCatalog {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_node: Option<TailscaleNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet_domain: Option<String>,
    #[serde(default)]
    pub tailscale_available: bool,
    #[serde(default)]
    pub hosts: Vec<CatalogHost>,
}

impl HostCatalog {
    /// Merge saved hosts, Tailscale discovery, and SSH config hosts into a deduplicated
    /// catalog using [`DEFAULT_MUX_PORT`] for discovered Tailscale peers.
    #[must_use]
    pub fn merge(
        saved: &[HostEntry],
        tailscale: &TailscaleDiscovery,
        ssh_config: &[SshConfigHost],
    ) -> Self {
        Self::merge_with_port(saved, tailscale, ssh_config, DEFAULT_MUX_PORT)
    }

    /// Merge saved hosts, Tailscale discovery, and SSH config hosts with a custom
    /// default `muxd` port for newly discovered Tailscale peers.
    #[must_use]
    pub fn merge_with_port(
        saved: &[HostEntry],
        tailscale: &TailscaleDiscovery,
        ssh_config: &[SshConfigHost],
        default_mux_port: u16,
    ) -> Self {
        let mut hosts: Vec<CatalogHost> = Vec::new();
        let mut key_to_index: HashMap<String, usize> = HashMap::new();
        let self_keys: std::collections::HashSet<String> = tailscale
            .self_node
            .as_ref()
            .map(tailscale_node_keys)
            .unwrap_or_default()
            .into_iter()
            .collect();
        let matches_self = |keys: &[String]| keys.iter().any(|key| self_keys.contains(key));

        // 1. Saved entries take top precedence and preserve all user overrides
        //    (skipping entries that resolve back to this machine's own Tailscale node).
        for entry in saved {
            let keys = entry_keys(entry);
            if matches_self(&keys) {
                continue;
            }
            if let Some(existing_idx) = find_matching_index(&keys, &key_to_index) {
                register_keys(&keys, existing_idx, &mut key_to_index);
                continue;
            }
            let idx = hosts.len();
            hosts.push(CatalogHost {
                entry: entry.clone(),
                tailscale: None,
                ssh_config: None,
                probe: HostProbeState::Unknown,
            });
            register_keys(&keys, idx, &mut key_to_index);
        }

        // 2. Merge Tailscale peers: enrich matching saved entries or append new peers.
        for peer in &tailscale.peers {
            if peer.is_self {
                continue;
            }
            let peer_keys = tailscale_node_keys(peer);
            if matches_self(&peer_keys) {
                continue;
            }
            let metadata = TailscaleMetadata::from(peer);
            if let Some(existing_idx) = find_matching_index(&peer_keys, &key_to_index) {
                hosts[existing_idx].tailscale = Some(metadata);
                register_keys(&peer_keys, existing_idx, &mut key_to_index);
                continue;
            }
            let Some(entry) = peer.to_host_entry(default_mux_port) else {
                continue;
            };
            let idx = hosts.len();
            let entry_k = entry_keys(&entry);
            hosts.push(CatalogHost {
                entry,
                tailscale: Some(metadata),
                ssh_config: None,
                probe: HostProbeState::Unknown,
            });
            register_keys(&entry_k, idx, &mut key_to_index);
            register_keys(&peer_keys, idx, &mut key_to_index);
        }

        // 3. Merge SSH config entries: attach metadata to existing hosts or append new ones.
        for ssh_host in ssh_config {
            let ssh_keys = ssh_config_keys(ssh_host);
            if matches_self(&ssh_keys) {
                continue;
            }
            if let Some(existing_idx) = find_matching_index(&ssh_keys, &key_to_index) {
                if hosts[existing_idx].ssh_config.is_none() {
                    hosts[existing_idx].ssh_config = Some(ssh_host.clone());
                }
                register_keys(&ssh_keys, existing_idx, &mut key_to_index);
                continue;
            }
            let entry = ssh_host.to_host_entry();
            let idx = hosts.len();
            let entry_k = entry_keys(&entry);
            hosts.push(CatalogHost {
                entry,
                tailscale: None,
                ssh_config: Some(ssh_host.clone()),
                probe: HostProbeState::Unknown,
            });
            register_keys(&entry_k, idx, &mut key_to_index);
            register_keys(&ssh_keys, idx, &mut key_to_index);
        }

        let mut catalog = Self {
            self_node: tailscale.self_node.clone(),
            tailnet_domain: tailscale.tailnet_domain.clone(),
            tailscale_available: tailscale.available,
            hosts,
        };
        catalog.sort();
        catalog
    }

    /// Update the probe state for a host by `id`. Returns `true` if the host was found.
    pub fn update_probe(&mut self, host_id: &str, state: HostProbeState) -> bool {
        let Some(host) = self
            .hosts
            .iter_mut()
            .find(|item| item.entry.id.eq_ignore_ascii_case(host_id))
        else {
            return false;
        };
        host.probe = state;
        true
    }

    /// Sort catalog hosts in place according to Mux's priority order.
    pub fn sort(&mut self) {
        sort_catalog_hosts(&mut self.hosts);
    }

    /// Return references to catalog hosts sorted in priority order without mutating.
    #[must_use]
    pub fn sorted_hosts(&self) -> Vec<&CatalogHost> {
        let mut refs: Vec<&CatalogHost> = self.hosts.iter().collect();
        refs.sort_by(|a, b| compare_catalog_hosts(a, b));
        refs
    }

    /// Find a catalog host by `id` (case-insensitive).
    #[must_use]
    pub fn get(&self, host_id: &str) -> Option<&CatalogHost> {
        self.hosts
            .iter()
            .find(|item| item.entry.id.eq_ignore_ascii_case(host_id))
    }
}

/// Sort a slice of [`CatalogHost`] items by live availability and urgency:
///
/// 1. Online native `muxd` with `waiting_agents > 0` (most waiting first, then lowest RTT)
/// 2. Online native `muxd` with `waiting_agents == 0` (lowest RTT first)
/// 3. Online SSH Compatibility Mode hosts (lowest RTT first)
/// 4. Reachable hosts needing action (`AuthRequired`, `ProtocolMismatch`)
/// 5. Unprobed / probing hosts (Tailscale-online first, then `Saved` first)
/// 6. Offline hosts
pub fn sort_catalog_hosts(hosts: &mut [CatalogHost]) {
    hosts.sort_by(compare_catalog_hosts);
}

fn compare_catalog_hosts(a: &CatalogHost, b: &CatalogHost) -> Ordering {
    let tier_a = probe_sort_tier(a);
    let tier_b = probe_sort_tier(b);

    tier_a
        .cmp(&tier_b)
        .then_with(|| b.probe.waiting_agents().cmp(&a.probe.waiting_agents()))
        .then_with(|| {
            a.probe
                .rtt_ms()
                .unwrap_or(u32::MAX)
                .cmp(&b.probe.rtt_ms().unwrap_or(u32::MAX))
        })
        .then_with(|| source_rank(a.entry.source).cmp(&source_rank(b.entry.source)))
        .then_with(|| {
            a.entry
                .label
                .to_ascii_lowercase()
                .cmp(&b.entry.label.to_ascii_lowercase())
        })
        .then_with(|| a.entry.id.cmp(&b.entry.id))
}

fn probe_sort_tier(host: &CatalogHost) -> u8 {
    match &host.probe {
        HostProbeState::NativeMuxd { waiting_agents, .. } if *waiting_agents > 0 => 0,
        HostProbeState::NativeMuxd { .. } => 1,
        HostProbeState::CompatSsh { .. } => 2,
        HostProbeState::AuthRequired | HostProbeState::ProtocolMismatch { .. } => 3,
        HostProbeState::Probing | HostProbeState::Unknown if host.tailscale_online() => 4,
        HostProbeState::Probing | HostProbeState::Unknown => 5,
        HostProbeState::Offline { .. } => 6,
    }
}

const fn source_rank(source: HostSource) -> u8 {
    match source {
        HostSource::Saved => 0,
        HostSource::Tailscale => 1,
        HostSource::SshConfig => 2,
    }
}

fn normalize_key(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw.trim())
        .trim_end_matches('.');
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn push_key(keys: &mut Vec<String>, raw: &str) {
    if let Some(norm) = normalize_key(raw)
        && !keys.contains(&norm)
    {
        keys.push(norm);
    }
}

fn push_dns_and_short_label(keys: &mut Vec<String>, dns_name: &str) {
    push_key(keys, dns_name);
    if let Some(first_label) = dns_name.trim_end_matches('.').split('.').next()
        && !first_label.is_empty()
        && first_label != dns_name.trim_end_matches('.')
    {
        // Only add short DNS label for Tailscale MagicDNS FQDNs (`.ts.net`) so
        // unrelated public domains like `api.staging.com` and `api.prod.com` do not collide.
        if dns_name
            .trim_end_matches('.')
            .to_ascii_lowercase()
            .ends_with(".ts.net")
        {
            push_key(keys, first_label);
        }
    }
}

fn entry_keys(entry: &HostEntry) -> Vec<String> {
    let mut keys = Vec::new();
    push_key(&mut keys, &entry.id);
    let primary = entry.transport.primary_host();
    push_dns_and_short_label(&mut keys, primary);
    if let HostEndpoint::Tailscale { ref ip, .. } = entry.transport
        && let Some(ip) = ip
    {
        push_key(&mut keys, ip);
    }
    keys
}

fn tailscale_node_keys(node: &TailscaleNode) -> Vec<String> {
    let mut keys = Vec::new();
    push_dns_and_short_label(&mut keys, &node.dns_name);
    push_key(&mut keys, &node.host_name);
    if let Some(ref ip) = node.ipv4 {
        push_key(&mut keys, ip);
    }
    if let Some(ref ip) = node.ipv6 {
        push_key(&mut keys, ip);
    }
    keys
}

fn ssh_config_keys(host: &SshConfigHost) -> Vec<String> {
    let mut keys = Vec::new();
    push_key(&mut keys, &host.alias);
    if let Some(ref hostname) = host.hostname {
        push_dns_and_short_label(&mut keys, hostname);
    }
    keys
}

fn find_matching_index(keys: &[String], index: &HashMap<String, usize>) -> Option<usize> {
    keys.iter().find_map(|key| index.get(key).copied())
}

fn register_keys(keys: &[String], idx: usize, index: &mut HashMap<String, usize>) {
    for key in keys {
        index.entry(key.clone()).or_insert(idx);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::tailscale::parse_tailscale_status_json;

    #[test]
    fn merges_and_deduplicates_saved_tailscale_and_ssh_config_preserving_overrides() {
        let saved = vec![HostEntry {
            id: "gpu-box".to_owned(),
            label: "My Custom GPU".to_owned(),
            transport: HostEndpoint::Tailscale {
                dns_name: "gpu-box.tail9f3a1.ts.net".to_owned(),
                ip: None,
                port: 8888,
                auth_token: Some("secret-token".to_owned()),
            },
            ink: Some(1),
            source: HostSource::Saved,
            prefer_compat_ssh: true,
        }];

        let tailscale = parse_tailscale_status_json(
            r#"{
                "BackendState": "Running",
                "MagicDNSSuffix": "tail9f3a1.ts.net",
                "Self": {
                    "ID": "n1",
                    "HostName": "macbook",
                    "DNSName": "macbook.tail9f3a1.ts.net.",
                    "OS": "macOS",
                    "TailscaleIPs": ["100.64.0.1"],
                    "Online": true
                },
                "Peer": {
                    "k1": {
                        "ID": "n2",
                        "HostName": "gpu-box",
                        "DNSName": "gpu-box.tail9f3a1.ts.net.",
                        "OS": "linux",
                        "TailscaleIPs": ["100.64.0.20"],
                        "Online": true,
                        "Active": true,
                        "Tags": ["tag:gpu"]
                    },
                    "k2": {
                        "ID": "n3",
                        "HostName": "win-desktop",
                        "DNSName": "win-desktop.tail9f3a1.ts.net.",
                        "OS": "windows",
                        "TailscaleIPs": ["100.64.0.30"],
                        "Online": false
                    }
                }
            }"#,
        )
        .expect("parse tailscale");

        let ssh_config = vec![
            // Matches `gpu-box` transitively via Tailscale IP `100.64.0.20`!
            SshConfigHost {
                alias: "gpu-direct".to_owned(),
                hostname: Some("100.64.0.20".to_owned()),
                user: Some("ml".to_owned()),
                port: Some(2222),
                identity_file: Some(PathBuf::from("/keys/gpu_ed25519")),
                proxy_jump: None,
            },
            // Distinct non-Tailscale SSH host.
            SshConfigHost {
                alias: "router-lan".to_owned(),
                hostname: Some("192.168.1.1".to_owned()),
                user: Some("root".to_owned()),
                port: Some(22),
                identity_file: None,
                proxy_jump: None,
            },
        ];

        let catalog = HostCatalog::merge(&saved, &tailscale, &ssh_config);
        assert!(catalog.tailscale_available);
        assert_eq!(
            catalog.hosts.len(),
            3,
            "saved+ts+ssh gpu host deduplicates to 1"
        );

        let gpu = catalog.get("gpu-box").expect("gpu-box exists");
        assert_eq!(gpu.entry.label, "My Custom GPU");
        assert_eq!(gpu.entry.ink, Some(1));
        assert_eq!(gpu.entry.source, HostSource::Saved);
        assert!(gpu.entry.prefer_compat_ssh);
        assert_eq!(gpu.os(), Some("linux"));
        assert_eq!(gpu.effective_tailscale_ip(), Some("100.64.0.20"));
        assert!(gpu.tailscale.as_ref().is_some_and(|ts| ts.online));
        assert_eq!(
            gpu.ssh_config.as_ref().and_then(|s| s.user.as_deref()),
            Some("ml")
        );

        let win = catalog.get("win-desktop").expect("win-desktop exists");
        assert_eq!(win.entry.source, HostSource::Tailscale);
        assert_eq!(win.os(), Some("windows"));

        let router = catalog.get("router-lan").expect("router-lan exists");
        assert_eq!(router.entry.source, HostSource::SshConfig);
        assert!(router.tailscale.is_none());
    }

    #[test]
    fn sorts_waiting_native_then_native_then_compat_then_offline() {
        let make_host = |id: &str, probe: HostProbeState| CatalogHost {
            entry: HostEntry {
                id: id.to_owned(),
                label: id.to_owned(),
                transport: HostEndpoint::Ssh {
                    destination: id.to_owned(),
                    port: None,
                    user: None,
                    identity_file: None,
                    extra_args: Vec::new(),
                },
                ink: None,
                source: HostSource::Saved,
                prefer_compat_ssh: false,
            },
            tailscale: None,
            ssh_config: None,
            probe,
        };

        let mut hosts = vec![
            make_host(
                "offline-box",
                HostProbeState::Offline {
                    reason: "connection refused".to_owned(),
                },
            ),
            make_host("compat-slow", HostProbeState::CompatSsh { rtt_ms: 85 }),
            make_host("compat-fast", HostProbeState::CompatSsh { rtt_ms: 12 }),
            make_host(
                "native-idle",
                HostProbeState::NativeMuxd {
                    rtt_ms: 15,
                    sessions: 2,
                    waiting_agents: 0,
                    host_id: "host-native-idle".to_owned(),
                    hostname: "native-idle".to_owned(),
                    os: "linux".to_owned(),
                    arch: "x86_64".to_owned(),
                    protocol_version: 13,
                },
            ),
            make_host(
                "native-waiting-1",
                HostProbeState::NativeMuxd {
                    rtt_ms: 40,
                    sessions: 1,
                    waiting_agents: 1,
                    host_id: "host-native-waiting-1".to_owned(),
                    hostname: "native-waiting-1".to_owned(),
                    os: "macos".to_owned(),
                    arch: "aarch64".to_owned(),
                    protocol_version: 13,
                },
            ),
            make_host(
                "native-waiting-3",
                HostProbeState::NativeMuxd {
                    rtt_ms: 60,
                    sessions: 3,
                    waiting_agents: 3,
                    host_id: "host-native-waiting-3".to_owned(),
                    hostname: "native-waiting-3".to_owned(),
                    os: "linux".to_owned(),
                    arch: "aarch64".to_owned(),
                    protocol_version: 13,
                },
            ),
            make_host("auth-needed", HostProbeState::AuthRequired),
            make_host(
                "mismatch",
                HostProbeState::ProtocolMismatch {
                    client: 13,
                    server: 11,
                },
            ),
            make_host("unknown-box", HostProbeState::Unknown),
        ];

        sort_catalog_hosts(&mut hosts);

        let ids: Vec<&str> = hosts.iter().map(|h| h.entry.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "native-waiting-3",
                "native-waiting-1",
                "native-idle",
                "compat-fast",
                "compat-slow",
                "auth-needed",
                "mismatch",
                "unknown-box",
                "offline-box",
            ]
        );
    }

    #[test]
    fn non_tailnet_domains_with_same_first_label_do_not_collide() {
        let staging = crate::registry::parse_host_uri("ssh://api.staging.example.com").unwrap();
        let prod = crate::registry::parse_host_uri("ssh://api.prod.example.com").unwrap();

        let catalog = HostCatalog::merge(&[staging, prod], &TailscaleDiscovery::unavailable(), &[]);
        assert_eq!(catalog.hosts.len(), 2);
    }

    #[test]
    fn update_probe_and_json_roundtrip_preserve_probe_state() {
        let entry = crate::registry::parse_host_uri("ssh://devbox").unwrap();
        let mut catalog = HostCatalog::merge(&[entry], &TailscaleDiscovery::unavailable(), &[]);
        assert!(catalog.update_probe(
            "devbox",
            HostProbeState::NativeMuxd {
                rtt_ms: 9,
                sessions: 2,
                waiting_agents: 1,
                host_id: "host-devbox".to_owned(),
                hostname: "devbox".to_owned(),
                os: "linux".to_owned(),
                arch: "aarch64".to_owned(),
                protocol_version: 13,
            }
        ));
        assert!(!catalog.update_probe("missing", HostProbeState::AuthRequired));

        let host = catalog.get("devbox").expect("devbox");
        assert!(host.probe.is_ready());
        assert!(host.probe.is_reachable());
        assert_eq!(host.probe.waiting_agents(), 1);
        assert_eq!(host.probe.rtt_ms(), Some(9));
        assert_eq!(host.os(), Some("linux"));

        let json = serde_json::to_string(&catalog).expect("serialize catalog");
        let restored: HostCatalog = serde_json::from_str(&json).expect("deserialize catalog");
        assert_eq!(restored, catalog);
    }

    #[test]
    fn excludes_self_host_from_saved_ssh_config_and_tailscale_peers() {
        let ts_json = r#"{
            "BackendState": "Running",
            "MagicDNSSuffix": "tail123abc.ts.net",
            "Self": {
                "ID": "self-id",
                "HostName": "mac-work",
                "DNSName": "mac-work.tail123abc.ts.net.",
                "OS": "macOS",
                "TailscaleIPs": ["100.88.1.5", "fd7a:115c:a1e0::5"],
                "Online": true
            },
            "Peer": {
                "peer-personal": {
                    "ID": "p1",
                    "HostName": "mac-personal",
                    "DNSName": "mac-personal.tail123abc.ts.net.",
                    "OS": "macOS",
                    "TailscaleIPs": ["100.100.240.348"],
                    "Online": true
                }
            }
        }"#;
        let tailscale = parse_tailscale_status_json(ts_json).expect("parse tailscale");
        let saved = vec![
            crate::registry::parse_host_uri("mux://100.88.1.5:4800").expect("saved self"),
            crate::registry::parse_host_uri("ssh://mac-work.tail123abc.ts.net").expect("saved dns"),
        ];
        let ssh = vec![SshConfigHost {
            alias: "mac-work".to_owned(),
            hostname: Some("mac-work.tail123abc.ts.net".to_owned()),
            user: Some("ryan".to_owned()),
            port: Some(22),
            identity_file: None,
            proxy_jump: None,
        }];
        let catalog = HostCatalog::merge(&saved, &tailscale, &ssh);
        let ids: Vec<&str> = catalog.hosts.iter().map(|h| h.entry.id.as_str()).collect();
        assert_eq!(ids, vec!["mac-personal"]);
    }
}
