use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use mux_acp::{AgentProfile, AgentSpec};

const SETTINGS_FILE: &str = "settings.json";

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AppSettings {
    #[serde(default)]
    disabled_agent_profiles: BTreeSet<String>,
    /// Zed-compatible custom ACP launch recipes. Keeping the same declarative
    /// command/args/env shape makes an existing Zed agent entry portable to
    /// Mux without introducing an application-specific agent protocol.
    #[serde(default)]
    agent_servers: BTreeMap<String, CustomAgentServerSettings>,
    /// Embedded `Mux --daemon` Tailnet TCP & Mobile PWA server settings.
    #[serde(default)]
    pub server: ServerSettings,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[allow(clippy::struct_excessive_bools)]
#[serde(default)]
pub struct ServerSettings {
    /// Enable the embedded daemon's Tailnet TCP listener (safe-off by default).
    pub enabled: bool,
    /// Bind strictly to the local Tailscale IPv4 address when available.
    pub listen_tailscale: bool,
    /// Explicit IP or `ip:port` bind override when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_addr: Option<String>,
    /// TCP port for native Mux clients (default `4800`).
    pub tcp_port: u16,
    /// Serve the embedded Android-first Mobile PWA gateway when `enabled` is true.
    pub web_enabled: bool,
    /// HTTP + WebSocket port for the Mobile PWA gateway (default `4801`).
    pub web_port: u16,
    /// Require a bearer token even on private Tailscale connections (default `false`:
    /// Tailnet peers are trusted by `WireGuard`; non-Tailnet binds always require a token).
    pub require_token: bool,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            listen_tailscale: true,
            bind_addr: None,
            tcp_port: mux_hosts::DEFAULT_MUX_PORT,
            web_enabled: true,
            web_port: mux_hosts::DEFAULT_WEB_PORT,
            require_token: false,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResolvedServerListeners {
    pub tcp_listen: Option<SocketAddr>,
    pub web_listen: Option<SocketAddr>,
    pub require_auth_token: bool,
    pub warning: Option<String>,
}

impl ServerSettings {
    /// Whether a bearer token must be enforced for the resolved bind IP.
    /// Tailnet (`100.64.0.0/10` / `fd7a:115c:a1e0::/48`) and loopback binds
    /// default to tokenless unless `require_token` is enabled; any LAN/wildcard
    /// bind always requires a token.
    #[must_use]
    pub fn effective_require_token(&self, bind_ip: IpAddr) -> bool {
        self.require_token || (!bind_ip.is_loopback() && !mux_hosts::is_tailscale_ip(bind_ip))
    }

    /// Resolve the concrete TCP and Mobile PWA listener addresses for the
    /// embedded daemon, never failing even if Tailscale is down or `bind_addr`
    /// is malformed.
    #[must_use]
    pub fn resolve_listeners(&self, tailscale_ip: Option<IpAddr>) -> ResolvedServerListeners {
        if !self.enabled {
            return ResolvedServerListeners::default();
        }

        let mut warnings = Vec::new();
        let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);

        let (bind_ip, tcp_port) = if let Some(raw) = self
            .bind_addr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(socket_addr) = raw.parse::<SocketAddr>() {
                (socket_addr.ip(), socket_addr.port())
            } else if let Ok(ip) = raw.parse::<IpAddr>() {
                (ip, self.tcp_port)
            } else {
                warnings.push(format!(
                    "invalid server.bind_addr '{raw}'; falling back to 127.0.0.1"
                ));
                (loopback, self.tcp_port)
            }
        } else if self.listen_tailscale {
            if let Some(ip) = tailscale_ip {
                (ip, self.tcp_port)
            } else {
                warnings.push(
                    "Tailscale is not connected; waiting for Tailscale before listening".to_owned(),
                );
                return ResolvedServerListeners {
                    tcp_listen: None,
                    web_listen: None,
                    require_auth_token: self.require_token,
                    warning: Some(warnings.join("; ")),
                };
            }
        } else {
            (loopback, self.tcp_port)
        };

        let tcp_listen = Some(SocketAddr::new(bind_ip, tcp_port));
        let web_listen = if !self.web_enabled {
            None
        } else if self.web_port == tcp_port {
            warnings.push(format!(
                "server.web_port ({}) matches tcp_port; skipping Mobile PWA listener",
                self.web_port
            ));
            None
        } else {
            Some(SocketAddr::new(bind_ip, self.web_port))
        };

        let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
        ResolvedServerListeners {
            tcp_listen,
            web_listen,
            require_auth_token: self.effective_require_token(bind_ip),
            warning,
        }
    }

    /// Resolve the displayable base URL (`http://<host>:<web_port>`) without any
    /// secret token, preferring `MagicDNS` when available and never returning a
    /// bogus `127.0.0.1` link when Tailnet sharing is requested.
    #[must_use]
    pub fn mobile_pwa_base_url(
        &self,
        metadata: Option<&mux_daemon::ServerMetadata>,
        tailscale_host: Option<&str>,
    ) -> Option<String> {
        let ts_host = tailscale_host.map(str::trim).filter(|s| !s.is_empty());
        let (host, port) = if let Some(web_addr) = metadata.and_then(|meta| meta.web_listen) {
            if web_addr.ip().is_loopback() && self.listen_tailscale {
                // Daemon is bound only to loopback; never pretend 127.0.0.1 works on a phone.
                return None;
            }
            let host = if web_addr.ip().is_unspecified()
                || (mux_hosts::is_tailscale_ip(web_addr.ip())
                    && ts_host.is_some_and(|h| h.parse::<IpAddr>().is_err()))
            {
                ts_host.map_or_else(|| web_addr.ip().to_string(), str::to_owned)
            } else {
                web_addr.ip().to_string()
            };
            (host, web_addr.port())
        } else if self.enabled && self.web_enabled {
            if self.listen_tailscale
                && self
                    .bind_addr
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty)
            {
                let host = ts_host?;
                (host.to_owned(), self.web_port)
            } else {
                let ts_ip = ts_host.and_then(|s| s.parse::<IpAddr>().ok());
                let resolved = self.resolve_listeners(ts_ip);
                let web_addr = resolved.web_listen?;
                (web_addr.ip().to_string(), web_addr.port())
            }
        } else {
            return None;
        };

        Some(format_http_origin(&host, port))
    }

    /// Whether the Mobile PWA URL requires appending `#token=<token>`.
    #[must_use]
    pub fn mobile_pwa_requires_token(&self, metadata: Option<&mux_daemon::ServerMetadata>) -> bool {
        if self.require_token {
            return true;
        }
        if let Some(web_addr) = metadata.and_then(|meta| meta.web_listen) {
            return !web_addr.ip().is_loopback() && !mux_hosts::is_tailscale_ip(web_addr.ip());
        }
        if let Some(raw) = self
            .bind_addr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let ip = raw
                .parse::<SocketAddr>()
                .map(|s| s.ip())
                .or_else(|_| raw.parse::<IpAddr>());
            if let Ok(ip) = ip {
                return !ip.is_loopback() && !mux_hosts::is_tailscale_ip(ip);
            }
        }
        false
    }

    /// Build the full Mobile PWA handoff URL (`http://<host>:<web_port>` on
    /// zero-token Tailnet, or `http://<host>:<web_port>/#token=<token>` when
    /// token auth is active) alongside a token-free display URL.
    pub fn mobile_pwa_handoff_url(
        &self,
        metadata: Option<&mux_daemon::ServerMetadata>,
        tailscale_host: Option<&str>,
        token: Option<&str>,
    ) -> Result<(String, String)> {
        let Some(base) = self.mobile_pwa_base_url(metadata, tailscale_host) else {
            if self.enabled && self.web_enabled && self.listen_tailscale {
                bail!("Tailscale not detected — connect Tailscale to get a phone link");
            }
            bail!("enable tailnet server & mobile pwa in settings (⌘,) first");
        };
        if let Some(raw_token) = token.map(str::trim).filter(|s| !s.is_empty()) {
            let full = format!("{base}/#token={raw_token}");
            Ok((full, base))
        } else {
            Ok((base.clone(), base))
        }
    }
}

