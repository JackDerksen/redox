//! A small blocking HTTP/1.1 client for a completion server.
//!
//! Only plain `http://` is supported: the server is meant to run on this
//! machine, or one on your own network, never a hosted service. Each request
//! opens its own connection so it can be cancelled by shutting that socket
//! down. An answer sent as server-sent events can be read as it arrives.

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

/// Takes the fields of server-sent events as they arrive: the field's name,
/// such as `data`, and its value. Returns false to stop reading, which closes
/// the connection and so ends the answer early.
pub(crate) type EventHandler<'a> = &'a mut dyn FnMut(&str, &str) -> bool;

pub(crate) fn get(
    endpoint: &Endpoint,
    path: &str,
    timeout: Duration,
    cancel: Option<&CancelToken>,
) -> Result<Response, AssistError> {
    send(endpoint, "GET", path, None, timeout, cancel, None)
}

pub(crate) fn post_json(
    endpoint: &Endpoint,
    path: &str,
    body: &serde_json::Value,
    timeout: Duration,
    cancel: Option<&CancelToken>,
) -> Result<Response, AssistError> {
    let body = serde_json::to_vec(body).map_err(|error| AssistError::Decode(error.to_string()))?;
    send(endpoint, "POST", path, Some(&body), timeout, cancel, None)
}

/// Like [`post_json`], for a request that asks to be answered as it goes. A
/// successful `text/event-stream` answer goes to `on_field` a line at a time
/// as it arrives, until it ends or `on_field` has heard enough, and comes
/// back with an empty body. Any other answer, such as an error, comes back
/// whole.
pub(crate) fn post_json_streaming(
    endpoint: &Endpoint,
    path: &str,
    body: &serde_json::Value,
    timeout: Duration,
    cancel: Option<&CancelToken>,
    on_field: EventHandler<'_>,
) -> Result<Response, AssistError> {
    let body = serde_json::to_vec(body).map_err(|error| AssistError::Decode(error.to_string()))?;
    send(
        endpoint,
        "POST",
        path,
        Some(&body),
        timeout,
        cancel,
        Some(on_field),
    )
}

fn send(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancelToken>,
    on_field: Option<EventHandler<'_>>,
) -> Result<Response, AssistError> {
    let cancelled = || cancel.is_some_and(CancelToken::is_cancelled);
    if cancelled() {
        return Err(AssistError::Cancelled);
    }
    let deadline = Instant::now() + timeout;
    let stream = connect(endpoint, timeout)?;
    let _attached = cancel.map(|token| token.attach(&stream)).transpose()?;
    let request = Request {
        endpoint,
        method,
        path,
        body,
    };
    let result =
        exchange(&stream, &request, deadline, on_field).map_err(|error| io_error(error, timeout));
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

struct Request<'a> {
    endpoint: &'a Endpoint,
    method: &'a str,
    path: &'a str,
    body: Option<&'a [u8]>,
}

fn exchange(
    stream: &TcpStream,
    request: &Request<'_>,
    deadline: Instant,
    on_field: Option<EventHandler<'_>>,
) -> io::Result<Response> {
    let Request {
        endpoint,
        method,
        path,
        body,
    } = *request;
    let accept = if on_field.is_some() {
        "text/event-stream, application/json"
    } else {
        "application/json"
    };
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: redox-assist\r\nAccept: {accept}\r\nConnection: close\r\n",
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

    read_response(
        &mut BufReader::new(DeadlineStream { stream, deadline }),
        on_field,
    )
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

pub(crate) fn read_response(
    reader: &mut impl BufRead,
    on_field: Option<EventHandler<'_>>,
) -> io::Result<Response> {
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
    let mut event_stream = false;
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
        } else if name.eq_ignore_ascii_case("content-type") {
            event_stream = value
                .split(';')
                .next()
                .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("text/event-stream"));
        }
    }

    if let Some(on_field) = on_field
        && event_stream
        && (200..300).contains(&status)
    {
        if chunked {
            let mut body = BufReader::new(ChunkedBody::new(reader));
            read_events(&mut body, MAX_BODY_BYTES, on_field)?;
        } else if let Some(length) = content_length {
            let mut body = reader.take(length as u64);
            read_events(&mut body, MAX_BODY_BYTES, on_field)?;
        } else {
            read_events(reader, MAX_BODY_BYTES, on_field)?;
        }
        return Ok(Response {
            status,
            body: Vec::new(),
        });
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
    ChunkedBody::new(reader)
        .take(MAX_BODY_BYTES as u64 + 1)
        .read_to_end(&mut body)?;
    if body.len() > MAX_BODY_BYTES {
        return Err(malformed("body too large".to_string()));
    }
    Ok(body)
}

/// The body of a chunked response, decoded as it is read.
struct ChunkedBody<'a, R> {
    reader: &'a mut R,
    /// Bytes left in the chunk being read.
    left: usize,
    done: bool,
}

impl<'a, R: BufRead> ChunkedBody<'a, R> {
    fn new(reader: &'a mut R) -> Self {
        Self {
            reader,
            left: 0,
            done: false,
        }
    }
}

