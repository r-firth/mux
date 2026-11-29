//! Safe SSH argument builders for `muxctl stdio` tunnels and interactive SSH
//! Compatibility Mode PTYs with OpenSSH `ControlMaster` connection reuse.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::HostError;
use crate::registry::{HostEndpoint, reject_control_chars, validate_host_token};

/// Subdirectory inside `state_dir` used for OpenSSH `ControlPath` sockets.
pub const CONTROL_DIR_NAME: &str = "ssh-ctrl";

/// Maximum byte length of the `ControlPath` directory so that
/// `<dir>/<40-char %C>.<16-char OpenSSH temp suffix>` plus NUL fits within
/// macOS's 104-byte `sockaddr_un.sun_path` limit (`103 - 1 - 40 - 17 = 45`).
pub const MAX_CONTROL_DIR_BYTES: usize = 45;

/// Default remote command invoked over an SSH stdio tunnel to speak the Mux protocol.
pub const DEFAULT_REMOTE_STDIO_COMMAND: &str = "muxctl stdio";

/// Default `ServerAliveInterval` in seconds.
pub const DEFAULT_SERVER_ALIVE_INTERVAL: u16 = 15;

/// Default `ServerAliveCountMax`.
pub const DEFAULT_SERVER_ALIVE_COUNT_MAX: u16 = 3;

/// Default `ConnectTimeout` in seconds.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u16 = 10;

/// Default `ControlPersist` duration in seconds for Compatibility Mode PTYs.
pub const DEFAULT_CONTROL_PERSIST_SECS: u16 = 60;

/// Validated `ssh` command ready to spawn via [`std::process::Command`] or a PTY layer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshCommandSpec {
    /// Executable path (typically `"ssh"`).
    pub program: PathBuf,
    /// Full argument list (excluding argv[0]), guaranteed to use `--` before destination.
    pub args: Vec<String>,
    /// Control socket directory created for Compatibility Mode, if applicable.
    pub control_dir: Option<PathBuf>,
}

impl SshCommandSpec {
    /// Return the argument list slice.
    #[must_use]
    pub fn argv(&self) -> &[String] {
        &self.args
    }

    /// Construct a [`std::process::Command`] configured with this program and arguments.
    #[must_use]
    pub fn to_std_command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command
    }
}

/// Options for building a `muxctl stdio` SSH tunnel command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshTunnelOptions {
    pub ssh_binary: PathBuf,
    pub remote_command: String,
    pub server_alive_interval: u16,
    pub server_alive_count_max: u16,
    pub connect_timeout: Option<u16>,
}

impl Default for SshTunnelOptions {
    fn default() -> Self {
        Self {
            ssh_binary: PathBuf::from("ssh"),
            remote_command: DEFAULT_REMOTE_STDIO_COMMAND.to_owned(),
            server_alive_interval: DEFAULT_SERVER_ALIVE_INTERVAL,
            server_alive_count_max: DEFAULT_SERVER_ALIVE_COUNT_MAX,
            connect_timeout: Some(DEFAULT_CONNECT_TIMEOUT_SECS),
        }
    }
}

/// Options for building an interactive SSH Compatibility Mode PTY command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshCompatOptions {
    pub ssh_binary: PathBuf,
    pub control_persist_secs: u16,
    pub server_alive_interval: u16,
    pub server_alive_count_max: u16,
    pub connect_timeout: Option<u16>,
    /// Optional remote command (adds `-t` for PTY allocation when set).
    pub remote_command: Option<String>,
}

impl Default for SshCompatOptions {
    fn default() -> Self {
        Self {
            ssh_binary: PathBuf::from("ssh"),
            control_persist_secs: DEFAULT_CONTROL_PERSIST_SECS,
            server_alive_interval: DEFAULT_SERVER_ALIVE_INTERVAL,
            server_alive_count_max: DEFAULT_SERVER_ALIVE_COUNT_MAX,
            connect_timeout: Some(DEFAULT_CONNECT_TIMEOUT_SECS),
            remote_command: None,
        }
    }
}

