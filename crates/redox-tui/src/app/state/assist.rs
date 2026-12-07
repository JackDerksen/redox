//! Inline suggestions from a local model, shown as ghost text in insert mode
//! and accepted with Tab. The `redox-assist` crate does the model work; this
//! module decides when to ask, what to show, and what accepting inserts.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use redox_assist::{
    Assist, AssistConfig, AssistStatus, RequestOutcome, Snapshot, Suggestion, TypeThrough,
};
use redox_core::{BufferId, BufferKind, BufferLoadPhase, Pos};

use super::lsp::CompletionPreview;
use super::{EditorMode, EditorState, StatusMessageStyle, status_key};

/// How often to check on a server that is still loading its model.
const STARTING_POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
pub(super) struct AssistState {
    engine: Option<Assist>,
    suggestion: Option<Suggestion>,
    /// When to ask, once typing pauses.
    due_at: Option<Instant>,
    /// Where the cursor was at the last update, while in insert mode.
    seen: Option<Spot>,
    /// The status last drawn.
    status: Option<AssistStatus>,
    /// The buffer and line in focus, remembered as context on leaving them.
    focus: Option<(BufferId, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Spot {
    buffer: BufferId,
    version: u64,
    cursor: Pos,
}

/// How much of a suggestion to accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AcceptPart {
    All,
    Word,
    Line,
}

/// The status bar's view of the assistant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssistIndicator {
    /// Loading the model, or asleep until the next request wakes it.
    Waiting,
    Ready,
    Failed,
}

impl EditorState {
    /// Replaces the assistant with one built from `config`, and starts it if
    /// it is enabled. The old one stops first, so two models are never loaded
    /// at once.
    pub(crate) fn configure_assist(&mut self, config: AssistConfig) {
        self.assist = AssistState::default();
        match Assist::new(config) {
            Ok(mut engine) => {
                engine.set_log_path(Some(assist_log_path()));
                if engine.is_enabled()
                    && let Err(error) = engine.start()
                {
                    self.set_status_error(format!("inline suggestions: {error}"));
                }
                self.assist.engine = Some(engine);
            }
            Err(error) => self.set_status_error(format!("inline suggestions: {error}")),
        }
        self.request_redraw();
    }

    #[cfg(test)]
    pub(crate) fn install_assist(&mut self, engine: Assist) {
        self.assist = AssistState {
            engine: Some(engine),
            ..AssistState::default()
        };
    }

    /// Collects answers, drops a suggestion the cursor has left, and asks
    /// again once typing pauses. Runs on every pass of the event loop.
    pub(super) fn update_assist(&mut self, now: Instant) {
        let Some(engine) = self.assist.engine.as_mut() else {
            return;
        };
        engine.maintain(now);
        let enabled = engine.is_enabled();
        let status = engine.status();
        let became_ready = status == AssistStatus::Ready
            && self.assist.status.as_ref() != Some(&AssistStatus::Ready);
        if let Some(suggestion) = engine.poll() {
            self.assist.suggestion = Some(suggestion);
            self.request_redraw();
        }
        if self.assist.status.as_ref() != Some(&status) {
            self.assist.status = Some(status);
            self.request_redraw();
        }
        if !enabled {
            // Nothing to ask for, so no reason to wake the event loop.
            self.assist.suggestion = None;
            self.assist.due_at = None;
            self.assist.seen = None;
            return;
        }
        self.observe_assist_focus();

        let spot = self.assist_spot();
        if self
            .assist
            .suggestion
            .as_ref()
            .is_some_and(|suggestion| !spot.is_some_and(|spot| spot.allows(suggestion)))
        {
            self.assist.suggestion = None;
            self.request_redraw();
        }
        if became_ready {
            // Requests made while the model loaded were skipped; ask again.
            self.assist.seen = None;
        }
        if spot != self.assist.seen {
            self.assist.seen = spot;
            if let Some(engine) = self.assist.engine.as_mut() {
                engine.cancel();
                self.assist.due_at = (spot.is_some() && self.assist.suggestion.is_none())
                    .then(|| now + engine.debounce());
            }
        }
        if let Some(spot) = spot
            && self.assist.due_at.is_some_and(|due_at| now >= due_at)
        {
            self.assist.due_at = None;
            self.request_assist(spot);
        }
    }

