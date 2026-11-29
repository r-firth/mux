//! `muxctl ports` and `muxctl forward` (`-L` local and `-R` reverse TCP
//! tunneling over the Mux protocol).

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{Ipv6Addr, SocketAddr};

use anyhow::{Context, Result, bail};
use mux_client::{Client, ClientError};
use mux_protocol::{ErrorCode, ListeningPort, ServerEvent};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::target::format_host_port;

const DEFAULT_BIND_ADDR: &str = "127.0.0.1";
const TUNNEL_READ_CHUNK_BYTES: usize = 32 * 1024;
const MAX_PENDING_REVERSE_BYTES: usize = 1024 * 1024;

/// Parsed `-L` or `-R` port forwarding specification:
/// `[bind_addr:]bind_port:target_host:target_port`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForwardSpec {
    pub bind_addr: String,
    pub bind_port: u16,
    pub target_host: String,
    pub target_port: u16,
}

impl ForwardSpec {
    #[must_use]
    pub fn bind_socket_addr(&self) -> String {
        format_host_port(&self.bind_addr, self.bind_port)
    }

    #[must_use]
    pub fn target_socket_addr(&self) -> String {
        format_host_port(&self.target_host, self.target_port)
    }
}

/// Active local forward bound by `muxctl forward -L`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ActiveLocalForward {
    pub bind_addr: String,
    pub bound_port: u16,
    pub target_host: String,
    pub target_port: u16,
}

/// Active reverse forward registered via `muxctl forward -R`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ActiveReverseForward {
    pub forward_id: u64,
    pub bind_addr: String,
    pub bound_port: u16,
    pub local_host: String,
    pub local_port: u16,
}

/// Summary emitted once all `-L` and `-R` listeners are active.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ActiveForwardsSummary {
    pub local: Vec<ActiveLocalForward>,
    pub reverse: Vec<ActiveReverseForward>,
}

/// Parse an SSH-style `-L` or `-R` forward spec:
/// - `local_port:target_host:target_port` (defaults bind address to `127.0.0.1`)
/// - `bind_addr:local_port:target_host:target_port`
/// - `*:local_port:target_host:target_port` (`*` maps to `0.0.0.0`)
/// - Bracketed IPv6 literals supported in both `bind_addr` and `target_host`,
///   e.g. `[::1]:8080:[::1]:3000`.
pub fn parse_forward_spec(raw: &str) -> Result<ForwardSpec> {
    if raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        bail!("forward spec '{raw}' must not contain whitespace or control characters");
    }
    if raw.is_empty() {
        bail!("forward spec must not be empty");
    }

    let tokens = split_spec_tokens(raw)?;
    let (raw_bind, bind_port_str, raw_target, target_port_str) = match tokens.as_slice() {
        [bind_port, target_host, target_port] => (None, *bind_port, *target_host, *target_port),
        [bind_addr, bind_port, target_host, target_port] => {
            (Some(*bind_addr), *bind_port, *target_host, *target_port)
        }
        _ => {
            bail!("invalid forward spec '{raw}': expected [bind_addr:]port:target_host:target_port")
        }
    };

    let bind_addr = match raw_bind {
        None => DEFAULT_BIND_ADDR.to_owned(),
        Some("*") => "0.0.0.0".to_owned(),
        Some(value) => parse_host_field(value, "bind address")?,
    };
    let bind_port = parse_port_field(bind_port_str, "bind port", true)?;
    let target_host = parse_host_field(raw_target, "target host")?;
    let target_port = parse_port_field(target_port_str, "target port", false)?;

    Ok(ForwardSpec {
        bind_addr,
        bind_port,
        target_host,
        target_port,
    })
}