/// Validate an SSH destination (`host` or `user@host`), rejecting leading `-` option
/// injection, whitespace, path separators, and control/NUL characters.
pub fn validate_ssh_destination(destination: &str) -> Result<(), HostError> {
    reject_control_chars(destination, "SSH destination")?;
    if destination.is_empty() {
        return Err(HostError::invalid("SSH destination must not be empty"));
    }
    if destination.starts_with('-') {
        return Err(HostError::invalid(format!(
            "SSH destination '{destination}' must not start with '-' (option injection rejected)"
        )));
    }
    if destination.chars().any(char::is_whitespace) {
        return Err(HostError::invalid(
            "SSH destination must not contain whitespace",
        ));
    }

    if let Some((user, host)) = destination.split_once('@') {
        if host.contains('@') {
            return Err(HostError::invalid(
                "SSH destination must not contain multiple '@'",
            ));
        }
        validate_ssh_user(user)?;
        validate_host_token(host, "SSH host")?;
        return Ok(());
    }

    validate_host_token(destination, "SSH destination")
}

/// Validate an SSH username, rejecting leading `-`, control characters, whitespace,
/// and separator characters.
pub fn validate_ssh_user(user: &str) -> Result<(), HostError> {
    reject_control_chars(user, "SSH user")?;
    if user.is_empty() {
        return Err(HostError::invalid("SSH user must not be empty"));
    }
    if user.starts_with('-') {
        return Err(HostError::invalid(format!(
            "SSH user '{user}' must not start with '-'"
        )));
    }
    if user.chars().any(char::is_whitespace) {
        return Err(HostError::invalid("SSH user must not contain whitespace"));
    }
    if user.contains(['@', ':', '/', '\\']) {
        return Err(HostError::invalid(
            "SSH user contains forbidden characters ('@', ':', '/', or '\\')",
        ));
    }
    Ok(())
}

/// Validate an SSH identity file path against empty values and control/NUL characters.
pub fn validate_ssh_identity_file(path: &Path) -> Result<(), HostError> {
    if path.as_os_str().is_empty() {
        return Err(HostError::invalid("SSH identity file must not be empty"));
    }
    let Some(as_str) = path.to_str() else {
        return Err(HostError::invalid(
            "SSH identity file path must be valid UTF-8",
        ));
    };
    reject_control_chars(as_str, "SSH identity file")
}

/// Validate user-supplied extra SSH arguments, rejecting control/NUL characters and
/// `"--"` (which would terminate SSH option parsing prematurely).
pub fn validate_ssh_extra_args(args: &[String]) -> Result<(), HostError> {
    for arg in args {
        reject_control_chars(arg, "SSH extra argument")?;
        if arg == "--" {
            return Err(HostError::invalid(
                "SSH extra_args must not contain '--' (option separator is added automatically)",
            ));
        }
    }
    Ok(())
}

/// Validate a remote command string passed after `-- <destination>`.
pub fn validate_remote_command(command: &str) -> Result<(), HostError> {
    reject_control_chars(command, "remote command")?;
    if command.trim().is_empty() {
        return Err(HostError::invalid("remote command must not be empty"));
    }
    Ok(())
}

/// Create `<state_dir>/ssh-ctrl` with mode `0700` on Unix and refuse symlinked paths.
///
/// When `<state_dir>/ssh-ctrl` would exceed [`MAX_CONTROL_DIR_BYTES`] (such as
/// `~/Library/Application Support/io.mux.Mux/ssh-ctrl` on macOS, where `sun_path`
/// is 104 bytes and OpenSSH expands `%C` to 40 bytes plus a 17-byte temp suffix),
/// falls back to a short per-user `0700` directory (`$XDG_RUNTIME_DIR/mux-ssh`,
/// `<temp_dir>/mux-ssh-<uid>`, or `/tmp/mux-ssh-<uid>`) verified to be owned by
/// the current user and not a symlink.
pub fn ensure_control_dir(state_dir: &Path) -> Result<PathBuf, HostError> {
    fs::create_dir_all(state_dir).map_err(|error| HostError::io(state_dir, error))?;
    let primary = state_dir.join(CONTROL_DIR_NAME);
    if control_dir_fits_sun_path(&primary) {
        ensure_private_control_dir(&primary, None)?;
        return Ok(primary);
    }

    let (fallback, expected_uid) = short_control_dir_fallback(state_dir)?;
    ensure_private_control_dir(&fallback, expected_uid)?;
    Ok(fallback)
}

