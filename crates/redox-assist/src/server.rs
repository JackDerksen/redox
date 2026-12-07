//! Running `llama-server` as Redox's child process.
//!
//! The server loads (and on first use downloads) the model in the background.
//! A monitor thread watches `/health` until the model is ready, then watches
//! for the process exiting. The server is killed when [`ManagedServer`] drops.
//!
//! The server listens on localhost and, by default, accepts requests from any
//! web page's origin. Each launch therefore gets a random API key that only
//! Redox knows, so a page in the browser can't read prompts (your code) from
//! `/slots` or use the model. `/health` needs no key.
//!
//! Known gap: if Redox is killed outright (SIGKILL, a crash that skips drop),
//! the server keeps running until it is stopped by hand.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::AssistError;
use crate::http::{self, Endpoint};

/// Where the model's weights come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelSource {
    /// `repo:quant` on Hugging Face, downloaded by llama-server into the
    /// Hugging Face cache.
    HuggingFace(String),
    /// A local `.gguf` file.
    File(PathBuf),
}

/// How to start the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerLaunch {
    pub executable: PathBuf,
    pub model: ModelSource,
    pub ctx_size: u32,
    /// `None` picks a free port.
    pub port: Option<u16>,
    /// Where the server's output goes. `None` discards it.
    pub log_path: Option<PathBuf>,
    pub extra_args: Vec<String>,
}

impl ServerLaunch {
    /// llama-server's arguments, tuned for one editor talking to it:
    ///
    /// - one slot (`-np 1`), so every request reuses the same KV cache;
    /// - `--cache-reuse 256`, so the cache survives the context window
    ///   sliding as the cursor moves;
    /// - the batch sizes llama.cpp's own FIM presets use;
    /// - a fixed context window. `-c 0` would load the model's native window,
    ///   which for Qwen3-Coder costs more memory than the weights.
    pub fn args(&self, port: u16) -> Vec<String> {
        let mut args: Vec<String> = vec![
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
        ];
        match &self.model {
            ModelSource::HuggingFace(repo) => args.extend(["-hf".into(), repo.clone()]),
            ModelSource::File(path) => args.extend(["-m".into(), path.display().to_string()]),
        }
        args.extend(["-c".into(), self.ctx_size.to_string()]);
        args.extend(
            [
                "-np",
                "1",
                "-b",
                "1024",
                "-ub",
                "1024",
                "--cache-reuse",
                "256",
                "--no-webui",
            ]
            .map(String::from),
        );
        args.extend(self.extra_args.iter().cloned());
        args
    }
}

/// What the server is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    /// Starting up, downloading or loading the model.
    Starting,
    Ready,
    /// The process exited. Holds a short explanation.
    Exited(String),
}

/// A `llama-server` process owned by Redox.
pub struct ManagedServer {
    child: Arc<Mutex<Child>>,
    endpoint: Endpoint,
    state: Arc<Mutex<ServerState>>,
    stop: Arc<AtomicBool>,
    monitor: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ManagedServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedServer")
            .field("endpoint", &self.endpoint)
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

const STARTING_POLL: Duration = Duration::from_millis(250);
const READY_POLL: Duration = Duration::from_millis(500);
const POLL_STEP: Duration = Duration::from_millis(25);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(500);

impl ManagedServer {
    pub fn spawn(launch: &ServerLaunch) -> Result<Self, AssistError> {
        let port = match launch.port {
            Some(port) => port,
            None => free_port()?,
        };
        let (stdout, stderr) = match &launch.log_path {
            Some(path) => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let file = File::create(path)?;
                (Stdio::from(file.try_clone()?), Stdio::from(file))
            }
            None => (Stdio::null(), Stdio::null()),
        };
        let api_key = random_api_key();
        let child = Command::new(&launch.executable)
            .args(launch.args(port))
            // Last, so it wins over a key in `extra_args`.
            .args(["--api-key", api_key.as_str()])
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .map_err(|source| {
                let executable = launch.executable.clone();
                if source.kind() == io::ErrorKind::NotFound {
                    AssistError::ServerNotFound { executable }
                } else {
                    AssistError::ServerSpawn { executable, source }
                }
            })?;

