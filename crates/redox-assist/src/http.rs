//! A small blocking HTTP/1.1 client for a completion server.
//!
//! Only plain `http://` is supported: the server is meant to run on this
//! machine, or one on your own network, never a hosted service. Each request
//! opens its own connection so it can be cancelled by shutting that socket
//! down.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::cancel::CancelToken;
use crate::error::AssistError;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Where a completion server listens, and the key it wants, if any.
#[derive(Clone, PartialEq, Eq)]
pub struct Endpoint {
    host: String,
    port: u16,
    base_path: String,
    api_key: Option<String>,
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("base_path", &self.base_path)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl Endpoint {
    /// Parses `http://host:port[/base]`. The scheme may be left off.
    pub fn parse(url: &str) -> Result<Self, AssistError> {
        let invalid = |reason| AssistError::InvalidEndpoint {
            endpoint: url.to_string(),
            reason,
        };
        let trimmed = url.trim();
        let rest = if let Some(rest) = trimmed.strip_prefix("http://") {
            rest
        } else if trimmed.starts_with("https://") {
            return Err(invalid(
                "https isn't supported; run the server on this machine or your own network",
            ));
        } else if trimmed.contains("://") {
            return Err(invalid("only http:// endpoints are supported"));
        } else {
            trimmed
        };
        let (authority, path) = match rest.find('/') {
            Some(index) => rest.split_at(index),
            None => (rest, ""),
        };
        let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
            let (host, after) = bracketed
                .split_once(']')
                .ok_or_else(|| invalid("unclosed `[` in the host"))?;
            let port = match after {
                "" => 80,
                _ => parse_port(
                    after
                        .strip_prefix(':')
                        .ok_or_else(|| invalid("unexpected text after the host"))?,
                )
                .ok_or_else(|| invalid("invalid port"))?,
            };
            (host, port)
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) => (
                    host,
                    parse_port(port).ok_or_else(|| invalid("invalid port"))?,
                ),
                None => (authority, 80),
            }
        };
        if host.is_empty() {
            return Err(invalid("missing host"));
        }
        Ok(Self {
            host: host.to_string(),
            port,
            base_path: path.trim_end_matches('/').to_string(),
            api_key: None,
        })
    }

    /// A server on this machine's loopback address.
    pub fn local(port: u16) -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port,
            base_path: String::new(),
            api_key: None,
        }
    }

    /// Sends `key` as a bearer token with every request.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// True when the server runs on this machine.
    pub fn is_loopback(&self) -> bool {
        self.host.eq_ignore_ascii_case("localhost")
            || self.host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }

    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn target(&self, path: &str) -> String {
        format!("{}{path}", self.base_path)
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "http://{}{}", self.authority(), self.base_path)
    }
}

fn parse_port(text: &str) -> Option<u16> {
    text.parse::<u16>().ok().filter(|port| *port != 0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

pub(crate) fn get(
    endpoint: &Endpoint,
    path: &str,
    timeout: Duration,
    cancel: Option<&CancelToken>,
) -> Result<Response, AssistError> {
    send(endpoint, "GET", path, None, timeout, cancel)
}

pub(crate) fn post_json(
    endpoint: &Endpoint,
    path: &str,
    body: &serde_json::Value,
    timeout: Duration,
    cancel: Option<&CancelToken>,
) -> Result<Response, AssistError> {
    let body = serde_json::to_vec(body).map_err(|error| AssistError::Decode(error.to_string()))?;
    send(endpoint, "POST", path, Some(&body), timeout, cancel)
}

fn send(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancelToken>,
) -> Result<Response, AssistError> {
    let cancelled = || cancel.is_some_and(CancelToken::is_cancelled);
    if cancelled() {
        return Err(AssistError::Cancelled);
    }
    let deadline = Instant::now() + timeout;
    let stream = connect(endpoint, timeout)?;
    let _attached = cancel.map(|token| token.attach(&stream)).transpose()?;
    let result = exchange(&stream, endpoint, method, path, body, deadline)
        .map_err(|error| io_error(error, timeout));
    match result {
        Err(_) if cancelled() => Err(AssistError::Cancelled),
        other => other,
    }
}

fn connect(endpoint: &Endpoint, timeout: Duration) -> Result<TcpStream, AssistError> {
    let address = endpoint.authority();
    let addresses: Vec<SocketAddr> = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|source| AssistError::Connect {
            address: address.clone(),
            source,
        })?
        .collect();
    let mut last_error = None;
    for socket in addresses {
        match TcpStream::connect_timeout(&socket, timeout) {
            Ok(stream) => {
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(AssistError::Connect {
        address,
        source: last_error
            .unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no addresses to try")),
    })
}

fn exchange(
    stream: &TcpStream,
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    deadline: Instant,
) -> io::Result<Response> {
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: redox-assist\r\nAccept: application/json\r\nConnection: close\r\n",
        endpoint.target(path),
        endpoint.authority()
    );
    if let Some(key) = &endpoint.api_key {
        head.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    if let Some(body) = body {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");

    let mut writer = DeadlineStream { stream, deadline };
    writer.write_all(head.as_bytes())?;
    if let Some(body) = body {
        writer.write_all(body)?;
    }
    writer.flush()?;

    read_response(&mut BufReader::new(DeadlineStream { stream, deadline }))
}

/// Reads and writes `stream`, failing with `TimedOut` once `deadline` passes.
struct DeadlineStream<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}

impl DeadlineStream<'_> {
    fn remaining(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(io::Error::new(io::ErrorKind::TimedOut, "deadline passed"))
        } else {
            Ok(remaining)
        }
    }
}

impl Read for DeadlineStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        let mut stream = self.stream;
        stream.read(buf)
    }
}