fn split_spec_tokens(raw: &str) -> Result<Vec<&str>> {
    let mut tokens = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0;
    let mut in_brackets = false;
    let mut index = 0;

    while index < bytes.len() {
        match bytes[index] {
            b'[' => {
                if in_brackets || index != start {
                    bail!("unexpected '[' in forward spec '{raw}'");
                }
                in_brackets = true;
            }
            b']' => {
                if !in_brackets {
                    bail!("unexpected ']' in forward spec '{raw}'");
                }
                in_brackets = false;
                // Only end-of-string or ':' may immediately follow ']'.
                if index + 1 < bytes.len() && bytes[index + 1] != b':' {
                    bail!("expected ':' after ']' in forward spec '{raw}'");
                }
            }
            b':' if !in_brackets => {
                tokens.push(&raw[start..index]);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }

    if in_brackets {
        bail!("unclosed '[' in forward spec '{raw}'");
    }
    tokens.push(&raw[start..]);
    Ok(tokens)
}

fn parse_host_field(raw: &str, label: &str) -> Result<String> {
    if raw.is_empty() {
        bail!("{label} must not be empty");
    }
    if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if inner.is_empty() {
            bail!("empty bracketed IPv6 {label}");
        }
        inner
            .parse::<Ipv6Addr>()
            .with_context(|| format!("invalid bracketed IPv6 {label} '{raw}'"))?;
        return Ok(inner.to_owned());
    }
    if raw.contains(['[', ']', ':']) {
        bail!("invalid {label} '{raw}' (bracket IPv6 addresses as [::1])");
    }
    Ok(raw.to_owned())
}

fn parse_port_field(raw: &str, label: &str, allow_zero: bool) -> Result<u16> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid {label} '{raw}'");
    }
    let port: u16 = raw
        .parse()
        .with_context(|| format!("{label} '{raw}' is out of range (0..=65535)"))?;
    if !allow_zero && port == 0 {
        bail!("{label} must be between 1 and 65535");
    }
    Ok(port)
}

/// Run `muxctl ports`: list daemon-detected listening TCP ports.
pub async fn run_ports(client: &mut Client, json: bool) -> Result<()> {
    let ports = client.list_listening_ports().await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&ports)?);
    } else if ports.is_empty() {
        println!("No listening TCP ports detected.");
    } else {
        print_ports_table(&ports);
    }
    Ok(())
}

fn print_ports_table(ports: &[ListeningPort]) {
    println!(
        "{:<8} {:<18} {:<8} {:<18} PANE",
        "PORT", "BIND", "PID", "PROCESS"
    );
    for port in ports {
        let pid = port.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
        let process = port.process_name.as_deref().unwrap_or("-");
        let pane = port.pane_id.map_or_else(
            || "-".to_owned(),
            |id| {
                let text = id.to_string();
                text[..text.len().min(8)].to_owned()
            },
        );
        println!(
            "{:<8} {:<18} {:<8} {:<18} {}",
            port.port, port.bind_addr, pid, process, pane
        );
    }
}

/// Run `muxctl forward` from raw CLI `-L` and `-R` spec strings until Ctrl+C.
pub async fn run_forward(
    client: &mut Client,
    local_raw: &[String],
    reverse_raw: &[String],
    json: bool,
) -> Result<()> {
    let local_specs: Vec<ForwardSpec> = local_raw
        .iter()
        .map(|spec| parse_forward_spec(spec))
        .collect::<Result<_>>()?;
    let reverse_specs: Vec<ForwardSpec> = reverse_raw
        .iter()
        .map(|spec| parse_forward_spec(spec))
        .collect::<Result<_>>()?;

    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    run_forward_with_shutdown(client, &local_specs, &reverse_specs, json, None, shutdown).await?;
    Ok(())
}

struct ActiveTunnel {
    write_tx: mpsc::UnboundedSender<Vec<u8>>,
    reader_task: JoinHandle<()>,
    writer_task: JoinHandle<()>,
}

enum TunnelOutbound {
    Data { tunnel_id: u64, bytes: Vec<u8> },
    Eof { tunnel_id: u64 },
}

struct PendingReverse {
    buffered: Vec<Vec<u8>>,
    buffered_bytes: usize,
    closed_remotely: bool,
}

struct ForwardMux {
    outbound_tx: mpsc::Sender<TunnelOutbound>,
    rev_conn_tx: mpsc::Sender<(u64, io::Result<TcpStream>)>,
    reverse_targets: HashMap<u64, ForwardSpec>,
    tunnels: HashMap<u64, ActiveTunnel>,
    pending_reverse: HashMap<u64, PendingReverse>,
    next_tunnel_id: u64,
}

