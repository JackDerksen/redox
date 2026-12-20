//! Runs completion requests off the UI thread.
//!
//! Only the newest request matters: submitting one drops any request still
//! waiting and cancels the one being answered, so a fast typist never queues
//! up work nobody will see. A streamed request also reports its answer line
//! by line, so the first lines can show while the rest is generated, and
//! stops as soon as the rest could not change the suggestion.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use crate::backend::{Completion, CompletionBackend, CompletionRequest};
use crate::cancel::CancelToken;
use crate::error::AssistError;
use crate::postprocess::completion_ended;

/// A request tagged so its answer can be matched up.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: u64,
    pub request: CompletionRequest,
}

/// The answer to a [`Job`]. Cancelled jobs send none.
#[derive(Debug)]
pub struct WorkerEvent {
    pub id: u64,
    pub result: Result<Completion, AssistError>,
    /// The answer so far of a streamed job, sent each time another line of
    /// it is complete. Its last line is unfinished, so it is marked cut
    /// short. The last event for a job is never partial.
    pub partial: bool,
}

#[derive(Default)]
struct Queue {
    pending: Option<Job>,
    current: Option<CancelToken>,
    closed: bool,
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

pub struct AssistWorker {
    shared: Shared,
    events: Receiver<WorkerEvent>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for AssistWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssistWorker").finish_non_exhaustive()
    }
}

impl AssistWorker {
    pub fn spawn(backend: Box<dyn CompletionBackend>) -> Result<Self, AssistError> {
        let shared = Shared::default();
        let (sender, events) = mpsc::channel();
        let thread_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("redox-assist".to_string())
            .spawn(move || run(backend, &thread_shared, &sender))?;
        Ok(Self {
            shared,
            events,
            handle: Some(handle),
        })
    }

    /// Queues `job`, replacing any job still waiting and cancelling the one
    /// in progress.
    pub fn submit(&self, job: Job) {
        let mut queue = lock(&self.shared.0);
        if let Some(token) = &queue.current {
            token.cancel();
        }
        queue.pending = Some(job);
        self.shared.1.notify_one();
    }

    /// Drops the waiting job and cancels the one in progress.
    pub fn cancel(&self) {
        let mut queue = lock(&self.shared.0);
        queue.pending = None;
        if let Some(token) = &queue.current {
            token.cancel();
        }
    }

    pub fn try_recv(&self) -> Option<WorkerEvent> {
        self.events.try_recv().ok()
    }
}

