//! Inline suggestions from a local model, shown as ghost text in insert mode
//! and accepted with Tab. The `redox-assist` crate does the model work; this
//! module decides when to ask, what to show, and what accepting inserts.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use redox_assist::{
    Assist, AssistConfig, AssistStatus, Fix, FixKind, FixTarget, RequestOutcome, SkipReason,
    Snapshot, Suggestion, TypeThrough,
};
use redox_core::{BufferId, BufferKind, BufferLoadPhase, Pos, TextBuffer};

use super::lsp::CompletionPreview;
use super::{EditorMode, EditorState, StatusMessageStyle, status_key};

/// How often to check on a server that is still loading its model.
const STARTING_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// How long the cursor rests outside insert mode before the server is sent
/// its surroundings to cache, so the first suggestion there is quick.
const WARM_DELAY: Duration = Duration::from_millis(400);

/// Buffers longer than this are not compared line by line on leaving insert
/// mode; the cursor line is reviewed.
const REVIEW_SCAN_LINES: usize = 20_000;

/// Lines the cursor may move before the server needs warming up again. The
/// server reuses its cache across smaller moves by itself, so warming up
/// only after a jump, or in another file, keeps the model mostly idle.
const WARM_REGION_LINES: usize = 64;

/// Marks the versions of requests that look past the selected completion,
/// so their answers are told apart from those for the buffer as it is.
const LOOKAHEAD_VERSIONS: u64 = 1 << 63;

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
    /// Skip the pause before the next request: a suggestion was just accepted,
    /// so nobody is typing.
    ask_now: bool,
    /// The region the cursor rests in outside insert mode, and when to warm
    /// the server up there.
    rest: Option<Rest>,
    warm_at: Option<Instant>,
    /// Where the server was last warmed up.
    warmed: Option<Rest>,
    /// The fix on screen in normal mode.
    fix: Option<ShownFix>,
    /// Lines to ask a fix for on the next update, and whether `:assist fix`
    /// asked, which reports finding none.
    fix_due: Option<(FixTarget, bool)>,
    /// A fix request in flight that `:assist fix` asked for.
    fix_asked: bool,
    /// The buffer as insert mode found it, to see which lines were edited.
    insert_start: Option<(BufferId, TextBuffer)>,
    /// While the completion popup is open, the suggestion past the selected
    /// completion.
    lookahead: Option<Lookahead>,
}

/// A suggestion for the buffer as accepting the selected completion would
/// leave it. The popup shows it after the completion, and accepting the
/// completion makes it the suggestion.
#[derive(Debug)]
struct Lookahead {
    /// Names the completion and where it was offered; also the version its
    /// request carries.
    version: u64,
    /// Where accepting the completion leaves things, unless it would start
    /// a snippet.
    target: Option<LookaheadTarget>,
    /// When to ask, once the selection rests.
    due_at: Option<Instant>,
    suggestion: Option<Suggestion>,
}

impl Lookahead {
    /// Keeps `suggestion`, unless it only carries on the completion's word,
    /// as though the completion were half typed: `name` becoming
    /// `names[0]`. A completion is a whole word.
    fn offer(&mut self, suggestion: Suggestion) {
        let runs_on = self.target.as_ref().is_some_and(|target| target.ends_word)
            && suggestion
                .text()
                .starts_with(|c: char| c.is_alphanumeric() || c == '_');
        if !runs_on {
            self.suggestion = Some(suggestion);
        }
    }
}

#[derive(Debug)]
struct LookaheadTarget {
    snapshot: Snapshot,
    /// The cursor line after accepting.
    line: String,
    /// Whether the completion leaves the cursor just after a word.
    ends_word: bool,
}

/// A fix, which characters of its old and new lines differ, and what it
/// does.
#[derive(Debug)]
struct ShownFix {
    fix: Fix,
    removed: Vec<Vec<bool>>,
    added: Vec<Vec<bool>>,
    label: String,
}