impl ForwardMux {
    fn new(
        outbound_tx: mpsc::Sender<TunnelOutbound>,
        rev_conn_tx: mpsc::Sender<(u64, io::Result<TcpStream>)>,
        reverse_targets: HashMap<u64, ForwardSpec>,
    ) -> Self {
        Self {
            outbound_tx,
            rev_conn_tx,
            reverse_targets,
            tunnels: HashMap::new(),
            pending_reverse: HashMap::new(),
            next_tunnel_id: 1,
        }
    }

    fn allocate_tunnel_id(&mut self) -> u64 {
        while self.tunnels.contains_key(&self.next_tunnel_id)
            || self.pending_reverse.contains_key(&self.next_tunnel_id)
        {
            self.next_tunnel_id = self.next_tunnel_id.wrapping_add(1).max(1);
        }
        let id = self.next_tunnel_id;
        self.next_tunnel_id = self.next_tunnel_id.wrapping_add(1).max(1);
        id
    }

    async fn handle_local_accept(
        &mut self,
        client: &mut Client,
        spec: &ForwardSpec,
        stream: TcpStream,
    ) {
        let tunnel_id = self.allocate_tunnel_id();
        match client
            .open_tunnel(tunnel_id, spec.target_host.clone(), spec.target_port)
            .await
        {
            Ok(()) => {
                let active = spawn_tunnel_io(tunnel_id, stream, self.outbound_tx.clone());
                self.tunnels.insert(tunnel_id, active);
            }
            Err(error) => {
                eprintln!(
                    "failed to open tunnel to {}:{}: {error}",
                    spec.target_host, spec.target_port
                );
            }
        }
    }

    async fn handle_reverse_connect(
        &mut self,
        client: &mut Client,
        tunnel_id: u64,
        connect_res: io::Result<TcpStream>,
    ) {
        let Some(pending) = self.pending_reverse.remove(&tunnel_id) else {
            return;
        };
        match connect_res {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                let active = spawn_tunnel_io(tunnel_id, stream, self.outbound_tx.clone());
                for chunk in pending.buffered {
                    let _ = active.write_tx.send(chunk);
                }
                if pending.closed_remotely {
                    drop(active.write_tx);
                    active.reader_task.abort();
                } else {
                    self.tunnels.insert(tunnel_id, active);
                }
            }
            Err(error) => {
                eprintln!("reverse forward local connect failed for tunnel {tunnel_id}: {error}");
                if !pending.closed_remotely {
                    let _ = client.close_tunnel(tunnel_id).await;
                }
            }
        }
    }

    async fn handle_outbound(
        &mut self,
        client: &mut Client,
        outbound: TunnelOutbound,
    ) -> Result<()> {
        match outbound {
            TunnelOutbound::Data { tunnel_id, bytes } => {
                if self.tunnels.contains_key(&tunnel_id) {
                    client.send_tunnel_data(tunnel_id, bytes).await?;
                }
            }
            TunnelOutbound::Eof { tunnel_id } => {
                if let Some(active) = self.tunnels.remove(&tunnel_id) {
                    drop(active.write_tx);
                    active.reader_task.abort();
                    let _ = client.close_tunnel(tunnel_id).await;
                }
            }
        }
        Ok(())
    }

    async fn handle_server_event(&mut self, client: &mut Client, event: ServerEvent) {
        match event {
            ServerEvent::TunnelOpened {
                tunnel_id,
                forward_id,
                ..
            } => {
                let Some(spec) = self.reverse_targets.get(&forward_id) else {
                    let _ = client.close_tunnel(tunnel_id).await;
                    return;
                };
                let target = spec.target_socket_addr();
                self.pending_reverse.insert(
                    tunnel_id,
                    PendingReverse {
                        buffered: Vec::new(),
                        buffered_bytes: 0,
                        closed_remotely: false,
                    },
                );
                let tx = self.rev_conn_tx.clone();
                tokio::spawn(async move {
                    let res = TcpStream::connect(&target).await;
                    let _ = tx.send((tunnel_id, res)).await;
                });
            }
            ServerEvent::TunnelData { tunnel_id, bytes } => {
                if let Some(active) = self.tunnels.get(&tunnel_id) {
                    let _ = active.write_tx.send(bytes);
                } else if let Some(pending) = self.pending_reverse.get_mut(&tunnel_id)
                    && pending.buffered_bytes.saturating_add(bytes.len())
                        <= MAX_PENDING_REVERSE_BYTES
                {
                    pending.buffered_bytes += bytes.len();
                    pending.buffered.push(bytes);
                }
            }
            ServerEvent::TunnelClosed { tunnel_id, .. } => {
                if let Some(active) = self.tunnels.remove(&tunnel_id) {
                    drop(active.write_tx);
                    active.reader_task.abort();
                } else if let Some(pending) = self.pending_reverse.get_mut(&tunnel_id) {
                    pending.closed_remotely = true;
                }
            }
            _ => {}
        }
    }

    async fn teardown(&mut self, client: &mut Client) {
        for (tunnel_id, active) in self.tunnels.drain() {
            active.reader_task.abort();
            drop(active.write_tx);
            active.writer_task.abort();
            let _ = client.close_tunnel(tunnel_id).await;
        }
        for &forward_id in self.reverse_targets.keys() {
            let _ = client.stop_reverse_forward(forward_id).await;
        }
    }
}