fn format_http_origin(host: &str, port: u16) -> String {
    let clean = host.trim().trim_end_matches('.');
    if clean.contains(':') && !clean.starts_with('[') {
        format!("http://[{clean}]:{port}")
    } else {
        format!("http://{clean}:{port}")
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CustomAgentServerSettings {
    Custom {
        command: PathBuf,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
}

impl AppSettings {
    #[must_use]
    pub fn agent_enabled(&self, profile_id: &str) -> bool {
        !self.disabled_agent_profiles.contains(profile_id)
    }

    pub fn set_agent_enabled(&mut self, profile_id: &str, enabled: bool) {
        if enabled {
            self.disabled_agent_profiles.remove(profile_id);
        } else {
            self.disabled_agent_profiles.insert(profile_id.to_owned());
        }
    }

    #[must_use]
    pub fn custom_agent_profiles(&self) -> Vec<AgentProfile> {
        self.agent_servers
            .iter()
            .filter_map(|(id, settings)| match settings {
                CustomAgentServerSettings::Custom { command, args, env }
                    if !id.trim().is_empty() && !command.as_os_str().is_empty() =>
                {
                    Some(AgentProfile {
                        id: id.clone(),
                        name: id.clone(),
                        description: "your own, from settings.json".to_owned(),
                        spec: AgentSpec {
                            name: id.clone(),
                            command: expand_home(command),
                            args: args.clone(),
                            environment: env
                                .iter()
                                .map(|(name, value)| (name.clone(), value.clone()))
                                .collect(),
                        },
                    })
                }
                CustomAgentServerSettings::Custom { .. } => None,
            })
            .collect()
    }

    pub fn load(state_dir: &Path) -> Result<Self> {
        let path = settings_path(state_dir);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("read settings from {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => {
                Err(error).with_context(|| format!("read settings from {}", path.display()))
            }
        }
    }

    pub fn save(&self, state_dir: &Path) -> Result<()> {
        fs::create_dir_all(state_dir)
            .with_context(|| format!("create settings directory {}", state_dir.display()))?;
        let destination = settings_path(state_dir);
        let temporary = temporary_settings_path(state_dir);
        let bytes = serde_json::to_vec_pretty(self).context("encode settings")?;
        let mut file = File::create(&temporary)
            .with_context(|| format!("create temporary settings file {}", temporary.display()))?;
        file.write_all(&bytes)
            .with_context(|| format!("write temporary settings file {}", temporary.display()))?;
        file.write_all(b"\n")
            .with_context(|| format!("finish temporary settings file {}", temporary.display()))?;
        file.sync_all()
            .with_context(|| format!("sync temporary settings file {}", temporary.display()))?;
        fs::rename(&temporary, &destination).with_context(|| {
            format!(
                "replace settings file {} with {}",
                destination.display(),
                temporary.display()
            )
        })
    }
}

fn settings_path(state_dir: &Path) -> PathBuf {
    state_dir.join(SETTINGS_FILE)
}

fn temporary_settings_path(state_dir: &Path) -> PathBuf {
    state_dir.join(format!(".{SETTINGS_FILE}.tmp"))
}

fn expand_home(path: &Path) -> PathBuf {
    let Some(path) = path.to_str() else {
        return path.to_path_buf();
    };
    if path == "~" {
        return directories::BaseDirs::new()
            .map_or_else(|| path.into(), |dirs| dirs.home_dir().to_path_buf());
    }
    path.strip_prefix("~/")
        .and_then(|relative| {
            directories::BaseDirs::new().map(|dirs| dirs.home_dir().join(relative))
        })
        .unwrap_or_else(|| path.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrations_default_to_enabled_and_round_trip() {
        let directory = tempfile::tempdir().expect("temporary settings directory");
        let mut settings = AppSettings::load(directory.path()).expect("default settings");
        assert!(settings.agent_enabled("codex-acp"));

        settings.set_agent_enabled("codex-acp", false);
        settings.set_agent_enabled("gemini", true);
        settings.save(directory.path()).expect("save settings");

        let restored = AppSettings::load(directory.path()).expect("restore settings");
        assert!(!restored.agent_enabled("codex-acp"));
        assert!(restored.agent_enabled("gemini"));
    }

    #[test]
    fn unknown_fields_are_ignored_for_forward_compatibility() {
        let decoded: AppSettings =
            serde_json::from_str(r#"{"disabled_agent_profiles":["gemini"],"future_setting":true}"#)
                .expect("forward-compatible settings");
        assert!(!decoded.agent_enabled("gemini"));
        assert!(decoded.agent_enabled("future-agent"));
    }

    #[test]
    fn zed_custom_agent_entries_become_plain_acp_specs() {
        let decoded: AppSettings = serde_json::from_str(
            r#"{
                "agent_servers": {
                    "my-agent": {
                        "type": "custom",
                        "command": "node",
                        "args": ["agent.js", "--acp"],
                        "env": {"AGENT_STYLE": "quiet"}
                    }
                }
            }"#,
        )
        .expect("Zed-compatible settings");

        let profiles = decoded.custom_agent_profiles();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "my-agent");
        assert_eq!(profiles[0].spec.command, PathBuf::from("node"));
        assert_eq!(profiles[0].spec.args, ["agent.js", "--acp"]);
        assert_eq!(
            profiles[0].spec.environment,
            [("AGENT_STYLE".to_owned(), "quiet".to_owned())]
        );
    }

    #[test]
    fn server_settings_default_safe_off_and_round_trip() {
        let dir = tempfile::tempdir().expect("temp settings dir");
        let defaults = AppSettings::load(dir.path()).expect("load defaults");
        assert!(!defaults.server.enabled);
        assert!(defaults.server.listen_tailscale);
        assert_eq!(defaults.server.bind_addr, None);
        assert_eq!(defaults.server.tcp_port, 4800);
        assert!(defaults.server.web_enabled);
        assert_eq!(defaults.server.web_port, 4801);

        let mut updated = defaults;
        updated.server.enabled = true;
        updated.server.web_enabled = false;
        updated.server.tcp_port = 4900;
        updated.server.bind_addr = Some("100.64.0.10".to_owned());
        updated.save(dir.path()).expect("save settings");

        let restored = AppSettings::load(dir.path()).expect("reload settings");
        assert_eq!(restored.server, updated.server);

        // Partial `server` block fills missing fields with defaults.
        let partial: AppSettings = serde_json::from_str(r#"{"server":{"enabled":true}}"#)
            .expect("partial server settings");
        assert!(partial.server.enabled);
        assert!(partial.server.listen_tailscale);
        assert_eq!(partial.server.tcp_port, 4800);
        assert!(partial.server.web_enabled);
        assert_eq!(partial.server.web_port, 4801);
    }

    #[test]
    fn server_listener_resolution_falls_back_cleanly_without_tailscale() {
        let mut cfg = ServerSettings::default();
        assert_eq!(
            cfg.resolve_listeners(Some("100.64.0.5".parse().expect("ip"))),
            ResolvedServerListeners::default()
        );

        cfg.enabled = true;
        let on_tailscale = cfg.resolve_listeners(Some("100.64.0.5".parse().expect("ip")));
        assert_eq!(
            on_tailscale.tcp_listen,
            Some("100.64.0.5:4800".parse().expect("addr"))
        );
        assert_eq!(
            on_tailscale.web_listen,
            Some("100.64.0.5:4801".parse().expect("addr"))
        );
        assert!(on_tailscale.warning.is_none());

        let tailscale_down = cfg.resolve_listeners(None);
        assert_eq!(tailscale_down.tcp_listen, None);
        assert_eq!(tailscale_down.web_listen, None);
        assert!(tailscale_down.warning.is_some());

        cfg.bind_addr = Some("100.64.0.9:5100".to_owned());
        let explicit_socket = cfg.resolve_listeners(None);
        assert_eq!(
            explicit_socket.tcp_listen,
            Some("100.64.0.9:5100".parse().expect("addr"))
        );
        assert_eq!(
            explicit_socket.web_listen,
            Some("100.64.0.9:4801".parse().expect("addr"))
        );
        assert!(!explicit_socket.require_auth_token);
        assert!(explicit_socket.warning.is_none());

        cfg.bind_addr = Some("0.0.0.0:5100".to_owned());
        let wildcard_socket = cfg.resolve_listeners(None);
        assert!(wildcard_socket.require_auth_token);

        cfg.bind_addr = Some("not-an-ip".to_owned());
        let bad_bind = cfg.resolve_listeners(None);
        assert_eq!(
            bad_bind.tcp_listen,
            Some("127.0.0.1:4800".parse().expect("addr"))
        );
        assert!(bad_bind.warning.is_some());
    }

    #[test]
    fn mobile_pwa_handoff_url_prefers_magic_dns_and_omits_token_on_tailnet() {
        let mut settings = ServerSettings::default();
        assert!(settings.mobile_pwa_handoff_url(None, None, None).is_err());

        // Never return a 127.0.0.1 link for a phone when Tailscale is missing.
        settings.enabled = true;
        assert!(settings.mobile_pwa_base_url(None, None).is_none());

        let meta = mux_daemon::ServerMetadata {
            pid: 123,
            host_id: "h1".to_owned(),
            hostname: "studio".to_owned(),
            tcp_listen: Some("100.64.0.12:4800".parse().expect("tcp")),
            web_listen: Some("100.64.0.12:4801".parse().expect("web")),
        };
        assert!(!settings.mobile_pwa_requires_token(Some(&meta)));

        let (full, display) = settings
            .mobile_pwa_handoff_url(Some(&meta), Some("mac-personal.tail123abc.ts.net"), None)
            .expect("magicdns url");
        assert_eq!(full, "http://mac-personal.tail123abc.ts.net:4801");
        assert_eq!(display, "http://mac-personal.tail123abc.ts.net:4801");

        let (full_with_tok, display_with_tok) = settings
            .mobile_pwa_handoff_url(Some(&meta), None, Some("secret-token-abc"))
            .expect("handoff url with token");
        assert_eq!(
            full_with_tok,
            "http://100.64.0.12:4801/#token=secret-token-abc"
        );
        assert_eq!(display_with_tok, "http://100.64.0.12:4801");
        assert!(!display_with_tok.contains("secret-token-abc"));
    }
}