    pub(super) fn assist_wake_deadline(&self, now: Instant) -> Option<Instant> {
        let engine = self.assist.engine.as_ref()?;
        let poll = if engine.is_busy() {
            Some(now + crate::ANIMATION_FRAME_INTERVAL)
        } else if self.assist.status == Some(AssistStatus::Starting) {
            Some(now + STARTING_POLL_INTERVAL)
        } else {
            None
        };
        [self.assist.due_at, poll].into_iter().flatten().min()
    }

    fn request_assist(&mut self, spot: Spot) {
        // Tab belongs to the snippet until it ends.
        if self.has_active_snippet() || spot.buffer != self.session.active_id() {
            return;
        }
        let snapshot = Snapshot {
            buffer_key: spot.buffer.get(),
            version: spot.version,
            path: self
                .session
                .meta(spot.buffer)
                .and_then(|meta| meta.path.as_deref())
                .map(|path| self.assist_path(path)),
            buffer: self.session.active_buffer().clone(),
            cursor: spot.cursor,
        };
        let Some(engine) = self.assist.engine.as_mut() else {
            return;
        };
        if let RequestOutcome::Cached(suggestion) = engine.request(&snapshot) {
            self.assist.suggestion = Some(suggestion);
            self.request_redraw();
        }
    }

    /// Remembers code around the cursor of the buffer just left, as context
    /// for suggestions in other files.
    fn observe_assist_focus(&mut self) {
        let focus = (self.session.active_id(), self.active_cursor_pos().line);
        let previous = self.assist.focus.replace(focus);
        let Some((buffer_id, line)) = previous.filter(|(id, _)| *id != focus.0) else {
            return;
        };
        let Some(path) = self
            .session
            .meta(buffer_id)
            .filter(|meta| meta.kind == BufferKind::File)
            .and_then(|meta| meta.path.as_deref())
            .map(|path| self.assist_path(path))
        else {
            return;
        };
        if let (Some(engine), Some(buffer)) =
            (self.assist.engine.as_mut(), self.session.buffer(buffer_id))
        {
            engine.observe(&path, buffer, line);
        }
    }

    /// Paths relative to where Redox was opened, as models saw them in
    /// training.
    fn assist_path(&self, path: &Path) -> PathBuf {
        path.strip_prefix(self.session.launch_dir())
            .unwrap_or(path)
            .to_path_buf()
    }

    /// Where a suggestion could apply: insert mode in a loaded file.
    fn assist_spot(&self) -> Option<Spot> {
        if self.mode != EditorMode::Insert {
            return None;
        }
        let buffer = self.session.active_id();
        if self.session.meta(buffer)?.kind != BufferKind::File
            || self
                .session
                .buffer_load_status(buffer)
                .is_some_and(|status| status.phase == BufferLoadPhase::Loading)
        {
            return None;
        }
        Some(Spot {
            buffer,
            version: self.views.get(&buffer)?.analysis_version(),
            cursor: self.active_cursor_pos(),
        })
    }

    /// The suggestion at the cursor, unless the completion popup or a
    /// snippet has Tab.
    fn visible_assist_suggestion(&self) -> Option<&Suggestion> {
        let spot = self.assist_spot()?;
        if self.has_visible_completion_popup() || self.has_active_snippet() {
            return None;
        }
        self.assist
            .suggestion
            .as_ref()
            .filter(|suggestion| spot.allows(suggestion))
    }

    pub(crate) fn has_assist_suggestion(&self) -> bool {
        self.visible_assist_suggestion().is_some()
    }

