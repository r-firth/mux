//! Minimal pure safe Rust HTTP/1.1 request parser, auth extractor, and response writer.

use std::fmt::Write as _;
use std::io;

use serde::Serialize;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::api::ApiErrorResponse;
use crate::crypto::constant_time_eq;

/// Maximum total size of the HTTP request head (request line + headers).
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Maximum number of HTTP headers accepted per request.
pub const MAX_HEADERS: usize = 64;
/// Maximum HTTP request body size (1 MiB).
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Errors produced while parsing an HTTP/1.1 request.
#[derive(Debug, Error)]
pub enum HttpError {
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    #[error("request headers exceed limit of {MAX_HEADER_BYTES} bytes")]
    HeadersTooLarge,
    #[error("too many HTTP headers (limit {MAX_HEADERS})")]
    TooManyHeaders,
    #[error("request body exceeds limit of {MAX_BODY_BYTES} bytes")]
    BodyTooLarge,
    #[error("malformed HTTP request: {0}")]
    Malformed(String),
    #[error("unexpected EOF while reading HTTP request")]
    UnexpectedEof,
}

/// Supported HTTP methods.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Delete,
    Head,
    Options,
    Other(String),
}

impl HttpMethod {
    fn parse(raw: &str) -> Self {
        match raw {
            "GET" => Self::Get,
            "POST" => Self::Post,
            "PUT" => Self::Put,
            "DELETE" => Self::Delete,
            "HEAD" => Self::Head,
            "OPTIONS" => Self::Options,
            other => Self::Other(other.to_owned()),
        }
    }
}

/// Parsed HTTP/1.1 request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub raw_target: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    /// Look up the first header matching `name` (ASCII case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Look up the first query parameter matching `key`.
    #[must_use]
    pub fn query_param(&self, key: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Extract a Bearer token from the `Authorization` header.
    #[must_use]
    pub fn bearer_token(&self) -> Option<&str> {
        let header = self.header("authorization")?.trim();
        let (scheme, token) = header.split_once(' ')?;
        if scheme.eq_ignore_ascii_case("bearer") {
            let token = token.trim();
            (!token.is_empty()).then_some(token)
        } else {
            None
        }
    }

    /// Extract a named cookie value from the `Cookie` header.
    #[must_use]
    pub fn cookie_value(&self, cookie_name: &str) -> Option<&str> {
        for (k, v) in &self.headers {
            if !k.eq_ignore_ascii_case("cookie") {
                continue;
            }
            for part in v.split(';') {
                if let Some((name, val)) = part.trim().split_once('=')
                    && name.trim() == cookie_name
                {
                    let val = val.trim();
                    if !val.is_empty() {
                        return Some(val);
                    }
                }
            }
        }
        None
    }

    /// Extract an authentication token from `Authorization: Bearer`, `Cookie: mux_token=...`,
    /// or (when `allow_query` is true, e.g. WebSocket upgrade) `?token=...`.
    #[must_use]
    pub fn extract_auth_token(&self, allow_query: bool) -> Option<String> {
        if let Some(token) = self.bearer_token() {
            return Some(token.to_owned());
        }
        if let Some(token) = self.cookie_value("mux_token") {
            return Some(token.to_owned());
        }
        if allow_query
            && let Some(token) = self.query_param("token")
            && !token.is_empty()
        {
            return Some(token.to_owned());
        }
        None
    }

    /// Verify the request carries a token matching `expected` in constant time.
    #[must_use]
    pub fn is_authorized(&self, expected: &str, allow_query: bool) -> bool {
        self.extract_auth_token(allow_query)
            .is_some_and(|provided| constant_time_eq(provided.as_bytes(), expected.as_bytes()))
    }

    /// Whether the request headers ask for a WebSocket protocol upgrade.
    #[must_use]
    pub fn wants_websocket_upgrade(&self) -> bool {
        let upgrade_ws = self
            .header("upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
        let conn_upgrade = self.header("connection").is_some_and(|v| {
            v.split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"))
        });
        upgrade_ws && conn_upgrade
    }

    /// Whether the HTTP connection should be kept alive after responding.
    #[must_use]
    pub fn keep_alive(&self) -> bool {
        if let Some(conn) = self.header("connection") {
            if conn
                .split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("close"))
            {
                return false;
            }
            if conn
                .split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("keep-alive"))
            {
                return true;
            }
        }
        self.version == "HTTP/1.1"
    }
}