impl<R: BufRead> Read for ChunkedBody<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let line = read_line(self.reader)?;
            let size_text = line.split(';').next().unwrap_or_default().trim();
            let size = usize::from_str_radix(size_text, 16)
                .map_err(|_| malformed(format!("bad chunk size `{size_text}`")))?;
            if size == 0 {
                // Skip any trailers up to the blank line that ends the body.
                while !read_line(self.reader)?.trim_end().is_empty() {}
                self.done = true;
                return Ok(0);
            }
            self.left = size;
        }
        let wanted = buf.len().min(self.left);
        let read = self.reader.read(&mut buf[..wanted])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed mid-chunk",
            ));
        }
        self.left -= read;
        if self.left == 0 {
            // The line break that ends the chunk.
            read_line(self.reader)?;
        }
        Ok(read)
    }
}

/// Hands each `field: value` line of an event stream to `on_field`, until
/// the body ends, `on_field` returns false, or the body passes `limit`
/// bytes. Comments and blank lines between events are skipped.
fn read_events(
    body: &mut impl BufRead,
    limit: usize,
    on_field: EventHandler<'_>,
) -> io::Result<()> {
    let mut line = Vec::new();
    let mut total = 0;
    loop {
        line.clear();
        let read = body
            .by_ref()
            .take((limit - total + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        total += read;
        if total > limit {
            return Err(malformed("event stream too large".to_string()));
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() || text.starts_with(':') {
            continue;
        }
        let (field, value) = text.split_once(':').unwrap_or((text, ""));
        if !on_field(field, value.strip_prefix(' ').unwrap_or(value)) {
            return Ok(());
        }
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

    /// Reads a streamed answer, collecting the fields it hands over.
    fn stream_fields(raw: &[u8]) -> (Response, Vec<(String, String)>) {
        stream_fields_until(raw, usize::MAX)
    }

    /// Reads fields until `wanted` have arrived.
    fn stream_fields_until(raw: &[u8], wanted: usize) -> (Response, Vec<(String, String)>) {
        let server = serve(vec![raw.to_vec()]);
        let mut fields = Vec::new();
        let response = post_json_streaming(
            &server.endpoint,
            "/infill",
            &serde_json::json!({"stream": true}),
            Duration::from_secs(5),
            None,
            &mut |field, value| {
                fields.push((field.to_string(), value.to_string()));
                fields.len() < wanted
            },
        )
        .unwrap();
        (response, fields)
    }

    #[test]
    fn event_stream_can_split_a_character_and_finish_before_http_eof() {
        let mut raw = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        // Each byte in its own chunk, including the two bytes of é. No
        // zero-length chunk: the consumer stops at the final event.
        for byte in "data: café\n\ndata: done\n\n".bytes() {
            raw.extend_from_slice(b"1\r\n");
            raw.push(byte);
            raw.extend_from_slice(b"\r\n");
        }
        let mut events = Vec::new();
        read_response(
            &mut raw.as_slice(),
            Some(&mut |field, value| {
                assert_eq!(field, "data");
                events.push(value.to_string());
                value != "done"
            }),
        )
        .unwrap();
        assert_eq!(events, ["café", "done"]);
    }

    #[test]
    fn reads_event_streams_a_line_at_a_time() {
        let events = "data: {\"content\":\"a\"}\n\n: a comment\ndata:{\"content\":\"b\"}\r\n\nerror: bad\n\n";
        let (split_at, _) = events.char_indices().nth(9).unwrap();
        let (first, rest) = events.split_at(split_at);
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n{:x}\r\n{rest}\r\n0\r\n\r\n",
            first.len(),
            rest.len()
        );
        let (response, fields) = stream_fields(raw.as_bytes());
        assert_eq!(response.status, 200);
        assert!(response.body.is_empty());
        let fields: Vec<(&str, &str)> = fields
            .iter()
            .map(|(field, value)| (field.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            fields,
            [
                ("data", r#"{"content":"a"}"#),
                ("data", r#"{"content":"b"}"#),
                ("error", "bad"),
            ]
        );

        let sized = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 9\r\n\r\ndata: 1\n\ndata: 2\n";
        let (_, fields) = stream_fields(sized.as_bytes());
        assert_eq!(fields, [("data".to_string(), "1".to_string())]);
    }

    #[test]
    fn reading_an_event_stream_stops_once_it_has_heard_enough() {
        let open = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: 1\n\ndata: 2\n\ndata: 3\n\n";
        let (response, fields) = stream_fields_until(open.as_bytes(), 2);
        assert_eq!(response.status, 200);
        assert_eq!(
            fields,
            [
                ("data".to_string(), "1".to_string()),
                ("data".to_string(), "2".to_string())
            ]
        );
    }

    #[test]
    fn errors_come_back_whole_even_when_a_stream_was_asked_for() {
        let (response, fields) = stream_fields(&http_response(503, r#"{"error":"loading"}"#));
        assert_eq!(response.status, 503);
        assert_eq!(response.body, br#"{"error":"loading"}"#);
        assert!(fields.is_empty());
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