        let endpoint = Endpoint::local(port).with_api_key(api_key);
        let child = Arc::new(Mutex::new(child));
        let state = Arc::new(Mutex::new(ServerState::Starting));
        let stop = Arc::new(AtomicBool::new(false));
        let monitor = {
            let child = Arc::clone(&child);
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            let endpoint = endpoint.clone();
            let log_path = launch.log_path.clone();
            thread::Builder::new()
                .name("redox-assist-server".to_string())
                .spawn(move || monitor(&child, &endpoint, &state, &stop, log_path.as_deref()))?
        };
        Ok(Self {
            child,
            endpoint,
            state,
            stop,
            monitor: Some(monitor),
        })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn state(&self) -> ServerState {
        lock(&self.state).clone()
    }

    /// Kills the server and waits for it to exit.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        {
            let mut child = lock(&self.child);
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        if let Some(monitor) = self.monitor.take() {
            let _ = monitor.join();
        }
    }
}

impl Drop for ManagedServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn monitor(
    child: &Mutex<Child>,
    endpoint: &Endpoint,
    state: &Mutex<ServerState>,
    stop: &AtomicBool,
    log_path: Option<&Path>,
) {
    let mut ready = false;
    while !stop.load(Ordering::SeqCst) {
        let exited = lock(child).try_wait();
        match exited {
            Ok(Some(status)) => {
                if !stop.load(Ordering::SeqCst) {
                    *lock(state) = ServerState::Exited(exit_message(status, log_path));
                }
                return;
            }
            Err(error) => {
                *lock(state) = ServerState::Exited(format!("llama-server: {error}"));
                return;
            }
            Ok(None) => {}
        }
        if !ready && probe(endpoint) == Probe::Ready {
            ready = true;
            *lock(state) = ServerState::Ready;
        }
        let mut waited = Duration::ZERO;
        let interval = if ready { READY_POLL } else { STARTING_POLL };
        while waited < interval && !stop.load(Ordering::SeqCst) {
            thread::sleep(POLL_STEP);
            waited += POLL_STEP;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    Ready,
    /// Answering, but still loading the model.
    Loading,
    Unreachable,
}

/// Asks llama-server's `/health`: 200 once the model is loaded, 503 before.
pub(crate) fn probe(endpoint: &Endpoint) -> Probe {
    match http::get(endpoint, "/health", HEALTH_TIMEOUT, None) {
        Ok(response) if response.status == 200 => Probe::Ready,
        Ok(_) => Probe::Loading,
        Err(_) => Probe::Unreachable,
    }
}

fn free_port() -> io::Result<u16> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

fn exit_message(status: ExitStatus, log_path: Option<&Path>) -> String {
    let mut message = format!("llama-server exited ({status})");
    if let Some(tail) = log_path.and_then(|path| last_lines(path, 3)) {
        message.push_str(": ");
        message.push_str(&tail);
    }
    message
}

/// The last `count` non-blank lines of a log, joined with ` / `.
fn last_lines(path: &Path, count: usize) -> Option<String> {
    const TAIL_BYTES: u64 = 4096;
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(count)..].join(" / ");
    (!tail.is_empty()).then_some(tail)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 128 unpredictable bits as hex. std's `RandomState` is seeded from the
/// operating system's randomness, which is plenty for a key that only has to
/// keep web pages out of a localhost server.
fn random_api_key() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    (0..2u8)
        .map(|round| {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u128(nanos);
            hasher.write_u32(std::process::id());
            hasher.write_u8(round);
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{http_response, serve};
    use std::time::Instant;

    fn launch(executable: &str, model: ModelSource) -> ServerLaunch {
        ServerLaunch {
            executable: PathBuf::from(executable),
            model,
            ctx_size: 16_384,
            port: Some(41_234),
            log_path: None,
            extra_args: vec!["--threads".into(), "4".into()],
        }
    }

    #[test]
    fn args_pin_the_context_window_and_one_slot() {
        let args = launch(
            "llama-server",
            ModelSource::HuggingFace("ggml-org/Qwen2.5-Coder-1.5B-Q8_0-GGUF:Q8_0".into()),
        )
        .args(8012);
        let joined = args.join(" ");
        assert_eq!(
            joined,
            "--host 127.0.0.1 --port 8012 -hf ggml-org/Qwen2.5-Coder-1.5B-Q8_0-GGUF:Q8_0 \
             -c 16384 -np 1 -b 1024 -ub 1024 --cache-reuse 256 --no-webui --threads 4"
        );
    }

    #[test]
    fn api_keys_are_long_and_never_repeat() {
        let first = random_api_key();
        assert_eq!(first.len(), 32);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(first, random_api_key());
    }

    #[cfg(unix)]
    #[test]
    fn the_server_gets_a_key_and_requests_carry_it() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("redox-assist-keyed-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-llama-server");
        let args_file = dir.join("args");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}'\nexec sleep 30\n",
                args_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut launch = launch("unused", ModelSource::File("m.gguf".into()));
        launch.executable = script;
        launch.port = None;
        launch.extra_args = vec!["--api-key".into(), "theirs".into()];
        let mut server = ManagedServer::spawn(&launch).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !args_file.exists() || fs::read_to_string(&args_file).unwrap().is_empty() {
            assert!(Instant::now() < deadline, "the script never ran");
            thread::sleep(Duration::from_millis(10));
        }
        let args = fs::read_to_string(&args_file).unwrap();
        server.shutdown();
        fs::remove_dir_all(&dir).unwrap();

        let key = args.trim().rsplit_once("--api-key ").unwrap().1;
        assert_eq!(key.len(), 32, "Redox's key comes last: {args}");
        assert_eq!(
            server.endpoint(),
            &Endpoint::local(server.endpoint().port()).with_api_key(key)
        );
    }

    #[test]
    fn args_use_a_local_file_when_given() {
        let args = launch("llama-server", ModelSource::File("/models/m.gguf".into())).args(1);
        let index = args.iter().position(|arg| arg == "-m").unwrap();
        assert_eq!(args[index + 1], "/models/m.gguf");
        assert!(!args.iter().any(|arg| arg == "-hf"));
    }

    #[test]
    fn a_missing_executable_says_how_to_install_llama_cpp() {
        let error = ManagedServer::spawn(&launch(
            "/definitely/not/llama-server",
            ModelSource::File("m.gguf".into()),
        ))
        .unwrap_err();
        assert!(
            matches!(error, AssistError::ServerNotFound { .. }),
            "{error:?}"
        );
        assert!(error.to_string().contains("brew install llama.cpp"));
    }

    #[cfg(unix)]
    #[test]
    fn notices_when_the_server_exits() {
        let mut server =
            ManagedServer::spawn(&launch("false", ModelSource::File("m.gguf".into()))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.state() == ServerState::Starting {
            assert!(Instant::now() < deadline, "exit not noticed");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(server.state(), ServerState::Exited(message) if message.contains("exited"))
        );
        server.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_kills_a_server_that_is_still_starting() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("redox-assist-sleeper-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-llama-server");
        fs::write(&script, "#!/bin/sh\nexec sleep 30\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut launch = launch("unused", ModelSource::File("m.gguf".into()));
        launch.executable = script;
        launch.port = None;
        let mut server = ManagedServer::spawn(&launch).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            server.state(),
            ServerState::Starting,
            "nothing answers /health"
        );

        let started = Instant::now();
        server.shutdown();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            matches!(lock(&server.child).try_wait(), Ok(Some(_))),
            "the process is gone"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn probe_reads_health_status() {
        let server = serve(vec![
            http_response(200, r#"{"status":"ok"}"#),
            http_response(503, r#"{"error":{"message":"Loading model"}}"#),
        ]);
        assert_eq!(probe(&server.endpoint), Probe::Ready);
        assert_eq!(probe(&server.endpoint), Probe::Loading);
        let endpoint = server.endpoint.clone();
        server.requests();
        assert_eq!(probe(&endpoint), Probe::Unreachable);
    }

    #[test]
    fn last_lines_reads_the_end_of_a_log() {
        let dir = std::env::temp_dir().join(format!("redox-assist-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("server.log");
        fs::write(&path, "one\n\ntwo\nthree\nfour\n").unwrap();
        assert_eq!(last_lines(&path, 2).as_deref(), Some("three / four"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