    /// The suggestion's first line as ghost text, and the rest of the cursor
    /// line to draw after it.
    pub fn assist_preview(&self) -> Option<CompletionPreview> {
        let suggestion = self.visible_assist_suggestion()?;
        let cursor = self.active_cursor_pos();
        let suffix = self
            .session
            .active_buffer()
            .line_string(cursor.line)
            .chars()
            .skip(cursor.col)
            .collect();
        let mut text = suggestion
            .first_line()
            .replace('\t', &" ".repeat(crate::SOFT_TAB_WIDTH));
        let more = suggestion.line_count().saturating_sub(1);
        if more > 0 {
            let plural = if more == 1 { "" } else { "s" };
            text.push_str(&format!(" … +{more} line{plural}"));
        }
        Some(CompletionPreview { text, suffix })
    }

    pub(crate) fn assist_indicator(&self) -> Option<AssistIndicator> {
        match self.assist.status.as_ref()? {
            AssistStatus::Off => None,
            AssistStatus::Starting | AssistStatus::Sleeping => Some(AssistIndicator::Waiting),
            AssistStatus::Ready => Some(AssistIndicator::Ready),
            AssistStatus::Failed(_) => Some(AssistIndicator::Failed),
        }
    }

    /// Inserts all or part of the suggestion at the cursor. False when there
    /// is none to accept.
    pub(super) fn accept_assist_suggestion(
        &mut self,
        part: AcceptPart,
        viewport_width_cells: usize,
        text_vh: usize,
    ) -> bool {
        if !self.has_assist_suggestion() {
            return false;
        }
        let Some(suggestion) = self.assist.suggestion.as_mut() else {
            return false;
        };
        let text = match part {
            AcceptPart::All => suggestion.take_all(),
            AcceptPart::Word => suggestion.take_word(),
            AcceptPart::Line => suggestion.take_line(),
        };
        if suggestion.is_empty() {
            self.assist.suggestion = None;
        }
        if text.is_empty() {
            return false;
        }
        self.insert_text_at_cursor(&text, viewport_width_cells, text_vh, true);
        self.close_completion();
        self.follow_assist_edit();
        true
    }

    /// Notes whether typing `typed` can follow the suggestion, before the
    /// edit: the buffer's length if a suggestion is showing.
    pub(super) fn assist_mark(&self) -> Option<usize> {
        self.visible_assist_suggestion()?;
        Some(self.session.active_buffer().len_chars())
    }

    /// Keeps the suggestion when what was typed matches its next character,
    /// and drops it otherwise. Auto-pairs and soft tabs insert more than was
    /// typed, so they drop it too.
    pub(super) fn assist_after_typed(&mut self, typed: char, mark: Option<usize>) {
        let Some(length_before) = mark else {
            return;
        };
        let one_char = self.session.active_buffer().len_chars() == length_before + 1;
        let followed =
            one_char
                && self.assist.suggestion.as_mut().is_some_and(|suggestion| {
                    suggestion.type_through(typed) == TypeThrough::Matched
                });
        if followed {
            self.follow_assist_edit();
        } else {
            self.assist.suggestion = None;
        }
    }

    /// Moves what is left of the suggestion to the edited buffer, if the
    /// cursor ended where the suggestion expects.
    fn follow_assist_edit(&mut self) {
        let spot = self.assist_spot();
        let Some(suggestion) = self.assist.suggestion.as_mut() else {
            return;
        };
        match spot {
            Some(spot) if suggestion.anchor == spot.cursor => suggestion.version = spot.version,
            _ => self.assist.suggestion = None,
        }
    }

    pub(super) fn command_assist(&mut self, argument: &str) {
        let Some(engine) = self.assist.engine.as_mut() else {
            self.set_status_error(
                "inline suggestions are unavailable; check [assist] in your config",
            );
            return;
        };
        let result = match argument {
            "on" => engine.set_enabled(true),
            "off" => engine.set_enabled(false),
            "toggle" => {
                let enabled = !engine.is_enabled();
                engine.set_enabled(enabled)
            }
            "restart" => {
                if engine.is_enabled() {
                    engine.restart()
                } else {
                    engine.set_enabled(true)
                }
            }
            "" | "status" => {
                self.command_assist_status();
                return;
            }
            _ => {
                self.set_status("usage: assist [on|off|toggle|restart|status]");
                return;
            }
        };
        self.assist.suggestion = None;
        self.assist.seen = None;
        self.assist.due_at = None;
        self.request_redraw();
        match result {
            Ok(()) => self.command_assist_status(),
            Err(error) => self.set_status_error(format!("inline suggestions: {error}")),
        }
    }

