//! Saved host registry, URI parsing/formatting, and atomic `hosts.json` persistence.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::HostError;
use crate::ssh_compat::{
    validate_ssh_destination, validate_ssh_extra_args, validate_ssh_identity_file,
    validate_ssh_user,
};

/// Default TCP port used by `muxd` for direct Mux and Tailscale transports.
pub const DEFAULT_MUX_PORT: u16 = 4800;

/// Default HTTP + WebSocket port used by `muxd` for the embedded Mobile PWA gateway.
pub const DEFAULT_WEB_PORT: u16 = 4801;

/// File name persisted inside `state_dir`.
pub const HOSTS_FILE_NAME: &str = "hosts.json";

/// Number of tab/host inks supported by Mux (`0..4`: Peach, Rose, Teal, Gold).
pub const INK_COUNT: u8 = 4;

const REGISTRY_VERSION: u32 = 1;
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Origin of a host entry in the unified catalog.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostSource {
    /// Explicitly saved by the user in `hosts.json`.
    #[default]
    Saved,
    /// Imported from `~/.ssh/config`.
    SshConfig,
    /// Discovered via `tailscale status --json`.
    Tailscale,
}

/// Transport configuration describing how Mux reaches a remote host.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostEndpoint {
    /// Reach the host over SSH (either `muxctl stdio` tunnel or interactive compat PTY).
    Ssh {
        destination: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_file: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extra_args: Vec<String>,
    },
    /// Reach a `muxd` listener directly over TCP (`host:port`).
    MuxTcp {
        addr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_token: Option<String>,
    },
    /// Reach a Tailnet peer over Tailscale MagicDNS/IP.
    Tailscale {
        dns_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ip: Option<String>,
        #[serde(default = "default_mux_port")]
        port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_token: Option<String>,
    },
}

const fn default_mux_port() -> u16 {
    DEFAULT_MUX_PORT
}

impl HostEndpoint {
    /// Validate all fields of this endpoint against option injection and malformed values.
    pub fn validate(&self) -> Result<(), HostError> {
        match self {
            Self::Ssh {
                destination,
                port,
                user,
                identity_file,
                extra_args,
            } => {
                validate_ssh_destination(destination)?;
                if let Some(port) = *port {
                    validate_port(port)?;
                }
                if let Some(user) = user {
                    validate_ssh_user(user)?;
                    if destination.contains('@') {
                        return Err(HostError::invalid(
                            "SSH destination must not include '@' when user is set separately",
                        ));
                    }
                }
                if let Some(identity) = identity_file {
                    validate_ssh_identity_file(identity)?;
                }
                validate_ssh_extra_args(extra_args)?;
                Ok(())
            }
            Self::MuxTcp { addr, auth_token } => {
                let (host, port) = split_host_and_required_port(addr)?;
                validate_host_token(host, "Mux TCP host")?;
                validate_port(port)?;
                if let Some(token) = auth_token {
                    validate_auth_token(token)?;
                }
                Ok(())
            }
            Self::Tailscale {
                dns_name,
                ip,
                port,
                auth_token,
            } => {
                let trimmed = dns_name.trim_end_matches('.');
                validate_host_token(trimmed, "Tailscale DNS name")?;
                if let Some(ip) = ip {
                    validate_host_token(ip, "Tailscale IP")?;
                }
                validate_port(*port)?;
                if let Some(token) = auth_token {
                    validate_auth_token(token)?;
                }
                Ok(())
            }
        }
    }

    /// Format this endpoint as a canonical URI (never embedding `auth_token`).
    #[must_use]
    pub fn to_uri(&self) -> String {
        match self {
            Self::Ssh {
                destination,
                port,
                user,
                ..
            } => format_ssh_uri(destination, user.as_deref(), *port),
            Self::MuxTcp { addr, .. } => format!("mux://{addr}"),
            Self::Tailscale { dns_name, port, .. } => {
                let clean = format_host_for_uri(dns_name.trim_end_matches('.'));
                if *port == DEFAULT_MUX_PORT {
                    format!("tailscale://{clean}")
                } else {
                    format!("tailscale://{clean}:{port}")
                }
            }
        }
    }