/// Percent-decode a URL path segment or query component, rejecting NUL bytes and invalid UTF-8.
pub fn percent_decode(input: &str, plus_as_space: bool) -> Result<String, HttpError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(HttpError::Malformed(
                        "truncated percent-encoding".to_owned(),
                    ));
                }
                let hi = hex_val(bytes[i + 1])
                    .ok_or_else(|| HttpError::Malformed("invalid percent hex digit".to_owned()))?;
                let lo = hex_val(bytes[i + 2])
                    .ok_or_else(|| HttpError::Malformed("invalid percent hex digit".to_owned()))?;
                let decoded = (hi << 4) | lo;
                if decoded == 0 {
                    return Err(HttpError::Malformed("NUL byte in URL".to_owned()));
                }
                out.push(decoded);
                i += 3;
            }
            0 => return Err(HttpError::Malformed("NUL byte in URL".to_owned())),
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| HttpError::Malformed("non-UTF-8 URL".to_owned()))
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

struct ParsedHead {
    method: HttpMethod,
    raw_target: String,
    path: String,
    query: Vec<(String, String)>,
    version: String,
    headers: Vec<(String, String)>,
    content_length: usize,
}

fn parse_request_head(head_bytes: &[u8]) -> Result<ParsedHead, HttpError> {
    let head_str = std::str::from_utf8(head_bytes)
        .map_err(|_| HttpError::Malformed("non-UTF-8 request headers".to_owned()))?;

    let mut lines = head_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| HttpError::Malformed("empty request line".to_owned()))?;
    let mut parts = request_line.split_ascii_whitespace();
    let method_str = parts
        .next()
        .ok_or_else(|| HttpError::Malformed("missing HTTP method".to_owned()))?;
    let raw_target = parts
        .next()
        .ok_or_else(|| HttpError::Malformed("missing request target".to_owned()))?;
    let version = parts
        .next()
        .ok_or_else(|| HttpError::Malformed("missing HTTP version".to_owned()))?;
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return Err(HttpError::Malformed("invalid request line".to_owned()));
    }

    let (raw_path, raw_query) = match raw_target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (raw_target, None),
    };
    if !raw_path.starts_with('/') {
        return Err(HttpError::Malformed(
            "request path must start with '/'".to_owned(),
        ));
    }
    let path = percent_decode(raw_path, false)?;
    let mut query = Vec::new();
    if let Some(q) = raw_query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (percent_decode(k, true)?, percent_decode(v, true)?),
                None => (percent_decode(pair, true)?, String::new()),
            };
            query.push((k, v));
        }
    }

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if headers.len() >= MAX_HEADERS {
            return Err(HttpError::TooManyHeaders);
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| HttpError::Malformed("header missing ':'".to_owned()))?;
        let name = name.trim();
        if name.is_empty() {
            return Err(HttpError::Malformed("empty header name".to_owned()));
        }
        headers.push((name.to_owned(), value.trim().to_owned()));
    }

    let content_length = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| {
            v.parse::<usize>()
                .map_err(|_| HttpError::Malformed("invalid Content-Length".to_owned()))
        })
        .transpose()?
        .unwrap_or(0);

    if content_length > MAX_BODY_BYTES {
        return Err(HttpError::BodyTooLarge);
    }

    Ok(ParsedHead {
        method: HttpMethod::parse(method_str),
        raw_target: raw_target.to_owned(),
        path,
        query,
        version: version.to_owned(),
        headers,
        content_length,
    })
}

