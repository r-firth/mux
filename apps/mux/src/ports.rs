//! Local TCP port forwarding and remote `localhost:PORT` URL rewriting so
//! remote web apps feel completely local.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

const TUNNEL_READ_CHUNK_BYTES: usize = 32 * 1024;
static NEXT_TUNNEL_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_FORWARD_ID: AtomicU64 = AtomicU64::new(1);

/// A parsed `http(s)://localhost:PORT...`, `127.0.0.1:PORT`, `0.0.0.0:PORT`,
/// or `[::1]:PORT` URL eligible for automatic remote port forwarding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalhostUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub rest: String,
}

impl LocalhostUrl {
    /// Rewrite this URL to target `localhost:{local_port}` while preserving
    /// scheme, path, query, and fragment.
    #[must_use]
    pub fn rewritten_for_local_port(&self, local_port: u16) -> String {
        format!("{}://localhost:{}{}", self.scheme, local_port, self.rest)
    }
}

/// Parse a URL targeting a loopback/wildcard address on a remote host.
/// Returns `None` for non-HTTP(S) URLs, non-localhost hosts, or missing/invalid ports.
#[must_use]
pub fn parse_remote_localhost_url(url: &str) -> Option<LocalhostUrl> {
    let trimmed = url.trim();
    let (scheme, after_scheme) = trimmed.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }

    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let rest = &after_scheme[authority_end..];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }

    let (host, port_str) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (ipv6, after_bracket) = bracketed.split_once(']')?;
        let port_str = after_bracket.strip_prefix(':')?;
        (ipv6, port_str)
    } else {
        authority.rsplit_once(':')?
    };

    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "0.0.0.0"
        || host == "::1";
    if !is_loopback {
        return None;
    }

    let port = port_str.parse::<u16>().ok().filter(|&port| port != 0)?;
    Some(LocalhostUrl {
        scheme: scheme.to_ascii_lowercase(),
        host: host.to_owned(),
        port,
        rest: rest.to_owned(),
    })
}

/// Rewrite a remote localhost URL to point to `localhost:{local_port}`.
#[must_use]
pub fn rewrite_localhost_url(url: &str, local_port: u16) -> Option<String> {
    parse_remote_localhost_url(url).map(|parsed| parsed.rewritten_for_local_port(local_port))
}

/// Parse a user-entered port number (accepting `3000` or `:3000`).
#[must_use]
pub fn parse_port_input(input: &str) -> Option<u16> {
    let trimmed = input.trim().trim_start_matches(':');
    trimmed.parse::<u16>().ok().filter(|&port| port != 0)
}

/// Active local-to-remote TCP port forward exposed to the GUI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ForwardedPort {
    pub forward_id: u64,
    pub host_label: String,
    pub remote_host: String,
    pub remote_port: u16,
    pub local_port: u16,
}

/// Events sent from local accepted TCP sockets to the backend `Client` loop.
#[derive(Debug)]
pub enum TunnelIoEvent {
    Opened {
        tunnel_id: u64,
        target_host: String,
        target_port: u16,
        to_local: mpsc::UnboundedSender<Vec<u8>>,
    },
    Data {
        tunnel_id: u64,
        bytes: Vec<u8>,
    },
    Closed {
        tunnel_id: u64,
    },
}

struct ActiveForward {
    info: ForwardedPort,
    shutdown: Option<oneshot::Sender<()>>,
}

/// Manages local TCP forward listeners and active tunnel streams on the backend
/// tokio runtime.
#[derive(Default)]
pub struct PortForwardManager {
    forwards: HashMap<u16, ActiveForward>,
    tunnels: HashMap<u64, mpsc::UnboundedSender<Vec<u8>>>,
}