    /// Primary host/address token without userinfo or port, normalized for display/matching.
    #[must_use]
    pub fn primary_host(&self) -> &str {
        match self {
            Self::Ssh { destination, .. } => {
                let host = destination
                    .rsplit_once('@')
                    .map_or(destination.as_str(), |(_, h)| h);
                strip_ipv6_brackets(host)
            }
            Self::MuxTcp { addr, .. } => split_host_and_optional_port(addr)
                .map_or_else(|_| strip_ipv6_brackets(addr), |(h, _)| h),
            Self::Tailscale { dns_name, .. } => strip_ipv6_brackets(dns_name.trim_end_matches('.')),
        }
    }
}

impl fmt::Debug for HostEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ssh {
                destination,
                port,
                user,
                identity_file,
                extra_args,
            } => f
                .debug_struct("Ssh")
                .field("destination", destination)
                .field("port", port)
                .field("user", user)
                .field("identity_file", identity_file)
                .field("extra_args", extra_args)
                .finish(),
            Self::MuxTcp { addr, auth_token } => f
                .debug_struct("MuxTcp")
                .field("addr", addr)
                .field("auth_token", &auth_token.as_ref().map(|_| "[REDACTED]"))
                .finish(),
            Self::Tailscale {
                dns_name,
                ip,
                port,
                auth_token,
            } => f
                .debug_struct("Tailscale")
                .field("dns_name", dns_name)
                .field("ip", ip)
                .field("port", port)
                .field("auth_token", &auth_token.as_ref().map(|_| "[REDACTED]"))
                .finish(),
        }
    }
}

impl fmt::Display for HostEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_uri())
    }
}

/// A saved or discovered remote host entry.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostEntry {
    /// Stable slug/alias uniquely identifying this host in the registry.
    pub id: String,
    /// Human-friendly display label.
    pub label: String,
    /// Transport details used to reach the host.
    pub transport: HostEndpoint,
    /// Optional Mux ink index (`0..4`: Peach, Rose, Teal, Gold).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ink: Option<u8>,
    /// Where this host entry originated.
    #[serde(default)]
    pub source: HostSource,
    /// Prefer interactive SSH Compatibility Mode over `muxd` native transport.
    #[serde(default)]
    pub prefer_compat_ssh: bool,
}

impl HostEntry {
    /// Validate the host entry's fields (`id`, `label`, `ink`, and `transport`).
    pub fn validate(&self) -> Result<(), HostError> {
        validate_host_id(&self.id)?;
        if self.label.trim().is_empty() {
            return Err(HostError::invalid("host label must not be empty"));
        }
        if self.label.chars().any(char::is_control) {
            return Err(HostError::invalid(
                "host label must not contain control characters",
            ));
        }
        if let Some(ink) = self.ink
            && ink >= INK_COUNT
        {
            return Err(HostError::invalid(format!(
                "host ink {ink} is out of range (expected 0..{INK_COUNT})"
            )));
        }
        self.transport.validate()
    }

    /// Format this entry's transport as a URI.
    #[must_use]
    pub fn to_uri(&self) -> String {
        self.transport.to_uri()
    }
}

/// Persistent collection of saved host entries stored in `hosts.json`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostRegistry {
    #[serde(default = "default_registry_version")]
    pub version: u32,
    #[serde(default)]
    pub hosts: Vec<HostEntry>,
}

const fn default_registry_version() -> u32 {
    REGISTRY_VERSION
}

impl Default for HostRegistry {
    fn default() -> Self {
        Self {
            version: REGISTRY_VERSION,
            hosts: Vec::new(),
        }
    }
}

impl HostRegistry {
    /// Canonical path to `hosts.json` inside `state_dir`.
    #[must_use]
    pub fn file_path(state_dir: &Path) -> PathBuf {
        state_dir.join(HOSTS_FILE_NAME)
    }