    fn command_assist_status(&mut self) {
        let Some(engine) = self.assist.engine.as_ref() else {
            return;
        };
        let model = engine.model().map_or_else(
            || engine.config().model.clone(),
            |spec| spec.name.to_string(),
        );
        let (state, style) = match engine.status() {
            AssistStatus::Off => (
                format!("off; turn on with {}", status_key(":assist on")),
                StatusMessageStyle::Normal,
            ),
            AssistStatus::Sleeping => (
                "asleep; the next suggestion starts the model".to_string(),
                StatusMessageStyle::Normal,
            ),
            AssistStatus::Starting => (
                "loading the model (the first run downloads it)".to_string(),
                StatusMessageStyle::Normal,
            ),
            AssistStatus::Ready => ("ready".to_string(), StatusMessageStyle::Normal),
            AssistStatus::Failed(message) => {
                (format!("failed: {message}"), StatusMessageStyle::Error)
            }
        };
        let mut lines = vec![
            (format!("Inline suggestions: {state}"), style),
            (format!("Model: {model}"), StatusMessageStyle::Normal),
        ];
        if let Some(timings) = engine.last_timings() {
            lines.push((
                format!(
                    "Last answer: {:.0} ms prompt ({} new tokens, {} cached), {:.0} ms for {} tokens",
                    timings.prompt_ms,
                    timings.prompt_tokens,
                    timings.cached_tokens,
                    timings.predicted_ms,
                    timings.predicted_tokens
                ),
                StatusMessageStyle::Dim,
            ));
        }
        if engine.config().managed {
            lines.push((
                format!("Server log: {}", assist_log_path().display()),
                StatusMessageStyle::Dim,
            ));
        }
        self.set_status_lines(lines);
    }
}

impl Spot {
    fn allows(&self, suggestion: &Suggestion) -> bool {
        suggestion.applies_at(self.buffer.get(), self.version, self.cursor)
    }
}

