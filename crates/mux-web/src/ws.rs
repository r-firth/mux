//! Pure safe Rust RFC 6455 WebSocket handshake and frame codec.

use std::io;

use serde::Serialize;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::crypto::{base64_decode, base64_encode, sha1};
use crate::http::{HttpMethod, HttpRequest};

/// RFC 6455 §1.3 globally unique identifier concatenated with `Sec-WebSocket-Key`.
pub const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// Default maximum reassembled WebSocket message size (2 MiB).
pub const DEFAULT_MAX_MESSAGE_SIZE: usize = 2 * 1024 * 1024;
/// RFC 6455 §5.5 maximum payload size for control frames (Ping, Pong, Close).
pub const MAX_CONTROL_PAYLOAD: usize = 125;

/// Errors raised during WebSocket handshake or frame processing.
#[derive(Debug, Error)]
pub enum WsError {
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid WebSocket upgrade request: {0}")]
    InvalidUpgrade(&'static str),
    #[error("protocol error: {0}")]
    Protocol(&'static str),
    #[error("client frame was not masked")]
    UnmaskedClientFrame,
    #[error("server frame was unexpectedly masked")]
    MaskedServerFrame,
    #[error("WebSocket message exceeds maximum size ({0} bytes)")]
    MessageTooLarge(usize),
    #[error("invalid UTF-8 in text frame")]
    InvalidUtf8,
    #[error("unexpected EOF on WebSocket stream")]
    UnexpectedEof,
}

/// RFC 6455 frame opcode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Opcode {
    Continuation = 0x0,
    Text = 0x1,
    Binary = 0x2,
    Close = 0x8,
    Ping = 0x9,
    Pong = 0xA,
}

impl Opcode {
    fn from_u8(raw: u8) -> Result<Self, WsError> {
        match raw {
            0x0 => Ok(Self::Continuation),
            0x1 => Ok(Self::Text),
            0x2 => Ok(Self::Binary),
            0x8 => Ok(Self::Close),
            0x9 => Ok(Self::Ping),
            0xA => Ok(Self::Pong),
            _ => Err(WsError::Protocol("unknown opcode")),
        }
    }

    const fn is_control(self) -> bool {
        matches!(self, Self::Close | Self::Ping | Self::Pong)
    }
}

/// Raw RFC 6455 frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WsFrame {
    pub fin: bool,
    pub opcode: Opcode,
    pub payload: Vec<u8>,
}

/// High-level reassembled WebSocket message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

/// Endpoint role controlling RFC 6455 masking requirements.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WsRole {
    /// Expects masked incoming frames; writes unmasked outgoing frames.
    Server,
    /// Expects unmasked incoming frames; writes masked outgoing frames.
    Client,
}

/// Compute `Sec-WebSocket-Accept` from `Sec-WebSocket-Key` per RFC 6455 §1.3.
#[must_use]
pub fn compute_accept_key(sec_websocket_key: &str) -> String {
    let mut combined = String::with_capacity(sec_websocket_key.len() + WS_GUID.len());
    combined.push_str(sec_websocket_key.trim());
    combined.push_str(WS_GUID);
    let digest = sha1(combined.as_bytes());
    base64_encode(&digest)
}

/// Validate an HTTP/1.1 WebSocket upgrade request and return the `Sec-WebSocket-Accept` key.
pub fn validate_upgrade_request(req: &HttpRequest) -> Result<String, WsError> {
    if req.method != HttpMethod::Get {
        return Err(WsError::InvalidUpgrade("WebSocket upgrade must use GET"));
    }
    if !req.wants_websocket_upgrade() {
        return Err(WsError::InvalidUpgrade(
            "missing Upgrade: websocket or Connection: Upgrade header",
        ));
    }
    let version = req
        .header("sec-websocket-version")
        .ok_or(WsError::InvalidUpgrade("missing Sec-WebSocket-Version"))?;
    if version.trim() != "13" {
        return Err(WsError::InvalidUpgrade("unsupported Sec-WebSocket-Version"));
    }
    let key = req
        .header("sec-websocket-key")
        .ok_or(WsError::InvalidUpgrade("missing Sec-WebSocket-Key"))?
        .trim();
    let decoded = base64_decode(key)
        .map_err(|_| WsError::InvalidUpgrade("Sec-WebSocket-Key is not valid base64"))?;
    if decoded.len() != 16 {
        return Err(WsError::InvalidUpgrade(
            "Sec-WebSocket-Key must decode to 16 bytes",
        ));
    }
    Ok(compute_accept_key(key))
}