impl PortForwardManager {
    /// Ensure a local listener is forwarding to `127.0.0.1:{remote_port}` on
    /// the active remote daemon, reusing an existing forward if present.
    pub async fn ensure_forward(
        &mut self,
        remote_port: u16,
        host_label: String,
        io_tx: mpsc::UnboundedSender<TunnelIoEvent>,
    ) -> Result<ForwardedPort> {
        if let Some(existing) = self.forwards.get(&remote_port) {
            return Ok(existing.info.clone());
        }

        let listener = match TcpListener::bind(("127.0.0.1", remote_port)).await {
            Ok(listener) => listener,
            Err(_) => TcpListener::bind(("127.0.0.1", 0))
                .await
                .with_context(|| format!("bind local forward port for :{remote_port}"))?,
        };
        let local_port = listener
            .local_addr()
            .context("read bound local forward address")?
            .port();
        let forward_id = NEXT_FORWARD_ID.fetch_add(1, Ordering::Relaxed);
        let info = ForwardedPort {
            forward_id,
            host_label,
            remote_host: "127.0.0.1".to_owned(),
            remote_port,
            local_port,
        };
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
        let target_host = info.remote_host.clone();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            break;
                        };
                        let _ = stream.set_nodelay(true);
                        let tunnel_id = NEXT_TUNNEL_ID.fetch_add(1, Ordering::Relaxed);
                        spawn_local_tunnel_pump(
                            tunnel_id,
                            target_host.clone(),
                            remote_port,
                            stream,
                            &io_tx,
                        );
                    }
                }
            }
        });

        self.forwards.insert(
            remote_port,
            ActiveForward {
                info: info.clone(),
                shutdown: Some(shutdown_tx),
            },
        );
        Ok(info)
    }

    pub fn register_tunnel(&mut self, tunnel_id: u64, to_local: mpsc::UnboundedSender<Vec<u8>>) {
        self.tunnels.insert(tunnel_id, to_local);
    }

    #[must_use]
    pub fn has_tunnel(&self, tunnel_id: u64) -> bool {
        self.tunnels.contains_key(&tunnel_id)
    }

    pub fn deliver_remote_data(&mut self, tunnel_id: u64, bytes: Vec<u8>) {
        if let Some(sender) = self.tunnels.get(&tunnel_id)
            && sender.send(bytes).is_err()
        {
            self.tunnels.remove(&tunnel_id);
        }
    }

    pub fn close_local_tunnel(&mut self, tunnel_id: u64) {
        self.tunnels.remove(&tunnel_id);
    }

    pub fn stop_forward(&mut self, remote_port: u16) -> Option<ForwardedPort> {
        let mut removed = self.forwards.remove(&remote_port)?;
        if let Some(shutdown) = removed.shutdown.take() {
            let _ = shutdown.send(());
        }
        Some(removed.info)
    }

    pub fn stop_all(&mut self) {
        for (_, mut forward) in self.forwards.drain() {
            if let Some(shutdown) = forward.shutdown.take() {
                let _ = shutdown.send(());
            }
        }
        self.tunnels.clear();
    }

    #[must_use]
    pub fn list(&self) -> Vec<ForwardedPort> {
        let mut list = self
            .forwards
            .values()
            .map(|forward| forward.info.clone())
            .collect::<Vec<_>>();
        list.sort_by_key(|forward| forward.remote_port);
        list
    }
}

fn spawn_local_tunnel_pump(
    tunnel_id: u64,
    target_host: String,
    target_port: u16,
    stream: tokio::net::TcpStream,
    io_tx: &mpsc::UnboundedSender<TunnelIoEvent>,
) {
    let (to_local_tx, mut to_local_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    if io_tx
        .send(TunnelIoEvent::Opened {
            tunnel_id,
            target_host,
            target_port,
            to_local: to_local_tx,
        })
        .is_err()
    {
        return;
    }

    let (mut reader, mut writer) = stream.into_split();
    let read_io_tx = io_tx.clone();
    tokio::spawn(async move {
        let mut buffer = vec![0_u8; TUNNEL_READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    if read_io_tx
                        .send(TunnelIoEvent::Data {
                            tunnel_id,
                            bytes: buffer[..count].to_vec(),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = read_io_tx.send(TunnelIoEvent::Closed { tunnel_id });
    });

    tokio::spawn(async move {
        while let Some(bytes) = to_local_rx.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_localhost_urls_are_parsed_and_rewritten() {
        let parsed =
            parse_remote_localhost_url("http://localhost:3000/api/items?page=2#top").expect("url");
        assert_eq!(parsed.scheme, "http");
        assert_eq!(parsed.host, "localhost");
        assert_eq!(parsed.port, 3000);
        assert_eq!(parsed.rest, "/api/items?page=2#top");
        assert_eq!(
            parsed.rewritten_for_local_port(49152),
            "http://localhost:49152/api/items?page=2#top"
        );

        assert_eq!(
            rewrite_localhost_url("http://127.0.0.1:5173", 5173).as_deref(),
            Some("http://localhost:5173")
        );
        assert_eq!(
            rewrite_localhost_url("http://0.0.0.0:8080/health", 18080).as_deref(),
            Some("http://localhost:18080/health")
        );
        assert_eq!(
            rewrite_localhost_url("https://[::1]:8443/app", 8443).as_deref(),
            Some("https://localhost:8443/app")
        );
        assert_eq!(
            rewrite_localhost_url("HTTP://LOCALHOST:3001/ok", 3001).as_deref(),
            Some("http://localhost:3001/ok")
        );
    }

    #[test]
    fn non_localhost_and_non_http_urls_are_not_rewritten() {
        assert_eq!(parse_remote_localhost_url("https://example.com:3000"), None);
        assert_eq!(parse_remote_localhost_url("http://localhost/no-port"), None);
        assert_eq!(parse_remote_localhost_url("http://localhost:0/zero"), None);
        assert_eq!(parse_remote_localhost_url("file:///tmp/index.html"), None);
        assert_eq!(parse_remote_localhost_url("ws://localhost:3000"), None);
        assert_eq!(
            parse_remote_localhost_url("http://user@localhost:3000"),
            None
        );
    }

    #[test]
    fn port_input_accepts_plain_or_colon_prefixed_ports() {
        assert_eq!(parse_port_input("3000"), Some(3000));
        assert_eq!(parse_port_input(":8080"), Some(8080));
        assert_eq!(parse_port_input("  5173  "), Some(5173));
        assert_eq!(parse_port_input("0"), None);
        assert_eq!(parse_port_input("abc"), None);
    }

    #[test]
    fn tunnel_registration_tracks_active_tunnels_until_closed() {
        let mut manager = PortForwardManager::default();
        assert!(!manager.has_tunnel(7));
        let (tx, _rx) = mpsc::unbounded_channel();
        manager.register_tunnel(7, tx);
        assert!(manager.has_tunnel(7));
        manager.close_local_tunnel(7);
        assert!(!manager.has_tunnel(7));
    }
}