fn assist_log_path() -> PathBuf {
    crate::storage::state_root()
        .join("assist")
        .join("llama-server.log")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::InputAction;
    use redox_assist::{
        AssistError, CancelToken, Completion, CompletionBackend, CompletionRequest,
    };
    use redox_core::{EditorSession, TextBuffer};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    /// A model that answers from a script, and remembers what it was asked.
    #[derive(Clone, Default)]
    struct FakeModel {
        replies: Arc<Mutex<VecDeque<&'static str>>>,
        seen: Arc<Mutex<Vec<CompletionRequest>>>,
    }

    impl FakeModel {
        fn new(replies: &[&'static str]) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies.iter().copied().collect())),
                ..Self::default()
            }
        }

        fn requests(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }

    impl CompletionBackend for FakeModel {
        fn complete(
            &mut self,
            request: &CompletionRequest,
            _cancel: &CancelToken,
        ) -> Result<Completion, AssistError> {
            self.seen.lock().unwrap().push(request.clone());
            let text = self.replies.lock().unwrap().pop_front().unwrap_or("");
            Ok(Completion {
                text: text.to_string(),
                timings: None,
            })
        }
    }

    fn editor(text: &str, model: &FakeModel) -> EditorState {
        let mut state = EditorState::new(EditorSession::open_initial_unnamed().unwrap());
        *state.session.active_buffer_mut() = TextBuffer::from_text(text);
        let mut engine = Assist::new(AssistConfig {
            enabled: true,
            managed: false,
            debounce_ms: 0,
            ..AssistConfig::default()
        })
        .unwrap();
        engine.start_with_backend(Box::new(model.clone())).unwrap();
        state.install_assist(engine);
        state
    }

    fn press(state: &mut EditorState, action: InputAction) {
        state.apply_input(action, 80, 24);
    }

    /// Runs the event loop's assist updates until nothing is pending.
    fn settle(state: &mut EditorState) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            state.update_assist(Instant::now());
            let busy = state.assist.engine.as_ref().is_some_and(Assist::is_busy);
            if !busy && state.assist.due_at.is_none() {
                return;
            }
            assert!(Instant::now() < deadline, "the model never answered");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn ghost(state: &EditorState) -> Option<String> {
        state.assist_preview().map(|preview| preview.text)
    }

    fn line(state: &EditorState, line: usize) -> String {
        state.session.active_buffer().line_string(line)
    }

    #[test]
    fn tab_accepts_and_repeating_inserts_the_same_text() {
        let model = FakeModel::new(&["42;"]);
        let mut state = editor("let x = \nlet y = \n", &model);
        assert_eq!(state.assist_indicator(), None, "not updated yet");
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert_eq!(state.assist_indicator(), Some(AssistIndicator::Ready));
        assert_eq!(ghost(&state).as_deref(), Some("42;"));

        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 0), "let x = 42;");
        assert_eq!(state.active_cursor_pos(), Pos::new(0, 11));
        assert_eq!(ghost(&state), None);
        press(&mut state, InputAction::SetMode(EditorMode::Normal));
        let asked = model.requests();

        press(
            &mut state,
            InputAction::Motion {
                motion: redox_core::motion::Motion::Down,
                count: 1,
            },
        );
        press(&mut state, InputAction::RepeatLastChange { count: None });
        assert_eq!(line(&state, 1), "let y = 42;");
        assert_eq!(model.requests(), asked, "a repeat never asks the model");
    }

    #[test]
    fn typing_the_suggestion_keeps_it_and_anything_else_drops_it() {
        let model = FakeModel::new(&["42;"]);
        let mut state = editor("let x = \n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);

        press(&mut state, InputAction::InsertChar('4'));
        assert_eq!(ghost(&state).as_deref(), Some("2;"));
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("2;"), "no new request");
        assert_eq!(model.requests(), 1);

        press(&mut state, InputAction::InsertChar('x'));
        assert_eq!(ghost(&state), None);
        assert_eq!(line(&state, 0), "let x = 4x");
    }

    #[test]
    fn tab_inserts_a_tab_when_there_is_nothing_to_accept() {
        let model = FakeModel::new(&[]);
        let mut state = editor("let x = \n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert_eq!(ghost(&state), None);
        press(&mut state, InputAction::SnippetNext);
        assert!(
            line(&state, 0).len() > "let x = ".len(),
            "inserted indentation"
        );
    }

    #[test]
    fn partial_accepts_take_a_word_then_the_line() {
        let model = FakeModel::new(&["foo(bar, baz);"]);
        let mut state = editor("let x = \n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);

        press(&mut state, InputAction::AssistAcceptWord);
        assert_eq!(line(&state, 0), "let x = foo");
        assert_eq!(ghost(&state).as_deref(), Some("(bar, baz);"));
        press(&mut state, InputAction::AssistAcceptLine);
        assert_eq!(line(&state, 0), "let x = foo(bar, baz);");
        assert_eq!(ghost(&state), None);
    }

    #[test]
    fn leaving_insert_mode_drops_the_suggestion() {
        let model = FakeModel::new(&["42;"]);
        let mut state = editor("let x = \n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert!(state.has_assist_suggestion());

        press(&mut state, InputAction::SetMode(EditorMode::Normal));
        settle(&mut state);
        assert!(state.assist.suggestion.is_none());
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert_eq!(
            ghost(&state).as_deref(),
            Some("42;"),
            "served from the cache"
        );
        assert_eq!(model.requests(), 1);
    }

    #[test]
    fn turning_off_hides_suggestions_and_the_indicator() {
        let model = FakeModel::new(&["42;"]);
        let mut state = editor("let x = \n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert!(state.has_assist_suggestion());

        state.command_assist("off");
        settle(&mut state);
        assert_eq!(ghost(&state), None);
        assert_eq!(state.assist_indicator(), None);

        press(&mut state, InputAction::InsertChar(' '));
        state.update_assist(Instant::now());
        assert_eq!(
            state.assist_wake_deadline(Instant::now()),
            None,
            "nothing scheduled while off"
        );
    }
}