/// What the view needs to draw a fix.
pub(crate) struct AssistFixView<'a> {
    pub(crate) start_line: usize,
    pub(crate) old: &'a [String],
    pub(crate) new: &'a [String],
    pub(crate) removed: &'a [Vec<bool>],
    pub(crate) added: &'a [Vec<bool>],
    pub(crate) label: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rest {
    buffer: BufferId,
    /// The cursor line over [`WARM_REGION_LINES`].
    region: usize,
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
        let polled = engine.poll();
        let fix = engine.take_fix();
        // Nothing in flight means the fix `:assist fix` asked for has answered.
        let fix_answered = self.assist.fix_asked && !engine.is_busy();
        if fix_answered {
            self.assist.fix_asked = false;
        }
        if let Some(suggestion) = polled {
            if let Some(lookahead) = self
                .assist
                .lookahead
                .as_mut()
                .filter(|lookahead| lookahead.version == suggestion.version)
            {
                lookahead.offer(suggestion);
                self.request_redraw();
            } else if suggestion.version & LOOKAHEAD_VERSIONS == 0 {
                self.assist.suggestion = Some(suggestion);
                self.request_redraw();
                self.prefetch_assist();
            }
        }
        if fix_answered && fix.is_none() {
            self.set_status("inline suggestions: no fix found here");
        }
        if let Some(fix) = fix {
            self.show_assist_fix(fix);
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
        self.review_after_insert();
        self.update_assist_fix();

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
            self.assist.rest = None;
            self.assist.warmed = None;
            self.assist.lookahead = None;
        }
        if self.update_assist_lookahead(now) {
            // The popup has the cursor; its lookahead stands in for the
            // suggestion until it closes.
            self.assist.due_at = None;
            return;
        }
        if spot != self.assist.seen {
            self.assist.seen = spot;
            let ask_now = std::mem::take(&mut self.assist.ask_now);
            if let Some(engine) = self.assist.engine.as_mut() {
                engine.cancel_request();
                let pause = if ask_now {
                    Duration::ZERO
                } else {
                    engine.debounce()
                };
                self.assist.due_at =
                    (spot.is_some() && self.assist.suggestion.is_none()).then(|| now + pause);
            }
        }
        if let Some(spot) = spot
            && self.assist.due_at.is_some_and(|due_at| now >= due_at)
        {
            self.assist.due_at = None;
            self.request_assist(spot);
        }
        self.warm_assist_at_rest(now);
    }

    /// Keeps the lookahead in step with the completion popup: a new one when
    /// the selection changes, asked for once it rests. Returns whether the
    /// popup is open. When it closes, the buffer as it is is asked about.
    fn update_assist_lookahead(&mut self, now: Instant) -> bool {
        let Some(version) = self
            .selected_completion_key()
            .map(|key| LOOKAHEAD_VERSIONS | (key >> 1))
        else {
            if self.assist.lookahead.take().is_some() {
                self.assist.seen = None;
                self.request_redraw();
            }
            return false;
        };
        if self
            .assist
            .lookahead
            .as_ref()
            .is_none_or(|lookahead| lookahead.version != version)
        {
            let target = self.lookahead_target(version);
            let Some(engine) = self.assist.engine.as_mut() else {
                return false;
            };
            engine.cancel_request();
            let due_at = target.as_ref().map(|_| now + engine.debounce());
            self.assist.lookahead = Some(Lookahead {
                version,
                target,
                due_at,
                suggestion: None,
            });
            self.request_redraw();
        }
        let Some(lookahead) = self.assist.lookahead.as_mut() else {
            return true;
        };
        if lookahead.due_at.is_some_and(|due_at| now >= due_at) {
            lookahead.due_at = None;
            if let Some((engine, target)) =
                self.assist.engine.as_mut().zip(lookahead.target.as_ref())
                && let RequestOutcome::Cached(suggestion) = engine.request(&target.snapshot)
            {
                lookahead.offer(suggestion);
                self.request_redraw();
            }
        }
        true
    }

    fn lookahead_target(&self, version: u64) -> Option<LookaheadTarget> {
        let (buffer, cursor) = self.selected_completion_result()?;
        let active = self.session.active_id();
        let path = self
            .session
            .meta(active)
            .and_then(|meta| meta.path.as_deref())
            .map(|path| self.assist_path(path));
        Some(LookaheadTarget {
            line: buffer.line_string(cursor.line),
            ends_word: buffer
                .char_before(cursor)
                .is_some_and(|c| c.is_alphanumeric() || c == '_'),
            snapshot: Snapshot {
                buffer_key: active.get(),
                version,
                path,
                buffer,
                cursor,
            },
        })
    }

    /// The popup's preview of the selected completion, carried on by the
    /// suggestion past it. Only its first line shows, and a count of the
    /// rest: the popup covers the rows below.
    pub(super) fn extend_completion_preview(
        &self,
        preview: CompletionPreview,
    ) -> CompletionPreview {
        let Some(lookahead) = self.assist.lookahead.as_ref() else {
            return preview;
        };
        let (Some(target), Some(suggestion)) = (&lookahead.target, &lookahead.suggestion) else {
            return preview;
        };
        let current = self
            .selected_completion_key()
            .map(|key| LOOKAHEAD_VERSIONS | (key >> 1));
        let cursor = self.active_cursor_pos();
        let goal = target.snapshot.cursor;
        if current != Some(lookahead.version) || goal.line != cursor.line {
            return preview;
        }
        // What the completion adds after the cursor, if it keeps what was
        // typed before it.
        let typed: Vec<char> = self
            .session
            .active_buffer()
            .line_string(cursor.line)
            .chars()
            .take(cursor.col)
            .collect();
        let line: Vec<char> = target.line.trim_end_matches(['\r', '\n']).chars().collect();
        if goal.col < typed.len() || !line.starts_with(&typed) {
            return preview;
        }
        let mut text: String = line[typed.len()..goal.col.min(line.len())].iter().collect();
        text.push_str(&ghost_text(suggestion.first_line()));
        let more = suggestion.line_count() - 1;
        if more > 0 {
            let plural = if more == 1 { "" } else { "s" };
            text.push_str(&format!(" … +{more} line{plural}"));
        }
        let rest = (goal.col + suggestion.consumed()).min(line.len());
        CompletionPreview {
            text,
            suffix: line[rest..].iter().collect(),
        }
    }

    /// After a completion is accepted, shows the suggestion asked for past
    /// it, if the buffer came out as expected.
    pub(super) fn adopt_assist_lookahead(&mut self) {
        let Some(lookahead) = self.assist.lookahead.take() else {
            return;
        };
        self.assist.seen = None;
        let (Some(target), Some(mut suggestion)) = (lookahead.target, lookahead.suggestion) else {
            return;
        };
        let Some(spot) = self.assist_spot() else {
            return;
        };
        let line = self.session.active_buffer().line_string(spot.cursor.line);
        if spot.cursor.col != target.snapshot.cursor.col || line != target.line {
            return;
        }
        suggestion.version = spot.version;
        suggestion.anchor = spot.cursor;
        self.assist.suggestion = Some(suggestion);
        self.request_redraw();
        self.prefetch_assist();
    }

    /// Notes the buffer on entering insert mode, and on leaving it for normal
    /// mode, asks for a fix to the line edited in between, or the edited line
    /// nearest the cursor.
    fn review_after_insert(&mut self) {
        let in_insert = self.mode == EditorMode::Insert;
        let active = self.session.active_id();
        match (&self.assist.insert_start, in_insert) {
            (None, true) => {
                self.assist.insert_start = Some((active, self.session.active_buffer().clone()));
            }
            (Some(_), false) => {
                let Some((buffer_id, before)) = self.assist.insert_start.take() else {
                    return;
                };
                let fixes = self
                    .assist
                    .engine
                    .as_ref()
                    .is_some_and(|engine| engine.config().fixes);
                if !fixes || self.mode != EditorMode::Normal || buffer_id != active {
                    return;
                }
                let after = self.session.active_buffer();
                let cursor_line = self.active_cursor_pos().line;
                if let Some(line) = review_line(&before, after, cursor_line)
                    && !after.line_string(line).trim().is_empty()
                {
                    self.assist.fix_due = Some((
                        FixTarget {
                            lines: line..line + 1,
                            diagnostic: None,
                        },
                        false,
                    ));
                }
            }
            _ => {}
        }
    }

    /// Drops a fix that no longer applies, and sends a fix request that is
    /// due.
    fn update_assist_fix(&mut self) {
        if self
            .assist
            .fix
            .as_ref()
            .is_some_and(|shown| !self.assist_fix_applies(&shown.fix))
        {
            self.assist.fix = None;
            self.request_redraw();
        }
        if self.mode != EditorMode::Normal {
            return;
        }
        let Some((target, asked)) = self.assist.fix_due.take() else {
            return;
        };
        let active = self.session.active_id();
        if self
            .session
            .meta(active)
            .is_none_or(|meta| meta.kind != BufferKind::File)
        {
            return;
        }
        let Some(version) = self.views.get(&active).map(|view| view.analysis_version()) else {
            return;
        };
        let snapshot = self.assist_snapshot(active, version, self.active_cursor_pos());
        let Some(engine) = self.assist.engine.as_mut() else {
            return;
        };
        match engine.request_fix(&snapshot, &target) {
            RequestOutcome::Sent => self.assist.fix_asked = asked,
            _ if asked => self.set_status("inline suggestions: not ready to look for a fix"),
            _ => {}
        }
    }

    /// Shows `fix` if the buffer and cursor are still where it was asked for.
    fn show_assist_fix(&mut self, fix: Fix) {
        if !self.assist_fix_applies(&fix) {
            return;
        }
        let (removed, added) = fix.changes();
        let label = fix.label();
        self.assist.fix = Some(ShownFix {
            fix,
            removed,
            added,
            label,
        });
        self.request_redraw();
    }

    /// Whether `fix` is for the active buffer as it is, with the cursor on its
    /// lines in normal mode.
    fn assist_fix_applies(&self, fix: &Fix) -> bool {
        let active = self.session.active_id();
        self.mode == EditorMode::Normal
            && fix.buffer_key == active.get()
            && self
                .views
                .get(&active)
                .is_some_and(|view| view.analysis_version() == fix.version)
            && fix.covers(self.active_cursor_pos().line)
    }

    /// Asks for a fix to the cursor line: for its diagnostic, if it has one.
    /// `asked` reports finding none.
    pub(super) fn queue_assist_fix(&mut self, line: usize, asked: bool) {
        let enabled = self
            .assist
            .engine
            .as_ref()
            .is_some_and(|engine| engine.is_enabled() && (asked || engine.config().fixes));
        if !enabled {
            if asked {
                self.set_status_error("inline suggestions are off; :assist on starts them");
            }
            return;
        }
        let diagnostic = self.assist_diagnostic_on_line(line);
        self.assist.fix = None;
        self.assist.fix_due = Some((
            FixTarget {
                lines: line..line + 1,
                diagnostic,
            },
            asked,
        ));
    }

    /// The fix on screen, for the view.
    pub(crate) fn assist_fix_view(&self) -> Option<AssistFixView<'_>> {
        let shown = self
            .assist
            .fix
            .as_ref()
            .filter(|shown| self.assist_fix_applies(&shown.fix))?;
        Some(AssistFixView {
            start_line: shown.fix.start_line,
            old: &shown.fix.old,
            new: &shown.fix.new,
            removed: &shown.removed,
            added: &shown.added,
            label: &shown.label,
        })
    }

    /// Replaces the fix's lines with its new ones, as one step to undo.
    pub(super) fn apply_assist_fix(&mut self, viewport_width_cells: usize, text_vh: usize) -> bool {
        let Some(shown) = self.assist.fix.take() else {
            return false;
        };
        if !self.assist_fix_applies(&shown.fix) {
            return false;
        }
        let fix = shown.fix;
        let before = self.capture_active_undo_checkpoint();
        let active_id = self.session.active_id();
        let view = self.views.entry(active_id).or_default();
        let cursor = view.cursor.cursor;
        let buffer = self.session.active_buffer_mut();
        let last = fix.end_line() - 1;
        let last_len = buffer
            .line_string(last)
            .trim_end_matches(['\r', '\n'])
            .chars()
            .count();
        buffer.delete_range(Pos::new(fix.start_line, 0), Pos::new(last, last_len));
        buffer.insert(Pos::new(fix.start_line, 0), &fix.text());
        let line = cursor
            .line
            .min(fix.start_line + fix.new.len().saturating_sub(1));
        let line_len = buffer
            .line_string(line)
            .trim_end_matches(['\r', '\n'])
            .chars()
            .count();
        view.cursor.cursor = Pos::new(line, cursor.col.min(line_len.saturating_sub(1)));
        view.cursor
            .reconcile_after_edit(buffer, viewport_width_cells, text_vh);
        self.refresh_active_indentation();
        self.invalidate_active_render_caches();
        let _ = self.record_active_undo_if_changed(before);
        let _ = self.session.recompute_active_dirty();
        let done = match fix.kind {
            FixKind::Spacing => "fixed spacing",
            FixKind::Typo => "fixed a typo",
            FixKind::Wrap => "wrapped the line",
            FixKind::Diagnostic => "fixed the diagnostic",
        };
        self.set_status(format!("inline suggestions: {done}"));
        true
    }

    /// Sends the server the code where the cursor rests outside insert mode,
    /// once it has rested a moment, so the first suggestion there comes fast.
    fn warm_assist_at_rest(&mut self, now: Instant) {
        let rest = self.assist_rest();
        if rest != self.assist.rest {
            self.assist.rest = rest;
            self.assist.warm_at = rest
                .filter(|rest| Some(*rest) != self.assist.warmed)
                .map(|_| now + WARM_DELAY);
        }
        let Some(rest) = rest else {
            return;
        };
        if self.assist.warm_at.is_none_or(|warm_at| now < warm_at) {
            return;
        }
        self.assist.warm_at = None;
        let Some(version) = self
            .views
            .get(&rest.buffer)
            .map(|view| view.analysis_version())
        else {
            return;
        };
        let snapshot = self.assist_snapshot(rest.buffer, version, self.active_cursor_pos());
        let Some(engine) = self.assist.engine.as_mut() else {
            return;
        };
        match engine.warm(&snapshot) {
            RequestOutcome::Sent => self.assist.warmed = Some(rest),
            RequestOutcome::Skipped(SkipReason::Busy) => {
                self.assist.warm_at = Some(now + WARM_DELAY);
            }
            _ => {}
        }
    }

    /// The region the cursor is in, in a file outside insert mode.
    fn assist_rest(&self) -> Option<Rest> {
        if self.mode == EditorMode::Insert || self.has_active_snippet() {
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
        Some(Rest {
            buffer,
            region: self.active_cursor_pos().line / WARM_REGION_LINES,
        })
    }

    /// Asks ahead for the suggestion after the one showing, so it is ready
    /// the moment this one is accepted.
    fn prefetch_assist(&mut self) {
        let Some(suggestion) = self.assist.suggestion.as_ref() else {
            return;
        };
        let active = self.session.active_id();
        if suggestion.buffer_key != active.get() || self.has_active_snippet() {
            return;
        }
        let (version, anchor, text) = (
            suggestion.version,
            suggestion.anchor,
            suggestion.text().to_string(),
        );
        let start = Pos::new(
            anchor.line,
            anchor.col.saturating_sub(suggestion.replaced()),
        );
        let typed_over = Pos::new(anchor.line, anchor.col + suggestion.consumed());
        let mut snapshot = self.assist_snapshot(active, version, anchor);
        snapshot.buffer.delete_range(anchor, typed_over);
        snapshot.buffer.delete_range(start, anchor);
        snapshot.cursor = snapshot.buffer.insert(start, &text);
        if let Some(engine) = self.assist.engine.as_mut() {
            engine.prefetch(&snapshot);
        }
    }

    /// The active buffer as a request sees it.
    fn assist_snapshot(&self, buffer: BufferId, version: u64, cursor: Pos) -> Snapshot {
        Snapshot {
            buffer_key: buffer.get(),
            version,
            path: self
                .session
                .meta(buffer)
                .and_then(|meta| meta.path.as_deref())
                .map(|path| self.assist_path(path)),
            buffer: self.session.active_buffer().clone(),
            cursor,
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
        let fix_due = self.assist.fix_due.as_ref().map(|_| now);
        let lookahead_due = self
            .assist
            .lookahead
            .as_ref()
            .and_then(|lookahead| lookahead.due_at);
        [
            self.assist.due_at,
            self.assist.warm_at,
            fix_due,
            lookahead_due,
            poll,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn request_assist(&mut self, spot: Spot) {
        // Tab belongs to the snippet until it ends.
        if self.has_active_snippet() || spot.buffer != self.session.active_id() {
            return;
        }
        let snapshot = self.assist_snapshot(spot.buffer, spot.version, spot.cursor);
        let Some(engine) = self.assist.engine.as_mut() else {
            return;
        };
        if let RequestOutcome::Cached(suggestion) = engine.request(&snapshot) {
            self.assist.suggestion = Some(suggestion);
            self.request_redraw();
            self.prefetch_assist();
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
        // The suggestion's own closing brackets stand in for the ones it
        // types over.
        let suffix = self
            .session
            .active_buffer()
            .line_string(cursor.line)
            .chars()
            .skip(cursor.col + suggestion.consumed())
            .collect();
        let text = ghost_text(suggestion.first_line());
        Some(CompletionPreview { text, suffix })
    }

    /// The suggestion's lines after its first. Each is drawn as ghost text in
    /// a row of its own under the cursor line, pushing the code there down.
    pub(crate) fn assist_ghost_lines(&self) -> Vec<String> {
        self.visible_assist_suggestion()
            .map(|suggestion| {
                suggestion
                    .text()
                    .split('\n')
                    .skip(1)
                    .map(ghost_text)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// How many rows the suggestion needs under the cursor line, or a fix
    /// under its last line.
    pub(crate) fn assist_ghost_rows(&self) -> usize {
        if let Some(suggestion) = self.visible_assist_suggestion() {
            return suggestion.line_count().saturating_sub(1);
        }
        self.assist_fix_view().map_or(0, |fix| fix.new.len())
    }

    /// How many lines below the cursor line those rows open: a fix's rows go
    /// under its last line.
    pub(crate) fn assist_ghost_below(&self) -> usize {
        if self.visible_assist_suggestion().is_some() {
            return 0;
        }
        self.assist_fix_view().map_or(0, |fix| {
            (fix.start_line + fix.old.len())
                .saturating_sub(1)
                .saturating_sub(self.active_cursor_pos().line)
        })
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
        let replaced = suggestion.replaced();
        let consumed = suggestion.consumed();
        let text = match part {
            AcceptPart::All => suggestion.take_all(),
            AcceptPart::Word => suggestion.take_word(),
            AcceptPart::Line => suggestion.take_line(),
        };
        let typed_over = consumed - suggestion.consumed();
        if suggestion.is_empty() {
            self.assist.suggestion = None;
            self.assist.ask_now = true;
        }
        if text.is_empty() {
            return false;
        }
        if replaced == 0 && typed_over == 0 {
            self.insert_text_at_cursor(&text, viewport_width_cells, text_vh, true);
        } else {
            self.replace_around_cursor(replaced, typed_over, &text, viewport_width_cells, text_vh);
        }
        self.close_completion();
        self.follow_assist_edit();
        true
    }

    /// Replaces the `replaced` characters before the cursor and the
    /// `typed_over` closing brackets after it with `text`, as one step to
    /// undo.
    fn replace_around_cursor(
        &mut self,
        replaced: usize,
        typed_over: usize,
        text: &str,
        viewport_width_cells: usize,
        text_vh: usize,
    ) {
        let before = self.capture_active_insert_coalesced_checkpoint();
        let active_id = self.session.active_id();
        let view = self.views.entry(active_id).or_default();
        let cursor = view.cursor.cursor;
        let start = Pos::new(cursor.line, cursor.col.saturating_sub(replaced));
        let buffer = self.session.active_buffer_mut();
        buffer.delete_range(cursor, Pos::new(cursor.line, cursor.col + typed_over));
        buffer.delete_range(start, cursor);
        view.cursor.cursor = buffer.insert(start, text);
        view.cursor
            .reconcile_after_edit(buffer, viewport_width_cells, text_vh);
        if text.contains('\n') {
            self.refresh_active_indentation();
        }
        self.invalidate_active_render_caches();
        let _ = self.record_active_undo_if_changed(before);
        let _ = self.session.recompute_active_dirty();
    }

    /// How many characters before the cursor accepting the suggestion
    /// replaces; the preview marks them.
    pub(crate) fn assist_replaced(&self) -> usize {
        self.visible_assist_suggestion()
            .map_or(0, Suggestion::replaced)
    }

    /// Notes whether typing `typed` can follow the suggestion, before the
    /// edit: the buffer's length if a suggestion is showing.
    pub(super) fn assist_mark(&self) -> Option<usize> {
        self.visible_assist_suggestion()?;
        Some(self.session.active_buffer().len_chars())
    }

    /// Keeps the suggestion when what was typed matches its next character,
    /// and drops it otherwise.
    ///
    /// The buffer's length says what the editor did with it: one more
    /// character is a plain insert; none, moving over the closing bracket
    /// after the cursor; two, an opening bracket and its auto-paired closer.
    /// Anything else, such as a soft tab, drops the suggestion.
    pub(super) fn assist_after_typed(&mut self, typed: char, mark: Option<usize>) {
        let Some(length_before) = mark else {
            return;
        };
        let added = self
            .session
            .active_buffer()
            .len_chars()
            .checked_sub(length_before);
        let followed = self.assist.suggestion.as_mut().is_some_and(|suggestion| {
            let outcome = match (added, closing_pair(typed)) {
                (Some(0), _) => suggestion.type_through(typed, true),
                (Some(1), _) => suggestion.type_through(typed, false),
                (Some(2), Some(close)) => suggestion.type_pair(typed, close),
                _ => TypeThrough::Diverged,
            };
            outcome == TypeThrough::Matched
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
            "model" => {
                self.command_assist_models();
                return;
            }
            "fix" => {
                let line = self.active_cursor_pos().line;
                self.queue_assist_fix(line, true);
                return;
            }
            _ if argument.starts_with("model ") => {
                let id = argument["model ".len()..].trim();
                let result = engine.set_model(id);
                self.assist.suggestion = None;
                self.assist.seen = None;
                self.assist.due_at = None;
                self.request_redraw();
                match result {
                    Ok(()) => self.command_assist_model_switched(),
                    Err(error) => self.set_status_error(format!("inline suggestions: {error}")),
                }
                return;
            }
            "multiline" | "multiline toggle" => {
                engine.set_multiline(!engine.config().multiline);
                Ok(())
            }
            "multiline on" => {
                engine.set_multiline(true);
                Ok(())
            }
            "multiline off" => {
                engine.set_multiline(false);
                Ok(())
            }
            "" | "status" => {
                self.command_assist_status();
                return;
            }
            _ => {
                self.set_status(
                    "usage: assist [on|off|toggle|restart|status|fix|model [id]|multiline [on|off]]",
                );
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

    /// Lists the models to choose from, marking the one in use.
    fn command_assist_models(&mut self) {
        let Some(engine) = self.assist.engine.as_ref() else {
            return;
        };
        let config = engine.config();
        let active = (config.model_path.is_none())
            .then(|| engine.model().map(|spec| spec.id))
            .flatten();
        let mut lines = vec![(
            format!("Models; {} switches", status_key(":assist model <id>")),
            StatusMessageStyle::Normal,
        )];
        if active.is_none() {
            let custom = config
                .model_path
                .as_ref()
                .map_or_else(|| config.model.clone(), |path| path.display().to_string());
            lines.push((format!("● {custom}"), StatusMessageStyle::Normal));
        }
        for spec in redox_assist::MODELS {
            let marker = if active == Some(spec.id) { "●" } else { " " };
            let download = if spec.is_downloaded() {
                "downloaded".to_string()
            } else {
                format!("{:.1} GB download", spec.size_gb)
            };
            lines.push((
                format!("{marker} {}", spec.name),
                StatusMessageStyle::Normal,
            ));
            lines.push((
                format!("  {} · {download}", spec.id),
                StatusMessageStyle::Dim,
            ));
            lines.push((format!("  {}", spec.summary), StatusMessageStyle::Dim));
        }
        self.set_status_lines(lines);
    }

    fn command_assist_model_switched(&mut self) {
        let Some(engine) = self.assist.engine.as_ref() else {
            return;
        };
        let (name, id, download) = match engine.model() {
            Some(spec) => (
                spec.name.to_string(),
                spec.id.to_string(),
                (!spec.is_downloaded()).then_some(spec.size_gb),
            ),
            None => (
                engine.config().model.clone(),
                engine.config().model.clone(),
                None,
            ),
        };
        let state = if !engine.is_enabled() {
            format!(
                "used once suggestions are on ({})",
                status_key(":assist on")
            )
        } else if let Some(size) = download {
            format!("downloading {size:.1} GB, then loading")
        } else {
            "loading".to_string()
        };
        self.set_status_lines(vec![
            (
                format!("Inline suggestions: {name}, {state}"),
                StatusMessageStyle::Normal,
            ),
            (
                format!("For this session; set model = \"{id}\" under [assist] to keep it"),
                StatusMessageStyle::Dim,
            ),
        ]);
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
        let length = if engine.is_multiline() {
            format!("up to {} lines", engine.config().line_limit())
        } else if engine.config().multiline {
            "one line (max_lines is 1)".to_string()
        } else {
            format!("one line; {} allows more", status_key(":assist multiline"))
        };
        let mut lines = vec![
            (format!("Inline suggestions: {state}"), style),
            (format!("Model: {model}"), StatusMessageStyle::Normal),
            (format!("Length: {length}"), StatusMessageStyle::Normal),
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

/// A suggestion's line as it is drawn: tabs take the width typed ones would.
fn ghost_text(line: &str) -> String {
    line.replace('\t', &" ".repeat(crate::SOFT_TAB_WIDTH))
}

/// The buffer line a click `row_offset` rows below the top of the view lands
/// on, counted from the first line shown, while `ghost_rows` rows of a
/// suggestion sit under the cursor row. A click on the suggestion counts as a
/// click on the cursor line.
/// The line to review after insert mode: of the lines of `after` that
/// differ from `before`, the buffer as insert mode found it, the cursor line
/// or the one nearest it. A long buffer gives the cursor line.
fn review_line(before: &TextBuffer, after: &TextBuffer, cursor_line: usize) -> Option<usize> {
    let (old_len, new_len) = (before.len_lines(), after.len_lines());
    if new_len > REVIEW_SCAN_LINES || old_len > REVIEW_SCAN_LINES {
        return Some(cursor_line);
    }
    let same = |old: usize, new: usize| before.line_string(old) == after.line_string(new);
    let mut first = 0;
    while first < old_len.min(new_len) && same(first, first) {
        first += 1;
    }
    if first == old_len && first == new_len {
        return None;
    }
    let mut kept_end = 0;
    while kept_end < old_len.min(new_len) - first
        && same(old_len - 1 - kept_end, new_len - 1 - kept_end)
    {
        kept_end += 1;
    }
    // A deleted line leaves the one after it to review.
    let last = (new_len - kept_end).max(first + 1).min(new_len) - 1;
    Some(cursor_line.clamp(first, last.max(first)))
}

pub(super) fn line_offset_around_ghost_rows(
    row_offset: usize,
    cursor_row: usize,
    ghost_rows: usize,
) -> usize {
    match row_offset.checked_sub(cursor_row) {
        Some(below) => cursor_row + below.saturating_sub(ghost_rows),
        None => row_offset,
    }
}

/// The bracket that auto-pairing types after `open`.
fn closing_pair(open: char) -> Option<char> {
    match open {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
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
                cut_short: false,
                timings: None,
            })
        }
    }

    fn editor(text: &str, model: &FakeModel) -> EditorState {
        editor_with_pause(text, model, 0)
    }

    /// An editor that waits `debounce_ms` for typing to pause before asking.
    fn editor_with_pause(text: &str, model: &FakeModel, debounce_ms: u64) -> EditorState {
        let mut state = EditorState::new(EditorSession::open_initial_unnamed().unwrap());
        *state.session.active_buffer_mut() = TextBuffer::from_text(text);
        let mut engine = Assist::new(AssistConfig {
            enabled: true,
            managed: false,
            debounce_ms,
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

    fn move_cursor(state: &mut EditorState, to: Pos) {
        let id = state.session.active_id();
        state.views.entry(id).or_default().cursor.cursor = to;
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
    fn the_next_suggestion_is_asked_ahead_and_shows_right_after_tab() {
        let model = FakeModel::new(&["42;", " // done"]);
        // Pauses for typing would fail this test: only Tab may skip them.
        let mut state = editor_with_pause("let x = \n", &model, 60_000);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state.update_assist(Instant::now());
        state.assist.due_at = Some(Instant::now());
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("42;"));
        assert_eq!(model.requests(), 2, "the suggestion after it was asked for");
        let ahead = model.seen.lock().unwrap()[1].clone();
        assert_eq!(ahead.context.prompt, "let x = 42;");

        press(&mut state, InputAction::SnippetNext);
        state.update_assist(Instant::now());
        assert_eq!(ghost(&state).as_deref(), Some(" // done"));
        settle(&mut state);
        assert_eq!(model.requests(), 3, "and the one after that");
    }

    #[test]
    fn resting_outside_insert_mode_warms_the_server_up_once_per_region() {
        let model = FakeModel::new(&[]);
        let text: String = (0..200).map(|n| format!("let v{n} = {n};\n")).collect();
        let mut state = editor(&text, &model);
        let start = Instant::now();
        state.update_assist(start);
        assert_eq!(model.requests(), 0, "not before the cursor rests");
        state.update_assist(start + WARM_DELAY);
        settle(&mut state);
        assert_eq!(model.requests(), 1);
        assert_eq!(model.seen.lock().unwrap()[0].n_predict, 0);

        // Nearby moves need nothing more; a jump does.
        let later = Instant::now();
        move_cursor(&mut state, Pos::new(10, 0));
        state.update_assist(later);
        state.update_assist(later + WARM_DELAY);
        settle(&mut state);
        assert_eq!(model.requests(), 1);
        move_cursor(&mut state, Pos::new(150, 0));
        let later = Instant::now();
        state.update_assist(later);
        state.update_assist(later + WARM_DELAY);
        settle(&mut state);
        assert_eq!(model.requests(), 2);
    }

    #[test]
    fn suggests_inside_parentheses_with_code_after_them() {
        let model = FakeModel::new(&["value: u32) -> Self {"]);
        let mut state = editor("fn new() -> Self {\n}\n", &model);
        press(&mut state, InputAction::SetMode(EditorMode::Insert));
        move_cursor(&mut state, Pos::new(0, 7));
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("value: u32"));
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 0), "fn new(value: u32) -> Self {");
    }

    #[test]
    fn accepting_replaces_loose_spaces_the_model_spaced_differently() {
        let model = FakeModel::new(&[" 42;"]);
        let mut state = editor("let x =   \n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("42;"));
        assert_eq!(state.assist_replaced(), 2);
        let window = draw(&mut state, 40, 6);
        let (row, _) = row_with(&window, 6, "let x =");
        assert!(
            window.row_text(row).contains("let x = ··42;"),
            "{}",
            window.row_text(row)
        );

        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 0), "let x = 42;");
        assert_eq!(state.active_cursor_pos(), Pos::new(0, 11));
        press(&mut state, InputAction::SetMode(EditorMode::Normal));
        press(&mut state, InputAction::Undo);
        assert_eq!(
            line(&state, 0),
            "let x =   ",
            "one undo restores the spaces"
        );
    }

    const TYPO: &str = "fn sum() -> u32 {\n    let total = 3;\n    retrun total\n}\n";

    /// Types `;` at the end of line 2 of [`TYPO`] and leaves insert mode.
    fn edit_line_two(state: &mut EditorState) {
        move_cursor(state, Pos::new(2, 0));
        press(
            state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(state);
        press(state, InputAction::InsertChar(';'));
        settle(state);
        press(state, InputAction::SetMode(EditorMode::Normal));
        settle(state);
    }

    #[test]
    fn leaving_insert_mode_offers_a_fix_for_the_lines_edited() {
        // Two empty answers in insert mode, then the fix.
        let model = FakeModel::new(&["", "", "return total;"]);
        let mut state = editor(TYPO, &model);
        edit_line_two(&mut state);
        let asked = model.seen.lock().unwrap()[2].clone();
        assert_eq!(asked.context.prompt, "    ");
        assert_eq!(asked.context.input_suffix, "\n}\n\n");
        let fix = state.assist_fix_view().expect("a fix on screen");
        assert_eq!((fix.start_line, fix.label), (2, "fix typo"));
        assert_eq!(state.assist_ghost_rows(), 1);

        let window = draw(&mut state, 50, 8);
        let (row, text) = row_with(&window, 8, "retrun total;");
        assert!(
            window
                .row_text(row + 1)
                .contains("return total;  ⇥ fix typo"),
            "{text}"
        );
        assert!(
            window.row_text(row + 2).contains('}'),
            "the code below moves down"
        );

        press(&mut state, InputAction::AssistApplyFix);
        assert_eq!(line(&state, 2), "    return total;");
        assert!(state.assist_fix_view().is_none());
        press(&mut state, InputAction::Undo);
        assert_eq!(
            line(&state, 2),
            "    retrun total;",
            "one undo takes it back"
        );
    }

    #[test]
    fn a_line_too_long_for_the_file_is_offered_wrapped() {
        let wide =
            "    let summary = format_summary_line(total(items), mean(items), items.len(), first)";
        // An empty answer in insert mode, then none to the review: the wrap
        // needs no model.
        let model = FakeModel::new(&["", ""]);
        let mut state = editor(&format!("fn report() {{\n{wide}\n}}\n"), &model);
        state.session.active_meta_mut().path =
            Some(std::path::PathBuf::from("/tmp/redox-assist-wrap-test.ts"));
        move_cursor(&mut state, Pos::new(1, 0));
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        press(&mut state, InputAction::InsertChar(';'));
        settle(&mut state);
        press(&mut state, InputAction::SetMode(EditorMode::Normal));
        settle(&mut state);
        let fix = state.assist_fix_view().expect("a wrap on screen");
        assert_eq!(fix.label, "wrap line");
        assert_eq!(state.assist_ghost_rows(), 3);

        press(&mut state, InputAction::AssistApplyFix);
        assert_eq!(line(&state, 1), "    let summary = format_summary_line(");
        assert_eq!(
            line(&state, 2),
            "        total(items), mean(items), items.len(), first"
        );
        assert_eq!(line(&state, 3), "    );");
        assert_eq!(line(&state, 4), "}");
        assert_eq!(state.active_cursor_pos().line, 1);
        press(&mut state, InputAction::Undo);
        assert_eq!(line(&state, 1), format!("{wide};"));
    }

    #[test]
    fn a_fix_goes_away_when_the_cursor_leaves_its_lines() {
        let model = FakeModel::new(&["", "", "return total;"]);
        let mut state = editor(TYPO, &model);
        edit_line_two(&mut state);
        assert!(state.assist_fix_view().is_some());
        move_cursor(&mut state, Pos::new(0, 0));
        state.update_assist(Instant::now());
        assert!(state.assist_fix_view().is_none());
        assert!(state.assist.fix.is_none());
        press(&mut state, InputAction::AssistApplyFix);
        assert_eq!(
            line(&state, 2),
            "    retrun total;",
            "Tab does nothing then"
        );
    }

    #[test]
    fn rewrites_that_are_not_fixes_are_never_shown() {
        let model = FakeModel::new(&["", "", "total * 2"]);
        let mut state = editor(TYPO, &model);
        edit_line_two(&mut state);
        assert_eq!(model.requests(), 3);
        assert!(state.assist_fix_view().is_none());
    }

    #[test]
    fn assist_fix_says_when_it_finds_nothing() {
        let model = FakeModel::new(&["something else entirely"]);
        let mut state = editor(TYPO, &model);
        move_cursor(&mut state, Pos::new(2, 4));
        run_command(&mut state, "assist fix");
        settle(&mut state);
        assert_eq!(model.requests(), 1);
        assert!(
            status_text(&state).contains("no fix found"),
            "{}",
            status_text(&state)
        );
    }

    #[test]
    fn jumping_to_a_diagnostic_offers_a_fix_for_it() {
        let model = FakeModel::new(&["let x: u32 = 5;"]);
        let mut state = editor("fn main() {\n    let x: u32 = \"5\";\n}\n", &model);
        state.session.active_meta_mut().path =
            Some(std::path::PathBuf::from("/tmp/redox-assist-fix-test.rs"));
        state.insert_test_diagnostic(1, "mismatched types\nexpected `u32`, found `&str`");
        state.toggle_diagnostics_popup();
        state.diagnostics_popup_open_selected();
        settle(&mut state);
        let asked = model.seen.lock().unwrap()[0].clone();
        assert!(
            asked
                .context
                .input_prefix
                .ends_with("    // FIXME: mismatched types\n"),
            "{}",
            asked.context.input_prefix
        );
        let fix = state.assist_fix_view().expect("a fix for the diagnostic");
        assert_eq!(fix.label, "fix diagnostic");
        press(&mut state, InputAction::AssistApplyFix);
        assert_eq!(line(&state, 1), "    let x: u32 = 5;");
    }

    #[test]
    fn the_review_takes_the_edited_line_nearest_the_cursor() {
        let before = TextBuffer::from_text("a\nb\nc\nd\n");
        let lines =
            |after: &str, cursor| review_line(&before, &TextBuffer::from_text(after), cursor);
        assert_eq!(lines("a\nb\nc\nd\n", 0), None);
        assert_eq!(lines("a\nB\nc\nd\n", 1), Some(1));
        assert_eq!(lines("a\nB\nnew\nc\nD\n", 2), Some(2), "the cursor line");
        assert_eq!(
            lines("a\nB\nnew\nc\nD\n", 0),
            Some(1),
            "the nearest edited line"
        );
        assert_eq!(lines("a\nB\nnew\nc\nD\n", 9), Some(4));
        assert_eq!(
            lines("a\nc\nd\n", 1),
            Some(1),
            "a deleted line reviews the one after"
        );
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
        assert_eq!(model.requests(), 2, "the suggestion and the one after it");

        press(&mut state, InputAction::InsertChar('x'));
        assert_eq!(ghost(&state), None);
        assert_eq!(line(&state, 0), "let x = 4x");
    }

    fn suffix(state: &EditorState) -> Option<String> {
        state.assist_preview().map(|preview| preview.suffix)
    }

    #[test]
    fn typing_brackets_follows_a_suggestion_through_auto_pairing() {
        let model = FakeModel::new(&["(x) + 1"]);
        let mut state = editor("let y = f\n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("(x) + 1"));

        // `(` comes with its `)`, which the suggestion's own `)` stands for.
        press(&mut state, InputAction::InsertChar('('));
        assert_eq!(line(&state, 0), "let y = f()");
        assert_eq!(ghost(&state).as_deref(), Some("x) + 1"));
        assert_eq!(suffix(&state).as_deref(), Some(""), "the `)` is hidden");

        press(&mut state, InputAction::InsertChar('x'));
        assert_eq!(ghost(&state).as_deref(), Some(") + 1"));
        // Typing `)` moves over the buffer's.
        press(&mut state, InputAction::InsertChar(')'));
        assert_eq!(line(&state, 0), "let y = f(x)");
        assert_eq!(ghost(&state).as_deref(), Some(" + 1"));

        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 0), "let y = f(x) + 1");
    }

    #[test]
    fn a_suggestion_inside_auto_paired_brackets_closes_them_itself() {
        let model = FakeModel::new(&["ls *LetStatement) String() string {"]);
        let mut state = editor("func ()\n", &model);
        move_cursor(&mut state, Pos::new(0, 6));
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::Insert),
        );
        settle(&mut state);
        assert_eq!(
            ghost(&state).as_deref(),
            Some("ls *LetStatement) String() string {")
        );
        assert_eq!(suffix(&state).as_deref(), Some(""));

        press(&mut state, InputAction::AssistAcceptWord);
        assert_eq!(line(&state, 0), "func (ls)", "the bracket is still ahead");
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 0), "func (ls *LetStatement) String() string {");
        assert_eq!(state.active_cursor_pos(), Pos::new(0, 41));
    }

    #[test]
    fn the_suggestion_follows_the_completion_selected() {
        let model = FakeModel::new(&[".len();", ".iter().count();"]);
        let mut state = editor("let n = na\n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state.open_test_completion(&["name", "names"]);
        settle(&mut state);
        let preview = state.completion_preview().unwrap();
        assert_eq!(preview.text, "me.len();");
        assert!(
            model.seen.lock().unwrap()[0]
                .context
                .prompt
                .ends_with("let n = name"),
            "asked about the buffer with the completion in it"
        );

        press(&mut state, InputAction::CompletionMoveNext);
        assert_eq!(
            state.completion_preview().unwrap().text,
            "mes",
            "the old suggestion is gone"
        );
        settle(&mut state);
        assert_eq!(
            state.completion_preview().unwrap().text,
            "mes.iter().count();"
        );

        // Accepting the completion shows the suggestion without asking again.
        press(&mut state, InputAction::CompletionAccept);
        assert_eq!(line(&state, 0), "let n = names");
        assert_eq!(ghost(&state).as_deref(), Some(".iter().count();"));
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 0), "let n = names.iter().count();");
    }

    #[test]
    fn a_suggestion_that_lengthens_the_completion_is_not_shown() {
        let model = FakeModel::new(&["s[0]"]);
        let mut state = editor("let n = na\n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state.open_test_completion(&["name"]);
        settle(&mut state);
        assert_eq!(model.requests(), 1);
        assert_eq!(state.completion_preview().unwrap().text, "me");
        press(&mut state, InputAction::CompletionAccept);
        assert_eq!(ghost(&state), None);
    }

    #[test]
    fn closing_the_popup_asks_about_the_buffer_as_it_is() {
        let model = FakeModel::new(&[".len();", " + 1;"]);
        let mut state = editor("let n = na\n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state.open_test_completion(&["name"]);
        settle(&mut state);
        assert_eq!(state.completion_preview().unwrap().text, "me.len();");
        state.close_completion();
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some(" + 1;"));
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

    const BLOCK: &str = "fn main() {\n    \n}\nfn other() {}\n";
    const THREE_LINES: &str = "let a = 1;\n    let b = 2;\n    a + b";

    /// Starts inserting at the end of the empty line in [`BLOCK`].
    fn insert_in_block(model: &FakeModel) -> EditorState {
        let mut state = editor(BLOCK, model);
        press(
            &mut state,
            InputAction::Motion {
                motion: redox_core::motion::Motion::Down,
                count: 1,
            },
        );
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        state
    }

    fn draw(state: &mut EditorState, width: u16, height: u16) -> crate::tests::TestWindow {
        let mut window = crate::tests::TestWindow::new(width, height);
        crate::view::draw_buffer_view(
            state,
            &crate::ui::UiStyle::default(),
            &mut window,
            &mut crate::app::FramePerfSample::default(),
        )
        .unwrap();
        window
    }

    /// The first row showing `text`, and the row as drawn.
    fn row_with(window: &crate::tests::TestWindow, height: u16, text: &str) -> (u16, String) {
        (0..height)
            .map(|row| (row, window.row_text(row)))
            .find(|(_, drawn)| drawn.contains(text))
            .unwrap_or_else(|| panic!("no row shows {text:?}"))
    }

    #[test]
    fn a_multi_line_suggestion_opens_rows_under_the_cursor() {
        let model = FakeModel::new(&[THREE_LINES]);
        let mut state = insert_in_block(&model);
        assert_eq!(ghost(&state).as_deref(), Some("let a = 1;"));
        assert_eq!(state.assist_ghost_lines(), ["    let b = 2;", "    a + b"]);
        assert_eq!(state.assist_ghost_rows(), 2);

        let window = draw(&mut state, 60, 16);
        let (first, _) = row_with(&window, 16, "let a = 1;");
        let second = window.row_text(first + 1);
        let third = window.row_text(first + 2);
        assert!(second.contains("    let b = 2;"), "{second:?}");
        assert!(third.contains("    a + b"), "{third:?}");
        // The suggestion's rows belong to no line, so they carry no number.
        for row in [&second, &third] {
            let gutter = row.split('▕').next().unwrap();
            assert!(gutter.trim().is_empty(), "{row:?}");
        }
        // The code under the cursor moves down by the two rows.
        let closing = window.row_text(first + 3);
        assert!(closing.trim_end().ends_with('}'), "{closing:?}");
        assert!(
            closing.split('▕').next().unwrap().contains('1'),
            "{closing:?}"
        );
        assert!(window.row_text(first + 4).contains("fn other() {}"));

        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 1), "    let a = 1;");
        assert_eq!(line(&state, 2), "    let b = 2;");
        assert_eq!(line(&state, 3), "    a + b");
        assert_eq!(line(&state, 4), "}");
        assert_eq!(state.active_cursor_pos(), Pos::new(3, 9));
        assert_eq!(state.assist_ghost_rows(), 0);

        // Without a suggestion the rows close up again.
        let window = draw(&mut state, 60, 16);
        let (last, _) = row_with(&window, 16, "a + b");
        assert!(window.row_text(last + 1).trim_end().ends_with('}'));
    }

    #[test]
    fn a_multi_line_suggestion_is_accepted_a_line_at_a_time() {
        let model = FakeModel::new(&[THREE_LINES]);
        let mut state = insert_in_block(&model);

        press(&mut state, InputAction::AssistAcceptLine);
        assert_eq!(line(&state, 1), "    let a = 1;");
        assert_eq!(ghost(&state).as_deref(), Some(""));
        assert_eq!(state.assist_ghost_lines(), ["    let b = 2;", "    a + b"]);
        let window = draw(&mut state, 60, 16);
        let (first, _) = row_with(&window, 16, "let a = 1;");
        assert!(window.row_text(first + 1).contains("let b = 2;"));
        assert!(window.row_text(first + 3).trim_end().ends_with('}'));

        press(&mut state, InputAction::AssistAcceptLine);
        assert_eq!(line(&state, 2), "    let b = 2;");
        assert_eq!(state.assist_ghost_lines(), ["    a + b"]);
        press(&mut state, InputAction::AssistAcceptLine);
        assert_eq!(line(&state, 3), "    a + b");
        assert_eq!(line(&state, 4), "}");
        assert!(!state.has_assist_suggestion());
        assert_eq!(model.requests(), 2, "the suggestion and the one after it");
    }

    #[test]
    fn lines_that_do_not_fit_are_counted_on_the_last_row_that_does() {
        let model = FakeModel::new(&["g1\n    g2\n    g3\n    g4\n    g5\n    g6\n    g7"]);
        let mut state = insert_in_block(&model);
        assert_eq!(state.assist_ghost_rows(), 6);

        let height = 7;
        let window = draw(&mut state, 60, height);
        let (first, _) = row_with(&window, height, "g1");
        let shown = (first + 1..height)
            .filter(|row| {
                let drawn = window.row_text(*row);
                (2..=7).any(|line| drawn.contains(&format!("    g{line}")))
            })
            .count();
        assert!((1..6).contains(&shown), "{shown} rows shown");
        let (_, last) = row_with(&window, height, "… +");
        let hidden = 6 - shown;
        let plural = if hidden == 1 { "" } else { "s" };
        assert!(
            last.contains(&format!("g{} … +{hidden} line{plural}", shown + 1)),
            "{last:?}"
        );
        // Nothing of the suggestion reaches the status bar.
        assert!(!window.row_text(height - 1).contains("    g"));
    }

    #[test]
    fn only_the_active_pane_makes_room_for_a_suggestion() {
        let model = FakeModel::new(&[THREE_LINES]);
        let mut state = editor(BLOCK, &model);
        state.split_active_pane(crate::app::state::SplitAxis::Vertical);
        press(
            &mut state,
            InputAction::Motion {
                motion: redox_core::motion::Motion::Down,
                count: 1,
            },
        );
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert_eq!(state.assist_ghost_rows(), 2);

        let window = draw(&mut state, 100, 16);
        let (first, _) = row_with(&window, 16, "let a = 1;");
        assert!(window.row_text(first + 1).contains("let b = 2;"));
        assert!(window.row_text(first + 2).contains("a + b"));
        // One pane shows `}` right under the cursor line, the other two rows lower.
        let closing_rows: Vec<u16> = (0..16)
            .filter(|row| {
                window.row_text(*row).contains('}') && !window.row_text(*row).contains('{')
            })
            .collect();
        assert_eq!(closing_rows, [first + 1, first + 3]);
    }

    #[test]
    fn clicks_under_a_suggestion_land_on_the_line_drawn_there() {
        assert_eq!(line_offset_around_ghost_rows(1, 2, 3), 1);
        assert_eq!(line_offset_around_ghost_rows(2, 2, 3), 2);
        assert_eq!(line_offset_around_ghost_rows(3, 2, 3), 2);
        assert_eq!(line_offset_around_ghost_rows(5, 2, 3), 2);
        assert_eq!(line_offset_around_ghost_rows(6, 2, 3), 3);
        assert_eq!(line_offset_around_ghost_rows(6, 2, 0), 6);

        let _lock = super::super::global_test_state_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let model = FakeModel::new(&[THREE_LINES]);
        let mut state = insert_in_block(&model);
        let (config, _) = crate::launch::LaunchConfig {
            default_only: true,
            ..crate::launch::LaunchConfig::default()
        }
        .load()
        .unwrap();
        state.configure_mouse(
            config.mouse,
            config.mouse_invert_vertical,
            config.mouse_invert_horizontal,
            config.mouse_scroll_step_vertical,
            config.mouse_scroll_step_horizontal,
        );
        let window = draw(&mut state, 60, 16);
        let (row, drawn) = row_with(&window, 16, "fn other() {}");
        let column = drawn.chars().position(|c| c == 'o').unwrap() as u16;
        let mut clipboard = None;
        crate::event_loop::handle_editor_event(
            &mut state,
            &mut clipboard,
            minui::prelude::input::Event::MouseClick {
                x: column,
                y: row,
                button: minui::MouseButton::Left,
            },
        );
        assert_eq!(state.active_cursor_pos().line, 3);
    }

    fn run_command(state: &mut EditorState, command: &str) {
        state.mode = EditorMode::Command;
        state.command_line = command.to_string();
        state.apply_input(InputAction::CommandEnter, 80, 24);
    }

    fn status_text(state: &EditorState) -> String {
        state.status_msg.clone().unwrap_or_default()
    }

    #[test]
    fn assist_commands_reach_their_subcommands() {
        let model = FakeModel::new(&[]);
        let mut state = editor(BLOCK, &model);
        run_command(&mut state, "assist multiline");
        assert!(!state.assist.engine.as_ref().unwrap().is_multiline());
        run_command(&mut state, "assist multiline on");
        assert!(state.assist.engine.as_ref().unwrap().is_multiline());

        run_command(&mut state, "assist model");
        let listing = status_text(&state);
        for spec in redox_assist::MODELS {
            assert!(listing.contains(spec.name), "{listing}");
            assert!(listing.contains(spec.id), "{listing}");
        }
        assert!(listing.contains("● Qwen2.5-Coder 1.5B"), "{listing}");

        // The test model runs on a server Redox doesn't manage.
        run_command(&mut state, "assist model qwen2.5-coder-7b");
        assert!(status_text(&state).contains("assist.managed is false"));
        assert_eq!(
            state.assist.engine.as_ref().unwrap().model().unwrap().id,
            "qwen2.5-coder-1.5b"
        );

        state.configure_command_completions(std::iter::empty());
        assert!(
            state
                .configured_command_completions
                .contains(&"assist model qwen2.5-coder-7b".to_string())
        );
    }

    #[test]
    fn multiline_can_be_switched_off_and_on() {
        // Each suggestion is followed by a request for the one after it.
        let model = FakeModel::new(&[THREE_LINES, "", THREE_LINES]);
        let mut state = insert_in_block(&model);
        assert_eq!(state.assist_ghost_rows(), 2);

        state.command_assist("multiline off");
        assert!(!state.assist.engine.as_ref().unwrap().is_multiline());
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("let a = 1;"));
        assert_eq!(state.assist_ghost_rows(), 0);
        assert_eq!(model.requests(), 4);

        state.command_assist("multiline");
        assert!(state.assist.engine.as_ref().unwrap().is_multiline());
        settle(&mut state);
        assert_eq!(state.assist_ghost_rows(), 2, "served from the cache");
        assert_eq!(model.requests(), 4);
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
        assert_eq!(model.requests(), 2, "the suggestion and the one after it");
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