/// Apply RFC 6455 XOR masking key in-place.
pub fn apply_mask(payload: &mut [u8], mask_key: [u8; 4]) {
    for (idx, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask_key[idx & 3];
    }
}

/// Buffered RFC 6455 WebSocket stream over any Tokio `AsyncRead + AsyncWrite`.
pub struct WsStream<S> {
    stream: S,
    read_buf: Vec<u8>,
    role: WsRole,
    max_message_size: usize,
    fragment_opcode: Option<Opcode>,
    fragment_buf: Vec<u8>,
    mask_counter: u32,
}

impl<S> WsStream<S> {
    /// Wrap an already-upgraded stream with any leftover buffered bytes from the HTTP handshake.
    #[must_use]
    pub fn new(stream: S, read_buf: Vec<u8>, role: WsRole) -> Self {
        Self {
            stream,
            read_buf,
            role,
            max_message_size: DEFAULT_MAX_MESSAGE_SIZE,
            fragment_opcode: None,
            fragment_buf: Vec::new(),
            mask_counter: 0x5A3C_91E7,
        }
    }

    /// Override the maximum reassembled message size.
    #[must_use]
    pub const fn with_max_message_size(mut self, max_bytes: usize) -> Self {
        self.max_message_size = max_bytes;
        self
    }

    fn next_mask_key(&mut self) -> [u8; 4] {
        // Simple xorshift32 PRNG for client test masking keys.
        let mut x = self.mask_counter;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.mask_counter = x;
        x.to_be_bytes()
    }
}

/// Inspect `buf` for a complete RFC 6455 frame without mutating `buf`.
///
/// Returns `Ok(None)` when more bytes are required, or `Ok(Some((consumed, frame)))`
/// once the full frame (header + extended length + mask key + payload) is present.
fn try_parse_frame(
    buf: &[u8],
    role: WsRole,
    max_message_size: usize,
) -> Result<Option<(usize, WsFrame)>, WsError> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let b0 = buf[0];
    let b1 = buf[1];

    let fin = (b0 & 0x80) != 0;
    let rsv = b0 & 0x70;
    if rsv != 0 {
        return Err(WsError::Protocol("non-zero RSV bits without extension"));
    }
    let opcode = Opcode::from_u8(b0 & 0x0F)?;
    let masked = (b1 & 0x80) != 0;
    let len_code = b1 & 0x7F;

    match role {
        WsRole::Server if !masked => return Err(WsError::UnmaskedClientFrame),
        WsRole::Client if masked => return Err(WsError::MaskedServerFrame),
        _ => {}
    }

    if opcode.is_control() && !fin {
        return Err(WsError::Protocol("control frame must not be fragmented"));
    }

    let mut offset = 2;
    let payload_len: usize = match len_code {
        0..=125 => usize::from(len_code),
        126 => {
            if buf.len() < offset + 2 {
                return Ok(None);
            }
            let n = usize::from(u16::from_be_bytes([buf[offset], buf[offset + 1]]));
            offset += 2;
            n
        }
        127 => {
            if buf.len() < offset + 8 {
                return Ok(None);
            }
            let raw = u64::from_be_bytes([
                buf[offset],
                buf[offset + 1],
                buf[offset + 2],
                buf[offset + 3],
                buf[offset + 4],
                buf[offset + 5],
                buf[offset + 6],
                buf[offset + 7],
            ]);
            offset += 8;
            if (raw >> 63) != 0 {
                return Err(WsError::Protocol("MSB of 64-bit payload length must be 0"));
            }
            usize::try_from(raw).map_err(|_| WsError::MessageTooLarge(max_message_size))?
        }
        _ => unreachable!(),
    };

    if opcode.is_control() && payload_len > MAX_CONTROL_PAYLOAD {
        return Err(WsError::Protocol("control frame payload exceeds 125 bytes"));
    }
    if payload_len > max_message_size {
        return Err(WsError::MessageTooLarge(max_message_size));
    }

    let mask_key = if masked {
        if buf.len() < offset + 4 {
            return Ok(None);
        }
        let mk = [
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ];
        offset += 4;
        Some(mk)
    } else {
        None
    };

    let total_len = offset
        .checked_add(payload_len)
        .ok_or(WsError::MessageTooLarge(max_message_size))?;
    if buf.len() < total_len {
        return Ok(None);
    }

    let mut payload = buf[offset..total_len].to_vec();
    if let Some(key) = mask_key {
        apply_mask(&mut payload, key);
    }

    Ok(Some((
        total_len,
        WsFrame {
            fin,
            opcode,
            payload,
        },
    )))
}

