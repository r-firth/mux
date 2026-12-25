//! Host identity, bearer token authentication, Tailscale bind resolution,
//! and private `server.json` metadata persistence for `muxd`.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;

use mux_protocol::{HostInfo, ServerCapability, constant_time_eq};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const HOST_ID_FILE: &str = "host-id";
pub const SERVER_TOKEN_FILE: &str = "server-token";
pub const SERVER_METADATA_FILE: &str = "server.json";
pub const SERVER_LISTENERS_FILE: &str = "server-listeners.json";

/// Desired network listener configuration written by the GUI so a running
/// embedded daemon can start, stop, or rebind TCP and Web listeners live
/// without restarting or interrupting shells.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct DesiredListeners {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_listen: Option<SocketAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_listen: Option<SocketAddr>,
    #[serde(default)]
    pub require_auth_token: bool,
}

/// Atomically persist `<state_dir>/server-listeners.json` with mode `0600`.
pub fn write_desired_listeners(state_dir: &Path, listeners: &DesiredListeners) -> io::Result<()> {
    let mut encoded = serde_json::to_vec_pretty(listeners)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    encoded.push(b'\n');
    write_private_atomic(state_dir, SERVER_LISTENERS_FILE, &encoded)
}

/// Read `<state_dir>/server-listeners.json`, returning `Ok(None)` if absent.
pub fn read_desired_listeners(state_dir: &Path) -> io::Result<Option<DesiredListeners>> {
    let path = state_dir.join(SERVER_LISTENERS_FILE);
    match fs::read(&path) {
        Ok(bytes) => {
            let parsed = serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            Ok(Some(parsed))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}
const TOKEN_RANDOM_BYTES: usize = 32;

/// Non-secret daemon runtime metadata written to `<state_dir>/server.json`
/// (mode `0600`). Intentionally never stores any authentication token.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ServerMetadata {
    pub pid: u32,
    pub host_id: String,
    pub hostname: String,
    pub tcp_listen: Option<SocketAddr>,
    pub web_listen: Option<SocketAddr>,
}

/// Load the persistent `UUIDv4` host identifier from `<state_dir>/host-id`,
/// generating and persisting a new one (mode `0600`) if missing or empty.
pub fn load_or_create_host_id(state_dir: &Path) -> io::Result<String> {
    fs::create_dir_all(state_dir)?;
    let path = state_dir.join(HOST_ID_FILE);
    if let Ok(existing) = fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            set_mode_0600(&path)?;
            return Ok(trimmed.to_owned());
        }
    }
    let id = Uuid::new_v4().to_string();
    write_private_atomic(state_dir, HOST_ID_FILE, format!("{id}\n").as_bytes())?;
    Ok(id)
}

/// Resolve the bearer authentication token for network listeners (TCP & Web).
///
/// Precedence:
/// 1. Explicit override (`--auth-token` or `MUX_AUTH_TOKEN`), if non-empty.
/// 2. Existing `<state_dir>/server-token` (permissions hardened to `0600`).
/// 3. Newly generated 32-byte cryptographically random hex token persisted to
///    `<state_dir>/server-token` with mode `0600`.
pub fn load_or_create_auth_token(
    state_dir: &Path,
    override_token: Option<&str>,
) -> io::Result<String> {
    if let Some(token) = override_token.map(str::trim).filter(|t| !t.is_empty()) {
        return Ok(token.to_owned());
    }

    fs::create_dir_all(state_dir)?;
    let path = state_dir.join(SERVER_TOKEN_FILE);
    if let Ok(existing) = fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            set_mode_0600(&path)?;
            return Ok(trimmed.to_owned());
        }
    }

    let token = generate_random_hex_token()?;
    write_private_atomic(
        state_dir,
        SERVER_TOKEN_FILE,
        format!("{token}\n").as_bytes(),
    )?;
    Ok(token)
}

/// Generate a fresh 256-bit random hex bearer token and atomically overwrite
/// `<state_dir>/server-token` with mode `0600`.
pub fn rotate_auth_token(state_dir: &Path) -> io::Result<String> {
    fs::create_dir_all(state_dir)?;
    let token = generate_random_hex_token()?;
    write_private_atomic(
        state_dir,
        SERVER_TOKEN_FILE,
        format!("{token}\n").as_bytes(),
    )?;
    Ok(token)
}

/// Verify a candidate bearer token against the expected server token using
/// constant-time comparison.
#[must_use]
pub fn verify_token(expected: &str, candidate: Option<&str>) -> bool {
    let Some(provided) = candidate else {
        return false;
    };
    if expected.is_empty() || provided.is_empty() {
        return false;
    }
    constant_time_eq(expected.as_bytes(), provided.as_bytes())
}

/// Persist `<state_dir>/server.json` atomically with mode `0600`.
pub fn write_server_metadata(state_dir: &Path, metadata: &ServerMetadata) -> io::Result<()> {
    let json = serde_json::to_string_pretty(metadata).map_err(io::Error::other)?;
    write_private_atomic(state_dir, SERVER_METADATA_FILE, json.as_bytes())
}

