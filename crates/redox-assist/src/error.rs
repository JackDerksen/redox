use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// Errors from starting, or talking to, a local completion server.
#[derive(Debug, thiserror::Error)]
pub enum AssistError {
    #[error("invalid endpoint `{endpoint}`: {reason}")]
    InvalidEndpoint {
        endpoint: String,
        reason: &'static str,
    },
    #[error("could not connect to {address}: {source}")]
    Connect {
        address: String,
        #[source]
        source: io::Error,
    },
    #[error("the completion server did not answer within {0:?}")]
    Timeout(Duration),
    #[error("request cancelled")]
    Cancelled,
    #[error("connection error: {0}")]
    Io(#[from] io::Error),
    #[error("malformed HTTP response: {0}")]
    MalformedResponse(String),
    #[error("server returned HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("unexpected response from the completion server: {0}")]
    Decode(String),
    #[error(
        "`{}` was not found; install llama.cpp (for example `brew install llama.cpp`) or set assist.server_path",
        executable.display()
    )]
    ServerNotFound { executable: PathBuf },
    #[error("could not start `{}`: {source}", executable.display())]
    ServerSpawn {
        executable: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("unknown model `{0}`; choose one of: {1}")]
    UnknownModel(String, String),
    #[error("Redox doesn't run this server (assist.managed is false), so choose its model there")]
    Unmanaged,
}