async fn bind_local_listeners(
    local_specs: &[ForwardSpec],
    accept_tx: &mpsc::Sender<(usize, TcpStream, SocketAddr)>,
    summary: &mut ActiveForwardsSummary,
) -> Result<Vec<JoinHandle<()>>> {
    let mut tasks = Vec::with_capacity(local_specs.len());
    for (index, spec) in local_specs.iter().enumerate() {
        let bind_addr = spec.bind_socket_addr();
        let listener = TcpListener::bind(&bind_addr)
            .await
            .with_context(|| format!("bind local forward listener on {bind_addr}"))?;
        let bound_port = listener.local_addr()?.port();
        summary.local.push(ActiveLocalForward {
            bind_addr: spec.bind_addr.clone(),
            bound_port,
            target_host: spec.target_host.clone(),
            target_port: spec.target_port,
        });

        let tx = accept_tx.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nodelay(true);
                        if tx.send((index, stream, peer)).await.is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        eprintln!("forward listener accept error: {error}");
                        break;
                    }
                }
            }
        }));
    }
    Ok(tasks)
}

async fn start_reverse_forwards(
    client: &mut Client,
    reverse_specs: &[ForwardSpec],
    summary: &mut ActiveForwardsSummary,
) -> Result<HashMap<u64, ForwardSpec>> {
    let mut reverse_targets = HashMap::with_capacity(reverse_specs.len());
    for (idx, spec) in reverse_specs.iter().enumerate() {
        let forward_id = u64::try_from(idx + 1).unwrap_or(u64::MAX);
        let bound_port = client
            .start_reverse_forward(forward_id, spec.bind_addr.clone(), spec.bind_port)
            .await
            .with_context(|| format!("start reverse forward on {}", spec.bind_socket_addr()))?;
        reverse_targets.insert(forward_id, spec.clone());
        summary.reverse.push(ActiveReverseForward {
            forward_id,
            bind_addr: spec.bind_addr.clone(),
            bound_port,
            local_host: spec.target_host.clone(),
            local_port: spec.target_port,
        });
    }
    Ok(reverse_targets)
}

fn print_forward_summary(summary: &ActiveForwardsSummary, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(summary)?);
        return Ok(());
    }
    for fwd in &summary.local {
        println!(
            "forwarding local {}:{} -> {}:{}",
            fwd.bind_addr, fwd.bound_port, fwd.target_host, fwd.target_port
        );
    }
    for fwd in &summary.reverse {
        println!(
            "forwarding remote {}:{} -> {}:{}",
            fwd.bind_addr, fwd.bound_port, fwd.local_host, fwd.local_port
        );
    }
    Ok(())
}

