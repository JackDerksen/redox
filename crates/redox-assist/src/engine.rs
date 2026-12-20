//! Non-blocking model requests and suggestion caching.
//! The frontend calls [`Assist::poll`] while [`Assist::is_busy`] is true.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use redox_core::{Pos, TextBuffer};

use crate::backend::{Api, Completion, CompletionBackend, CompletionRequest, HttpBackend, Timings};
use crate::chunks::ChunkRing;
use crate::config::AssistConfig;
use crate::context::{
    BLOCK_ALLOWANCE, ContextLimits, CursorContext, LineMode, cache_key, cursor_context,
};
use crate::error::AssistError;
use crate::exclude::ExcludeList;
use crate::fim::FimTemplate;
use crate::fix::{Fix, FixPlan, FixTarget, plan_fix};
use crate::http::Endpoint;
use crate::models::{self, ModelSpec};
use crate::postprocess::{
    brackets_typed_over, finish_completion, finish_partial_completion, fit_to_spaces,
};
use crate::server::{ManagedServer, ModelSource, ServerLaunch, ServerState};
use crate::suggestion::{Suggestion, SuggestionCache};
use crate::worker::{AssistWorker, Job};

const CACHE_ENTRIES: usize = 256;
const FALLBACK_CTX_SIZE: u32 = 16_384;

/// A buffer at the moment a suggestion is asked for.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// Identifies the buffer, for example `BufferId::get()`.
    pub buffer_key: u64,
    /// The buffer's edit version. The suggestion only applies to it.
    pub version: u64,
    /// The path the model sees; relative to the project reads best. `None`
    /// for a buffer that was never saved.
    pub path: Option<PathBuf>,
    /// A clone of the buffer; cloning shares the underlying rope.
    pub buffer: TextBuffer,
    pub cursor: Pos,
}

/// What the status bar should say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssistStatus {
    /// Not started.
    Off,
    /// Stopped after sitting idle; the next request starts it again.
    Sleeping,
    /// The server is starting, downloading the model or loading it.
    Starting,
    Ready,
    /// The server or the last request failed. Requests are still tried, and
    /// a success clears this.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestOutcome {
    /// Answered from the cache: show it now.
    Cached(Suggestion),
    /// Sent. The answer arrives through [`Assist::poll`].
    Sent,
    Skipped(SkipReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    Disabled,
    /// Not started, or the model is still loading.
    NotReady,
    /// The file matches `assist.exclude`.
    Excluded,
    /// The cursor is mid-word or in front of code.
    NotHere,
    /// The model already had nothing to suggest at this exact spot.
    NothingToSuggest,
    /// A warm-up or prefetch would cancel a real request.
    Busy,
    /// A prefetch found the answer already cached.
    Known,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixOutcome {
    Found(Fix),
    NotFound,
}

impl FixOutcome {
    pub fn fix(self) -> Option<Fix> {
        match self {
            Self::Found(fix) => Some(fix),
            Self::NotFound => None,
        }
    }
}

/// Why a request was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// Shows the answer when it arrives.
    Show,
    /// Caches the prompt on the server; generates nothing.
    Warm,
    /// Caches the answer for a spot the cursor may reach next.
    Prefetch,
    /// Rewrites lines; kept as a [`Fix`] if the answer is one.
    Fix,
}

#[derive(Debug)]
struct InFlight {
    id: u64,
    buffer_key: u64,
    version: u64,
    anchor: Pos,
    cache_key: u64,
    context: CursorContext,
    purpose: Purpose,
    // Keep the latest cumulative stream update until a prefetch becomes visible.
    partial: Option<Completion>,
    fix: Option<FixPlan>,
    /// A fix's first answer, kept while its confirmation is asked.
    fix_answer: Option<Option<String>>,
}

#[derive(Debug)]
pub struct Assist {
    config: AssistConfig,
    model: Option<&'static ModelSpec>,
    template: FimTemplate,
    limits: ContextLimits,
    exclude: ExcludeList,
    ring: ChunkRing,
    cache: SuggestionCache,
    log_path: Option<PathBuf>,
    worker: Option<AssistWorker>,
    server: Option<ManagedServer>,
    in_flight: Option<InFlight>,
    fix_outcome: Option<FixOutcome>,
    next_id: u64,
    failure: Option<String>,
    last_timings: Option<Timings>,
    last_used: Instant,
    asleep: bool,
}

impl Assist {
    /// Validate the configuration without starting the model.
    pub fn new(config: AssistConfig) -> Result<Self, AssistError> {
        config.validate()?;
        let model = models::model(&config.model);
        let template = config
            .template
            .or(model.map(|spec| spec.template))
            .unwrap_or(FimTemplate::Qwen);
        let limits = ContextLimits {
            prefix_lines: config.prefix_lines,
            suffix_lines: config.suffix_lines,
            max_lines: config.line_limit(),
            ..ContextLimits::default()
        };
        Ok(Self {
            model,
            template,
            limits,
            exclude: ExcludeList::new(&config.exclude),
            ring: ChunkRing::new(config.ring_chunks, config.chunk_lines),
            cache: SuggestionCache::new(CACHE_ENTRIES),
            log_path: None,
            worker: None,
            server: None,
            in_flight: None,
            fix_outcome: None,
            next_id: 0,
            failure: None,
            last_timings: None,
            last_used: Instant::now(),
            asleep: false,
            config,
        })
    }

    pub fn config(&self) -> &AssistConfig {
        &self.config
    }