impl<S> WsStream<S>
where
    S: AsyncRead + Unpin,
{
    /// Read a single RFC 6455 frame.
    ///
    /// Cancellation-safe: `self.read_buf` is only drained atomically once an entire
    /// frame has been buffered, so dropping this future inside `tokio::select!` never
    /// loses header/mask bytes or desynchronizes the stream.
    pub async fn read_frame(&mut self) -> Result<WsFrame, WsError> {
        let mut temp = [0u8; 4096];
        loop {
            if let Some((consumed, frame)) =
                try_parse_frame(&self.read_buf, self.role, self.max_message_size)?
            {
                self.read_buf.drain(..consumed);
                return Ok(frame);
            }
            let n = self.stream.read(&mut temp).await?;
            if n == 0 {
                return Err(WsError::UnexpectedEof);
            }
            self.read_buf.extend_from_slice(&temp[..n]);
        }
    }

    /// Read the next complete WebSocket message, reassembling fragmented data frames
    /// and delivering control frames immediately even if interleaved mid-message.
    pub async fn read_message(&mut self) -> Result<Option<WsMessage>, WsError> {
        loop {
            let frame = match self.read_frame().await {
                Ok(frame) => frame,
                Err(WsError::UnexpectedEof) if self.fragment_opcode.is_none() => return Ok(None),
                Err(err) => return Err(err),
            };

            match frame.opcode {
                Opcode::Ping => return Ok(Some(WsMessage::Ping(frame.payload))),
                Opcode::Pong => return Ok(Some(WsMessage::Pong(frame.payload))),
                Opcode::Close => {
                    let close_info = parse_close_payload(&frame.payload)?;
                    return Ok(Some(WsMessage::Close(close_info)));
                }
                Opcode::Text | Opcode::Binary => {
                    if self.fragment_opcode.is_some() {
                        return Err(WsError::Protocol(
                            "received new data frame while fragmented message is in progress",
                        ));
                    }
                    if frame.fin {
                        return decode_data_message(frame.opcode, frame.payload).map(Some);
                    }
                    self.fragment_opcode = Some(frame.opcode);
                    self.fragment_buf = frame.payload;
                }
                Opcode::Continuation => {
                    let Some(opcode) = self.fragment_opcode else {
                        return Err(WsError::Protocol("unexpected continuation frame"));
                    };
                    if self.fragment_buf.len().saturating_add(frame.payload.len())
                        > self.max_message_size
                    {
                        self.fragment_opcode = None;
                        self.fragment_buf.clear();
                        return Err(WsError::MessageTooLarge(self.max_message_size));
                    }
                    self.fragment_buf.extend_from_slice(&frame.payload);
                    if frame.fin {
                        self.fragment_opcode = None;
                        let payload = std::mem::take(&mut self.fragment_buf);
                        return decode_data_message(opcode, payload).map(Some);
                    }
                }
            }
        }
    }
}