/// Core testable forward loop multiplexing multiple `-L` and `-R` specs over
/// a single [`Client`] until `shutdown` resolves.
pub async fn run_forward_with_shutdown<F>(
    client: &mut Client,
    local_specs: &[ForwardSpec],
    reverse_specs: &[ForwardSpec],
    json: bool,
    ready_tx: Option<oneshot::Sender<ActiveForwardsSummary>>,
    shutdown: F,
) -> Result<ActiveForwardsSummary>
where
    F: Future<Output = ()>,
{
    if local_specs.is_empty() && reverse_specs.is_empty() {
        bail!("specify at least one -L or -R forward specification");
    }

    let (accept_tx, mut accept_rx) = mpsc::channel::<(usize, TcpStream, SocketAddr)>(64);
    let mut summary = ActiveForwardsSummary::default();
    let accept_tasks = bind_local_listeners(local_specs, &accept_tx, &mut summary).await?;
    let reverse_targets = start_reverse_forwards(client, reverse_specs, &mut summary).await?;
    print_forward_summary(&summary, json)?;

    if let Some(tx) = ready_tx {
        let _ = tx.send(summary.clone());
    }

    let (outbound_tx, mut outbound_rx) = mpsc::channel::<TunnelOutbound>(128);
    let (rev_conn_tx, mut rev_conn_rx) = mpsc::channel::<(u64, io::Result<TcpStream>)>(64);
    let mut mux = ForwardMux::new(outbound_tx, rev_conn_tx, reverse_targets);

    tokio::pin!(shutdown);

    let loop_result: Result<()> = loop {
        tokio::select! {
            () = &mut shutdown => break Ok(()),
            Some((spec_index, stream, _peer)) = accept_rx.recv() => {
                mux.handle_local_accept(client, &local_specs[spec_index], stream).await;
            }
            Some((tunnel_id, connect_res)) = rev_conn_rx.recv() => {
                mux.handle_reverse_connect(client, tunnel_id, connect_res).await;
            }
            Some(outbound) = outbound_rx.recv() => {
                if let Err(error) = mux.handle_outbound(client, outbound).await {
                    break Err(error);
                }
            }
            event = client.next_event() => match event {
                Ok(event) => mux.handle_server_event(client, event).await,
                Err(ClientError::Remote(ref remote)) if remote.code == ErrorCode::NotFound => {
                    // Benign race: unacknowledged TunnelData arrived at the daemon
                    // right after the remote peer closed the tunnel.
                }
                Err(error) => break Err(error.into()),
            },
        }
    };

    for task in accept_tasks {
        task.abort();
    }
    mux.teardown(client).await;

    loop_result?;
    Ok(summary)
}