fn control_dir_fits_sun_path(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_CONTROL_DIR_BYTES
}

#[cfg(unix)]
fn short_control_dir_fallback(state_dir: &Path) -> Result<(PathBuf, Option<u32>), HostError> {
    use std::os::unix::fs::MetadataExt as _;

    let uid = fs::metadata(state_dir)
        .map_err(|error| HostError::io(state_dir, error))?
        .uid();

    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        let candidate = PathBuf::from(runtime_dir).join("mux-ssh");
        if control_dir_fits_sun_path(&candidate) {
            return Ok((candidate, Some(uid)));
        }
    }

    let dir_name = format!("mux-ssh-{uid}");
    let temp_candidate = std::env::temp_dir().join(&dir_name);
    if control_dir_fits_sun_path(&temp_candidate) {
        return Ok((temp_candidate, Some(uid)));
    }

    let short_tmp = PathBuf::from("/tmp").join(dir_name);
    Ok((short_tmp, Some(uid)))
}

#[cfg(not(unix))]
fn short_control_dir_fallback(_state_dir: &Path) -> Result<(PathBuf, Option<u32>), HostError> {
    Ok((std::env::temp_dir().join(CONTROL_DIR_NAME), None))
}

fn ensure_private_control_dir(
    control_dir: &Path,
    expected_uid: Option<u32>,
) -> Result<(), HostError> {
    match fs::symlink_metadata(control_dir) {
        Ok(meta) => verify_control_dir_meta(control_dir, &meta, expected_uid)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match create_private_dir(control_dir) {
                Ok(()) => {}
                Err(HostError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            let meta = fs::symlink_metadata(control_dir)
                .map_err(|error| HostError::io(control_dir, error))?;
            verify_control_dir_meta(control_dir, &meta, expected_uid)?;
        }
        Err(error) => return Err(HostError::io(control_dir, error)),
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(control_dir, fs::Permissions::from_mode(0o700))
            .map_err(|error| HostError::io(control_dir, error))?;
    }

    Ok(())
}

fn verify_control_dir_meta(
    control_dir: &Path,
    meta: &fs::Metadata,
    expected_uid: Option<u32>,
) -> Result<(), HostError> {
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(HostError::invalid(format!(
            "SSH control directory {} must be a real directory, not a symlink or file",
            control_dir.display()
        )));
    }
    #[cfg(unix)]
    if let Some(uid) = expected_uid {
        use std::os::unix::fs::MetadataExt as _;
        if meta.uid() != uid {
            return Err(HostError::invalid(format!(
                "SSH control directory {} is not owned by the current user",
                control_dir.display()
            )));
        }
    }
    #[cfg(not(unix))]
    let _ = expected_uid;
    Ok(())
}

fn create_private_dir(path: &Path) -> Result<(), HostError> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|error| HostError::io(path, error))
}