    /// The built-in model in use, if `config.model` names one.
    pub fn model(&self) -> Option<&'static ModelSpec> {
        self.model
    }

    /// How long typing should pause before [`Assist::request`].
    pub fn debounce(&self) -> Duration {
        Duration::from_millis(self.config.debounce_ms)
    }

    /// Where a managed server writes its output. Takes effect on the next
    /// start.
    pub fn set_log_path(&mut self, path: Option<PathBuf>) {
        self.log_path = path;
    }

    /// Starts the managed server (or connects to `endpoint`) and the worker.
    /// Returns while the model is still loading; see [`Assist::status`]. A
    /// failure is also kept for [`Assist::status`].
    pub fn start(&mut self) -> Result<(), AssistError> {
        let result = self.try_start();
        if let Err(error) = &result {
            self.failure = Some(error.to_string());
        }
        result
    }

    fn try_start(&mut self) -> Result<(), AssistError> {
        if self.worker.is_some() {
            return Ok(());
        }
        let endpoint = if self.config.managed {
            let server = ManagedServer::spawn(&self.server_launch())?;
            let endpoint = server.endpoint().clone();
            self.server = Some(server);
            endpoint
        } else {
            Endpoint::parse(&self.config.endpoint)?
        };
        let backend = HttpBackend::new(
            endpoint,
            self.config.api,
            self.template,
            self.config.model.clone(),
            Duration::from_millis(self.config.request_timeout_ms),
        );
        self.start_with_backend(Box::new(backend))
    }

    /// Starts with a backend of the caller's choosing and no managed server.
    pub fn start_with_backend(
        &mut self,
        backend: Box<dyn CompletionBackend>,
    ) -> Result<(), AssistError> {
        self.worker = Some(AssistWorker::spawn(backend)?);
        self.asleep = false;
        self.failure = None;
        self.last_used = Instant::now();
        Ok(())
    }

    /// Stops everything and starts again, clearing any failure. Use it after
    /// the server exits, or to apply a changed log path.
    pub fn restart(&mut self) -> Result<(), AssistError> {
        self.stop();
        self.failure = None;
        self.start()
    }

    /// Cancels any request and stops the worker and the managed server.
    pub fn stop(&mut self) {
        self.in_flight = None;
        self.fix_outcome = None;
        self.last_timings = None;
        // The worker first, so its request fails fast rather than on a
        // server that is being killed.
        self.worker = None;
        self.server = None;
        self.asleep = false;
    }

    /// Turns suggestions on, starting the server, or off, stopping it.
    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), AssistError> {
        self.config.enabled = enabled;
        if enabled {
            self.start()
        } else {
            self.stop();
            self.failure = None;
            Ok(())
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// Switches to another model: a built-in id, or a Hugging Face
    /// `repo:quant`. The running server stops first, since two models never
    /// share memory, and the new one starts when suggestions are on. Its first
    /// start downloads it.
    pub fn set_model(&mut self, model: &str) -> Result<(), AssistError> {
        if !self.config.managed {
            return Err(AssistError::Unmanaged);
        }
        let config = AssistConfig {
            model: model.to_string(),
            model_path: None,
            template: None,
            ..self.config.clone()
        };
        config.validate()?;
        self.stop();
        self.model = models::model(&config.model);
        self.template = self.model.map_or(FimTemplate::Qwen, |spec| spec.template);
        self.config = config;
        // Answers from the old model would come back from the cache.
        self.cache = SuggestionCache::new(CACHE_ENTRIES);
        self.failure = None;
        if self.config.enabled {
            self.start()
        } else {
            Ok(())
        }
    }

    /// Switches between suggestions of several lines and of one. An answer
    /// still on its way was asked for under the old setting, so it is dropped.
    pub fn set_multiline(&mut self, multiline: bool) {
        self.config.multiline = multiline;
        self.limits.max_lines = self.config.line_limit();
        self.cancel();
    }

    pub fn is_multiline(&self) -> bool {
        self.limits.max_lines > 1
    }

    /// The managed server exited and needs an explicit restart.
    pub fn needs_restart(&self) -> bool {
        self.server
            .as_ref()
            .is_some_and(|server| matches!(server.state(), ServerState::Exited(_)))
    }

    pub fn status(&self) -> AssistStatus {
        if self.worker.is_none() {
            return match (&self.failure, self.asleep) {
                (Some(message), _) => AssistStatus::Failed(message.clone()),
                (None, true) => AssistStatus::Sleeping,
                (None, false) => AssistStatus::Off,
            };
        }
        match self.server.as_ref().map(ManagedServer::state) {
            Some(ServerState::Starting) => return AssistStatus::Starting,
            Some(ServerState::Exited(message)) => return AssistStatus::Failed(message),
            Some(ServerState::Ready) | None => {}
        }
        match &self.failure {
            Some(message) => AssistStatus::Failed(message.clone()),
            None => AssistStatus::Ready,
        }
    }

    /// Reuse a matching prefetch or replace the previous request.
    pub fn request(&mut self, snapshot: &Snapshot) -> RequestOutcome {
        self.send(snapshot, Purpose::Show)
    }

    /// Prime the prompt cache while idle. Fall back to the end of the line
    /// if the cursor is outside a valid completion position.
    pub fn warm(&mut self, snapshot: &Snapshot) -> RequestOutcome {
        if self.is_busy() {
            return RequestOutcome::Skipped(SkipReason::Busy);
        }
        self.send(snapshot, Purpose::Warm)
    }

    /// Predict a future cursor position while idle. A matching [`Assist::request`]
    /// can reuse the stream before it finishes.
    pub fn prefetch(&mut self, snapshot: &Snapshot) -> RequestOutcome {
        if self.is_busy() {
            return RequestOutcome::Skipped(SkipReason::Busy);
        }
        self.send(snapshot, Purpose::Prefetch)
    }

    /// Replace the current request with a fix. After [`Assist::poll`],
    /// collect the result with [`Assist::take_fix`].
    pub fn request_fix(&mut self, snapshot: &Snapshot, target: &FixTarget) -> RequestOutcome {
        if let Some(skipped) = self.refusal(snapshot) {
            return RequestOutcome::Skipped(skipped);
        }
        let path = display_path(snapshot.path.as_deref());
        let Some((context, plan)) = plan_fix(&snapshot.buffer, &path, target, &self.limits) else {
            return RequestOutcome::Skipped(SkipReason::NotHere);
        };
        let Some(worker) = &self.worker else {
            return RequestOutcome::Skipped(SkipReason::NotReady);
        };
        self.last_used = Instant::now();
        let id = self.next_id;
        self.next_id += 1;
        worker.submit(Job {
            id,
            request: CompletionRequest {
                path,
                context: context.clone(),
                extras: if self.config.extra_context {
                    self.ring.chunks()
                } else {
                    Vec::new()
                },
                n_predict: self.config.n_predict,
                max_predict_ms: self.config.max_predict_ms,
                stream: false,
            },
        });
        self.fix_outcome = None;
        self.in_flight = Some(InFlight {
            id,
            buffer_key: snapshot.buffer_key,
            version: snapshot.version,
            anchor: snapshot.cursor,
            cache_key: 0,
            context,
            purpose: Purpose::Fix,
            fix: Some(plan),
            partial: None,
            fix_answer: None,
        });
        RequestOutcome::Sent
    }

    /// What the last [`Assist::request_fix`] came to, once its answer has
    /// been polled. A fix request cancelled by another request comes to
    /// nothing.
    pub fn take_fix(&mut self) -> Option<FixOutcome> {
        self.fix_outcome.take()
    }

    /// True while a fix request is waiting for its answer.
    pub fn is_fixing(&self) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|in_flight| in_flight.purpose == Purpose::Fix)
    }

    /// Why a request can't go out now, if it can't.
    fn refusal(&mut self, snapshot: &Snapshot) -> Option<SkipReason> {
        if !self.config.enabled {
            return Some(SkipReason::Disabled);
        }
        if self.asleep {
            // A failure is kept for status().
            let _ = self.start();
            return Some(SkipReason::NotReady);
        }
        if !self.can_send() {
            return Some(SkipReason::NotReady);
        }
        snapshot
            .path
            .as_deref()
            .is_some_and(|path| self.exclude.matches(path))
            .then_some(SkipReason::Excluded)
    }

    fn send(&mut self, snapshot: &Snapshot, purpose: Purpose) -> RequestOutcome {
        if let Some(skipped) = self.refusal(snapshot) {
            return RequestOutcome::Skipped(skipped);
        }
        let context =
            cursor_context(&snapshot.buffer, snapshot.cursor, &self.limits).or_else(|| {
                let line_end = Pos::new(snapshot.cursor.line, usize::MAX);
                (purpose == Purpose::Warm)
                    .then(|| cursor_context(&snapshot.buffer, line_end, &self.limits))
                    .flatten()
            });
        let Some(context) = context else {
            return RequestOutcome::Skipped(SkipReason::NotHere);
        };
        self.last_used = Instant::now();
        let path = display_path(snapshot.path.as_deref());
        let key = cache_key(&path, &context);
        match purpose {
            Purpose::Show => {
                if let Some(text) = self.cache.get(key) {
                    self.cancel();
                    if text.is_empty() {
                        return RequestOutcome::Skipped(SkipReason::NothingToSuggest);
                    }
                    return RequestOutcome::Cached(placed(
                        &text,
                        &context,
                        snapshot.buffer_key,
                        snapshot.version,
                        snapshot.cursor,
                    ));
                }
                if let Some(in_flight) = self.in_flight.as_mut()
                    && in_flight.purpose == Purpose::Prefetch
                    && in_flight.cache_key == key
                {
                    in_flight.purpose = Purpose::Show;
                    in_flight.buffer_key = snapshot.buffer_key;
                    in_flight.version = snapshot.version;
                    in_flight.anchor = snapshot.cursor;
                    return RequestOutcome::Sent;
                }
            }
            Purpose::Prefetch => {
                if self.cache.get(key).is_some() {
                    return RequestOutcome::Skipped(SkipReason::Known);
                }
            }
            Purpose::Warm | Purpose::Fix => {}
        }
        let Some(worker) = &self.worker else {
            return RequestOutcome::Skipped(SkipReason::NotReady);
        };
        let id = self.next_id;
        self.next_id += 1;
        // A prefetch may be taken over by a request to show it.
        let stream = matches!(context.mode, LineMode::Multi { .. })
            && matches!(purpose, Purpose::Show | Purpose::Prefetch);
        // Only native llama-server routes enforce the generation time
        // budget. Keep the configured token cap on compatible endpoints.
        let allowance = if stream && self.config.api != Api::OpenAi {
            BLOCK_ALLOWANCE
        } else {
            1
        };
        worker.submit(Job {
            id,
            request: CompletionRequest {
                path,
                context: context.clone(),
                extras: if self.config.extra_context {
                    self.ring.chunks()
                } else {
                    Vec::new()
                },
                n_predict: if purpose == Purpose::Warm {
                    0
                } else {
                    self.config.n_predict.saturating_mul(allowance)
                },
                max_predict_ms: self
                    .config
                    .max_predict_ms
                    .saturating_mul(u64::from(allowance)),
                stream,
            },
        });
        self.in_flight = Some(InFlight {
            id,
            buffer_key: snapshot.buffer_key,
            version: snapshot.version,
            anchor: snapshot.cursor,
            cache_key: key,
            context,
            purpose,
            fix: None,
            partial: None,
            fix_answer: None,
        });
        RequestOutcome::Sent
    }

    fn can_send(&self) -> bool {
        self.worker.is_some()
            && self
                .server
                .as_ref()
                .is_none_or(|server| server.state() == ServerState::Ready)
    }

    /// Return the latest complete lines from the active request. Each
    /// stream update includes previous lines and keeps the original anchor.
    pub fn poll(&mut self) -> Option<Suggestion> {
        let mut ready = None;
        while let Some(event) = self.worker.as_ref().and_then(AssistWorker::try_recv) {
            let Some(flight) = self.in_flight.as_mut().filter(|f| f.id == event.id) else {
                continue;
            };
            if event.partial {
                flight.partial = event.result.ok();
                continue;
            }
            let Some(in_flight) = self.in_flight.take() else {
                continue;
            };
            match event.result {
                Ok(completion) => {
                    self.failure = None;
                    // Keep timings specific to foreground requests.
                    if matches!(in_flight.purpose, Purpose::Show | Purpose::Fix) {
                        self.last_timings = completion.timings;
                    }
                    if in_flight.purpose == Purpose::Warm {
                        continue;
                    }
                    if in_flight.fix.is_some() {
                        self.fix_answered(in_flight, &completion);
                        continue;
                    }
                    let text = finish_completion(&completion, &in_flight.context);
                    // Cache empty answers to avoid repeated requests at the same spot.
                    self.cache
                        .insert(in_flight.cache_key, text.clone().unwrap_or_default());
                    if in_flight.purpose == Purpose::Prefetch {
                        continue;
                    }
                    if let Some(text) = text {
                        ready = Some(placed(
                            &text,
                            &in_flight.context,
                            in_flight.buffer_key,
                            in_flight.version,
                            in_flight.anchor,
                        ));
                    }
                }
                Err(AssistError::Cancelled) => {}
                Err(error) => self.failure = Some(error.to_string()),
            }
        }
        if let Some(flight) = &mut self.in_flight
            && flight.purpose == Purpose::Show
            && let Some(completion) = flight.partial.take()
            && let Some(text) = finish_partial_completion(&completion, &flight.context)
        {
            return Some(placed(
                &text,
                &flight.context,
                flight.buffer_key,
                flight.version,
                flight.anchor,
            ));
        }
        ready
    }

    /// Takes a fix request's answer: sends the request that confirms typos
    /// after the first answer, if the fix needs one, and otherwise makes the
    /// fix.
    fn fix_answered(&mut self, in_flight: InFlight, completion: &Completion) {
        let answer = finish_completion(completion, &in_flight.context);
        let confirm = in_flight
            .fix_answer
            .is_none()
            .then(|| in_flight.fix.as_ref().and_then(FixPlan::confirmation))
            .flatten()
            .cloned();
        if let (Some(blind), Some(plan), Some(worker)) =
            (confirm, in_flight.fix.as_ref(), self.worker.as_ref())
        {
            let id = self.next_id;
            self.next_id += 1;
            worker.submit(Job {
                id,
                request: CompletionRequest {
                    path: plan.path.clone(),
                    context: blind.clone(),
                    extras: if self.config.extra_context {
                        self.ring.chunks()
                    } else {
                        Vec::new()
                    },
                    n_predict: self.config.n_predict,
                    max_predict_ms: self.config.max_predict_ms,
                    stream: false,
                },
            });
            self.in_flight = Some(InFlight {
                id,
                context: blind,
                fix_answer: Some(answer),
                ..in_flight
            });
            return;
        }
        let Some(plan) = &in_flight.fix else {
            return;
        };
        let (first, blind) = match &in_flight.fix_answer {
            Some(first) => (first.as_deref(), answer.as_deref()),
            None => (answer.as_deref(), None),
        };
        self.fix_outcome = Some(
            plan.finish(
                first,
                blind,
                &in_flight.context,
                in_flight.buffer_key,
                in_flight.version,
            )
            .map_or(FixOutcome::NotFound, FixOutcome::Found),
        );
    }

    /// Cancels the request in flight, if any.
    pub fn cancel(&mut self) {
        if let Some(worker) = &self.worker {
            worker.cancel();
        }
        self.in_flight = None;
    }

    /// Cancel visible suggestions on cursor movement. A prefetch may still match.
    pub fn cancel_request(&mut self) {
        if self
            .in_flight
            .as_ref()
            .is_some_and(|in_flight| in_flight.purpose == Purpose::Show)
        {
            self.cancel();
        }
    }

    /// Foreground work only. Warm-ups and prefetches stay out of the UI.
    pub fn is_generating(&self) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|job| matches!(job.purpose, Purpose::Show | Purpose::Fix))
    }

    /// Keep polling while any request is in flight.
    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Timings of the last answer, for a performance overlay.
    pub fn last_timings(&self) -> Option<Timings> {
        self.last_timings
    }

    /// Remembers code around `line` of `buffer` as context for later
    /// requests. Call it when leaving a buffer, and after a yank or save.
    pub fn observe(&mut self, path: &Path, buffer: &TextBuffer, line: usize) -> bool {
        if !self.config.extra_context || self.exclude.matches(path) {
            return false;
        }
        self.ring.observe(&display_path(Some(path)), buffer, line)
    }

    /// Stops a managed server that has sat idle past
    /// `assist.idle_shutdown_secs`. The next request starts it again.
    pub fn maintain(&mut self, now: Instant) {
        let idle = self.config.idle_shutdown_secs;
        if idle == 0 || self.server.is_none() || self.is_busy() {
            return;
        }
        if now.saturating_duration_since(self.last_used) >= Duration::from_secs(idle) {
            self.stop();
            self.asleep = true;
        }
    }

    fn server_launch(&self) -> ServerLaunch {
        let model = match (&self.config.model_path, self.model) {
            (Some(path), _) => ModelSource::File(path.clone()),
            (None, Some(spec)) => ModelSource::HuggingFace(spec.hf_arg()),
            (None, None) => ModelSource::HuggingFace(self.config.model.clone()),
        };
        ServerLaunch {
            executable: self.config.server_path.clone(),
            model,
            ctx_size: self
                .config
                .ctx_size
                .or(self.model.map(|spec| spec.ctx_size))
                .unwrap_or(FALLBACK_CTX_SIZE),
            port: None,
            log_path: self.log_path.clone(),
            extra_args: self.config.server_args.clone(),
        }
    }
}