    /// Load `hosts.json` from `state_dir`. Returns an empty registry if missing.
    pub fn load(state_dir: &Path) -> Result<Self, HostError> {
        let path = Self::file_path(state_dir);
        match fs::read(&path) {
            Ok(bytes) => {
                let registry: Self = serde_json::from_slice(&bytes)?;
                Ok(registry)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(HostError::io(path, error)),
        }
    }

    /// Atomically persist `hosts.json` inside `state_dir` with mode `0600` on Unix.
    pub fn save(&self, state_dir: &Path) -> Result<(), HostError> {
        for entry in &self.hosts {
            entry.validate()?;
        }
        fs::create_dir_all(state_dir).map_err(|error| HostError::io(state_dir, error))?;

        let destination = Self::file_path(state_dir);
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');

        let temporary = create_unique_temp_path(state_dir);
        let write_result = write_private_file(&temporary, &bytes);
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }

        if let Err(error) = fs::rename(&temporary, &destination) {
            let _ = fs::remove_file(&temporary);
            return Err(HostError::io(destination, error));
        }

        Ok(())
    }

    /// All saved host entries in insertion order.
    #[must_use]
    pub fn hosts(&self) -> &[HostEntry] {
        &self.hosts
    }

    /// Look up a saved host by `id` (exact match first, then ASCII case-insensitive).
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&HostEntry> {
        self.hosts.iter().find(|entry| entry.id == id).or_else(|| {
            self.hosts
                .iter()
                .find(|entry| entry.id.eq_ignore_ascii_case(id))
        })
    }

    /// Insert or replace a host entry by `id`, validating it first.
    pub fn upsert(&mut self, entry: HostEntry) -> Result<(), HostError> {
        entry.validate()?;
        if let Some(existing) = self
            .hosts
            .iter_mut()
            .find(|item| item.id.eq_ignore_ascii_case(&entry.id))
        {
            *existing = entry;
        } else {
            self.hosts.push(entry);
        }
        Ok(())
    }

    /// Remove a saved host by `id`, returning the removed entry if found.
    pub fn remove(&mut self, id: &str) -> Option<HostEntry> {
        let index = self
            .hosts
            .iter()
            .position(|entry| entry.id.eq_ignore_ascii_case(id))?;
        Some(self.hosts.remove(index))
    }
}

/// Parse a host URI or bare host/alias string into a [`HostEndpoint`].
///
/// Supported forms:
/// - `ssh://[user@]host[:port]`
/// - `mux://host[:port]` (defaults to port `4800`)
/// - `tailscale://host[:port]` (defaults to port `4800`)
/// - Bare host/alias strings: `host`, `user@host`, `host:port`, `user@host:port`, `[ipv6]:port`
pub fn parse_endpoint(input: &str) -> Result<HostEndpoint, HostError> {
    reject_control_chars(input, "host URI")?;
    let trimmed = input.trim_matches(' ');
    if trimmed.is_empty() {
        return Err(HostError::invalid("host URI must not be empty"));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(HostError::invalid(
            "host URI must not contain whitespace characters",
        ));
    }

    if let Some((scheme, rest)) = trimmed.split_once("://") {
        return parse_schemed_endpoint(scheme, rest);
    }

    if trimmed.contains(":/") {
        return Err(HostError::invalid(format!(
            "malformed host URI '{trimmed}': expected scheme://host"
        )));
    }

    parse_bare_ssh_endpoint(trimmed)
}

/// Parse a host URI or bare host/alias string into a ready-to-save [`HostEntry`].
pub fn parse_host_uri(input: &str) -> Result<HostEntry, HostError> {
    let endpoint = parse_endpoint(input)?;
    let raw_host = endpoint.primary_host();
    let id = slugify_host_id(raw_host)?;
    let label = raw_host.to_owned();
    let entry = HostEntry {
        id,
        label,
        transport: endpoint,
        ink: None,
        source: HostSource::Saved,
        prefer_compat_ssh: false,
    };
    entry.validate()?;
    Ok(entry)
}