impl Write for DeadlineStream<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        let mut stream = self.stream;
        stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut stream = self.stream;
        stream.flush()
    }
}

fn read_response(reader: &mut impl BufRead) -> io::Result<Response> {
    let status_line = read_line(reader)?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|_| status_line.starts_with("HTTP/"))
        .ok_or_else(|| malformed(format!("bad status line `{}`", status_line.trim())))?;

    let mut header_bytes = status_line.len();
    let mut content_length = None;
    let mut chunked = false;
    loop {
        let line = read_line(reader)?;
        header_bytes += line.len();
        if header_bytes > MAX_HEADER_BYTES {
            return Err(malformed("headers too large".to_string()));
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| malformed(format!("bad Content-Length `{value}`")))?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value
                .split(',')
                .any(|coding| coding.trim().eq_ignore_ascii_case("chunked"));
        }
    }

    let body = if chunked {
        read_chunked(reader)?
    } else if let Some(length) = content_length {
        if length > MAX_BODY_BYTES {
            return Err(malformed(format!("body of {length} bytes is too large")));
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        body
    } else {
        let mut body = Vec::new();
        reader
            .take(MAX_BODY_BYTES as u64 + 1)
            .read_to_end(&mut body)?;
        if body.len() > MAX_BODY_BYTES {
            return Err(malformed("body too large".to_string()));
        }
        body
    };
    Ok(Response { status, body })
}

fn read_chunked(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line = read_line(reader)?;
        let size_text = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| malformed(format!("bad chunk size `{size_text}`")))?;
        if size == 0 {
            // Skip any trailers up to the blank line that ends the body.
            while !read_line(reader)?.trim_end().is_empty() {}
            return Ok(body);
        }
        if body.len() + size > MAX_BODY_BYTES {
            return Err(malformed("body too large".to_string()));
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..])?;
        read_line(reader)?;
    }
}

fn read_line(reader: &mut impl BufRead) -> io::Result<String> {
    let mut line = Vec::new();
    let read = reader
        .take(MAX_HEADER_BYTES as u64)
        .read_until(b'\n', &mut line)?;
    if read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "connection closed mid-response",
        ));
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

