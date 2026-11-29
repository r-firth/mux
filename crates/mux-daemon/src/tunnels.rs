//! Per-connection forward and reverse TCP port tunneling (`OpenTunnel`,
//! `TunnelData`, `CloseTunnel`, `StartReverseForward`, `StopReverseForward`).
//!
//! Every connection owns a [`TunnelManager`]; dropping it immediately aborts
//! all reverse listeners and active tunnel tasks so disconnecting clients
//! never leak sockets or background tasks.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mux_protocol::{ErrorCode, RemoteError, ServerEvent};
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::debug;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_CHUNK_SIZE: usize = 32 * 1024;
const WRITER_QUEUE_CAPACITY: usize = 256;
const MAX_ACTIVE_TUNNELS: usize = 256;
const MAX_REVERSE_FORWARDS: usize = 64;
/// Server-allocated reverse tunnel IDs start with the high bit set so they
/// never collide with client-chosen forward tunnel IDs (1, 2, 3, ...).
const REVERSE_TUNNEL_ID_START: u64 = (1_u64 << 63) + 1;

struct TunnelHandle {
    writer_tx: mpsc::Sender<Vec<u8>>,
    reader_task: Option<JoinHandle<()>>,
    writer_task: JoinHandle<()>,
}

impl TunnelHandle {
    /// Gracefully close the tunnel: stop reading, and drop `writer_tx` without
    /// aborting `writer_task` so any already-queued bytes are flushed and the
    /// TCP write half shuts down cleanly (avoiding truncating `Connection: close`
    /// responses).
    fn close_gracefully(self) {
        if let Some(reader) = self.reader_task {
            reader.abort();
        }
        drop(self.writer_tx);
    }

    fn abort(self) {
        if let Some(reader) = self.reader_task {
            reader.abort();
        }
        self.writer_task.abort();
    }
}

/// Manages all forward tunnels and reverse forward listeners belonging to a
/// single client IPC connection.
pub struct TunnelManager {
    active: Arc<Mutex<HashMap<u64, TunnelHandle>>>,
    reverse_forwards: HashMap<u64, JoinHandle<()>>,
    events_tx: mpsc::Sender<ServerEvent>,
    next_reverse_tunnel_id: Arc<AtomicU64>,
}

impl TunnelManager {
    #[must_use]
    pub fn new(events_tx: mpsc::Sender<ServerEvent>) -> Self {
        Self {
            active: Arc::new(Mutex::new(HashMap::new())),
            reverse_forwards: HashMap::new(),
            events_tx,
            next_reverse_tunnel_id: Arc::new(AtomicU64::new(REVERSE_TUNNEL_ID_START)),
        }
    }