fn parse_schemed_endpoint(scheme: &str, rest: &str) -> Result<HostEndpoint, HostError> {
    if scheme.is_empty() {
        return Err(HostError::invalid("missing URI scheme before '://'"));
    }
    if rest.is_empty() {
        return Err(HostError::invalid(format!(
            "missing host after '{scheme}://'"
        )));
    }
    if rest.contains(['?', '#']) {
        return Err(HostError::invalid(
            "host URI must not contain query or fragment components",
        ));
    }

    let authority = match rest.split_once('/') {
        Some((auth, "")) => auth,
        Some((_, path)) => {
            return Err(HostError::invalid(format!(
                "host URI must not contain a path ('/{path}')"
            )));
        }
        None => rest,
    };

    if authority.is_empty() {
        return Err(HostError::invalid(format!(
            "missing host in '{scheme}://{rest}'"
        )));
    }

    match scheme.to_ascii_lowercase().as_str() {
        "ssh" => parse_ssh_authority(authority),
        "mux" => parse_mux_tcp_authority(authority),
        "tailscale" => parse_tailscale_authority(authority),
        other => Err(HostError::invalid(format!(
            "unsupported host URI scheme '{other}': expected ssh://, mux://, or tailscale://"
        ))),
    }
}

fn parse_ssh_authority(authority: &str) -> Result<HostEndpoint, HostError> {
    let (user, host_port) = split_optional_user(authority)?;
    let (host, port) = split_host_and_optional_port(host_port)?;
    validate_ssh_destination(host)?;
    if let Some(ref u) = user {
        validate_ssh_user(u)?;
    }
    if let Some(p) = port {
        validate_port(p)?;
    }
    Ok(HostEndpoint::Ssh {
        destination: host.to_owned(),
        port,
        user,
        identity_file: None,
        extra_args: Vec::new(),
    })
}

fn parse_bare_ssh_endpoint(raw: &str) -> Result<HostEndpoint, HostError> {
    if raw.contains('/') || raw.contains('\\') {
        return Err(HostError::invalid(
            "host name must not contain path separators",
        ));
    }
    parse_ssh_authority(raw)
}

fn parse_mux_tcp_authority(authority: &str) -> Result<HostEndpoint, HostError> {
    if authority.contains('@') {
        return Err(HostError::invalid(
            "mux:// URI does not accept a username (use ssh:// for SSH userinfo)",
        ));
    }
    let (host, port) = split_host_and_optional_port(authority)?;
    let port = port.unwrap_or(DEFAULT_MUX_PORT);
    validate_host_token(host, "Mux TCP host")?;
    validate_port(port)?;
    let formatted_host = format_host_for_uri(host);
    Ok(HostEndpoint::MuxTcp {
        addr: format!("{formatted_host}:{port}"),
        auth_token: None,
    })
}

fn parse_tailscale_authority(authority: &str) -> Result<HostEndpoint, HostError> {
    if authority.contains('@') {
        return Err(HostError::invalid(
            "tailscale:// URI does not accept a username",
        ));
    }
    let (host, port) = split_host_and_optional_port(authority)?;
    let clean_host = host.trim_end_matches('.');
    let port = port.unwrap_or(DEFAULT_MUX_PORT);
    validate_host_token(clean_host, "Tailscale DNS name")?;
    validate_port(port)?;
    Ok(HostEndpoint::Tailscale {
        dns_name: clean_host.to_owned(),
        ip: None,
        port,
        auth_token: None,
    })
}

fn split_optional_user(authority: &str) -> Result<(Option<String>, &str), HostError> {
    let Some((user, rest)) = authority.split_once('@') else {
        return Ok((None, authority));
    };
    if user.is_empty() {
        return Err(HostError::invalid("empty username before '@'"));
    }
    if rest.is_empty() {
        return Err(HostError::invalid("missing host after '@'"));
    }
    if rest.contains('@') {
        return Err(HostError::invalid("host URI must not contain multiple '@'"));
    }
    Ok((Some(user.to_owned()), rest))
}