/// Read one HTTP/1.1 request from `reader`, preserving any leftover pipelined
/// bytes (e.g. a subsequent request or WebSocket frames) in `buf`.
///
/// Returns `Ok(None)` on a clean EOF before any request bytes arrived.
pub async fn read_http_request<R>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> Result<Option<HttpRequest>, HttpError>
where
    R: AsyncRead + Unpin,
{
    let mut temp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_end(buf) {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err(HttpError::HeadersTooLarge);
        }
        let n = reader.read(&mut temp).await?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(HttpError::UnexpectedEof);
        }
        buf.extend_from_slice(&temp[..n]);
    };

    if header_end > MAX_HEADER_BYTES {
        return Err(HttpError::HeadersTooLarge);
    }

    let head = parse_request_head(&buf[..header_end])?;
    buf.drain(..header_end + 4);

    while buf.len() < head.content_length {
        let n = reader.read(&mut temp).await?;
        if n == 0 {
            return Err(HttpError::UnexpectedEof);
        }
        buf.extend_from_slice(&temp[..n]);
        if buf.len() > MAX_BODY_BYTES + MAX_HEADER_BYTES {
            return Err(HttpError::BodyTooLarge);
        }
    }

    let body: Vec<u8> = buf.drain(..head.content_length).collect();

    Ok(Some(HttpRequest {
        method: head.method,
        raw_target: head.raw_target,
        path: head.path,
        query: head.query,
        version: head.version,
        headers: head.headers,
        body,
    }))
}