    /// Connect to `target_host:target_port` and register the bidirectional
    /// tunnel under `tunnel_id`.
    pub async fn open_tunnel(
        &self,
        tunnel_id: u64,
        target_host: &str,
        target_port: u16,
    ) -> Result<(), RemoteError> {
        let host = target_host.trim();
        if host.is_empty() || target_port == 0 {
            return Err(RemoteError::new(
                ErrorCode::InvalidRequest,
                "tunnel target host must be non-empty and port must be > 0",
            ));
        }

        {
            let active = self.active.lock();
            if active.contains_key(&tunnel_id) {
                return Err(RemoteError::new(
                    ErrorCode::Conflict,
                    format!("tunnel {tunnel_id} is already open"),
                ));
            }
            if active.len() >= MAX_ACTIVE_TUNNELS {
                return Err(RemoteError::new(
                    ErrorCode::Conflict,
                    format!("too many open tunnels (limit: {MAX_ACTIVE_TUNNELS})"),
                ));
            }
        }

        let connect_result =
            tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, target_port))).await;
        let stream = match connect_result {
            Ok(Ok(stream)) => stream,
            Ok(Err(err)) => {
                return Err(RemoteError::new(
                    ErrorCode::Internal,
                    format!("failed connecting tunnel to {host}:{target_port}: {err}"),
                ));
            }
            Err(_) => {
                return Err(RemoteError::new(
                    ErrorCode::Internal,
                    format!("timed out connecting tunnel to {host}:{target_port}"),
                ));
            }
        };
        let _ = stream.set_nodelay(true);

        if !register_tunnel(
            &self.active,
            tunnel_id,
            stream,
            self.events_tx.clone(),
            None,
        )
        .await
        {
            return Err(RemoteError::new(
                ErrorCode::Conflict,
                format!("tunnel {tunnel_id} could not be registered"),
            ));
        }
        Ok(())
    }

    /// Write raw bytes into an open forward or reverse tunnel.
    pub async fn send_data(&self, tunnel_id: u64, bytes: Vec<u8>) -> Result<(), RemoteError> {
        let tx = {
            let active = self.active.lock();
            active.get(&tunnel_id).map(|entry| entry.writer_tx.clone())
        };
        let Some(tx) = tx else {
            return Err(RemoteError::new(
                ErrorCode::NotFound,
                format!("tunnel not found: {tunnel_id}"),
            ));
        };
        if tx.send(bytes).await.is_err() {
            return Err(RemoteError::new(
                ErrorCode::NotFound,
                format!("tunnel closed: {tunnel_id}"),
            ));
        }
        Ok(())
    }

    /// Close an open tunnel if present (idempotent if the remote peer already closed).
    pub fn close_tunnel(&self, tunnel_id: u64) {
        if let Some(handle) = self.active.lock().remove(&tunnel_id) {
            handle.close_gracefully();
        }
    }

    /// Bind a reverse TCP listener on `bind_addr:bind_port` and return the
    /// actual bound port.
    pub async fn start_reverse_forward(
        &mut self,
        forward_id: u64,
        bind_addr: &str,
        bind_port: u16,
    ) -> Result<u16, RemoteError> {
        let addr = bind_addr.trim();
        if addr.is_empty() {
            return Err(RemoteError::new(
                ErrorCode::InvalidRequest,
                "reverse forward bind_addr cannot be empty",
            ));
        }
        if self.reverse_forwards.contains_key(&forward_id) {
            return Err(RemoteError::new(
                ErrorCode::Conflict,
                format!("reverse forward {forward_id} is already active"),
            ));
        }
        if self.reverse_forwards.len() >= MAX_REVERSE_FORWARDS {
            return Err(RemoteError::new(
                ErrorCode::Conflict,
                format!("too many reverse forwards (limit: {MAX_REVERSE_FORWARDS})"),
            ));
        }

        let listener = TcpListener::bind((addr, bind_port)).await.map_err(|err| {
            RemoteError::new(
                ErrorCode::Internal,
                format!("failed binding reverse forward {addr}:{bind_port}: {err}"),
            )
        })?;
        let bound_port = listener
            .local_addr()
            .map_err(|err| {
                RemoteError::new(
                    ErrorCode::Internal,
                    format!("failed reading reverse forward local address: {err}"),
                )
            })?
            .port();

        let active = Arc::clone(&self.active);
        let events_tx = self.events_tx.clone();
        let next_id = Arc::clone(&self.next_reverse_tunnel_id);
        let task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, peer_addr)) => {
                        let _ = stream.set_nodelay(true);
                        let tunnel_id = next_id.fetch_add(1, Ordering::Relaxed);
                        let opened = ServerEvent::TunnelOpened {
                            tunnel_id,
                            forward_id,
                            peer: peer_addr.to_string(),
                        };
                        if !register_tunnel(
                            &active,
                            tunnel_id,
                            stream,
                            events_tx.clone(),
                            Some(opened),
                        )
                        .await
                        {
                            debug!(
                                forward_id,
                                tunnel_id, "dropping reverse tunnel: connection busy or closed"
                            );
                            if events_tx.is_closed() {
                                break;
                            }
                        }
                    }
                    Err(err) => {
                        debug!(forward_id, %err, "reverse forward listener stopped");
                        break;
                    }
                }
            }
        });

        self.reverse_forwards.insert(forward_id, task);
        Ok(bound_port)
    }

    /// Stop an active reverse TCP forward listener and unbind its socket.
    pub fn stop_reverse_forward(&mut self, forward_id: u64) -> Result<(), RemoteError> {
        let Some(task) = self.reverse_forwards.remove(&forward_id) else {
            return Err(RemoteError::new(
                ErrorCode::NotFound,
                format!("reverse forward not found: {forward_id}"),
            ));
        };
        task.abort();
        Ok(())
    }

    /// Immediately tear down all reverse listeners and open tunnels.
    pub fn shutdown_all(&mut self) {
        for (_, task) in self.reverse_forwards.drain() {
            task.abort();
        }
        let handles: Vec<TunnelHandle> = self.active.lock().drain().map(|(_, h)| h).collect();
        for handle in handles {
            handle.abort();
        }
    }
}

impl Drop for TunnelManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

