//! Fake servers and backends for tests.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::backend::{Completion, CompletionBackend, CompletionRequest};
use crate::cancel::CancelToken;
use crate::error::AssistError;
use crate::http::Endpoint;

pub(crate) struct FakeServer {
    pub endpoint: Endpoint,
    handle: JoinHandle<Vec<String>>,
}

impl FakeServer {
    /// The raw requests the server received, once it has answered them all.
    pub fn requests(self) -> Vec<String> {
        self.handle.join().expect("fake server panicked")
    }
}

/// Answers one connection per response, in order.
pub(crate) fn serve(responses: Vec<Vec<u8>>) -> FakeServer {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = Endpoint::local(listener.local_addr().unwrap().port());
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let (mut stream, _) = listener.accept().unwrap();
            requests.push(read_request(&mut stream));
            let _ = stream.write_all(&response);
        }
        requests
    });
    FakeServer { endpoint, handle }
}

/// Accepts a connection, reads the request and never answers, until the
/// returned sender is dropped or five seconds pass.
pub(crate) fn silent_server() -> (Endpoint, Sender<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = Endpoint::local(listener.local_addr().unwrap().port());
    let (release, released) = mpsc::channel::<()>();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            read_request(&mut stream);
            let _ = released.recv_timeout(Duration::from_secs(5));
        }
    });
    (endpoint, release)
}

pub(crate) fn http_response(status: u16, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Some(value) = line
            .to_ascii_lowercase()
            .strip_prefix("content-length:")
            .map(|value| value.trim().to_string())
        {
            content_length = value.parse().unwrap_or(0);
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0; content_length];
    let _ = reader.read_exact(&mut body);
    head + &String::from_utf8_lossy(&body)
}

/// A backend that replies from a script and records what it was asked.
#[derive(Clone, Default)]
pub(crate) struct ScriptedBackend {
    pub replies: Arc<Mutex<VecDeque<Reply>>>,
    pub seen: Arc<Mutex<Vec<CompletionRequest>>>,
}

pub(crate) enum Reply {
    Text(&'static str),
    /// An answer the server stopped at a limit.
    CutShort(&'static str),
    Fail(&'static str),
    /// Block until cancelled.
    Hang,
    /// An answer arriving in these pieces, when the request asks for a
    /// stream. It ends early once the listener has heard enough.
    Stream(&'static [&'static str]),
    /// These pieces of an answer, then a wait until cancelled.
    StreamThenHang(&'static [&'static str]),
}

impl ScriptedBackend {
    pub fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies.into_iter().collect())),
            seen: Arc::default(),
        }
    }

    pub fn seen(&self) -> Vec<CompletionRequest> {
        self.seen.lock().unwrap().clone()
    }
}

impl CompletionBackend for ScriptedBackend {
    fn complete(
        &mut self,
        request: &CompletionRequest,
        cancel: &CancelToken,
    ) -> Result<Completion, AssistError> {
        self.complete_streaming(request, cancel, &mut |_| true)
    }

    fn complete_streaming(
        &mut self,
        request: &CompletionRequest,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Completion, AssistError> {
        self.seen.lock().unwrap().push(request.clone());
        let reply = self.replies.lock().unwrap().pop_front();
        if cancel.is_cancelled() {
            return Err(AssistError::Cancelled);
        }
        match reply {
            Some(Reply::Text(text)) => Ok(Completion {
                text: text.to_string(),
                cut_short: false,
                timings: None,
            }),
            Some(Reply::CutShort(text)) => Ok(Completion {
                text: text.to_string(),
                cut_short: true,
                timings: None,
            }),
            Some(Reply::Fail(message)) => Err(AssistError::Decode(message.to_string())),
            Some(Reply::Hang) => {
                while !cancel.is_cancelled() {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(AssistError::Cancelled)
            }
            Some(Reply::StreamThenHang(pieces)) => {
                let mut text = String::new();
                for piece in pieces {
                    text.push_str(piece);
                    if !progress(&text) {
                        return Ok(Completion {
                            text,
                            cut_short: true,
                            timings: None,
                        });
                    }
                }
                while !cancel.is_cancelled() {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(AssistError::Cancelled)
            }
            Some(Reply::Stream(pieces)) => {
                let mut text = String::new();
                for piece in pieces {
                    text.push_str(piece);
                    if request.stream && !progress(&text) {
                        return Ok(Completion {
                            text,
                            cut_short: true,
                            timings: None,
                        });
                    }
                }
                Ok(Completion {
                    text,
                    cut_short: false,
                    timings: None,
                })
            }
            None => Ok(Completion {
                text: String::new(),
                cut_short: false,
                timings: None,
            }),
        }
    }
}
