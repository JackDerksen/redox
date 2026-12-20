//! End-to-end checks against a real llama-server, and a rough latency probe.
//!
//! Ignored by default. Either point at a server you started:
//!
//! ```text
//! llama-server --fim-qwen-1.5b-default -c 16384 -np 1
//! REDOX_ASSIST_ENDPOINT=http://127.0.0.1:8012 \
//!     cargo test -p redox-assist --test live_server -- --ignored --nocapture
//! ```
//!
//! or let Redox start one (downloads the model on first run):
//!
//! ```text
//! REDOX_ASSIST_MODEL=qwen3-coder-30b-a3b \
//!     cargo test -p redox-assist --test live_server -- --ignored --nocapture
//! ```

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use redox_assist::{
    Assist, AssistConfig, AssistStatus, RequestOutcome, SkipReason, Snapshot, Suggestion, Timings,
};
use redox_core::{Pos, TextBuffer};

const SOURCE: &str = "\
use std::collections::HashMap;

/// Counts how often each word appears.
pub fn word_counts(text: &str) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for word in text.split_whitespace() {
        *counts
    }
    counts
}

fn main() {
    let counts = word_counts(\"a b a\");
    println!(\"{counts:?}\");
}
";

fn live_assist() -> Option<Assist> {
    let mut config = AssistConfig {
        enabled: true,
        ..AssistConfig::default()
    };
    if let Ok(endpoint) = std::env::var("REDOX_ASSIST_ENDPOINT") {
        config.managed = false;
        config.endpoint = endpoint;
    } else if let Ok(model) = std::env::var("REDOX_ASSIST_MODEL") {
        config.model = model;
    } else {
        eprintln!("set REDOX_ASSIST_ENDPOINT or REDOX_ASSIST_MODEL to run this test");
        return None;
    }
    let mut assist = Assist::new(config).expect("valid config");
    assist.set_log_path(Some(std::env::temp_dir().join("redox-assist-live.log")));
    assist.start().expect("server starts");

    // A first run downloads the model, so allow plenty of time.
    let deadline = Instant::now() + Duration::from_secs(30 * 60);
    loop {
        match assist.status() {
            AssistStatus::Ready => return Some(assist),
            AssistStatus::Failed(message) => panic!("server failed: {message}"),
            _ => {}
        }
        assert!(Instant::now() < deadline, "server never became ready");
        thread::sleep(Duration::from_millis(250));
    }
}

fn snapshot(text: &str, cursor: Pos, version: u64) -> Snapshot {
    Snapshot {
        buffer_key: 1,
        version,
        path: Some(PathBuf::from("src/main.rs")),
        buffer: TextBuffer::from(text),
        cursor,
    }
}

fn answer(assist: &mut Assist, snapshot: &Snapshot) -> (Option<Suggestion>, Duration) {
    let started = Instant::now();
    match assist.request(snapshot) {
        RequestOutcome::Sent => {}
        RequestOutcome::Cached(suggestion) => return (Some(suggestion), started.elapsed()),
        RequestOutcome::Skipped(SkipReason::NothingToSuggest) => return (None, started.elapsed()),
        RequestOutcome::Skipped(reason) => panic!("request skipped: {reason:?}"),
    }
    let deadline = started + Duration::from_secs(120);
    // The first preview can arrive before the cache and timings are ready.
    let mut latest = None;
    while assist.is_busy() {
        latest = assist.poll().or(latest);
        assert!(Instant::now() < deadline, "no answer");
        thread::sleep(Duration::from_millis(1));
    }
    if let AssistStatus::Failed(message) = assist.status() {
        panic!("request failed: {message}");
    }
    (latest, started.elapsed())
}

fn report(
    label: &str,
    suggestion: &Option<Suggestion>,
    elapsed: Duration,
    timings: Option<Timings>,
) {
    let text = suggestion.as_ref().map(|s| s.text().to_string());
    match timings {
        Some(t) => eprintln!(
            "{label}: {elapsed:?} total; prompt {} new + {} cached tokens in {:.0} ms, \
             {} tokens generated in {:.0} ms -> {text:?}",
            t.prompt_tokens, t.cached_tokens, t.prompt_ms, t.predicted_tokens, t.predicted_ms
        ),
        None => eprintln!("{label}: {elapsed:?} -> {text:?}"),
    }
}

#[test]
#[ignore = "needs llama-server; see the module docs"]
fn suggests_code_and_reports_latency() {
    let Some(mut assist) = live_assist() else {
        return;
    };

    // Cold: the server has never seen this file. The cursor ends `*counts`.
    let line = 6;
    let end = SOURCE.lines().nth(line).unwrap().len();
    let cold = snapshot(SOURCE, Pos::new(line, end), 1);
    let (suggestion, elapsed) = answer(&mut assist, &cold);
    report("cold", &suggestion, elapsed, assist.last_timings());

    // Warm: the same file after typing a few characters, as when typing on
    // after ignoring a suggestion. Most of the prompt should come from cache.
    let mut typed = SOURCE.to_string();
    let offset = SOURCE
        .lines()
        .take(line)
        .map(|l| l.len() + 1)
        .sum::<usize>()
        + end;
    typed.insert_str(offset, ".en");
    let warm = snapshot(&typed, Pos::new(line, end + 3), 2);
    let (suggestion, elapsed) = answer(&mut assist, &warm);
    report("warm", &suggestion, elapsed, assist.last_timings());
    let timings = assist.last_timings().expect("llama-server reports timings");
    assert!(
        timings.cached_tokens > timings.prompt_tokens,
        "expected the prompt cache to be reused: {timings:?}"
    );

    // The same spot again comes from Redox's own cache.
    let started = Instant::now();
    let cached = assist.request(&warm);
    eprintln!("repeat: {:?} (cache)", started.elapsed());
    assert_eq!(
        cached,
        RequestOutcome::Cached(suggestion.expect("warm suggestion"))
    );
}