/// Outgoing HTTP/1.1 response.
#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Construct a response with standard status and body.
    #[must_use]
    pub fn new(status: u16, reason: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            reason,
            headers: vec![
                ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
                ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
                ("X-Frame-Options".to_owned(), "DENY".to_owned()),
            ],
            body,
        }
    }

    /// Append a response header.
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// `200 OK` JSON response.
    #[must_use]
    pub fn ok_json<T: Serialize>(value: &T) -> Self {
        Self::json(200, "OK", value)
    }

    /// `201 Created` JSON response.
    #[must_use]
    pub fn created_json<T: Serialize>(value: &T) -> Self {
        Self::json(201, "Created", value)
    }

    /// Serialize `value` as a `no-store` JSON response.
    #[must_use]
    pub fn json<T: Serialize>(status: u16, reason: &'static str, value: &T) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
        Self::new(status, reason, body)
            .with_header("Content-Type", "application/json; charset=utf-8")
            .with_header("Cache-Control", "no-store")
    }

    /// Standard JSON error response.
    #[must_use]
    pub fn error_json(
        status: u16,
        reason: &'static str,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        let payload = ApiErrorResponse {
            code: code.into(),
            error: message.into(),
        };
        Self::json(status, reason, &payload)
    }

    /// `401 Unauthorized` JSON response with `WWW-Authenticate` challenge.
    #[must_use]
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::error_json(401, "Unauthorized", "unauthorized", message)
            .with_header("WWW-Authenticate", "Bearer realm=\"mux\"")
    }

    /// Static embedded asset response.
    #[must_use]
    pub fn static_asset(content_type: &str, cache_control: &str, bytes: &[u8]) -> Self {
        Self::new(200, "OK", bytes.to_vec())
            .with_header("Content-Type", content_type)
            .with_header("Cache-Control", cache_control)
    }

    /// `101 Switching Protocols` response for RFC 6455 WebSocket upgrade.
    #[must_use]
    pub fn switching_protocols(accept_key: &str) -> Self {
        Self {
            status: 101,
            reason: "Switching Protocols",
            headers: vec![
                ("Upgrade".to_owned(), "websocket".to_owned()),
                ("Connection".to_owned(), "Upgrade".to_owned()),
                ("Sec-WebSocket-Accept".to_owned(), accept_key.to_owned()),
            ],
            body: Vec::new(),
        }
    }

    /// Write the serialized HTTP/1.1 response to `writer`.
    pub async fn write_to<W>(
        &self,
        writer: &mut W,
        head_only: bool,
        keep_alive: bool,
    ) -> io::Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let mut head = String::with_capacity(256);
        let _ = write!(head, "HTTP/1.1 {} {}\r\n", self.status, self.reason);
        if self.status != 101 {
            let _ = write!(head, "Content-Length: {}\r\n", self.body.len());
            let conn = if keep_alive { "keep-alive" } else { "close" };
            let _ = write!(head, "Connection: {conn}\r\n");
        }
        for (name, value) in &self.headers {
            let _ = write!(head, "{name}: {value}\r\n");
        }
        head.push_str("\r\n");

        writer.write_all(head.as_bytes()).await?;
        if !head_only && !self.body.is_empty() && self.status != 101 {
            writer.write_all(&self.body).await?;
        }
        writer.flush().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn parses_get_with_query_and_headers() {
        let raw = b"GET /api/v1/panes/pane%2D1/text?lines=50&foo=bar+baz HTTP/1.1\r\n\
Host: localhost:7878\r\n\
Authorization: Bearer secret-xyz\r\n\
Connection: keep-alive\r\n\r\n";
        let mut cursor = Cursor::new(raw.as_slice());
        let mut buf = Vec::new();
        let req = read_http_request(&mut cursor, &mut buf)
            .await
            .expect("parse")
            .expect("some");
        assert_eq!(req.method, HttpMethod::Get);
        assert_eq!(req.path, "/api/v1/panes/pane-1/text");
        assert_eq!(req.query_param("lines"), Some("50"));
        assert_eq!(req.query_param("foo"), Some("bar baz"));
        assert_eq!(req.bearer_token(), Some("secret-xyz"));
        assert!(req.is_authorized("secret-xyz", false));
        assert!(!req.is_authorized("wrong", false));
        assert!(req.keep_alive());
        assert!(buf.is_empty());
    }

    #[tokio::test]
    async fn parses_post_body_and_preserves_pipelined_bytes() {
        let raw = b"POST /api/v1/sessions HTTP/1.1\r\n\
Content-Length: 15\r\n\
Cookie: other=1; mux_token=tok_abc\r\n\r\n\
{\"name\":\"work\"}LEFTOVER";
        let mut cursor = Cursor::new(raw.as_slice());
        let mut buf = Vec::new();
        let req = read_http_request(&mut cursor, &mut buf)
            .await
            .expect("parse")
            .expect("some");
        assert_eq!(req.method, HttpMethod::Post);
        assert_eq!(req.body, br#"{"name":"work"}"#);
        assert_eq!(req.cookie_value("mux_token"), Some("tok_abc"));
        assert!(req.is_authorized("tok_abc", false));
        assert_eq!(buf, b"LEFTOVER");
    }

    #[tokio::test]
    async fn query_token_only_honored_when_allowed() {
        let raw = b"GET /api/v1/ws?token=qtok HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let mut cursor = Cursor::new(raw.as_slice());
        let mut buf = Vec::new();
        let req = read_http_request(&mut cursor, &mut buf)
            .await
            .expect("parse")
            .expect("some");
        assert!(!req.is_authorized("qtok", false));
        assert!(req.is_authorized("qtok", true));
    }

    #[tokio::test]
    async fn rejects_nul_percent_encoding_and_oversized_headers() {
        let raw = b"GET /%00evil HTTP/1.1\r\nHost: x\r\n\r\n";
        let mut cursor = Cursor::new(raw.as_slice());
        let mut buf = Vec::new();
        assert!(matches!(
            read_http_request(&mut cursor, &mut buf).await,
            Err(HttpError::Malformed(_))
        ));

        let big = vec![b'A'; MAX_HEADER_BYTES + 128];
        let mut cursor = Cursor::new(big.as_slice());
        let mut buf = Vec::new();
        assert!(matches!(
            read_http_request(&mut cursor, &mut buf).await,
            Err(HttpError::HeadersTooLarge)
        ));
    }

    #[tokio::test]
    async fn response_writer_formats_headers_and_body() {
        let resp = HttpResponse::unauthorized("missing token");
        let mut out = Vec::new();
        resp.write_to(&mut out, false, false).await.expect("write");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
        assert!(text.contains("WWW-Authenticate: Bearer realm=\"mux\"\r\n"));
        assert!(text.contains("X-Content-Type-Options: nosniff\r\n"));
        assert!(text.contains("\"code\":\"unauthorized\""));
    }
}