fn spawn_tunnel_io(
    tunnel_id: u64,
    stream: TcpStream,
    outbound_tx: mpsc::Sender<TunnelOutbound>,
) -> ActiveTunnel {
    let (mut tcp_read, mut tcp_write) = stream.into_split();
    let (write_tx, mut write_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    let writer_task = tokio::spawn(async move {
        while let Some(chunk) = write_rx.recv().await {
            if tcp_write.write_all(&chunk).await.is_err() {
                break;
            }
            if tcp_write.flush().await.is_err() {
                break;
            }
        }
        let _ = tcp_write.shutdown().await;
    });

    let reader_task = tokio::spawn(async move {
        let mut buf = vec![0_u8; TUNNEL_READ_CHUNK_BYTES];
        loop {
            match tcp_read.read(&mut buf).await {
                Ok(0) | Err(_) => {
                    let _ = outbound_tx.send(TunnelOutbound::Eof { tunnel_id }).await;
                    break;
                }
                Ok(count) => {
                    if outbound_tx
                        .send(TunnelOutbound::Data {
                            tunnel_id,
                            bytes: buf[..count].to_vec(),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });

    ActiveTunnel {
        write_tx,
        reader_task,
        writer_task,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_protocol::{
        ClientHello, ClientMessage, HostInfo, Request, Response, ServerHello, ServerMessage,
        read_frame, write_frame,
    };

    #[test]
    fn parses_valid_local_and_reverse_specs_including_ipv6() {
        assert_eq!(
            parse_forward_spec("8080:localhost:3000").expect("3-part"),
            ForwardSpec {
                bind_addr: "127.0.0.1".to_owned(),
                bind_port: 8080,
                target_host: "localhost".to_owned(),
                target_port: 3000,
            }
        );

        assert_eq!(
            parse_forward_spec("0.0.0.0:8080:127.0.0.1:80").expect("4-part"),
            ForwardSpec {
                bind_addr: "0.0.0.0".to_owned(),
                bind_port: 8080,
                target_host: "127.0.0.1".to_owned(),
                target_port: 80,
            }
        );

        assert_eq!(
            parse_forward_spec("*:9000:db.internal:5432").expect("wildcard"),
            ForwardSpec {
                bind_addr: "0.0.0.0".to_owned(),
                bind_port: 9000,
                target_host: "db.internal".to_owned(),
                target_port: 5432,
            }
        );

        let ipv6 = parse_forward_spec("[::1]:8080:[::1]:3000").expect("ipv6 both");
        assert_eq!(
            ipv6,
            ForwardSpec {
                bind_addr: "::1".to_owned(),
                bind_port: 8080,
                target_host: "::1".to_owned(),
                target_port: 3000,
            }
        );
        assert_eq!(ipv6.bind_socket_addr(), "[::1]:8080");
        assert_eq!(ipv6.target_socket_addr(), "[::1]:3000");

        let ipv6_target = parse_forward_spec("8080:[fe80::1]:443").expect("ipv6 target");
        assert_eq!(ipv6_target.bind_addr, "127.0.0.1");
        assert_eq!(ipv6_target.target_host, "fe80::1");
        assert_eq!(ipv6_target.target_port, 443);
    }

    #[test]
    fn rejects_invalid_forward_specs() {
        for bad in [
            "",
            "8080:localhost",
            "a:b:c:d:e",
            "notaport:localhost:80",
            "8080:localhost:0",
            "8080:localhost:70000",
            ":8080:localhost:80",
            "8080::80",
            "[::1:8080:localhost:80",
            "[not-ipv6]:8080:localhost:80",
            "[::1]foo:8080:localhost:80",
            "8080:localhost:80\n",
            "8080:local host:80",
        ] {
            assert!(
                parse_forward_spec(bad).is_err(),
                "expected error for spec '{bad}'"
            );
        }
    }

    #[tokio::test]
    async fn local_forward_pumps_bidirectional_tunnel_data() {
        let (client_stream, mut server_stream) = tokio::io::duplex(64 * 1024);

        // Mock daemon that accepts OpenTunnel, echoes reversed TunnelData, and handles CloseTunnel.
        let daemon = tokio::spawn(async move {
            let _: ClientMessage = read_frame(&mut server_stream).await.expect("hello");
            write_frame(
                &mut server_stream,
                &ServerMessage::Hello(ServerHello::new(1, HostInfo::default())),
            )
            .await
            .expect("write hello");

            loop {
                let Ok(msg) = read_frame::<ClientMessage, _>(&mut server_stream).await else {
                    break;
                };
                if let ClientMessage::Request {
                    request_id,
                    request,
                } = msg
                {
                    match request {
                        Request::OpenTunnel {
                            tunnel_id,
                            target_host,
                            target_port,
                        } => {
                            assert_eq!(target_host, "service.local");
                            assert_eq!(target_port, 9090);
                            write_frame(
                                &mut server_stream,
                                &ServerMessage::Response {
                                    request_id,
                                    response: Ok(Response::Ack),
                                },
                            )
                            .await
                            .expect("ack open");
                            let _ = tunnel_id;
                        }
                        Request::TunnelData { tunnel_id, bytes } => {
                            let mut reply = b"echo:".to_vec();
                            reply.extend_from_slice(&bytes);
                            write_frame(
                                &mut server_stream,
                                &ServerMessage::Event(ServerEvent::TunnelData {
                                    tunnel_id,
                                    bytes: reply,
                                }),
                            )
                            .await
                            .expect("send tunnel data");
                        }
                        Request::CloseTunnel { .. } => {
                            write_frame(
                                &mut server_stream,
                                &ServerMessage::Response {
                                    request_id,
                                    response: Ok(Response::Ack),
                                },
                            )
                            .await
                            .expect("ack close");
                        }
                        other => panic!("unexpected request: {other:?}"),
                    }
                }
            }
        });

        let mut client = Client::connect_stream_with_hello(client_stream, ClientHello::new("fwd"))
            .await
            .expect("connect");

        let spec = parse_forward_spec("127.0.0.1:0:service.local:9090").expect("spec");
        let (ready_tx, ready_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let fwd_task = tokio::spawn(async move {
            run_forward_with_shutdown(
                &mut client,
                &[spec],
                &[],
                false,
                Some(ready_tx),
                async move {
                    let _ = stop_rx.await;
                },
            )
            .await
            .expect("forward clean exit")
        });

        let summary = ready_rx.await.expect("ready");
        let bound_port = summary.local[0].bound_port;
        assert_ne!(bound_port, 0);

        let mut tcp = TcpStream::connect(("127.0.0.1", bound_port))
            .await
            .expect("connect forwarded port");
        tcp.write_all(b"ping-mux").await.expect("write");
        let mut response = [0_u8; 13];
        tcp.read_exact(&mut response).await.expect("read");
        assert_eq!(&response, b"echo:ping-mux");
        drop(tcp);

        let _ = stop_tx.send(());
        fwd_task.await.expect("join fwd");
        daemon.await.expect("join daemon");
    }

    async fn serve_mock_reverse_daemon(
        mut server_stream: tokio::io::DuplexStream,
        expected_reply: &'static [u8],
    ) {
        let _: ClientMessage = read_frame(&mut server_stream).await.expect("hello");
        write_frame(
            &mut server_stream,
            &ServerMessage::Hello(ServerHello::new(1, HostInfo::default())),
        )
        .await
        .expect("write hello");

        let req: ClientMessage = read_frame(&mut server_stream).await.expect("start rev");
        let ClientMessage::Request {
            request_id,
            request: Request::StartReverseForward { forward_id, .. },
        } = req
        else {
            panic!("expected StartReverseForward");
        };
        write_frame(
            &mut server_stream,
            &ServerMessage::Response {
                request_id,
                response: Ok(Response::ReverseForwardStarted { bound_port: 18080 }),
            },
        )
        .await
        .expect("ack rev");

        // Send TunnelOpened followed immediately by TunnelData to test early-data buffering.
        write_frame(
            &mut server_stream,
            &ServerMessage::Event(ServerEvent::TunnelOpened {
                tunnel_id: 42,
                forward_id,
                peer: "10.0.0.2:55555".to_owned(),
            }),
        )
        .await
        .expect("opened");
        write_frame(
            &mut server_stream,
            &ServerMessage::Event(ServerEvent::TunnelData {
                tunnel_id: 42,
                bytes: b"hello-rev".to_vec(),
            }),
        )
        .await
        .expect("data");

        let mut received = Vec::new();
        while received.len() < expected_reply.len() {
            let msg: ClientMessage = read_frame(&mut server_stream).await.expect("read data");
            if let ClientMessage::Request {
                request: Request::TunnelData { tunnel_id, bytes },
                ..
            } = msg
            {
                assert_eq!(tunnel_id, 42);
                received.extend_from_slice(&bytes);
            }
        }
        assert_eq!(received, expected_reply);

        write_frame(
            &mut server_stream,
            &ServerMessage::Event(ServerEvent::TunnelClosed {
                tunnel_id: 42,
                reason: None,
            }),
        )
        .await
        .expect("closed");

        while let Ok(msg) = read_frame::<ClientMessage, _>(&mut server_stream).await {
            if let ClientMessage::Request {
                request_id,
                request: Request::StopReverseForward { .. } | Request::CloseTunnel { .. },
            } = msg
            {
                write_frame(
                    &mut server_stream,
                    &ServerMessage::Response {
                        request_id,
                        response: Ok(Response::Ack),
                    },
                )
                .await
                .expect("ack stop");
            }
        }
    }

    #[tokio::test]
    async fn reverse_forward_dials_local_service_and_pumps_data() {
        let local_service = TcpListener::bind("127.0.0.1:0").await.expect("bind local");
        let local_port = local_service.local_addr().expect("addr").port();
        let echo_task = tokio::spawn(async move {
            let (mut sock, _) = local_service.accept().await.expect("accept");
            let mut buf = [0_u8; 64];
            let n = sock.read(&mut buf).await.expect("read");
            let mut out = b"local:".to_vec();
            out.extend_from_slice(&buf[..n]);
            sock.write_all(&out).await.expect("write");
        });

        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let daemon = tokio::spawn(serve_mock_reverse_daemon(server_stream, b"local:hello-rev"));

        let mut client = Client::connect_stream_with_hello(client_stream, ClientHello::new("rev"))
            .await
            .expect("connect");

        let spec =
            parse_forward_spec(&format!("127.0.0.1:0:127.0.0.1:{local_port}")).expect("spec");
        let (ready_tx, ready_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let fwd_task = tokio::spawn(async move {
            run_forward_with_shutdown(
                &mut client,
                &[],
                &[spec],
                false,
                Some(ready_tx),
                async move {
                    let _ = stop_rx.await;
                },
            )
            .await
            .expect("reverse forward exit")
        });

        let summary = ready_rx.await.expect("ready");
        assert_eq!(summary.reverse[0].bound_port, 18080);

        echo_task.await.expect("local echo served");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = stop_tx.send(());
        fwd_task.await.expect("join fwd");
        daemon.await.expect("join daemon");
    }

    #[tokio::test]
    async fn stale_tunnel_not_found_does_not_terminate_active_forwards() {
        use mux_protocol::{RemoteError, UNACKNOWLEDGED_REQUEST_ID};

        let (client_stream, mut server_stream) = tokio::io::duplex(64 * 1024);
        let daemon = tokio::spawn(async move {
            let _: ClientMessage = read_frame(&mut server_stream).await.expect("hello");
            write_frame(
                &mut server_stream,
                &ServerMessage::Hello(ServerHello::new(1, HostInfo::default())),
            )
            .await
            .expect("write hello");

            // Emit an unacknowledged NotFound error simulating stale TunnelData
            // arriving right after a remote tunnel closed, then serve a normal tunnel.
            write_frame(
                &mut server_stream,
                &ServerMessage::Response {
                    request_id: UNACKNOWLEDGED_REQUEST_ID,
                    response: Err(RemoteError::new(ErrorCode::NotFound, "tunnel closed")),
                },
            )
            .await
            .expect("write stale not found");

            while let Ok(msg) = read_frame::<ClientMessage, _>(&mut server_stream).await {
                if let ClientMessage::Request {
                    request_id,
                    request,
                } = msg
                {
                    match request {
                        Request::OpenTunnel { .. } | Request::CloseTunnel { .. } => {
                            write_frame(
                                &mut server_stream,
                                &ServerMessage::Response {
                                    request_id,
                                    response: Ok(Response::Ack),
                                },
                            )
                            .await
                            .expect("ack");
                        }
                        Request::TunnelData { tunnel_id, bytes } => {
                            write_frame(
                                &mut server_stream,
                                &ServerMessage::Event(ServerEvent::TunnelData { tunnel_id, bytes }),
                            )
                            .await
                            .expect("echo");
                        }
                        other => panic!("unexpected request: {other:?}"),
                    }
                }
            }
        });

        let mut client = Client::connect_stream_with_hello(client_stream, ClientHello::new("race"))
            .await
            .expect("connect");

        let spec = parse_forward_spec("127.0.0.1:0:service.local:8080").expect("spec");
        let (ready_tx, ready_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let fwd_task = tokio::spawn(async move {
            run_forward_with_shutdown(
                &mut client,
                &[spec],
                &[],
                false,
                Some(ready_tx),
                async move {
                    let _ = stop_rx.await;
                },
            )
            .await
            .expect("forward must survive benign NotFound")
        });

        let summary = ready_rx.await.expect("ready");
        let bound_port = summary.local[0].bound_port;

        // Give the forward loop a moment to process the stale NotFound frame first.
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        let mut tcp = TcpStream::connect(("127.0.0.1", bound_port))
            .await
            .expect("listener still alive after stale NotFound");
        tcp.write_all(b"still-alive").await.expect("write");
        let mut reply = [0_u8; 11];
        tcp.read_exact(&mut reply).await.expect("read");
        assert_eq!(&reply, b"still-alive");
        drop(tcp);

        let _ = stop_tx.send(());
        fwd_task.await.expect("join fwd");
        daemon.await.expect("join daemon");
    }
}