/// Read `<state_dir>/server.json` if present.
pub fn read_server_metadata(state_dir: &Path) -> io::Result<Option<ServerMetadata>> {
    let path = state_dir.join(SERVER_METADATA_FILE);
    match fs::read(&path) {
        Ok(bytes) => {
            let meta = serde_json::from_slice(&bytes)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
            Ok(Some(meta))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Best-effort local hostname for [`HostInfo`] and `server.json`.
#[must_use]
pub fn system_hostname() -> String {
    sysinfo::System::host_name()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

/// Capabilities advertised by this daemon in `ServerHello` and `Request::HostInfo`.
#[must_use]
pub fn server_capabilities() -> Vec<ServerCapability> {
    #[allow(unused_mut)]
    let mut caps = Vec::with_capacity(9);
    #[cfg(feature = "ghostty")]
    caps.push(ServerCapability::GhosttyCheckpoint);
    caps.extend([
        ServerCapability::VtReplay,
        ServerCapability::PortForwarding,
        ServerCapability::ReversePortForwarding,
        ServerCapability::FileStaging,
        ServerCapability::PaneFiles,
        ServerCapability::ClipboardSync,
        ServerCapability::Fleet,
        ServerCapability::Acp,
    ]);
    caps
}

/// Construct a populated [`HostInfo`] for the local daemon.
#[must_use]
pub fn local_host_info(host_id: impl Into<String>, hostname: impl Into<String>) -> HostInfo {
    HostInfo::local(host_id, hostname, server_capabilities())
}

/// Resolve the local Tailscale IPv4 bind address for `--listen-tailscale`.
pub fn resolve_tailscale_bind_addr(port: u16) -> Result<SocketAddr, String> {
    let ip = mux_hosts::local_tailscale_ipv4().ok_or_else(|| {
        "Tailscale is not running or unavailable; cannot resolve --listen-tailscale address"
            .to_owned()
    })?;
    Ok(SocketAddr::new(IpAddr::V4(ip), port))
}

fn generate_random_hex_token() -> io::Result<String> {
    let mut bytes = [0_u8; TOKEN_RANDOM_BYTES];
    fill_random_bytes(&mut bytes)?;
    let mut hex = String::with_capacity(TOKEN_RANDOM_BYTES * 2);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

#[cfg(unix)]
fn fill_random_bytes(dest: &mut [u8]) -> io::Result<()> {
    let mut urandom = fs::File::open("/dev/urandom")?;
    urandom.read_exact(dest)
}

#[cfg(not(unix))]
fn fill_random_bytes(dest: &mut [u8]) -> io::Result<()> {
    for chunk in dest.chunks_mut(16) {
        let random = *Uuid::new_v4().as_bytes();
        chunk.copy_from_slice(&random[..chunk.len()]);
    }
    Ok(())
}

/// Atomically write a private file with mode `0600` (created directly with
/// `0600` on Unix so its contents are never briefly world-readable).
pub fn write_private_atomic(directory: &Path, name: &str, contents: &[u8]) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let tmp_name = format!(".{name}.tmp-{}-{}", std::process::id(), Uuid::new_v4());
    let tmp_path = directory.join(tmp_name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp_path)?;
    if let Err(err) = file
        .write_all(contents)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(file);
    let final_path = directory.join(name);
    set_mode_0600(&tmp_path)?;
    if let Err(err) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

#[cfg(unix)]
fn set_mode_0600(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn set_mode_0600(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_id_persists_across_loads_with_private_permissions() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = load_or_create_host_id(dir.path()).expect("create host id");
        assert!(Uuid::parse_str(&first).is_ok());

        let second = load_or_create_host_id(dir.path()).expect("reload host id");
        assert_eq!(first, second);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.path().join(HOST_ID_FILE))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn auth_token_generates_64_hex_chars_and_honors_override() {
        let dir = tempfile::tempdir().expect("temp dir");
        let generated = load_or_create_auth_token(dir.path(), None).expect("generate token");
        assert_eq!(generated.len(), 64);
        assert!(generated.chars().all(|c| c.is_ascii_hexdigit()));

        let reloaded = load_or_create_auth_token(dir.path(), None).expect("reload token");
        assert_eq!(generated, reloaded);

        let overridden =
            load_or_create_auth_token(dir.path(), Some("custom-secret")).expect("override token");
        assert_eq!(overridden, "custom-secret");

        assert!(verify_token(&generated, Some(&reloaded)));
        assert!(!verify_token(&generated, Some("wrong")));
        assert!(!verify_token(&generated, None));
        assert!(!verify_token("", Some("")));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.path().join(SERVER_TOKEN_FILE))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn server_metadata_never_contains_token_and_is_private() {
        let dir = tempfile::tempdir().expect("temp dir");
        let meta = ServerMetadata {
            pid: 4242,
            host_id: "host-123".to_owned(),
            hostname: "workstation".to_owned(),
            tcp_listen: Some("127.0.0.1:4800".parse().expect("addr")),
            web_listen: Some("127.0.0.1:4801".parse().expect("addr")),
        };
        write_server_metadata(dir.path(), &meta).expect("write metadata");
        let raw = fs::read_to_string(dir.path().join(SERVER_METADATA_FILE)).expect("read");
        assert!(!raw.contains("token"));
        let decoded: ServerMetadata = serde_json::from_str(&raw).expect("parse");
        assert_eq!(decoded, meta);
        assert_eq!(
            read_server_metadata(dir.path()).expect("read helper"),
            Some(meta)
        );

        let first = load_or_create_auth_token(dir.path(), None).expect("token");
        let rotated = rotate_auth_token(dir.path()).expect("rotate token");
        assert_ne!(first, rotated);
        assert_eq!(
            load_or_create_auth_token(dir.path(), None).expect("reloaded"),
            rotated
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.path().join(SERVER_METADATA_FILE))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