impl<S> WsStream<S>
where
    S: AsyncWrite + Unpin,
{
    /// Write a single RFC 6455 frame.
    pub async fn send_frame(
        &mut self,
        fin: bool,
        opcode: Opcode,
        payload: &[u8],
    ) -> Result<(), WsError> {
        let mut out = Vec::with_capacity(14 + payload.len());
        let first = (if fin { 0x80 } else { 0x00 }) | (opcode as u8);
        out.push(first);

        let mask_bit = if self.role == WsRole::Client {
            0x80
        } else {
            0x00
        };
        let len = payload.len();
        if len <= 125 {
            #[allow(clippy::cast_possible_truncation)]
            out.push(mask_bit | (len as u8));
        } else if let Ok(len16) = u16::try_from(len) {
            out.push(mask_bit | 0x7E);
            out.extend_from_slice(&len16.to_be_bytes());
        } else {
            out.push(mask_bit | 0x7F);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }

        if self.role == WsRole::Client {
            let mask_key = self.next_mask_key();
            out.extend_from_slice(&mask_key);
            let mut masked = payload.to_vec();
            apply_mask(&mut masked, mask_key);
            out.extend_from_slice(&masked);
        } else {
            out.extend_from_slice(payload);
        }

        self.stream.write_all(&out).await?;
        self.stream.flush().await?;
        Ok(())
    }

    /// Send a UTF-8 text message.
    pub async fn send_text(&mut self, text: &str) -> Result<(), WsError> {
        self.send_frame(true, Opcode::Text, text.as_bytes()).await
    }

    /// Serialize `value` as JSON and send it as a UTF-8 text message.
    pub async fn send_json<T: Serialize>(&mut self, value: &T) -> Result<(), WsError> {
        let json = serde_json::to_string(value)
            .map_err(|_| WsError::Protocol("failed to serialize JSON message"))?;
        self.send_text(&json).await
    }

    /// Send a binary message.
    pub async fn send_binary(&mut self, data: &[u8]) -> Result<(), WsError> {
        self.send_frame(true, Opcode::Binary, data).await
    }

    /// Send a Ping control frame.
    pub async fn send_ping(&mut self, data: &[u8]) -> Result<(), WsError> {
        let slice = &data[..data.len().min(MAX_CONTROL_PAYLOAD)];
        self.send_frame(true, Opcode::Ping, slice).await
    }

    /// Send a Pong control frame echoing `data`.
    pub async fn send_pong(&mut self, data: &[u8]) -> Result<(), WsError> {
        let slice = &data[..data.len().min(MAX_CONTROL_PAYLOAD)];
        self.send_frame(true, Opcode::Pong, slice).await
    }

    /// Send a Close control frame with optional status code and reason.
    pub async fn send_close(&mut self, code: u16, reason: &str) -> Result<(), WsError> {
        let mut payload = Vec::with_capacity(2 + reason.len().min(MAX_CONTROL_PAYLOAD - 2));
        payload.extend_from_slice(&code.to_be_bytes());
        let max_reason = MAX_CONTROL_PAYLOAD - 2;
        let reason_bytes = reason.as_bytes();
        let take = reason_bytes.len().min(max_reason);
        // Ensure we don't slice mid UTF-8 char.
        let mut end = take;
        while end > 0 && !reason.is_char_boundary(end) {
            end -= 1;
        }
        payload.extend_from_slice(&reason_bytes[..end]);
        self.send_frame(true, Opcode::Close, &payload).await
    }
}

fn decode_data_message(opcode: Opcode, payload: Vec<u8>) -> Result<WsMessage, WsError> {
    match opcode {
        Opcode::Text => {
            let text = String::from_utf8(payload).map_err(|_| WsError::InvalidUtf8)?;
            Ok(WsMessage::Text(text))
        }
        Opcode::Binary => Ok(WsMessage::Binary(payload)),
        _ => Err(WsError::Protocol("invalid data opcode")),
    }
}