impl Drop for AssistWorker {
    fn drop(&mut self) {
        {
            let mut queue = lock(&self.shared.0);
            queue.closed = true;
            queue.pending = None;
            if let Some(token) = &queue.current {
                token.cancel();
            }
            self.shared.1.notify_one();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run(
    mut backend: Box<dyn CompletionBackend>,
    shared: &(Mutex<Queue>, Condvar),
    events: &Sender<WorkerEvent>,
) {
    let (queue_lock, wake) = shared;
    loop {
        let (job, token) = {
            let mut queue = lock(queue_lock);
            loop {
                if queue.closed {
                    return;
                }
                if let Some(job) = queue.pending.take() {
                    let token = CancelToken::new();
                    queue.current = Some(token.clone());
                    break (job, token);
                }
                queue = wake.wait(queue).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let mut lines_sent = 0;
        let result = backend.complete_streaming(&job.request, &token, &mut |text| {
            if token.is_cancelled() {
                return false;
            }
            let lines = text.matches('\n').count();
            if lines == lines_sent {
                return true;
            }
            lines_sent = lines;
            // The last event, sent below, carries the answer from here.
            if completion_ended(text, &job.request.context) {
                return false;
            }
            let _ = events.send(WorkerEvent {
                id: job.id,
                result: Ok(Completion {
                    text: text.to_string(),
                    cut_short: true,
                    timings: None,
                }),
                partial: true,
            });
            true
        });
        lock(queue_lock).current = None;
        if token.is_cancelled() || matches!(result, Err(AssistError::Cancelled)) {
            continue;
        }
        let event = WorkerEvent {
            id: job.id,
            result,
            partial: false,
        };
        if events.send(event).is_err() {
            return;
        }
    }
}

fn lock(mutex: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{CursorContext, LineMode};
    use crate::test_support::{Reply, ScriptedBackend};
    use std::time::{Duration, Instant};

    fn job(id: u64) -> Job {
        Job {
            id,
            request: CompletionRequest {
                path: "a.rs".to_string(),
                context: CursorContext {
                    input_prefix: String::new(),
                    prompt: format!("job {id}"),
                    line_suffix: String::new(),
                    input_suffix: String::new(),
                    next_lines: Vec::new(),
                    indent: 0,
                    mode: LineMode::Single,
                    loose_spaces: String::new(),
                },
                extras: Vec::new(),
                n_predict: 8,
                max_predict_ms: 100,
                stream: false,
            },
        }
    }

    fn wait_for_event(worker: &AssistWorker) -> WorkerEvent {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(event) = worker.try_recv() {
                return event;
            }
            assert!(Instant::now() < deadline, "no event from the worker");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn answers_a_job() {
        let worker =
            AssistWorker::spawn(Box::new(ScriptedBackend::new([Reply::Text("ok")]))).unwrap();
        worker.submit(job(1));
        let event = wait_for_event(&worker);
        assert_eq!(event.id, 1);
        assert_eq!(event.result.unwrap().text, "ok");
    }

    #[test]
    fn a_new_job_cancels_the_one_in_progress() {
        let backend = ScriptedBackend::new([Reply::Hang, Reply::Text("second")]);
        let seen = backend.clone();
        let worker = AssistWorker::spawn(Box::new(backend)).unwrap();
        worker.submit(job(1));
        let deadline = Instant::now() + Duration::from_secs(5);
        while seen.seen().is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        worker.submit(job(2));
        let event = wait_for_event(&worker);
        assert_eq!(event.id, 2, "the cancelled job sends nothing");
        assert_eq!(event.result.unwrap().text, "second");
    }

    #[test]
    fn a_streamed_job_reports_each_line_as_it_completes() {
        let backend = ScriptedBackend::new([Reply::Stream(&[
            "let a",
            " = 1;\nlet b",
            " = 2;\n",
            "let c",
        ])]);
        let worker = AssistWorker::spawn(Box::new(backend)).unwrap();
        let mut streamed = job(4);
        streamed.request.stream = true;
        worker.submit(streamed);
        let first = wait_for_event(&worker);
        assert!(first.partial);
        assert_eq!(first.result.unwrap().text, "let a = 1;\nlet b");
        let second = wait_for_event(&worker);
        assert!(second.partial);
        assert_eq!(second.result.unwrap().text, "let a = 1;\nlet b = 2;\n");
        let last = wait_for_event(&worker);
        assert!(
            !last.partial,
            "pieces that finish no line send nothing early"
        );
        assert_eq!(last.result.unwrap().text, "let a = 1;\nlet b = 2;\nlet c");
    }

    #[test]
    fn a_streamed_job_stops_once_the_rest_cannot_change_the_suggestion() {
        // The suggestion ends where the block its first line opens closes.
        let backend = ScriptedBackend::new([Reply::Stream(&[
            "x {\n",
            "    a();\n",
            "}\n",
            "\n",
            "fn next() {\n",
        ])]);
        let worker = AssistWorker::spawn(Box::new(backend)).unwrap();
        let mut streamed = job(5);
        streamed.request.stream = true;
        streamed.request.context.prompt = "fn ".to_string();
        streamed.request.context.mode = LineMode::Multi { max_lines: 8 };
        worker.submit(streamed);
        let mut texts = Vec::new();
        loop {
            let event = wait_for_event(&worker);
            let partial = event.partial;
            let completion = event.result.unwrap();
            texts.push(completion.text);
            if !partial {
                assert!(completion.cut_short, "a stream stopped early is cut short");
                break;
            }
        }
        assert_eq!(
            texts,
            [
                "x {\n",
                "x {\n    a();\n",
                "x {\n    a();\n}\n",
                "x {\n    a();\n}\n\n"
            ],
            "nothing is read past the line after the block"
        );
    }

    #[test]
    fn errors_are_reported() {
        let worker =
            AssistWorker::spawn(Box::new(ScriptedBackend::new([Reply::Fail("boom")]))).unwrap();
        worker.submit(job(3));
        let event = wait_for_event(&worker);
        assert!(matches!(event.result, Err(AssistError::Decode(_))));
    }

    #[test]
    fn dropping_the_worker_cancels_a_hung_request() {
        let backend = ScriptedBackend::new([Reply::Hang]);
        let seen = backend.clone();
        let worker = AssistWorker::spawn(Box::new(backend)).unwrap();
        worker.submit(job(1));
        while seen.seen().is_empty() {
            thread::sleep(Duration::from_millis(2));
        }
        let started = Instant::now();
        drop(worker);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