fn malformed(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn io_error(error: io::Error, timeout: Duration) -> AssistError {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => AssistError::Timeout(timeout),
        io::ErrorKind::InvalidData => AssistError::MalformedResponse(error.to_string()),
        _ => AssistError::Io(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{http_response, serve, silent_server};
    use std::thread;

    #[test]
    fn parses_endpoints() {
        let endpoint = Endpoint::parse("http://127.0.0.1:8012").unwrap();
        assert_eq!((endpoint.host(), endpoint.port()), ("127.0.0.1", 8012));
        assert!(endpoint.is_loopback());
        assert_eq!(endpoint.to_string(), "http://127.0.0.1:8012");

        let endpoint = Endpoint::parse("gpu-box.lan:9000/llama/").unwrap();
        assert_eq!((endpoint.host(), endpoint.port()), ("gpu-box.lan", 9000));
        assert_eq!(endpoint.target("/infill"), "/llama/infill");
        assert!(!endpoint.is_loopback());

        let endpoint = Endpoint::parse("http://[::1]:8080").unwrap();
        assert_eq!(endpoint.host(), "::1");
        assert!(endpoint.is_loopback());
        assert_eq!(endpoint.to_string(), "http://[::1]:8080");

        assert_eq!(Endpoint::parse("localhost").unwrap().port(), 80);
    }

    #[test]
    fn rejects_bad_endpoints() {
        for url in [
            "https://api.example.com",
            "ftp://x",
            "http://",
            "http://:80",
            "http://host:0",
            "http://host:99999",
            "http://[::1",
        ] {
            assert!(
                matches!(
                    Endpoint::parse(url),
                    Err(AssistError::InvalidEndpoint { .. })
                ),
                "{url} should be rejected"
            );
        }
    }

    #[test]
    fn posts_json_and_reads_a_sized_body() {
        let server = serve(vec![http_response(200, r#"{"content":"ok"}"#)]);
        let response = post_json(
            &server.endpoint,
            "/infill",
            &serde_json::json!({"a": 1}),
            Duration::from_secs(5),
            None,
        )
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, br#"{"content":"ok"}"#);

        let request = server.requests().remove(0);
        assert!(
            request.starts_with("POST /infill HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request.contains("Content-Length: 7\r\n"), "{request}");
        assert!(request.ends_with(r#"{"a":1}"#), "{request}");
    }

    #[test]
    fn sends_the_api_key_and_keeps_it_out_of_debug_output() {
        let server = serve(vec![http_response(200, "{}")]);
        let endpoint = server.endpoint.clone().with_api_key("s3cret");
        assert!(!format!("{endpoint:?}").contains("s3cret"));
        assert!(!endpoint.to_string().contains("s3cret"));
        get(&endpoint, "/slots", Duration::from_secs(5), None).unwrap();
        let request = server.requests().remove(0);
        assert!(
            request.contains("Authorization: Bearer s3cret\r\n"),
            "{request}"
        );

        let plain = serve(vec![http_response(200, "{}")]);
        get(&plain.endpoint, "/health", Duration::from_secs(5), None).unwrap();
        assert!(!plain.requests()[0].contains("Authorization"));
    }

    #[test]
    fn reads_chunked_bodies() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3;ext=1\r\n:1}\r\n0\r\nX-Trailer: y\r\n\r\n".to_vec();
        let server = serve(vec![raw]);
        let response = get(&server.endpoint, "/health", Duration::from_secs(5), None).unwrap();
        assert_eq!(response.body, br#"{"a":1}"#);
    }

    #[test]
    fn reads_bodies_that_end_at_close() {
        let server = serve(vec![b"HTTP/1.0 503 Unavailable\r\n\r\nloading".to_vec()]);
        let response = get(&server.endpoint, "/health", Duration::from_secs(5), None).unwrap();
        assert_eq!(response.status, 503);
        assert_eq!(response.body, b"loading");
    }

    #[test]
    fn times_out_when_the_server_never_answers() {
        let (endpoint, _release) = silent_server();
        let started = Instant::now();
        let error = get(&endpoint, "/infill", Duration::from_millis(150), None).unwrap_err();
        assert!(matches!(error, AssistError::Timeout(_)), "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn cancelling_unblocks_a_waiting_request() {
        let (endpoint, _release) = silent_server();
        let token = CancelToken::new();
        let canceller = token.clone();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            canceller.cancel();
        });
        let started = Instant::now();
        let error = get(&endpoint, "/infill", Duration::from_secs(10), Some(&token)).unwrap_err();
        handle.join().unwrap();
        assert!(matches!(error, AssistError::Cancelled), "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn an_already_cancelled_token_sends_nothing() {
        let token = CancelToken::new();
        token.cancel();
        let endpoint = Endpoint::local(9);
        let error = get(&endpoint, "/", Duration::from_secs(1), Some(&token)).unwrap_err();
        assert!(matches!(error, AssistError::Cancelled));
    }

    #[test]
    fn refused_connections_are_connect_errors() {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let error = get(&Endpoint::local(port), "/", Duration::from_secs(1), None).unwrap_err();
        assert!(matches!(error, AssistError::Connect { .. }), "{error:?}");
    }
}