fn split_host_and_optional_port(host_port: &str) -> Result<(&str, Option<u16>), HostError> {
    if host_port.is_empty() {
        return Err(HostError::invalid("host must not be empty"));
    }

    if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((host, remainder)) = after_open.split_once(']') else {
            return Err(HostError::invalid(
                "unclosed '[' in bracketed IPv6 host address",
            ));
        };
        if host.is_empty() {
            return Err(HostError::invalid("empty bracketed IPv6 host address"));
        }
        if remainder.is_empty() {
            return Ok((host, None));
        }
        let Some(port_str) = remainder.strip_prefix(':') else {
            return Err(HostError::invalid(format!(
                "unexpected characters '{remainder}' after closing ']'"
            )));
        };
        let port = parse_port(port_str)?;
        return Ok((host, Some(port)));
    }

    if host_port.contains(['[', ']']) {
        return Err(HostError::invalid("unexpected bracket in host address"));
    }

    let colon_count = host_port.bytes().filter(|&b| b == b':').count();
    if colon_count == 0 {
        return Ok((host_port, None));
    }
    if colon_count > 1 {
        // Bare unbracketed IPv6 address (e.g. `fd7a:115c:a1e0::1`).
        return Ok((host_port, None));
    }

    let Some((host, port_str)) = host_port.rsplit_once(':') else {
        return Ok((host_port, None));
    };
    if host.is_empty() {
        return Err(HostError::invalid("missing host before ':'"));
    }
    let port = parse_port(port_str)?;
    Ok((host, Some(port)))
}

fn split_host_and_required_port(addr: &str) -> Result<(&str, u16), HostError> {
    let (host, port) = split_host_and_optional_port(addr)?;
    let Some(port) = port else {
        return Err(HostError::invalid(format!(
            "address '{addr}' must include a ':port'"
        )));
    };
    Ok((host, port))
}

fn parse_port(port_str: &str) -> Result<u16, HostError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HostError::invalid(format!("invalid port '{port_str}'")));
    }
    let port: u16 = port_str.parse().map_err(|_| {
        HostError::invalid(format!("port '{port_str}' is out of range (1..=65535)"))
    })?;
    validate_port(port)?;
    Ok(port)
}

fn validate_port(port: u16) -> Result<(), HostError> {
    if port == 0 {
        return Err(HostError::invalid("port must be in 1..=65535"));
    }
    Ok(())
}

pub(crate) fn reject_control_chars(value: &str, label: &str) -> Result<(), HostError> {
    if value.chars().any(char::is_control) {
        return Err(HostError::invalid(format!(
            "{label} must not contain control characters or NUL bytes"
        )));
    }
    Ok(())
}

pub(crate) fn validate_host_token(value: &str, label: &str) -> Result<(), HostError> {
    reject_control_chars(value, label)?;
    if value.is_empty() {
        return Err(HostError::invalid(format!("{label} must not be empty")));
    }
    if value.starts_with('-') {
        return Err(HostError::invalid(format!(
            "{label} '{value}' must not start with '-'"
        )));
    }
    if value.chars().any(char::is_whitespace) {
        return Err(HostError::invalid(format!(
            "{label} must not contain whitespace"
        )));
    }
    if value.contains(['/', '\\', '[', ']']) {
        return Err(HostError::invalid(format!(
            "{label} must not contain path separators or brackets"
        )));
    }
    Ok(())
}

fn validate_auth_token(token: &str) -> Result<(), HostError> {
    reject_control_chars(token, "auth token")?;
    if token.trim().is_empty() {
        return Err(HostError::invalid("auth token must not be empty"));
    }
    Ok(())
}

fn validate_host_id(id: &str) -> Result<(), HostError> {
    reject_control_chars(id, "host id")?;
    if id.is_empty() {
        return Err(HostError::invalid("host id must not be empty"));
    }
    if id.starts_with('-') {
        return Err(HostError::invalid("host id must not start with '-'"));
    }
    if id.chars().any(char::is_whitespace) {
        return Err(HostError::invalid("host id must not contain whitespace"));
    }
    if id.contains(['/', '\\']) {
        return Err(HostError::invalid(
            "host id must not contain path separators",
        ));
    }
    Ok(())
}