/// Build a safe `ssh` command for tunneling `muxctl stdio` over SSH:
/// `ssh -T -o BatchMode=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3 ... -- <dest> <remote_cmd>`
pub fn build_stdio_tunnel_command(
    destination: &str,
    port: Option<u16>,
    user: Option<&str>,
    identity_file: Option<&Path>,
    extra_args: &[String],
    options: &SshTunnelOptions,
) -> Result<SshCommandSpec, HostError> {
    validate_common_ssh_params(destination, port, user, identity_file, extra_args)?;
    validate_remote_command(&options.remote_command)?;

    let mut args = vec![
        "-T".to_owned(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        format!("ServerAliveInterval={}", options.server_alive_interval),
        "-o".to_owned(),
        format!("ServerAliveCountMax={}", options.server_alive_count_max),
    ];
    if let Some(timeout) = options.connect_timeout {
        args.push("-o".to_owned());
        args.push(format!("ConnectTimeout={timeout}"));
    }

    append_connection_args(&mut args, port, user, identity_file, extra_args)?;
    args.push("--".to_owned());
    args.push(destination.to_owned());
    args.push(options.remote_command.clone());

    Ok(SshCommandSpec {
        program: options.ssh_binary.clone(),
        args,
        control_dir: None,
    })
}

/// Build a safe interactive SSH Compatibility Mode PTY spawn command using OpenSSH
/// `ControlMaster=auto`, `ControlPersist=60`, and `ControlPath=<state_dir>/ssh-ctrl/%C`.
///
/// Creates `<state_dir>/ssh-ctrl` with mode `0700` on Unix so splitting panes reuses
/// the existing SSH connection with zero re-authentication.
pub fn build_compat_pty_command(
    destination: &str,
    port: Option<u16>,
    user: Option<&str>,
    identity_file: Option<&Path>,
    extra_args: &[String],
    state_dir: &Path,
    options: &SshCompatOptions,
) -> Result<SshCommandSpec, HostError> {
    validate_common_ssh_params(destination, port, user, identity_file, extra_args)?;
    if let Some(ref cmd) = options.remote_command {
        validate_remote_command(cmd)?;
    }

    let control_dir = ensure_control_dir(state_dir)?;
    let control_dir_str = control_dir
        .to_str()
        .ok_or_else(|| HostError::invalid("SSH control directory path must be valid UTF-8"))?;
    reject_control_chars(control_dir_str, "SSH control directory")?;

    // Escape literal `%` in `state_dir` so OpenSSH does not misinterpret it as a token.
    let escaped_dir = control_dir_str.replace('%', "%%");
    let separator = std::path::MAIN_SEPARATOR;
    let control_path_str = if escaped_dir.ends_with(separator) {
        format!("{escaped_dir}%C")
    } else {
        format!("{escaped_dir}{separator}%C")
    };

    let mut args = Vec::new();
    if options.remote_command.is_some() {
        args.push("-t".to_owned());
    }
    args.extend([
        "-o".to_owned(),
        "ControlMaster=auto".to_owned(),
        "-o".to_owned(),
        format!("ControlPersist={}", options.control_persist_secs),
        "-o".to_owned(),
        format!("ControlPath={control_path_str}"),
        "-o".to_owned(),
        format!("ServerAliveInterval={}", options.server_alive_interval),
        "-o".to_owned(),
        format!("ServerAliveCountMax={}", options.server_alive_count_max),
    ]);
    if let Some(timeout) = options.connect_timeout {
        args.push("-o".to_owned());
        args.push(format!("ConnectTimeout={timeout}"));
    }

    append_connection_args(&mut args, port, user, identity_file, extra_args)?;
    args.push("--".to_owned());
    args.push(destination.to_owned());
    if let Some(ref cmd) = options.remote_command {
        args.push(cmd.clone());
    }

    Ok(SshCommandSpec {
        program: options.ssh_binary.clone(),
        args,
        control_dir: Some(control_dir),
    })
}

/// Build a `muxctl stdio` SSH tunnel command from a [`HostEndpoint`].
///
/// Works for both [`HostEndpoint::Ssh`] and [`HostEndpoint::Tailscale`] (falling back
/// to SSH over MagicDNS/IP). Returns an error for [`HostEndpoint::MuxTcp`].
pub fn build_stdio_tunnel_for_endpoint(
    endpoint: &HostEndpoint,
    options: &SshTunnelOptions,
) -> Result<SshCommandSpec, HostError> {
    match endpoint {
        HostEndpoint::Ssh {
            destination,
            port,
            user,
            identity_file,
            extra_args,
        } => build_stdio_tunnel_command(
            destination,
            *port,
            user.as_deref(),
            identity_file.as_deref(),
            extra_args,
            options,
        ),
        HostEndpoint::Tailscale { dns_name, ip, .. } => {
            let target = tailscale_ssh_target(dns_name, ip.as_deref())?;
            build_stdio_tunnel_command(target, None, None, None, &[], options)
        }
        HostEndpoint::MuxTcp { .. } => Err(HostError::invalid(
            "cannot build SSH stdio tunnel for a direct MuxTcp endpoint",
        )),
    }
}

/// Build an interactive SSH Compatibility Mode PTY command from a [`HostEndpoint`].
///
/// Works for both [`HostEndpoint::Ssh`] and [`HostEndpoint::Tailscale`] (so non-`muxd`
/// Tailnet peers like Windows OpenSSH or fresh Linux boxes open seamlessly in compat mode).
pub fn build_compat_pty_for_endpoint(
    endpoint: &HostEndpoint,
    state_dir: &Path,
    options: &SshCompatOptions,
) -> Result<SshCommandSpec, HostError> {
    match endpoint {
        HostEndpoint::Ssh {
            destination,
            port,
            user,
            identity_file,
            extra_args,
        } => build_compat_pty_command(
            destination,
            *port,
            user.as_deref(),
            identity_file.as_deref(),
            extra_args,
            state_dir,
            options,
        ),
        HostEndpoint::Tailscale { dns_name, ip, .. } => {
            let target = tailscale_ssh_target(dns_name, ip.as_deref())?;
            build_compat_pty_command(target, None, None, None, &[], state_dir, options)
        }
        HostEndpoint::MuxTcp { .. } => Err(HostError::invalid(
            "cannot build SSH compatibility PTY for a direct MuxTcp endpoint",
        )),
    }
}

fn tailscale_ssh_target<'a>(dns_name: &'a str, ip: Option<&'a str>) -> Result<&'a str, HostError> {
    let trimmed = dns_name.trim_end_matches('.');
    if !trimmed.is_empty() {
        return Ok(trimmed);
    }
    ip.filter(|s| !s.is_empty())
        .ok_or_else(|| HostError::invalid("Tailscale endpoint has neither dns_name nor ip"))
}

fn validate_common_ssh_params(
    destination: &str,
    port: Option<u16>,
    user: Option<&str>,
    identity_file: Option<&Path>,
    extra_args: &[String],
) -> Result<(), HostError> {
    validate_ssh_destination(destination)?;
    if let Some(port) = port
        && port == 0
    {
        return Err(HostError::invalid("SSH port must be in 1..=65535"));
    }
    if let Some(user) = user {
        validate_ssh_user(user)?;
        if destination.contains('@') {
            return Err(HostError::invalid(
                "SSH destination must not include '@' when user is passed separately",
            ));
        }
    }
    if let Some(identity) = identity_file {
        validate_ssh_identity_file(identity)?;
    }
    validate_ssh_extra_args(extra_args)
}

fn append_connection_args(
    args: &mut Vec<String>,
    port: Option<u16>,
    user: Option<&str>,
    identity_file: Option<&Path>,
    extra_args: &[String],
) -> Result<(), HostError> {
    if let Some(port) = port {
        args.push("-p".to_owned());
        args.push(port.to_string());
    }
    if let Some(user) = user {
        args.push("-l".to_owned());
        args.push(user.to_owned());
    }
    if let Some(identity) = identity_file {
        let identity_str = identity
            .to_str()
            .ok_or_else(|| HostError::invalid("SSH identity file path must be valid UTF-8"))?;
        args.push("-i".to_owned());
        args.push(identity_str.to_owned());
    }
    args.extend(extra_args.iter().cloned());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short_tempdir() -> tempfile::TempDir {
        #[cfg(unix)]
        {
            tempfile::tempdir_in("/tmp").expect("short temp dir in /tmp")
        }
        #[cfg(not(unix))]
        {
            tempfile::tempdir().expect("temp dir")
        }
    }

    #[test]
    fn builds_safe_muxctl_stdio_tunnel_command() {
        let spec = build_stdio_tunnel_command(
            "gpu-box.tail9f3a1.ts.net",
            Some(2222),
            Some("ryan"),
            Some(Path::new("/home/ryan/.ssh/id_ed25519")),
            &["-J".to_owned(), "bastion".to_owned()],
            &SshTunnelOptions::default(),
        )
        .expect("build stdio tunnel");

        assert_eq!(spec.program, PathBuf::from("ssh"));
        assert_eq!(
            spec.argv(),
            &[
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "ConnectTimeout=10",
                "-p",
                "2222",
                "-l",
                "ryan",
                "-i",
                "/home/ryan/.ssh/id_ed25519",
                "-J",
                "bastion",
                "--",
                "gpu-box.tail9f3a1.ts.net",
                "muxctl stdio",
            ]
        );
    }

    #[test]
    fn builds_compat_pty_command_and_creates_0700_control_dir() {
        let state_dir = short_tempdir();
        let spec = build_compat_pty_command(
            "win-box.tail9f3a1.ts.net",
            None,
            Some("Administrator"),
            None,
            &[],
            state_dir.path(),
            &SshCompatOptions::default(),
        )
        .expect("build compat pty");

        let control_dir = spec.control_dir.as_ref().expect("control dir");
        assert_eq!(control_dir, &state_dir.path().join("ssh-ctrl"));
        assert!(control_dir.is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(control_dir)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "ssh-ctrl directory must have mode 0700");
        }

        let expected_ctrl = format!("ControlPath={}/%C", control_dir.display());
        assert!(spec.argv().contains(&"ControlMaster=auto".to_owned()));
        assert!(spec.argv().contains(&"ControlPersist=60".to_owned()));
        assert!(spec.argv().contains(&expected_ctrl));
        let sep_idx = spec
            .argv()
            .iter()
            .position(|a| a == "--")
            .expect("must contain --");
        assert_eq!(spec.argv()[sep_idx + 1], "win-box.tail9f3a1.ts.net");
        assert_eq!(spec.argv().len(), sep_idx + 2);
    }

    #[test]
    fn compat_pty_with_remote_command_adds_tty_flag() {
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let options = SshCompatOptions {
            remote_command: Some("cd /srv/app && exec $SHELL -l".to_owned()),
            ..SshCompatOptions::default()
        };
        let spec = build_compat_pty_command(
            "linux-box",
            None,
            None,
            None,
            &[],
            state_dir.path(),
            &options,
        )
        .expect("build compat pty with cmd");

        assert_eq!(spec.argv()[0], "-t");
        assert_eq!(
            spec.argv().last().map(String::as_str),
            Some("cd /srv/app && exec $SHELL -l")
        );
    }

    #[test]
    fn rejects_ssh_option_injection_and_control_characters() {
        let state_dir = tempfile::tempdir().expect("temp state dir");

        let bad_destinations = [
            "",
            "-oProxyCommand=id",
            "-Jevil",
            "user@-host",
            "-user@host",
            "host\n-oProxyCommand=id",
            "host\0nul",
            "host with spaces",
            "host/path",
        ];

        for bad in bad_destinations {
            assert!(
                build_stdio_tunnel_command(
                    bad,
                    None,
                    None,
                    None,
                    &[],
                    &SshTunnelOptions::default()
                )
                .is_err(),
                "stdio tunnel must reject '{bad:?}'"
            );
            assert!(
                build_compat_pty_command(
                    bad,
                    None,
                    None,
                    None,
                    &[],
                    state_dir.path(),
                    &SshCompatOptions::default()
                )
                .is_err(),
                "compat pty must reject '{bad:?}'"
            );
        }

        // Reject `--` inside extra_args.
        assert!(
            build_stdio_tunnel_command(
                "safe-host",
                None,
                None,
                None,
                &["--".to_owned(), "injected".to_owned()],
                &SshTunnelOptions::default()
            )
            .is_err()
        );

        // Reject control characters in remote command.
        let bad_cmd_opts = SshTunnelOptions {
            remote_command: "muxctl stdio\nrm -rf /".to_owned(),
            ..SshTunnelOptions::default()
        };
        assert!(
            build_stdio_tunnel_command("safe-host", None, None, None, &[], &bad_cmd_opts).is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn tightens_existing_control_dir_permissions_and_rejects_symlinks() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let state_dir = short_tempdir();
        let ctrl = state_dir.path().join(CONTROL_DIR_NAME);
        fs::create_dir(&ctrl).expect("create loose dir");
        fs::set_permissions(&ctrl, fs::Permissions::from_mode(0o755)).expect("chmod 755");

        ensure_control_dir(state_dir.path()).expect("tighten permissions");
        let mode = fs::metadata(&ctrl).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        let symlink_state = short_tempdir();
        let target = short_tempdir();
        symlink(target.path(), symlink_state.path().join(CONTROL_DIR_NAME)).expect("symlink");
        assert!(ensure_control_dir(symlink_state.path()).is_err());

        // Also verify ensure_private_control_dir rejects symlinks on fallback paths.
        let fallback_parent = short_tempdir();
        let fallback_symlink = fallback_parent.path().join("mux-ssh-link");
        symlink(target.path(), &fallback_symlink).expect("fallback symlink");
        assert!(ensure_private_control_dir(&fallback_symlink, None).is_err());
    }

    #[test]
    fn builds_commands_directly_from_tailscale_endpoints() {
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let ts_endpoint = HostEndpoint::Tailscale {
            dns_name: "fresh-linux.tail9f3a1.ts.net.".to_owned(),
            ip: Some("100.64.0.77".to_owned()),
            port: 7878,
            auth_token: None,
        };

        let tunnel = build_stdio_tunnel_for_endpoint(&ts_endpoint, &SshTunnelOptions::default())
            .expect("tailscale tunnel");
        assert!(
            tunnel
                .argv()
                .contains(&"fresh-linux.tail9f3a1.ts.net".to_owned())
        );

        let compat = build_compat_pty_for_endpoint(
            &ts_endpoint,
            state_dir.path(),
            &SshCompatOptions::default(),
        )
        .expect("tailscale compat pty");
        assert!(
            compat
                .argv()
                .contains(&"fresh-linux.tail9f3a1.ts.net".to_owned())
        );

        let tcp_endpoint = HostEndpoint::MuxTcp {
            addr: "100.64.0.77:7878".to_owned(),
            auth_token: None,
        };
        assert!(
            build_stdio_tunnel_for_endpoint(&tcp_endpoint, &SshTunnelOptions::default()).is_err()
        );
        assert!(
            build_compat_pty_for_endpoint(
                &tcp_endpoint,
                state_dir.path(),
                &SshCompatOptions::default()
            )
            .is_err()
        );
    }

    #[test]
    fn escapes_percent_signs_in_state_dir_for_control_path() {
        let base = short_tempdir();
        let tricky_state = base.path().join("m 100% s");
        let spec = build_compat_pty_command(
            "devbox",
            None,
            None,
            None,
            &[],
            &tricky_state,
            &SshCompatOptions::default(),
        )
        .expect("build compat pty");

        let ctrl_arg = spec
            .argv()
            .iter()
            .find(|arg| arg.starts_with("ControlPath="))
            .expect("ControlPath arg");
        assert!(ctrl_arg.contains("m 100%% s"));
        assert!(ctrl_arg.ends_with("/%C") || ctrl_arg.ends_with("\\%C"));
    }

    #[test]
    fn falls_back_to_short_control_dir_when_state_dir_exceeds_sun_path_limit() {
        let base = tempfile::tempdir().expect("temp dir");
        let long_state = base
            .path()
            .join("Library")
            .join("Application Support")
            .join("io.mux.Mux");
        assert!(
            long_state.join(CONTROL_DIR_NAME).as_os_str().len() > MAX_CONTROL_DIR_BYTES,
            "test fixture must exceed MAX_CONTROL_DIR_BYTES"
        );

        let spec = build_compat_pty_command(
            "mac-host",
            None,
            None,
            None,
            &[],
            &long_state,
            &SshCompatOptions::default(),
        )
        .expect("build compat pty with long state dir");

        let control_dir = spec.control_dir.as_ref().expect("control dir");
        assert_ne!(control_dir, &long_state.join(CONTROL_DIR_NAME));
        assert!(control_dir.is_dir());
        assert!(
            control_dir.as_os_str().len() <= MAX_CONTROL_DIR_BYTES,
            "fallback control dir {} ({} bytes) must fit within {MAX_CONTROL_DIR_BYTES} bytes",
            control_dir.display(),
            control_dir.as_os_str().len()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(control_dir)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "fallback control dir must have mode 0700");
        }
    }
}