fn parse_close_payload(payload: &[u8]) -> Result<Option<(u16, String)>, WsError> {
    if payload.is_empty() {
        return Ok(None);
    }
    if payload.len() == 1 {
        return Err(WsError::Protocol("close frame payload length cannot be 1"));
    }
    let code = u16::from_be_bytes([payload[0], payload[1]]);
    let reason = std::str::from_utf8(&payload[2..])
        .map_err(|_| WsError::InvalidUtf8)?
        .to_owned();
    Ok(Some((code, reason)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::read_http_request;
    use std::io::Cursor;

    #[test]
    fn rfc6455_accept_key_test_vector() {
        // RFC 6455 Section 1.3 canonical test vector
        assert_eq!(
            compute_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[tokio::test]
    async fn validates_upgrade_request_headers() {
        let raw = b"GET /api/v1/ws HTTP/1.1\r\n\
Host: server.example.com\r\n\
Upgrade: websocket\r\n\
Connection: keep-alive, Upgrade\r\n\
Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
Sec-WebSocket-Version: 13\r\n\r\n";
        let mut cursor = Cursor::new(raw.as_slice());
        let mut buf = Vec::new();
        let req = read_http_request(&mut cursor, &mut buf)
            .await
            .expect("read")
            .expect("req");
        let accept = validate_upgrade_request(&req).expect("valid upgrade");
        assert_eq!(accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[tokio::test]
    async fn round_trips_small_medium_and_large_frames_over_duplex() {
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let mut client = WsStream::new(client_io, Vec::new(), WsRole::Client);
        let mut server = WsStream::new(server_io, Vec::new(), WsRole::Server);

        let small = "hello mux".to_owned();
        let medium = "m".repeat(1024);
        let large = "L".repeat(70_000);

        let server_task = tokio::spawn(async move {
            let m1 = server.read_message().await.expect("m1").expect("some");
            let m2 = server.read_message().await.expect("m2").expect("some");
            let m3 = server.read_message().await.expect("m3").expect("some");
            server.send_text("ack").await.expect("ack");
            (m1, m2, m3)
        });

        client.send_text(&small).await.expect("send small");
        client.send_text(&medium).await.expect("send medium");
        client.send_text(&large).await.expect("send large");

        let reply = client
            .read_message()
            .await
            .expect("reply")
            .expect("some reply");
        assert_eq!(reply, WsMessage::Text("ack".to_owned()));

        let (m1, m2, m3) = server_task.await.expect("join");
        assert_eq!(m1, WsMessage::Text(small));
        assert_eq!(m2, WsMessage::Text(medium));
        assert_eq!(m3, WsMessage::Text(large));
    }

    #[tokio::test]
    async fn reassembles_fragmented_frames_with_interleaved_ping_and_close() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let mut client = WsStream::new(client_io, Vec::new(), WsRole::Client);
        let mut server = WsStream::new(server_io, Vec::new(), WsRole::Server);

        let client_task = tokio::spawn(async move {
            client
                .send_frame(false, Opcode::Text, b"Hel")
                .await
                .expect("frag1");
            client.send_ping(b"hb").await.expect("ping");
            client
                .send_frame(false, Opcode::Continuation, b"lo, ")
                .await
                .expect("frag2");
            client
                .send_frame(true, Opcode::Continuation, b"Mux!")
                .await
                .expect("frag3");
            client.send_close(1000, "bye").await.expect("close");
        });

        // Interleaved Ping is surfaced immediately while fragments buffer.
        assert_eq!(
            server.read_message().await.expect("ping"),
            Some(WsMessage::Ping(b"hb".to_vec()))
        );
        assert_eq!(
            server.read_message().await.expect("text"),
            Some(WsMessage::Text("Hello, Mux!".to_owned()))
        );
        assert_eq!(
            server.read_message().await.expect("close"),
            Some(WsMessage::Close(Some((1000, "bye".to_owned()))))
        );
        client_task.await.expect("join");
    }

    #[tokio::test]
    async fn server_rejects_unmasked_client_frame() {
        let (client_io, server_io) = tokio::io::duplex(1024);
        // Pretend client uses Server role (sends unmasked frames) -> server must reject!
        let mut bad_client = WsStream::new(client_io, Vec::new(), WsRole::Server);
        let mut server = WsStream::new(server_io, Vec::new(), WsRole::Server);

        bad_client.send_text("unmasked").await.expect("send");
        let err = server.read_message().await.expect_err("must reject");
        assert!(matches!(err, WsError::UnmaskedClientFrame));
    }

    #[tokio::test]
    async fn read_message_is_cancellation_safe_mid_frame() {
        let (mut raw_client, server_io) = tokio::io::duplex(4096);
        let mut server = WsStream::new(server_io, Vec::new(), WsRole::Server);

        // Build a valid masked client text frame for "hello-cancel-safe"
        let text = b"hello-cancel-safe";
        let mask_key = [0x37, 0xFA, 0x21, 0x3D];
        let mut frame = Vec::new();
        frame.push(0x81); // FIN + Text
        #[allow(clippy::cast_possible_truncation)]
        frame.push(0x80 | (text.len() as u8));
        frame.extend_from_slice(&mask_key);
        let mut masked_payload = text.to_vec();
        apply_mask(&mut masked_payload, mask_key);
        frame.extend_from_slice(&masked_payload);

        // Send only the first 4 bytes (header + half of mask key)
        raw_client.write_all(&frame[..4]).await.expect("partial 1");
        raw_client.flush().await.expect("flush 1");

        // Cancel read_message mid-frame via tokio::select!
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let _ = tx.send(());
        tokio::select! {
            biased;
            res = server.read_message() => panic!("should not complete on 4 bytes: {res:?}"),
            _ = rx => {}
        }

        // Send 5 more bytes (rest of mask key + partial payload) and cancel again
        raw_client.write_all(&frame[4..9]).await.expect("partial 2");
        raw_client.flush().await.expect("flush 2");
        let (tx2, rx2) = tokio::sync::oneshot::channel::<()>();
        let _ = tx2.send(());
        tokio::select! {
            biased;
            res = server.read_message() => panic!("should not complete on 9 bytes: {res:?}"),
            _ = rx2 => {}
        }

        // Send the remaining bytes and verify clean reassembly
        raw_client.write_all(&frame[9..]).await.expect("rest");
        raw_client.flush().await.expect("flush rest");
        let msg = server.read_message().await.expect("decode").expect("some");
        assert_eq!(msg, WsMessage::Text("hello-cancel-safe".to_owned()));
    }
}