impl Drop for Assist {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A suggestion from a cleaned answer, replacing whatever loose spaces before
/// the cursor the answer didn't keep, and typing over the closing brackets
/// after it that the answer closes itself.
fn placed(
    text: &str,
    context: &CursorContext,
    buffer_key: u64,
    version: u64,
    anchor: Pos,
) -> Suggestion {
    let (text, replaced) = fit_to_spaces(text, &context.loose_spaces);
    let over = brackets_typed_over(&text, &context.line_suffix);
    Suggestion::new(buffer_key, version, anchor, text)
        .replacing(replaced)
        .typing_over(over)
}

fn display_path(path: Option<&Path>) -> String {
    path.map_or_else(
        || "untitled".to_string(),
        |path| path.to_string_lossy().replace('\\', "/"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::LineMode;
    use crate::fix::FixKind;
    use crate::test_support::{Reply, ScriptedBackend};
    use std::thread;

    fn config() -> AssistConfig {
        AssistConfig {
            enabled: true,
            managed: false,
            ..AssistConfig::default()
        }
    }

    fn started(replies: Vec<Reply>) -> (Assist, ScriptedBackend) {
        let backend = ScriptedBackend::new(replies);
        let mut assist = Assist::new(config()).unwrap();
        assist
            .start_with_backend(Box::new(backend.clone()))
            .unwrap();
        (assist, backend)
    }

    fn snapshot(text: &str, cursor: Pos) -> Snapshot {
        Snapshot {
            buffer_key: 1,
            version: 3,
            path: Some(PathBuf::from("src/main.rs")),
            buffer: TextBuffer::from(text),
            cursor,
        }
    }

    fn settle(assist: &mut Assist) -> Option<Suggestion> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut latest = None;
        while assist.is_busy() {
            latest = assist.poll().or(latest);
            assert!(Instant::now() < deadline, "no answer");
            thread::sleep(Duration::from_millis(2));
        }
        latest
    }

    #[test]
    fn asks_cleans_and_caches() {
        let (mut assist, backend) = started(vec![Reply::Text("42;   \n")]);
        let snap = snapshot("let x = ", Pos::new(0, 8));
        assert_eq!(assist.request(&snap), RequestOutcome::Sent);
        let suggestion = settle(&mut assist).unwrap();
        assert_eq!(suggestion.text(), "42;");
        assert!(suggestion.applies_at(1, 3, Pos::new(0, 8)));

        match assist.request(&snap) {
            RequestOutcome::Cached(cached) => assert_eq!(cached.text(), "42;"),
            other => panic!("expected a cache hit, got {other:?}"),
        }
        assert_eq!(backend.seen().len(), 1);
        assert_eq!(assist.status(), AssistStatus::Ready);
    }

    #[test]
    fn a_prefetch_without_a_closer_cannot_swallow_an_auto_pair() {
        let (mut assist, backend) = started(vec![Reply::Text("x);"), Reply::Text("y);")]);
        let bare = snapshot("foo(", Pos::new(0, 4));
        let paired = snapshot("foo()", Pos::new(0, 4));
        assert_eq!(assist.prefetch(&bare), RequestOutcome::Sent);
        assert_eq!(assist.request(&paired), RequestOutcome::Sent);
        let suggestion = settle(&mut assist).unwrap();
        assert_eq!(suggestion.consumed(), 1);
        // The worker may have been cancelled before it picked up the first job.
        assert_eq!(backend.seen().last().unwrap().context.line_suffix, ")");
        assert_eq!(assist.request(&bare), RequestOutcome::Sent);
    }

    #[test]
    fn suggests_several_lines_only_while_multiline_is_on() {
        let (mut assist, backend) = started(vec![
            Reply::Text("a();\n    b();"),
            Reply::Text("a();\n    b();"),
        ]);
        let snap = snapshot("fn main() {\n    \n}\n", Pos::new(1, 4));
        assert!(assist.is_multiline());
        assert_eq!(assist.request(&snap), RequestOutcome::Sent);
        assert_eq!(settle(&mut assist).unwrap().text(), "a();\n    b();");

        // The one-line answer is its own cache entry, so the model is asked again.
        assist.set_multiline(false);
        assert!(!assist.is_multiline());
        assert_eq!(assist.request(&snap), RequestOutcome::Sent);
        assert_eq!(settle(&mut assist).unwrap().text(), "a();");
        let seen = backend.seen();
        assert_eq!(seen[0].context.mode, LineMode::Multi { max_lines: 8 });
        assert_eq!(seen[1].context.mode, LineMode::Single);

        assist.set_multiline(true);
        match assist.request(&snap) {
            RequestOutcome::Cached(cached) => assert_eq!(cached.text(), "a();\n    b();"),
            other => panic!("expected a cache hit, got {other:?}"),
        }
    }

    #[test]
    fn several_lines_show_as_they_arrive() {
        let (mut assist, backend) = started(vec![
            Reply::StreamThenHang(&["a();\n", "    b", "();\n    c"]),
            Reply::Stream(&["x();\n", "    y();"]),
        ]);
        let snap = snapshot("fn main() {\n    \n}\n", Pos::new(1, 4));
        assert_eq!(assist.request(&snap), RequestOutcome::Sent);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut shown = Vec::new();
        while shown.last().map(String::as_str) != Some("a();\n    b();") {
            if let Some(suggestion) = assist.poll() {
                assert!(suggestion.applies_at(1, 3, Pos::new(1, 4)));
                shown.push(suggestion.text().to_string());
            }
            assert!(Instant::now() < deadline, "only {shown:?} arrived");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            shown
                .iter()
                .all(|text| text == "a();" || text == "a();\n    b();"),
            "an unfinished line never shows: {shown:?}"
        );
        assert!(assist.is_busy(), "the rest is still on its way");
        assert!(backend.seen()[0].stream);

        // The finished answer arrives the same way, and is the one cached.
        let other = snapshot("fn main() {\n    \n\n}\n", Pos::new(1, 4));
        assert_eq!(assist.request(&other), RequestOutcome::Sent);
        assert_eq!(settle(&mut assist).unwrap().text(), "x();\n    y();");
        match assist.request(&other) {
            RequestOutcome::Cached(cached) => assert_eq!(cached.text(), "x();\n    y();"),
            outcome => panic!("expected a cache hit, got {outcome:?}"),
        }
        assert!(
            !matches!(assist.request(&snap), RequestOutcome::Cached(_)),
            "a cancelled stream caches nothing"
        );
    }

    #[test]
    fn one_line_requests_and_fixes_are_not_streamed() {
        let (mut assist, backend) = started(vec![Reply::Text("42;")]);
        assist.set_multiline(false);
        assist.request(&snapshot("let x = ", Pos::new(0, 8)));
        settle(&mut assist);
        assert!(!backend.seen()[0].stream);
    }

    #[test]
    fn streamed_requests_have_room_to_finish_a_block() {
        let (mut assist, backend) = started(vec![Reply::Text("a();"), Reply::Text("42;")]);
        let snap = snapshot("fn main() {\n    \n}\n", Pos::new(1, 4));
        assist.request(&snap);
        settle(&mut assist);
        assist.set_multiline(false);
        assist.request(&snapshot("let x = ", Pos::new(0, 8)));
        settle(&mut assist);
        let seen = backend.seen();
        let defaults = AssistConfig::default();
        let allowance = BLOCK_ALLOWANCE;
        assert_eq!(seen[0].n_predict, defaults.n_predict * allowance);
        assert_eq!(
            seen[0].max_predict_ms,
            defaults.max_predict_ms * u64::from(allowance)
        );
        assert_eq!(seen[1].n_predict, defaults.n_predict);
        assert_eq!(seen[1].max_predict_ms, defaults.max_predict_ms);

        // OpenAI-style servers stream but keep the usual token budget.
        let backend = ScriptedBackend::new([Reply::Text("a();")]);
        let mut assist = Assist::new(AssistConfig {
            api: Api::OpenAi,
            ..config()
        })
        .unwrap();
        assist
            .start_with_backend(Box::new(backend.clone()))
            .unwrap();
        assist.request(&snap);
        settle(&mut assist);
        assert!(backend.seen()[0].stream);
        assert_eq!(backend.seen()[0].n_predict, defaults.n_predict);
    }

    #[test]
    fn a_cut_off_answer_loses_its_unfinished_line() {
        let (mut assist, _) = started(vec![
            Reply::CutShort("let a = 1;\n    let b = a +"),
            Reply::CutShort("let total = a +"),
        ]);
        assist.request(&snapshot("fn main() {\n    \n}\n", Pos::new(1, 4)));
        assert_eq!(settle(&mut assist).unwrap().text(), "let a = 1;");

        // One unfinished line is still worth showing.
        assist.request(&snapshot("fn other() {\n    \n}\n", Pos::new(1, 4)));
        assert_eq!(settle(&mut assist).unwrap().text(), "let total = a +");
    }

    #[test]
    fn remembers_spots_with_nothing_to_suggest() {
        let (mut assist, backend) = started(vec![Reply::Text("   ")]);
        let snap = snapshot("let x = ", Pos::new(0, 8));
        assert_eq!(assist.request(&snap), RequestOutcome::Sent);
        assert_eq!(settle(&mut assist), None);
        assert_eq!(
            assist.request(&snap),
            RequestOutcome::Skipped(SkipReason::NothingToSuggest)
        );
        assert_eq!(backend.seen().len(), 1);
    }

    #[test]
    fn a_newer_request_wins() {
        let (mut assist, _) = started(vec![Reply::Hang, Reply::Text("b")]);
        assist.request(&snapshot("let a = ", Pos::new(0, 8)));
        thread::sleep(Duration::from_millis(20));
        assist.request(&snapshot("let b = ", Pos::new(0, 8)));
        let suggestion = settle(&mut assist).unwrap();
        assert_eq!(suggestion.text(), "b");
    }

    #[test]
    fn skips_where_a_suggestion_does_not_belong() {
        let (mut assist, backend) = started(vec![]);
        let mut secret = snapshot("TOKEN=", Pos::new(0, 6));
        secret.path = Some(PathBuf::from("/proj/.env"));
        assert_eq!(
            assist.request(&secret),
            RequestOutcome::Skipped(SkipReason::Excluded)
        );
        assert_eq!(
            assist.request(&snapshot("let value", Pos::new(0, 6))),
            RequestOutcome::Skipped(SkipReason::NotHere)
        );
        assert!(backend.seen().is_empty());

        let mut disabled = Assist::new(AssistConfig {
            enabled: false,
            ..config()
        })
        .unwrap();
        assert_eq!(
            disabled.request(&snapshot("x", Pos::new(0, 1))),
            RequestOutcome::Skipped(SkipReason::Disabled)
        );

        let mut not_started = Assist::new(config()).unwrap();
        assert_eq!(
            not_started.request(&snapshot("x", Pos::new(0, 1))),
            RequestOutcome::Skipped(SkipReason::NotReady)
        );
    }

    #[test]
    fn warm_up_generates_nothing_and_shows_nothing() {
        let (mut assist, backend) = started(vec![Reply::Text("ignored")]);
        assert_eq!(
            assist.warm(&snapshot("let x = ", Pos::new(0, 8))),
            RequestOutcome::Sent
        );
        assert_eq!(settle(&mut assist), None);
        assert_eq!(backend.seen()[0].n_predict, 0);
    }

    #[test]
    fn a_typo_the_file_suggests_is_confirmed_by_a_second_request() {
        // The first answer copies the typo; the blind one writes the word.
        let (mut assist, backend) = started(vec![
            Reply::Text("show(satte);"),
            Reply::Text("show(state);"),
        ]);
        let snap = snapshot(
            "fn main() {\n    let state = make();\n    show(satte);\n}\n",
            Pos::new(2, 4),
        );
        let target = FixTarget {
            lines: 2..3,
            diagnostic: None,
        };
        assert_eq!(assist.request_fix(&snap, &target), RequestOutcome::Sent);
        settle(&mut assist);
        let fix = assist
            .take_fix()
            .and_then(FixOutcome::fix)
            .expect("a confirmed typo");
        assert_eq!(fix.new, ["    show(state);"]);
        let seen = backend.seen();
        assert_eq!(seen.len(), 2);
        assert!(
            seen[0]
                .context
                .input_prefix
                .contains("Fix typos and spacing: show(satte);")
        );
        assert!(
            !seen[1].context.input_prefix.contains("satte"),
            "the second is blind"
        );
    }

    #[test]
    fn a_fix_is_kept_only_when_the_rewrite_is_one() {
        let (mut assist, backend) = started(vec![
            Reply::Text("return total;"),
            Reply::Text("total * 2;"),
            Reply::Text("total * 2"),
        ]);
        let snap = snapshot(
            "fn sum() -> u32 {\n    let total = 3;\n    retrun total;\n}\n",
            Pos::new(2, 4),
        );
        let target = FixTarget {
            lines: 2..3,
            diagnostic: None,
        };
        assert_eq!(assist.request_fix(&snap, &target), RequestOutcome::Sent);
        assert!(settle(&mut assist).is_none(), "a fix is no suggestion");
        let fix = assist
            .take_fix()
            .and_then(FixOutcome::fix)
            .expect("a typo fix");
        assert_eq!(fix.kind, FixKind::Typo);
        assert_eq!(
            (fix.start_line, fix.old.as_slice()),
            (2, ["    retrun total;".to_string()].as_slice())
        );
        assert_eq!(fix.new, ["    return total;"]);
        assert_eq!(backend.seen()[0].context.prompt, "    ");
        assert!(assist.take_fix().is_none());

        assist.request_fix(&snap, &target);
        settle(&mut assist);
        assert_eq!(
            assist.take_fix(),
            Some(FixOutcome::NotFound),
            "different code is no fix"
        );

        let diagnostic = FixTarget {
            lines: 2..3,
            diagnostic: Some("cannot find value `retrun`".to_string()),
        };
        assist.request_fix(&snap, &diagnostic);
        settle(&mut assist);
        let fix = assist.take_fix().and_then(FixOutcome::fix).unwrap();
        assert_eq!(fix.kind, FixKind::Diagnostic);
        assert!(
            backend.seen()[2]
                .context
                .input_prefix
                .contains("// FIXME: cannot find value")
        );
    }

    #[test]
    fn an_answer_with_other_spacing_replaces_loose_spaces() {
        let (mut assist, backend) = started(vec![Reply::Text(" 42;"), Reply::Text("  // ok")]);
        let snap = snapshot("let x =   \nfoo();  \n", Pos::new(0, 10));
        assist.request(&snap);
        let suggestion = settle(&mut assist).unwrap();
        assert_eq!(backend.seen()[0].context.prompt, "let x =");
        assert_eq!((suggestion.text(), suggestion.replaced()), ("42;", 2));
        let RequestOutcome::Cached(cached) = assist.request(&snap) else {
            panic!("cached");
        };
        assert_eq!(cached.replaced(), 2);

        assist.request(&snapshot("let x =   \nfoo();  \n", Pos::new(1, 8)));
        let kept = settle(&mut assist).unwrap();
        assert_eq!((kept.text(), kept.replaced()), ("// ok", 0));
    }

    #[test]
    fn a_prefetched_answer_is_kept_for_when_the_cursor_gets_there() {
        let (mut assist, backend) = started(vec![Reply::Text("b();")]);
        let next = snapshot("fn main() {\n    a();\n    \n}\n", Pos::new(2, 4));
        assert_eq!(assist.prefetch(&next), RequestOutcome::Sent);
        assert!(settle(&mut assist).is_none(), "a prefetch shows nothing");
        assert_eq!(backend.seen().len(), 1);
        let RequestOutcome::Cached(suggestion) = assist.request(&next) else {
            panic!("the prefetched answer is cached");
        };
        assert_eq!(suggestion.text(), "b();");
        assert_eq!(
            assist.prefetch(&next),
            RequestOutcome::Skipped(SkipReason::Known)
        );
    }

    #[test]
    fn promoting_a_prefetch_reuses_finished_lines_before_the_stream_ends() {
        let (mut assist, backend) = started(vec![Reply::StreamThenHang(&["a();\n    b"])]);
        let next = snapshot("fn main() {\n    \n}\n", Pos::new(1, 4));
        assert_eq!(assist.prefetch(&next), RequestOutcome::Sent);
        assert!(!assist.is_generating());
        let deadline = Instant::now() + Duration::from_secs(5);
        while assist.in_flight.as_ref().unwrap().partial.is_none() {
            assert!(assist.poll().is_none());
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let shown = Snapshot { version: 5, ..next };
        assert_eq!(assist.request(&shown), RequestOutcome::Sent);
        assert!(assist.is_generating());
        let suggestion = assist.poll().unwrap();
        assert_eq!(suggestion.text(), "a();");
        assert_eq!(suggestion.version, 5);
        assert!(assist.poll().is_none());
        assert_eq!(backend.seen().len(), 1);
    }

    #[test]
    fn a_request_takes_over_a_prefetch_for_the_same_spot() {
        let (mut assist, backend) = started(vec![Reply::Text("b();")]);
        let next = snapshot("fn main() {\n    a();\n    \n}\n", Pos::new(2, 4));
        assert_eq!(assist.prefetch(&next), RequestOutcome::Sent);
        // Accepting leaves the old spot, then asks at the new one.
        assist.cancel_request();
        let shown = Snapshot {
            version: 2,
            ..next.clone()
        };
        assert_eq!(assist.request(&shown), RequestOutcome::Sent);
        let suggestion = settle(&mut assist).expect("the prefetch answers");
        assert_eq!(suggestion.text(), "b();");
        assert_eq!(suggestion.version, 2);
        assert_eq!(backend.seen().len(), 1, "nothing was sent twice");
    }

    #[test]
    fn leaving_a_spot_cancels_its_request_but_not_a_prefetch() {
        let (mut assist, _) = started(vec![Reply::Text("1;"), Reply::Text("2;")]);
        assist.request(&snapshot("let x = ", Pos::new(0, 8)));
        assist.cancel_request();
        assert!(!assist.is_busy());
        assist.prefetch(&snapshot("let y = ", Pos::new(0, 8)));
        assist.cancel_request();
        assert!(assist.is_busy());
    }

    #[test]
    fn warming_up_in_front_of_code_sends_the_line_end() {
        let (mut assist, backend) = started(vec![Reply::Text("")]);
        let snap = snapshot("fn main() {}\n", Pos::new(0, 3));
        assert_eq!(assist.warm(&snap), RequestOutcome::Sent);
        settle(&mut assist);
        let requests = backend.seen();
        assert_eq!(requests[0].context.prompt, "fn main() {}");
        assert_eq!(requests[0].n_predict, 0);
        assert_eq!(
            assist.request(&snap),
            RequestOutcome::Skipped(SkipReason::NotHere)
        );
    }

    #[test]
    fn observed_code_is_sent_as_extra_context_but_secrets_are_not() {
        let (mut assist, backend) = started(vec![Reply::Text("1")]);
        let other = TextBuffer::from("fn helper() -> u32 {\n    7\n}\n");
        assert!(assist.observe(Path::new("src/helper.rs"), &other, 0));
        assert!(!assist.observe(Path::new("certs/server.key"), &other, 0));
        assist.request(&snapshot("let x = ", Pos::new(0, 8)));
        settle(&mut assist);
        let extras = &backend.seen()[0].extras;
        assert_eq!(extras.len(), 1);
        assert_eq!(extras[0].filename, "src/helper.rs");
    }

    #[test]
    fn failures_show_in_status_until_a_success() {
        let (mut assist, _) = started(vec![Reply::Fail("boom"), Reply::Text("ok")]);
        assist.request(&snapshot("let a = ", Pos::new(0, 8)));
        settle(&mut assist);
        assert!(
            matches!(assist.status(), AssistStatus::Failed(message) if message.contains("boom"))
        );
        assist.request(&snapshot("let b = ", Pos::new(0, 8)));
        settle(&mut assist);
        assert_eq!(assist.status(), AssistStatus::Ready);
    }

    #[test]
    fn validates_config() {
        let unknown = Assist::new(AssistConfig {
            model: "gpt-9".into(),
            ..AssistConfig::default()
        })
        .unwrap_err();
        assert!(
            unknown.to_string().contains("qwen2.5-coder-1.5b"),
            "{unknown}"
        );

        let repo = Assist::new(AssistConfig {
            model: "someone/Some-Coder-GGUF:Q4_K_M".into(),
            ..AssistConfig::default()
        })
        .unwrap();
        assert_eq!(
            repo.server_launch().model,
            ModelSource::HuggingFace("someone/Some-Coder-GGUF:Q4_K_M".into())
        );

        assert!(
            Assist::new(AssistConfig {
                managed: false,
                endpoint: "https://api.example.com".into(),
                ..AssistConfig::default()
            })
            .is_err()
        );
    }

    #[test]
    fn heavy_model_launch_uses_its_repo_and_a_fixed_window() {
        let assist = Assist::new(AssistConfig {
            model: "qwen3-coder-30b-a3b".into(),
            ..AssistConfig::default()
        })
        .unwrap();
        let launch = assist.server_launch();
        assert_eq!(
            launch.model,
            ModelSource::HuggingFace("unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF:Q4_K_M".into())
        );
        assert_eq!(launch.ctx_size, 16_384);
    }

    #[test]
    fn a_failed_start_shows_in_status_until_turned_off() {
        let mut assist = Assist::new(AssistConfig {
            enabled: true,
            server_path: PathBuf::from("/definitely/not/llama-server"),
            ..AssistConfig::default()
        })
        .unwrap();
        let error = assist.start().unwrap_err();
        assert!(matches!(error, AssistError::ServerNotFound { .. }));
        assert!(
            matches!(assist.status(), AssistStatus::Failed(message) if message.contains("llama-server"))
        );
        assert!(assist.restart().is_err());
        assert!(matches!(assist.status(), AssistStatus::Failed(_)));

        assist.set_enabled(false).unwrap();
        assert_eq!(assist.status(), AssistStatus::Off);
        assert!(!assist.is_enabled());
        assert!(assist.set_enabled(true).is_err());
        assert!(assist.is_enabled());
    }

    #[test]
    fn switching_models_checks_the_choice_and_drops_a_custom_file() {
        // This engine talks to a server Redox doesn't run.
        let (mut assist, _) = started(Vec::new());
        assert!(matches!(
            assist.set_model("qwen2.5-coder-7b"),
            Err(AssistError::Unmanaged)
        ));

        let mut managed = Assist::new(AssistConfig {
            managed: true,
            enabled: false,
            model_path: Some(PathBuf::from("/models/custom.gguf")),
            ..config()
        })
        .unwrap();
        assert!(matches!(
            managed.set_model("not-a-model"),
            Err(AssistError::UnknownModel(..))
        ));
        managed.set_model("qwen2.5-coder-7b").unwrap();
        assert_eq!(managed.model().unwrap().id, "qwen2.5-coder-7b");
        assert_eq!(managed.config().model_path, None);
        assert_eq!(managed.status(), AssistStatus::Off);
    }

    #[test]
    fn turning_off_stops_requests() {
        let (mut assist, _) = started(vec![Reply::Text("1")]);
        assist.set_enabled(false).unwrap();
        assert_eq!(assist.status(), AssistStatus::Off);
        assert_eq!(
            assist.request(&snapshot("let x = ", Pos::new(0, 8))),
            RequestOutcome::Skipped(SkipReason::Disabled)
        );
    }

    #[test]
    fn idle_shutdown_needs_a_managed_server() {
        let (mut assist, _) = started(vec![]);
        assist.config.idle_shutdown_secs = 1;
        assist.maintain(Instant::now() + Duration::from_secs(5));
        assert_eq!(assist.status(), AssistStatus::Ready, "no server to stop");
    }
}
