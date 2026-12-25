//! Host registry, SSH config reader, Tailnet discovery, unified catalog, and
//! SSH compatibility mode builders for Mux Everywhere.

pub mod catalog;
pub mod registry;
pub mod ssh_compat;
pub mod ssh_config;
pub mod tailscale;

use std::path::PathBuf;

use thiserror::Error;

pub use catalog::{
    CatalogHost, HostCatalog, HostProbeState, TailscaleMetadata, sort_catalog_hosts,
};
pub use registry::{
    DEFAULT_MUX_PORT, DEFAULT_WEB_PORT, HOSTS_FILE_NAME, HostEndpoint, HostEntry, HostRegistry,
    HostSource, INK_COUNT, parse_endpoint, parse_host_uri,
};
pub use ssh_compat::{
    CONTROL_DIR_NAME, DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_CONTROL_PERSIST_SECS,
    DEFAULT_REMOTE_STDIO_COMMAND, DEFAULT_SERVER_ALIVE_COUNT_MAX, DEFAULT_SERVER_ALIVE_INTERVAL,
    SshCommandSpec, SshCompatOptions, SshTunnelOptions, build_compat_pty_command,
    build_compat_pty_for_endpoint, build_stdio_tunnel_command, build_stdio_tunnel_for_endpoint,
    ensure_control_dir, validate_remote_command, validate_ssh_destination, validate_ssh_extra_args,
    validate_ssh_user,
};
pub use ssh_config::{
    SshConfigHost, parse_ssh_config_file, parse_ssh_config_file_with_home, parse_ssh_config_str,
    read_default_ssh_config,
};
pub use tailscale::{
    DEFAULT_TAILSCALE_TIMEOUT, TailscaleDiscovery, TailscaleNode, detect_local_tailscale_ipv4,
    detect_local_tailscale_ipv6, discover_tailscale_peers, discover_tailscale_peers_with_timeout,
    is_tailscale_ip, is_tailscale_ipv4, is_tailscale_ipv6, local_tailscale_ipv4,
    parse_ifconfig_tailscale_ipv4, parse_ifconfig_tailscale_ipv6, parse_ip_addr_tailscale_ipv4,
    parse_tailscale_status_json, run_tailscale_command,
};

/// Errors produced by host parsing, validation, discovery, or persistence.
#[derive(Debug, Error)]
pub enum HostError {
    /// A URI, host entry, or SSH parameter failed validation.
    #[error("invalid host specification: {0}")]
    InvalidInput(String),

    /// Reading or writing host registry or control directories failed.
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Encoding or decoding JSON failed.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

impl HostError {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::InvalidInput(message.into())
    }

    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