async fn register_tunnel(
    active: &Arc<Mutex<HashMap<u64, TunnelHandle>>>,
    tunnel_id: u64,
    stream: TcpStream,
    events_tx: mpsc::Sender<ServerEvent>,
    opened_event: Option<ServerEvent>,
) -> bool {
    let (mut read_half, mut write_half) = stream.into_split();
    let (writer_tx, mut writer_rx) = mpsc::channel::<Vec<u8>>(WRITER_QUEUE_CAPACITY);

    let active_for_writer = Arc::clone(active);
    let writer_task = tokio::spawn(async move {
        while let Some(chunk) = writer_rx.recv().await {
            if write_half.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = write_half.shutdown().await;
        // Let the reader observe EOF/error and emit TunnelClosed; only clean up
        // the map if the reader already finished.
        let _ = active_for_writer;
    });

    {
        let mut guard = active.lock();
        if guard.len() >= MAX_ACTIVE_TUNNELS || guard.contains_key(&tunnel_id) {
            writer_task.abort();
            return false;
        }
        guard.insert(
            tunnel_id,
            TunnelHandle {
                writer_tx,
                reader_task: None,
                writer_task,
            },
        );
    }

    // For reverse tunnels, guarantee `TunnelOpened` is enqueued BEFORE any
    // `TunnelData` or `TunnelClosed` can possibly be produced by the reader.
    if let Some(opened) = opened_event
        && events_tx.send(opened).await.is_err()
    {
        if let Some(handle) = active.lock().remove(&tunnel_id) {
            handle.abort();
        }
        return false;
    }

    let active_for_reader = Arc::clone(active);
    let reader_task = tokio::spawn(async move {
        let mut buf = vec![0_u8; READ_CHUNK_SIZE];
        let reason = loop {
            match read_half.read(&mut buf).await {
                Ok(0) => break None,
                Ok(n) => {
                    if events_tx
                        .send(ServerEvent::TunnelData {
                            tunnel_id,
                            bytes: buf[..n].to_vec(),
                        })
                        .await
                        .is_err()
                    {
                        break Some("client disconnected".to_owned());
                    }
                }
                Err(err) => break Some(err.to_string()),
            }
        };
        if let Some(handle) = active_for_reader.lock().remove(&tunnel_id) {
            // Drop `writer_tx` without aborting `writer_task` so any queued
            // outbound bytes flush and call `write_half.shutdown()` cleanly.
            drop(handle.writer_tx);
        }
        let _ = events_tx
            .send(ServerEvent::TunnelClosed { tunnel_id, reason })
            .await;
    });

    if let Some(entry) = active.lock().get_mut(&tunnel_id) {
        entry.reader_task = Some(reader_task);
    } else {
        reader_task.abort();
        return false;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn spawn_echo_server() -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
        let port = listener.local_addr().expect("addr").port();
        let task = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0_u8; 4096];
                    loop {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if sock.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });
        (port, task)
    }

    #[tokio::test]
    async fn forward_tunnel_echoes_and_cleans_up() {
        let (echo_port, echo_task) = spawn_echo_server().await;
        let (tx, mut rx) = mpsc::channel(64);
        let manager = TunnelManager::new(tx);

        manager
            .open_tunnel(42, "127.0.0.1", echo_port)
            .await
            .expect("open tunnel");
        manager
            .send_data(42, b"ping-forward".to_vec())
            .await
            .expect("send data");

        let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timeout")
            .expect("event");
        assert_eq!(
            event,
            ServerEvent::TunnelData {
                tunnel_id: 42,
                bytes: b"ping-forward".to_vec(),
            }
        );

        manager.close_tunnel(42);
        assert!(
            manager
                .send_data(42, b"after-close".to_vec())
                .await
                .is_err()
        );
        echo_task.abort();
    }

    #[tokio::test]
    async fn reverse_forward_accepts_streams_and_unbinds_on_drop() {
        let (tx, mut rx) = mpsc::channel(64);
        let bound_port = {
            let mut manager = TunnelManager::new(tx);
            let port = manager
                .start_reverse_forward(7, "127.0.0.1", 0)
                .await
                .expect("start reverse");
            assert!(port > 0);

            let mut client = TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect reverse");
            client.write_all(b"from-peer").await.expect("write peer");

            let opened = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("opened timeout")
                .expect("opened event");
            let ServerEvent::TunnelOpened {
                tunnel_id,
                forward_id,
                ..
            } = opened
            else {
                panic!("expected TunnelOpened, got {opened:?}");
            };
            assert_eq!(forward_id, 7);

            let data = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("data timeout")
                .expect("data event");
            assert_eq!(
                data,
                ServerEvent::TunnelData {
                    tunnel_id,
                    bytes: b"from-peer".to_vec(),
                }
            );

            manager
                .send_data(tunnel_id, b"reply-to-peer".to_vec())
                .await
                .expect("reply");
            let mut reply = [0_u8; 13];
            client.read_exact(&mut reply).await.expect("read reply");
            assert_eq!(&reply, b"reply-to-peer");

            port
        };

        // Dropping TunnelManager must immediately unbind the reverse listener.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(TcpStream::connect(("127.0.0.1", bound_port)).await.is_err());
    }

    #[tokio::test]
    async fn close_tunnel_flushes_queued_bytes_before_shutdown() {
        let (tx, mut rx) = mpsc::channel(64);
        let mut manager = TunnelManager::new(tx);
        let port = manager
            .start_reverse_forward(9, "127.0.0.1", 0)
            .await
            .expect("start reverse");

        let mut peer = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect peer");
        let opened = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("opened timeout")
            .expect("opened event");
        let ServerEvent::TunnelOpened { tunnel_id, .. } = opened else {
            panic!("expected TunnelOpened, got {opened:?}");
        };

        let payload = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nMUX_REVERSE_OK".to_vec();
        manager
            .send_data(tunnel_id, payload.clone())
            .await
            .expect("queue payload");
        // Immediately close the tunnel right after queuing the response.
        manager.close_tunnel(tunnel_id);

        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), peer.read_to_end(&mut received))
            .await
            .expect("read timeout")
            .expect("read to EOF");
        assert_eq!(received, payload);
    }
}