pub(crate) fn slugify_host_id(raw: &str) -> Result<String, HostError> {
    let trimmed = strip_ipv6_brackets(raw.trim()).trim_end_matches('.');
    if trimmed.is_empty() {
        return Err(HostError::invalid("cannot derive host id from empty host"));
    }
    let mut slug = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            slug.push(ch.to_ascii_lowercase());
        } else if ch == ':' {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() {
        return Err(HostError::invalid(format!(
            "cannot derive valid host id from '{raw}'"
        )));
    }
    Ok(slug)
}

fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

fn format_host_for_uri(host: &str) -> String {
    let bare = strip_ipv6_brackets(host);
    if bare.contains(':') {
        format!("[{bare}]")
    } else {
        bare.to_owned()
    }
}

fn format_ssh_uri(destination: &str, user: Option<&str>, port: Option<u16>) -> String {
    let (embedded_user, host) = destination
        .rsplit_once('@')
        .map_or((None, destination), |(u, h)| (Some(u), h));
    let effective_user = user.or(embedded_user);
    let formatted_host = format_host_for_uri(host);

    let mut uri = String::from("ssh://");
    if let Some(u) = effective_user {
        uri.push_str(u);
        uri.push('@');
    }
    uri.push_str(&formatted_host);
    if let Some(p) = port {
        use std::fmt::Write as _;
        let _ = write!(uri, ":{p}");
    }
    uri
}

fn create_unique_temp_path(state_dir: &Path) -> PathBuf {
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    state_dir.join(format!(".{HOSTS_FILE_NAME}.tmp-{pid}-{seq}"))
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), HostError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }

    let mut file = options
        .open(path)
        .map_err(|error| HostError::io(path, error))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| HostError::io(path, error))?;
    }

    file.write_all(bytes)
        .map_err(|error| HostError::io(path, error))?;
    file.sync_all().map_err(|error| HostError::io(path, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_ssh_mux_tailscale_and_bare_uris() {
        let ssh = parse_endpoint("ssh://alice@gpu-box.internal:2222").expect("ssh uri");
        assert_eq!(
            ssh,
            HostEndpoint::Ssh {
                destination: "gpu-box.internal".to_owned(),
                port: Some(2222),
                user: Some("alice".to_owned()),
                identity_file: None,
                extra_args: Vec::new(),
            }
        );
        assert_eq!(ssh.to_uri(), "ssh://alice@gpu-box.internal:2222");

        let mux_default = parse_endpoint("mux://100.64.0.10").expect("mux default port");
        assert_eq!(
            mux_default,
            HostEndpoint::MuxTcp {
                addr: format!("100.64.0.10:{DEFAULT_MUX_PORT}"),
                auth_token: None,
            }
        );
        assert_eq!(
            mux_default.to_uri(),
            format!("mux://100.64.0.10:{DEFAULT_MUX_PORT}")
        );

        let mux_custom = parse_endpoint("mux://[fd7a:115c::2]:9000").expect("mux ipv6");
        assert_eq!(
            mux_custom,
            HostEndpoint::MuxTcp {
                addr: "[fd7a:115c::2]:9000".to_owned(),
                auth_token: None,
            }
        );
        assert_eq!(mux_custom.to_uri(), "mux://[fd7a:115c::2]:9000");

        let ts = parse_endpoint("tailscale://mac-studio.tail123.ts.net.").expect("tailscale uri");
        assert_eq!(
            ts,
            HostEndpoint::Tailscale {
                dns_name: "mac-studio.tail123.ts.net".to_owned(),
                ip: None,
                port: DEFAULT_MUX_PORT,
                auth_token: None,
            }
        );
        assert_eq!(ts.to_uri(), "tailscale://mac-studio.tail123.ts.net");

        let ts_port =
            parse_endpoint("tailscale://linux-box.tail123.ts.net:8888").expect("tailscale port");
        assert_eq!(
            ts_port.to_uri(),
            "tailscale://linux-box.tail123.ts.net:8888"
        );

        let bare = parse_endpoint("devbox").expect("bare alias");
        assert_eq!(
            bare,
            HostEndpoint::Ssh {
                destination: "devbox".to_owned(),
                port: None,
                user: None,
                identity_file: None,
                extra_args: Vec::new(),
            }
        );
        assert_eq!(bare.to_uri(), "ssh://devbox");

        let bare_user_port = parse_endpoint("ops@bastion.lan:2200").expect("bare user@host:port");
        assert_eq!(bare_user_port.to_uri(), "ssh://ops@bastion.lan:2200");

        let bare_ipv6 = parse_endpoint("fd7a:115c:a1e0::1").expect("bare ipv6");
        assert_eq!(bare_ipv6.to_uri(), "ssh://[fd7a:115c:a1e0::1]");
    }

    #[test]
    fn rejects_option_injection_control_chars_and_invalid_uris() {
        let bad_inputs = [
            "",
            "   ",
            "-oProxyCommand=id",
            "ssh://-oProxyCommand=id",
            "ssh://-alice@example.com",
            "ssh://alice@-example.com",
            "mux://-evil:7878",
            "tailscale://-evil.ts.net",
            "ssh://host\nnewline",
            "ssh://host\rreturn",
            "ssh://host\0nul",
            "host\x1besc",
            "ssh://host:0",
            "ssh://host:99999",
            "ssh://host:notaport",
            "http://example.com",
            "ssh://user@host/extra/path",
            "mux://user@host:7878",
            "tailscale://user@host.ts.net",
            "ssh://a@b@host",
            "ssh://[::1",
        ];

        for input in bad_inputs {
            assert!(
                parse_endpoint(input).is_err(),
                "expected '{input:?}' to be rejected"
            );
        }
    }

    #[test]
    fn uri_and_debug_formatting_omit_auth_tokens() {
        let tcp = HostEndpoint::MuxTcp {
            addr: "100.64.0.9:7878".to_owned(),
            auth_token: Some("super-secret-token".to_owned()),
        };
        assert!(!tcp.to_uri().contains("super-secret-token"));
        let tcp_debug = format!("{tcp:?}");
        assert!(!tcp_debug.contains("super-secret-token"));
        assert!(tcp_debug.contains("[REDACTED]"));

        let ts = HostEndpoint::Tailscale {
            dns_name: "workstation.tail.ts.net".to_owned(),
            ip: Some("100.64.0.9".to_owned()),
            port: 7878,
            auth_token: Some("another-secret".to_owned()),
        };
        assert!(!ts.to_uri().contains("another-secret"));
        let ts_debug = format!("{ts:?}");
        assert!(!ts_debug.contains("another-secret"));
        assert!(ts_debug.contains("[REDACTED]"));

        let entry = HostEntry {
            id: "workstation".to_owned(),
            label: "Workstation".to_owned(),
            transport: ts,
            ink: None,
            source: HostSource::Saved,
            prefer_compat_ssh: false,
        };
        let entry_debug = format!("{entry:?}");
        assert!(!entry_debug.contains("another-secret"));
        assert!(entry_debug.contains("[REDACTED]"));

        let no_token = HostEndpoint::MuxTcp {
            addr: "100.64.0.9:7878".to_owned(),
            auth_token: None,
        };
        assert!(format!("{no_token:?}").contains("auth_token: None"));
    }

    #[test]
    fn registry_persists_atomically_with_0600_and_forward_compat() {
        let dir = tempfile::tempdir().expect("temp state dir");

        let empty = HostRegistry::load(dir.path()).expect("missing file returns empty");
        assert!(empty.hosts().is_empty());

        let mut registry = HostRegistry::default();
        let mut entry = parse_host_uri("ssh://ryan@studio.local:2222").expect("parse entry");
        entry.ink = Some(2);
        entry.prefer_compat_ssh = true;
        registry.upsert(entry.clone()).expect("upsert");

        let ts_entry = HostEntry {
            id: "gpu-node".to_owned(),
            label: "GPU Node".to_owned(),
            transport: HostEndpoint::Tailscale {
                dns_name: "gpu-node.tail123.ts.net".to_owned(),
                ip: Some("100.64.0.42".to_owned()),
                port: 7878,
                auth_token: Some("tok_abc123".to_owned()),
            },
            ink: Some(0),
            source: HostSource::Saved,
            prefer_compat_ssh: false,
        };
        registry.upsert(ts_entry).expect("upsert tailscale");
        registry.save(dir.path()).expect("save hosts.json");

        let path = HostRegistry::file_path(dir.path());
        assert!(path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "hosts.json must have mode 0600");
        }

        let restored = HostRegistry::load(dir.path()).expect("reload hosts.json");
        assert_eq!(restored, registry);
        assert_eq!(restored.get("studio.local"), Some(&entry));
        assert_eq!(restored.get("STUDIO.LOCAL"), Some(&entry));

        // Ensure no stray temp files remain after atomic rename.
        let entries: Vec<_> = fs::read_dir(dir.path())
            .expect("read_dir")
            .flatten()
            .collect();
        assert_eq!(entries.len(), 1);

        // Forward compatibility: unknown fields in JSON are ignored cleanly.
        let future_json = r#"{
            "version": 2,
            "future_top_level": true,
            "hosts": [
                {
                    "id": "win-box",
                    "label": "Windows OpenSSH",
                    "transport": {
                        "kind": "ssh",
                        "destination": "win-box.lan",
                        "future_transport_flag": 42
                    },
                    "future_entry_field": "ignored"
                }
            ]
        }"#;
        let decoded: HostRegistry =
            serde_json::from_str(future_json).expect("forward-compatible decode");
        assert_eq!(decoded.hosts.len(), 1);
        assert_eq!(decoded.hosts[0].id, "win-box");
        assert_eq!(decoded.hosts[0].source, HostSource::Saved);
        assert!(!decoded.hosts[0].prefer_compat_ssh);
    }

    #[test]
    fn validates_ink_bounds() {
        let mut entry = parse_host_uri("devbox").expect("parse");
        entry.ink = Some(3);
        assert!(entry.validate().is_ok());

        entry.ink = Some(4);
        assert!(entry.validate().is_err());
    }

    #[test]
    fn upsert_updates_in_place_remove_deletes_and_save_rejects_invalid() {
        let dir = tempfile::tempdir().expect("temp state dir");
        let mut registry = HostRegistry::default();

        let mut first = parse_host_uri("ssh://alice@devbox").expect("parse");
        first.label = "Dev Box v1".to_owned();
        registry.upsert(first).expect("insert");

        let mut updated = parse_host_uri("ssh://bob@devbox:2222").expect("parse");
        updated.label = "Dev Box v2".to_owned();
        updated.ink = Some(3);
        registry.upsert(updated).expect("update");

        assert_eq!(registry.hosts().len(), 1);
        assert_eq!(registry.get("devbox").expect("found").label, "Dev Box v2");

        let removed = registry.remove("DEVBOX").expect("removed");
        assert_eq!(removed.label, "Dev Box v2");
        assert!(registry.hosts().is_empty());

        // Push an invalid entry directly and ensure save() refuses to write it.
        registry.hosts.push(HostEntry {
            id: "bad".to_owned(),
            label: "Bad".to_owned(),
            transport: HostEndpoint::Ssh {
                destination: "-oProxyCommand=id".to_owned(),
                port: None,
                user: None,
                identity_file: None,
                extra_args: Vec::new(),
            },
            ink: None,
            source: HostSource::Saved,
            prefer_compat_ssh: false,
        });
        assert!(registry.save(dir.path()).is_err());
        assert!(!HostRegistry::file_path(dir.path()).exists());
    }
}
