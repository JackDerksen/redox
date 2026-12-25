//! Coordinates inline suggestions, popup lookahead, and normal-mode fixes.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use redox_assist::{
    Assist, AssistConfig, AssistStatus, Fix, FixKind, FixOutcome, FixTarget, RequestOutcome,
    SkipReason, Snapshot, Suggestion, TypeThrough,
};
use redox_core::{BufferId, BufferKind, BufferLoadPhase, Pos, TextBuffer, TextDiff};

use super::lsp::CompletionPreview;
use super::{EditorMode, EditorState, StatusMessageStyle, status_key};

const STARTING_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SPINNER_DELAY: Duration = Duration::from_millis(150);

const WARM_DELAY: Duration = Duration::from_millis(400);

/// Nearby cursor positions already share most of the cached prompt.
const WARM_REGION_LINES: usize = 64;

/// Reserve the high bit for speculative versions of the buffer.
const LOOKAHEAD_VERSIONS: u64 = 1 << 63;

#[derive(Debug, Default)]
pub(super) struct AssistState {
    engine: Option<Assist>,
    generating_since: Option<Instant>,
    spinner: Option<&'static str>,
    row_starts: Vec<Option<Instant>>,
    suggestion: Option<Suggestion>,
    due_at: Option<Instant>,
    seen: Option<Spot>,
    /// Requests survive startup. Dismissals last until the cursor moves or the buffer changes.
    intent: Option<(Spot, Intent)>,
    status: Option<AssistStatus>,
    focus: Option<(BufferId, usize)>,
    /// Skip debounce after accepting the entire suggestion.
    ask_now: bool,
    rest: Option<Rest>,
    warm_at: Option<Instant>,
    warmed: Option<Rest>,
    fix: Option<ShownFix>,
    /// The flag distinguishes explicit requests, which report an empty result.
    fix_due: Option<(FixTarget, bool)>,
    fix_asked: bool,
    insert_start: Option<(BufferId, TextBuffer)>,
    lookahead: Option<Lookahead>,
    arriving: Option<Arriving>,
}

/// Only replay uninterrupted typing between the request and the current cursor.
#[derive(Debug)]
struct Arriving {
    origin: Spot,
    current: Spot,
    manual: bool,
    /// Preserve the selected word even if the stream starts after acceptance.
    after_word: bool,
    typed: Vec<Typed>,
}

impl Arriving {
    fn catch_up(&self, mut suggestion: Suggestion, spot: Spot) -> Option<Suggestion> {
        if !self.origin.allows(&suggestion)
            || spot != self.current
            || (self.after_word && continues_word(&suggestion))
        {
            return None;
        }
        // A completion may have inserted an import above the cursor.
        // Ordinary typing can only advance the column.
        suggestion.anchor.line = spot.cursor.line;
        for step in &self.typed {
            if step.replay(&mut suggestion) != TypeThrough::Matched {
                return None;
            }
        }
        suggestion.version = spot.version;
        spot.allows(&suggestion).then_some(suggestion)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Typed {
    /// `over`: the editor moved over the closing bracket after the cursor
    /// instead of inserting `c`.
    Char {
        c: char,
        over: bool,
    },
    Pair {
        open: char,
        close: char,
    },
}

impl Typed {
    fn replay(self, suggestion: &mut Suggestion) -> TypeThrough {
        match self {
            Self::Char { c, over } => suggestion.type_through(c, over),
            Self::Pair { open, close } => suggestion.type_pair(open, close),
        }
    }
}

/// A prediction for the buffer after accepting the selected completion.
#[derive(Debug)]
struct Lookahead {
    /// Also identifies the selection and its original cursor position.
    version: u64,
    /// Snippets own Tab and have no lookahead target.
    target: Option<LookaheadTarget>,
    due_at: Option<Instant>,
    suggestion: Option<Suggestion>,
}

impl Lookahead {
    fn request(&mut self, engine: &mut Assist) {
        self.due_at = None;
        let Some(target) = &self.target else {
            return;
        };
        match engine.request(&target.snapshot) {
            RequestOutcome::Cached(suggestion) => self.offer(suggestion),
            RequestOutcome::Sent | RequestOutcome::Skipped(SkipReason::NothingToSuggest) => {}
            RequestOutcome::Skipped(_) => self.target = None,
        }
    }

    /// Never extend a selected identifier, e.g. `name` to `names[0]`.
    fn offer(&mut self, suggestion: Suggestion) {
        let runs_on = self.target.as_ref().is_some_and(|target| target.ends_word)
            && continues_word(&suggestion);
        if !runs_on {
            self.suggestion = Some(suggestion);
        }
    }
}

fn continues_word(suggestion: &Suggestion) -> bool {
    suggestion
        .text()
        .starts_with(|c: char| c.is_alphanumeric() || c == '_')
}

#[derive(Debug)]
struct LookaheadTarget {
    snapshot: Snapshot,
    line: String,
    ends_word: bool,
}

#[derive(Debug)]
struct ShownFix {
    fix: Fix,
    removed: Vec<Vec<bool>>,
    added: Vec<Vec<bool>>,
    label: String,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intent {
    Request,
    Dismiss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AcceptPart {
    All,
    Word,
    Line,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssistIndicator {
    /// Loading the model, or asleep until the next request wakes it.
    Waiting,
    Generating(&'static str),
    Ready,
    Failed,
}

impl EditorState {
    /// Drop the old engine before loading another model.
    pub(crate) fn configure_assist(&mut self, config: AssistConfig) {
        self.assist = AssistState::default();
        match Assist::new(config) {
            Ok(mut engine) => {
                engine.set_log_path(Some(assist_log_path()));
                if engine.is_enabled()
                    && let Err(error) = engine.start()
                {
                    self.set_status_error(format!("inline suggestions: {error}"));
                    self.assist.status = Some(engine.status());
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

    pub(super) fn update_assist(&mut self, now: Instant) {
        self.update_suggestions(now);
        self.update_assist_animation(now);
    }

    fn update_assist_animation(&mut self, now: Instant) {
        let spinner = if self
            .assist
            .engine
            .as_ref()
            .is_some_and(Assist::is_generating)
        {
            let start = *self.assist.generating_since.get_or_insert(now);
            now.saturating_duration_since(start)
                .checked_sub(SPINNER_DELAY)
                .map(|elapsed| self.loading_spinner(elapsed))
        } else {
            self.assist.generating_since = None;
            None
        };
        if self.assist.spinner != spinner {
            self.assist.spinner = spinner;
            self.request_redraw();
        }

        if let Some(Some(last)) = self.assist.row_starts.last()
            && (self.assist.suggestion.is_none()
                || now.saturating_duration_since(*last)
                    >= self.animations.duration(self.animations.assist_fade_ms))
        {
            self.assist.row_starts.clear();
            self.request_redraw();
        }
    }

    pub(super) fn assist_fading(&self) -> bool {
        !self.assist.row_starts.is_empty()
    }

    pub(crate) fn assist_row_accent(&self, row: usize, now: Instant) -> f32 {
        let Some(Some(start)) = self.assist.row_starts.get(row) else {
            return 0.0;
        };
        let duration = self.animations.duration(self.animations.assist_fade_ms);
        if duration.is_zero() {
            return 0.0;
        }
        let elapsed = now.saturating_duration_since(*start);
        (1.0 - elapsed.as_secs_f32() / duration.as_secs_f32())
            .max(0.0)
            .powi(2)
    }

    fn show_suggestion(&mut self, suggestion: Suggestion, now: Instant) {
        let duration = self.animations.duration(self.animations.assist_fade_ms);
        if !duration.is_zero() {
            // Stream updates include earlier lines. Only accent the newly arrived rows.
            let previous = self
                .assist
                .suggestion
                .as_ref()
                .map_or(0, Suggestion::line_count);
            let count = suggestion.line_count();
            if count > previous {
                let starts = &mut self.assist.row_starts;
                starts.resize(previous, None);
                let stagger = (duration / 8).min(Duration::from_millis(20));
                let first = starts.last().copied().flatten().unwrap_or(now).max(now);
                starts
                    .extend((0..count - previous).map(|i| Some(first + stagger * i.min(4) as u32)));
            }
        }
        self.assist.suggestion = Some(suggestion);
        self.request_redraw();
    }

    fn update_suggestions(&mut self, now: Instant) {
        let Some(engine) = self.assist.engine.as_mut() else {
            return;
        };
        engine.maintain(now);
        let enabled = engine.is_enabled();
        let automatic = engine.config().automatic;
        let polled = engine.poll();
        let still_arriving = engine.is_generating();
        // Read status after polling so failures appear in the same frame.
        let status = engine.status();
        let became_ready = status == AssistStatus::Ready
            && self.assist.status.as_ref() != Some(&AssistStatus::Ready);
        let fix = engine.take_fix();
        let needs_restart = engine.needs_restart();
        // Cancelled fixes have no outcome to report.
        let fix_asked = std::mem::take(&mut self.assist.fix_asked);
        self.assist.fix_asked = fix_asked && fix.is_none() && engine.is_fixing();
        if let Some(suggestion) = polled {
            if let Some(lookahead) = self
                .assist
                .lookahead
                .as_mut()
                .filter(|lookahead| lookahead.version == suggestion.version)
            {
                lookahead.offer(suggestion);
                self.request_redraw();
            } else if let Some(spot) = self.assist_spot()
                && let Some(arriving) = &self.assist.arriving
                && let Some(suggestion) = arriving.catch_up(suggestion, spot)
            {
                // This answer also covers what was typed while waiting.
                self.assist.due_at = None;
                self.show_suggestion(suggestion, now);
                if !still_arriving {
                    self.prefetch_assist();
                }
            }
        }
        if !still_arriving
            && let Some(arriving) = self.assist.arriving.take()
            && arriving.manual
            && status == AssistStatus::Ready
            && self.assist.suggestion.is_none()
            && self.assist_spot() == Some(arriving.origin)
        {
            self.set_status("no inline suggestion here");
        }
        match fix {
            Some(FixOutcome::Found(fix)) => self.show_assist_fix(fix),
            Some(FixOutcome::NotFound) if fix_asked => {
                self.set_status("inline suggestions: no fix found here");
            }
            _ => {}
        }
        if self.assist.status.as_ref() != Some(&status) {
            if let AssistStatus::Failed(message) = &status
                && !matches!(self.assist.status, Some(AssistStatus::Failed(_)))
            {
                let hint = if needs_restart {
                    format!("; {} starts it again", status_key(":assist restart"))
                } else {
                    String::new()
                };
                self.set_status_error(format!("inline suggestions: {message}{hint}"));
            }
            self.assist.status = Some(status);
            self.request_redraw();
        }
        if !enabled {
            self.assist.suggestion = None;
            self.assist.arriving = None;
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
            self.assist.arriving = None;
            self.request_redraw();
        }
        if became_ready {
            // Retry requests skipped during startup.
            self.assist.seen = None;
            self.assist.rest = None;
            self.assist.warmed = None;
            self.assist.lookahead = None;
        }
        if self.assist.intent.is_some_and(|(at, _)| Some(at) != spot) {
            self.assist.intent = None;
        }
        if automatic && self.update_assist_lookahead(now) {
            self.assist.warm_at = None;
            self.assist.rest = None;
            self.assist.due_at = None;
            return;
        }
        if spot != self.assist.seen {
            self.assist.seen = spot;
            let ask_now = std::mem::take(&mut self.assist.ask_now);
            let assist = &mut self.assist;
            if let Some(engine) = assist.engine.as_mut() {
                // Let an answer catch up with ordinary typing until the
                // next debounce deadline. Other edits cancel immediately.
                if !assist
                    .arriving
                    .as_ref()
                    .is_some_and(|a| Some(a.current) == spot)
                {
                    engine.cancel_request();
                    assist.arriving = None;
                }
                let pause = if ask_now {
                    Duration::ZERO
                } else {
                    engine.debounce()
                };
                assist.due_at = (automatic
                    && spot.is_some()
                    && assist.suggestion.is_none()
                    && assist.intent.is_none())
                .then(|| now + pause);
            }
        }
        if let Some(spot) = spot {
            let manual = self.assist.intent == Some((spot, Intent::Request));
            if (manual && self.assist.status != Some(AssistStatus::Starting))
                || self.assist.due_at.is_some_and(|due| now >= due)
            {
                self.assist.due_at = None;
                self.assist.intent = None;
                self.request_assist(spot, manual, now);
            }
        }
        if automatic {
            self.warm_assist_at_rest(now);
        }
    }

    /// Debounce changes to the popup selection. Returns true while the popup owns Tab.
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
            self.assist.arriving = None;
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
        if lookahead.due_at.is_some_and(|due_at| now >= due_at)
            && let Some(engine) = &mut self.assist.engine
        {
            lookahead.request(engine);
            if lookahead.suggestion.is_some() {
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

    pub(super) fn extend_completion_preview<'a>(
        &'a self,
        preview: CompletionPreview<'a>,
    ) -> CompletionPreview<'a> {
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
        let rest = (goal.col + suggestion.consumed()).min(line.len());
        CompletionPreview {
            suggestion: Some(suggestion),
            text,
            suffix: line[rest..].iter().collect(),
        }
    }

    /// Reuse the popup prediction only when the accepted edit matches its target.
    pub(super) fn adopt_assist_lookahead(&mut self, inserted: std::ops::Range<usize>) {
        let Some(mut lookahead) = self.assist.lookahead.take() else {
            return;
        };
        self.assist.seen = None;
        self.assist.arriving = None;
        self.assist.suggestion = None;
        let (Some(target), Some(spot)) = (&lookahead.target, self.assist_spot()) else {
            return;
        };
        if spot.buffer.get() != target.snapshot.buffer_key
            || spot.cursor.col != target.snapshot.cursor.col
            || self.has_active_snippet()
            || self.session.active_buffer().line_string(spot.cursor.line) != target.line
        {
            return;
        }

        let Some(engine) = &mut self.assist.engine else {
            return;
        };
        // A quick acceptance can beat the popup debounce.
        if lookahead.due_at.is_some() {
            lookahead.request(engine);
        }
        let Some(target) = lookahead.target else {
            return;
        };
        // Do not retry a rejected suffix from the cache.
        self.assist.seen = Some(spot);
        self.assist.due_at = None;
        let pending = engine.is_generating();
        self.animate_completion(inserted);
        if pending {
            self.assist.arriving = Some(Arriving {
                origin: Spot {
                    version: lookahead.version,
                    cursor: target.snapshot.cursor,
                    ..spot
                },
                current: spot,
                manual: false,
                after_word: target.ends_word,
                typed: Vec::new(),
            });
        }
        if let Some(mut suggestion) = lookahead.suggestion {
            suggestion.version = spot.version;
            suggestion.anchor = spot.cursor;
            self.show_suggestion(suggestion, Instant::now());
            if !pending {
                self.prefetch_assist();
            }
        }
    }

    /// On leaving insert mode, review the changed line nearest the cursor.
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
            RequestOutcome::Skipped(SkipReason::NotHere) if asked => {
                self.set_status("inline suggestions: line too long to fix in full");
            }
            _ if asked => self.set_status("inline suggestions: not ready to look for a fix"),
            _ => {}
        }
    }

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

    /// Prefer a diagnostic on the cursor line when one is available.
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

    /// Apply all changed lines in one undo step.
    pub(super) fn apply_assist_fix(&mut self, viewport_width_cells: usize, text_vh: usize) -> bool {
        let Some(shown) = self.assist.fix.take() else {
            return false;
        };
        if !self.assist_fix_applies(&shown.fix) {
            return false;
        }
        let fix = shown.fix;
        let buffer = self.session.active_buffer();
        if fix.end_line() > buffer.len_lines()
            || fix.old.iter().enumerate().any(|(offset, expected)| {
                let current = buffer.line_slice(fix.start_line + offset);
                current.len_bytes() > expected.len() + 1
                    || current.to_string().trim_end_matches('\r') != expected
            })
        {
            return false;
        }
        let before = self.capture_active_undo_checkpoint();
        let active_id = self.session.active_id();
        let view = self.views.entry(active_id).or_default();
        let cursor = view.cursor.cursor;
        let buffer = self.session.active_buffer_mut();
        let last = fix.end_line() - 1;
        let last_len = fix.old.last().unwrap().chars().count();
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

    /// Warm the prompt cache after the cursor settles outside insert mode.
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

    /// Predict what follows a full acceptance.
    fn prefetch_assist(&mut self) {
        let Some(suggestion) = self.assist.suggestion.as_ref() else {
            return;
        };
        let active = self.session.active_id();
        if suggestion.buffer_key != active.get()
            || self.has_active_snippet()
            || !self
                .assist
                .engine
                .as_ref()
                .is_some_and(|engine| engine.config().automatic)
        {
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
        if !engine.is_enabled() {
            return None;
        }
        let poll = if engine.is_busy() {
            Some(now + crate::ANIMATION_FRAME_INTERVAL)
        } else if engine.status() == AssistStatus::Starting {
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

    pub(super) fn trigger_assist(&mut self) {
        let Some(spot) = self.assist_spot() else {
            return;
        };
        if self.has_active_snippet()
            || self.has_visible_completion_popup()
            || self.has_assist_suggestion()
        {
            return;
        }
        if !self.assist.engine.as_ref().is_some_and(Assist::is_enabled) {
            self.set_status("inline suggestions are off. Use :assist on to start them");
            return;
        }
        if let Some(arriving) = self.assist.arriving.as_mut()
            && arriving.origin == spot
        {
            // Repeated requests at the same cursor must not restart inference.
            arriving.manual = true;
            return;
        }
        self.assist.intent = Some((spot, Intent::Request));
        self.assist.due_at = None;
    }

    pub(super) fn dismiss_assist(&mut self) {
        let Some(spot) = self.assist_spot() else {
            return;
        };
        if self.has_visible_completion_popup() || self.has_active_snippet() {
            return;
        }
        let Some(engine) = self
            .assist
            .engine
            .as_mut()
            .filter(|engine| engine.is_enabled())
        else {
            return;
        };
        engine.cancel_request();
        self.assist.intent = Some((spot, Intent::Dismiss));
        self.assist.due_at = None;
        self.assist.suggestion = None;
        self.assist.arriving = None;
        self.request_redraw();
    }

    fn request_assist(&mut self, spot: Spot, manual: bool, now: Instant) {
        // Tab belongs to the snippet until it ends.
        if self.has_active_snippet()
            || self.has_visible_completion_popup()
            || spot.buffer != self.session.active_id()
        {
            return;
        }
        let snapshot = self.assist_snapshot(spot.buffer, spot.version, spot.cursor);
        let Some(engine) = self.assist.engine.as_mut() else {
            return;
        };
        match engine.request(&snapshot) {
            RequestOutcome::Sent => {
                self.assist.arriving = Some(Arriving {
                    origin: spot,
                    current: spot,
                    manual,
                    after_word: false,
                    typed: Vec::new(),
                });
            }
            RequestOutcome::Cached(suggestion) => {
                self.assist.arriving = None;
                self.show_suggestion(suggestion, now);
                self.prefetch_assist();
            }
            RequestOutcome::Skipped(reason) => {
                engine.cancel_request();
                self.assist.arriving = None;
                if manual {
                    match reason {
                        SkipReason::NotReady if engine.status() == AssistStatus::Starting => {
                            self.assist.intent = Some((spot, Intent::Request));
                        }
                        SkipReason::Excluded => {
                            self.set_status("inline suggestions are excluded for this file")
                        }
                        SkipReason::NotReady => self.command_assist_status(),
                        _ => self.set_status("no inline suggestion here"),
                    }
                }
            }
        }
    }

    /// Keep nearby code from the previous buffer as cross-file context.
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

    fn assist_path(&self, path: &Path) -> PathBuf {
        path.strip_prefix(self.session.launch_dir())
            .unwrap_or(path)
            .to_path_buf()
    }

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

    /// Render the first line with the untouched suffix of the cursor line.
    pub fn assist_preview(&self) -> Option<CompletionPreview<'_>> {
        let suggestion = self.visible_assist_suggestion()?;
        let cursor = self.active_cursor_pos();
        let suffix = self
            .session
            .active_buffer()
            .line_string(cursor.line)
            .chars()
            .skip(cursor.col + suggestion.consumed())
            .collect();
        let text = ghost_text(suggestion.first_line());
        Some(CompletionPreview {
            suggestion: Some(suggestion),
            text,
            suffix,
        })
    }

    #[cfg(test)]
    fn assist_ghost_lines(&self) -> Vec<String> {
        self.assist_preview()
            .map(|preview| preview.ghost_lines(usize::MAX))
            .unwrap_or_default()
    }

    pub(super) fn has_assist_lookahead(&self) -> bool {
        self.assist.lookahead.is_some()
    }

    pub(crate) fn assist_ghost_rows(&self) -> usize {
        if let Some(suggestion) = self.visible_assist_suggestion() {
            return suggestion.line_count().saturating_sub(1);
        }
        if self
            .assist
            .lookahead
            .as_ref()
            .is_some_and(|lookahead| lookahead.suggestion.is_some())
            && let Some(preview) = self.completion_preview()
        {
            return self.completion_rows(preview.extra_rows()).preview;
        }
        self.assist_fix_view().map_or(0, |fix| fix.new.len())
    }

    /// A fix opens rows after its last changed line, which can be below the cursor.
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
            AssistStatus::Ready => Some(
                self.assist
                    .spinner
                    .map_or(AssistIndicator::Ready, AssistIndicator::Generating),
            ),
            AssistStatus::Failed(_) => Some(AssistIndicator::Failed),
        }
    }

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
        let starts = &mut self.assist.row_starts;
        starts.drain(..text.matches('\n').count().min(starts.len()));
        if suggestion.is_empty() {
            self.assist.suggestion = None;
            starts.clear();
            self.assist.ask_now = true;
        }
        // Later stream updates still use the original anchor.
        self.assist.arriving = None;
        if let Some(engine) = self.assist.engine.as_mut() {
            engine.cancel_request();
        }
        if text.is_empty() {
            return false;
        }
        let buffer = self.session.active_buffer();
        let start = buffer
            .pos_to_char(self.active_cursor_pos())
            .saturating_sub(replaced);
        if replaced == 0 && typed_over == 0 {
            self.insert_text_at_cursor(&text, viewport_width_cells, text_vh, true);
        } else {
            self.replace_around_cursor(replaced, typed_over, &text, viewport_width_cells, text_vh);
        }
        let end = self
            .session
            .active_buffer()
            .pos_to_char(self.active_cursor_pos());
        self.animate_completion(start..end);
        self.close_completion();
        self.follow_assist_edit();
        true
    }

    fn animate_completion(&mut self, inserted: std::ops::Range<usize>) {
        if inserted.is_empty() {
            return;
        }
        let buffer = self.session.active_buffer();
        let selection = redox_core::Selection::new(
            buffer.char_to_pos(inserted.start),
            buffer.char_to_pos(inserted.end - 1),
        );
        self.set_one_shot_highlight(
            selection,
            redox_core::VisualModeKind::Char,
            super::HighlightKind::Completion,
        );
    }

    /// Replace preceding spaces and auto-paired closers in one undo step.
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

    #[cfg(test)]
    pub(crate) fn assist_replaced(&self) -> usize {
        self.visible_assist_suggestion()
            .map_or(0, Suggestion::replaced)
    }

    /// Capture the pre-edit length to distinguish insertion from stepping over a closer.
    pub(super) fn assist_mark(&self) -> Option<usize> {
        if self.assist.suggestion.is_none() && self.assist.arriving.is_none() {
            return None;
        }
        let spot = self.assist_spot()?;
        if !self
            .assist
            .arriving
            .as_ref()
            .is_some_and(|a| a.current == spot)
            && !self.has_assist_suggestion()
        {
            return None;
        }
        Some(self.session.active_buffer().len_chars())
    }

    /// Replay one keystroke, including auto-pair insertion or skipping a closer.
    pub(super) fn assist_after_typed(&mut self, typed: char, mark: Option<usize>) {
        let Some(length_before) = mark else {
            return;
        };
        let added = self
            .session
            .active_buffer()
            .len_chars()
            .checked_sub(length_before);
        let step = match (added, closing_pair(typed)) {
            (Some(0), _) => Some(Typed::Char {
                c: typed,
                over: true,
            }),
            (Some(1), _) => Some(Typed::Char {
                c: typed,
                over: false,
            }),
            (Some(2), Some(close)) => Some(Typed::Pair { open: typed, close }),
            _ => None,
        };
        let spot = self.assist_spot();
        let progress = step
            .zip(self.assist.suggestion.as_mut())
            .map(|(step, suggestion)| step.replay(suggestion));
        if step.is_none() || progress == Some(TypeThrough::Diverged) {
            self.assist.arriving = None;
        } else if let (Some(step), Some(spot), Some(arriving)) =
            (step, spot, self.assist.arriving.as_mut())
        {
            if spot.buffer == arriving.current.buffer
                && spot.cursor
                    == Pos::new(
                        arriving.current.cursor.line,
                        arriving.current.cursor.col + 1,
                    )
            {
                arriving.typed.push(step);
                arriving.current = spot;
            } else {
                self.assist.arriving = None;
            }
        }
        if progress == Some(TypeThrough::Matched) {
            self.follow_assist_edit();
        } else {
            self.assist.suggestion = None;
        }
    }

    fn follow_assist_edit(&mut self) {
        let spot = self.assist_spot();
        let Some(suggestion) = self.assist.suggestion.as_mut() else {
            return;
        };
        match spot {
            Some(spot) if suggestion.anchor == spot.cursor => suggestion.version = spot.version,
            _ => {
                self.assist.suggestion = None;
                self.assist.arriving = None;
            }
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
                self.reset_assist_session();
                match result {
                    Ok(()) => self.command_assist_model_switched(),
                    Err(error) => self.set_status_error(format!("inline suggestions: {error}")),
                }
                self.note_assist_status_shown();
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
        self.reset_assist_session();
        match result {
            Ok(()) => self.command_assist_status(),
            Err(error) => self.set_status_error(format!("inline suggestions: {error}")),
        }
        self.note_assist_status_shown();
    }

    /// Drop pending work and previews belonging to the previous settings.
    fn reset_assist_session(&mut self) {
        self.assist = AssistState {
            engine: self.assist.engine.take(),
            status: self.assist.status.take(),
            ..AssistState::default()
        };
        self.request_redraw();
    }

    /// Avoid reporting the same startup failure twice.
    fn note_assist_status_shown(&mut self) {
        let status = self.assist.engine.as_ref().map(Assist::status);
        if matches!(status, Some(AssistStatus::Failed(_))) {
            self.assist.status = status;
        }
    }

    fn command_assist_models(&mut self) {
        let Some(engine) = self.assist.engine.as_ref() else {
            return;
        };
        let config = engine.config();
        let active = (config.model_path.is_none())
            .then(|| engine.model().map(|spec| spec.id))
            .flatten();
        let mut lines = vec![(
            format!(
                "Models (experimental) · {}",
                status_key(":assist model <id>")
            ),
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
                format!("Inline suggestions (experimental) · {name}, {state}"),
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
            AssistStatus::Ready if !engine.config().automatic => (
                format!("ready on request ({})", status_key(r"Alt+\")),
                StatusMessageStyle::Normal,
            ),
            AssistStatus::Ready => ("ready".to_string(), StatusMessageStyle::Normal),
            AssistStatus::Failed(message) => {
                (format!("failed: {message}"), StatusMessageStyle::Error)
            }
        };
        let length = if engine.is_multiline() {
            format!(
                "about {} lines, more to finish a block",
                engine.config().line_limit()
            )
        } else if engine.config().multiline {
            "one line (max_lines is 1)".to_string()
        } else {
            format!("one line; {} allows more", status_key(":assist multiline"))
        };
        let mut lines = vec![
            (
                format!("Inline suggestions (experimental) · {state}"),
                style,
            ),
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

impl CompletionPreview<'_> {
    pub(crate) fn extra_rows(&self) -> usize {
        self.suggestion
            .map_or(0, |s| s.line_count().saturating_sub(1))
    }

    pub(crate) fn ghost_lines(&self, limit: usize) -> Vec<String> {
        self.suggestion
            .map(|s| {
                s.text()
                    .split('\n')
                    .skip(1)
                    .take(limit)
                    .map(ghost_text)
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn ghost_text(line: &str) -> String {
    line.replace('\t', &" ".repeat(crate::SOFT_TAB_WIDTH))
}

/// Choose the line in the edited range nearest the cursor.
fn review_line(before: &TextBuffer, after: &TextBuffer, cursor_line: usize) -> Option<usize> {
    let diff = TextDiff::between(before, after)?;
    let first = after.char_to_pos(diff.start_char).line;
    // The line holding the last inserted character, or after a deletion,
    // the line that closed the gap.
    let inserted = diff.inserted.chars().count();
    let last = after
        .char_to_pos(diff.start_char + inserted.saturating_sub(1))
        .line;
    Some(cursor_line.clamp(first, last.max(first)))
}

/// Map clicks on ghost rows to the cursor line and shift lower rows back up.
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

    /// What a [`SteppedModel`] does with each request, in turn.
    #[derive(Debug, Clone, Copy)]
    enum Step {
        /// Answers at once.
        Text(&'static str),
        /// Streams the first text at once, and the second, the whole
        /// answer, once released.
        Stream(&'static str, &'static str),
        /// Answers only by being cancelled.
        Hang,
        Fail,
    }

    /// A model that takes its time where a test says so. Requests past the
    /// script get no suggestion.
    #[derive(Clone, Default)]
    struct SteppedModel {
        steps: Arc<Mutex<VecDeque<Step>>>,
        released: Arc<std::sync::atomic::AtomicBool>,
        seen: Arc<Mutex<Vec<CompletionRequest>>>,
    }

    impl SteppedModel {
        fn new(steps: &[Step]) -> Self {
            Self {
                steps: Arc::new(Mutex::new(steps.iter().copied().collect())),
                ..Self::default()
            }
        }

        fn release(&self) {
            self.released
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn requests(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }

    impl CompletionBackend for SteppedModel {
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
            let step = self.steps.lock().unwrap().pop_front();
            let wait = |until: &dyn Fn() -> bool| {
                while !until() {
                    if cancel.is_cancelled() {
                        return Err(AssistError::Cancelled);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            };
            let stopped = |text: &str| Completion {
                text: text.to_string(),
                cut_short: true,
                timings: None,
            };
            let text = match step {
                Some(Step::Text(text)) => text,
                Some(Step::Stream(first, whole)) => {
                    assert!(request.stream, "a multi-line request streams");
                    if !progress(first) {
                        return Ok(stopped(first));
                    }
                    wait(&|| self.released.load(std::sync::atomic::Ordering::SeqCst))?;
                    if !progress(whole) {
                        return Ok(stopped(whole));
                    }
                    whole
                }
                Some(Step::Hang) => {
                    wait(&|| false)?;
                    ""
                }
                Some(Step::Fail) => return Err(AssistError::Timeout(Duration::from_secs(30))),
                None => "",
            };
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

    fn editor_with(text: &str, model: &SteppedModel) -> EditorState {
        editor_configured(text, model.clone(), 0, true)
    }

    /// Runs the event loop's assist updates until `done` holds.
    fn update_until(state: &mut EditorState, done: impl Fn(&EditorState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(state) {
            state.update_assist(Instant::now());
            assert!(Instant::now() < deadline, "never happened");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// An editor that waits `debounce_ms` for typing to pause before asking.
    fn editor_with_pause(text: &str, model: &FakeModel, debounce_ms: u64) -> EditorState {
        editor_configured(text, model.clone(), debounce_ms, true)
    }

    fn editor_configured(
        text: &str,
        model: impl CompletionBackend + 'static,
        debounce_ms: u64,
        automatic: bool,
    ) -> EditorState {
        let mut state = EditorState::new(EditorSession::open_initial_unnamed().unwrap());
        *state.session.active_buffer_mut() = TextBuffer::from_text(text);
        let mut engine = Assist::new(AssistConfig {
            enabled: true,
            managed: false,
            debounce_ms,
            automatic,
            ..AssistConfig::default()
        })
        .unwrap();
        engine.start_with_backend(Box::new(model)).unwrap();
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
    fn applying_a_fix_requires_the_entire_original_line() {
        let model = FakeModel::new(&["", "", "return total;"]);
        let mut state = editor(TYPO, &model);
        edit_line_two(&mut state);
        assert!(state.assist_fix_view().is_some());
        // Simulate a change outside the version tracker.
        state
            .session
            .active_buffer_mut()
            .insert(Pos::new(2, 17), " // keep");
        assert!(!state.apply_assist_fix(80, 24));
        assert_eq!(line(&state, 2), "    retrun total; // keep");
    }

    #[test]
    fn a_line_too_long_for_the_file_is_offered_wrapped() {
        let wide =
            "    let summary = format_summary_line(total(items), mean(items), items.len(), first)";
        // The wrap is local even when the model returns nothing.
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
    fn a_fix_cancelled_by_typing_says_nothing() {
        let model = SteppedModel::new(&[Step::Hang, Step::Text("")]);
        let mut state = editor_with(TYPO, &model);
        move_cursor(&mut state, Pos::new(1, 0));
        run_command(&mut state, "assist fix");
        update_until(&mut state, |_| model.requests() == 1);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert_eq!(model.requests(), 2);
        assert!(
            !status_text(&state).contains("no fix found"),
            "{}",
            status_text(&state)
        );
    }

    #[test]
    fn a_failure_is_reported_once() {
        let model = SteppedModel::new(&[Step::Fail, Step::Fail]);
        let mut state = editor_with("let x = \nlet y = \n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert_eq!(state.assist_indicator(), Some(AssistIndicator::Failed));
        let status = status_text(&state);
        assert!(
            status.starts_with("inline suggestions: the completion server did not answer"),
            "{status}"
        );
        assert!(!status.contains("restart"), "requests are still tried");

        state.status_msg = None;
        move_cursor(&mut state, Pos::new(1, 8));
        settle(&mut state);
        assert_eq!(model.requests(), 2);
        assert_eq!(state.status_msg, None, "still failing says nothing new");
    }

    #[test]
    fn a_server_that_cannot_start_is_reported_once() {
        let model = FakeModel::new(&[]);
        let mut state = editor("", &model);
        let engine = Assist::new(AssistConfig {
            server_path: PathBuf::from("/nonexistent/llama-server"),
            ..AssistConfig::default()
        })
        .unwrap();
        state.install_assist(engine);
        run_command(&mut state, "assist on");
        let status = status_text(&state);
        assert!(status.contains("was not found"), "{status}");
        state.status_msg = None;
        state.update_assist(Instant::now());
        assert_eq!(state.assist_indicator(), Some(AssistIndicator::Failed));
        assert_eq!(state.status_msg, None, "said once");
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
    fn the_review_line_comes_from_where_the_buffers_differ() {
        let before = TextBuffer::from_text("a\nb\nc\nd\n");
        let review = |after: &str, cursor: usize| {
            review_line(&before, &TextBuffer::from_text(after), cursor)
        };
        assert_eq!(review("a\nb\nc\nd\n", 2), None, "nothing changed");
        assert_eq!(review("a\nbx\nc\nd\n", 3), Some(1));
        assert_eq!(review("a\nb\nnew\nc\nd\n", 0), Some(2), "an added line");
        assert_eq!(
            review("a\nc\nd\n", 3),
            Some(1),
            "the line after a deleted one"
        );
        assert_eq!(review("ax\nb\nc\ndx\n", 2), Some(2), "between two edits");
        assert_eq!(review("ax\nb\nc\ndx\n", 0), Some(0));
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
    fn accepting_a_body_inside_braces_reuses_the_closing_brace() {
        let model = FakeModel::new(&["\n    go();\n}"]);
        let mut state = editor("fn run() {}\n", &model);
        move_cursor(&mut state, Pos::new(0, 10));
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::Insert),
        );
        settle(&mut state);
        assert_eq!(suffix(&state).as_deref(), Some(""));
        assert_eq!(state.assist_ghost_lines(), ["    go();", "}"]);
        let window = draw(&mut state, 60, 16);
        let (row, header) = row_with(&window, 16, "fn run() {");
        assert!(!header.contains('}'), "{header}");
        assert!(window.row_text(row + 2).trim_end().ends_with('}'));
        press(&mut state, InputAction::AssistAcceptLine);
        assert_eq!(line(&state, 1), "    go();}");
        assert_eq!(suffix(&state).as_deref(), Some(""));
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 1), "    go();");
        assert_eq!(line(&state, 2), "}");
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

    fn popup_with_stream(model: &SteppedModel) -> EditorState {
        let mut state = editor_with("let n = na\n", model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state.open_test_completion(&["name", "names"]);
        update_until(&mut state, |_| model.requests() == 1);
        state
    }

    #[test]
    fn accepting_a_completion_keeps_the_rest_of_its_stream() {
        let model = SteppedModel::new(&[Step::Stream(".len();\n", ".len();\nshow(n);")]);
        let mut state = popup_with_stream(&model);
        update_until(&mut state, |s| {
            s.completion_preview().unwrap().text == "me.len();"
        });
        press(&mut state, InputAction::CompletionAccept);
        assert_eq!(ghost(&state).as_deref(), Some(".len();"));
        press(&mut state, InputAction::InsertChar('.'));
        state.update_assist(Instant::now());
        model.release();
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("len();"));
        assert_eq!(state.assist_ghost_lines(), ["show(n);"]);
        assert_eq!(model.requests(), 2, "one stream, then a prefetch");
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 0), "let n = name.len();");
        assert_eq!(line(&state, 1), "show(n);");
    }

    #[test]
    fn accepting_before_the_first_line_does_not_restart_inference() {
        let model = SteppedModel::new(&[Step::Stream(".l", ".len();")]);
        let mut state = popup_with_stream(&model);
        press(&mut state, InputAction::CompletionAccept);
        state.update_assist(Instant::now());
        model.release();
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some(".len();"));
        assert_eq!(model.requests(), 2);
        assert_eq!(
            model.seen.lock().unwrap()[1].context.prompt,
            "let n = name.len();"
        );
    }

    #[test]
    fn fast_popup_acceptance_preserves_the_word_boundary_without_waiting() {
        let model = FakeModel::new(&["s[0]"]);
        let mut state = editor_configured("let n = na\n", model.clone(), 60_000, true);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state.open_test_completion(&["name"]);
        state.update_assist(Instant::now());
        assert_eq!(model.requests(), 0);
        press(&mut state, InputAction::CompletionAccept);
        state.update_assist(Instant::now());
        assert!(state.assist.due_at.is_none());
        settle(&mut state);
        assert_eq!(model.requests(), 1);
        assert_eq!(ghost(&state), None);
    }

    #[test]
    fn a_late_answer_cannot_extend_an_accepted_identifier() {
        let model = SteppedModel::new(&[Step::Stream("s", "s[0]")]);
        let mut state = popup_with_stream(&model);
        press(&mut state, InputAction::CompletionAccept);
        state.update_assist(Instant::now());
        model.release();
        settle(&mut state);
        assert_eq!(line(&state, 0), "let n = name");
        assert_eq!(ghost(&state), None);
        assert_eq!(model.requests(), 1);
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
        settle(&mut state);
        assert_eq!(ghost(&state), None);
        assert_eq!(
            model.requests(),
            1,
            "a rejected suffix stays hidden after acceptance"
        );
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

    /// [`BLOCK`] with the cursor at the end of its empty line, in insert
    /// mode.
    fn insert_in_block_with(model: &SteppedModel) -> EditorState {
        let mut state = editor_with(BLOCK, model);
        move_cursor(&mut state, Pos::new(1, 0));
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state
    }

    fn start_slow_request(model: &SteppedModel) -> EditorState {
        let mut state = editor_configured("let x = \n", model.clone(), 60_000, true);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        press(&mut state, InputAction::AssistRequest);
        update_until(&mut state, |_| model.requests() == 1);
        state
    }

    #[test]
    fn spinner_waits_for_slow_requests_and_stops_on_dismissal() {
        let model = SteppedModel::new(&[Step::Hang]);
        let mut state = start_slow_request(&model);
        let start = state.assist.generating_since.unwrap();
        state.update_assist(start + SPINNER_DELAY - Duration::from_millis(1));
        assert_eq!(state.assist_indicator(), Some(AssistIndicator::Ready));

        let visible = start + SPINNER_DELAY;
        state.update_assist(visible);
        let Some(AssistIndicator::Generating(first)) = state.assist_indicator() else {
            panic!("expected a spinner");
        };
        row_with(&draw(&mut state, 80, 16), 16, first);
        let interval = Duration::from_millis(state.animations.spinner_frame_ms);
        state.update_assist(visible + interval);
        assert_ne!(state.assist.spinner, Some(first));
        state.animations.enabled = false;
        state.update_assist(visible + interval * 2);
        assert_eq!(state.assist.spinner, Some(first));
        press(&mut state, InputAction::AssistDismiss);
        state.update_assist(visible + interval * 3);
        assert_eq!(state.assist_indicator(), Some(AssistIndicator::Ready));
    }

    #[test]
    fn new_lines_fade_independently_and_tab_works_during_the_fade() {
        let model = SteppedModel::new(&[
            Step::Stream("let a = 1;\n    let b", THREE_LINES),
            Step::Hang,
        ]);
        let mut state = insert_in_block_with(&model);
        update_until(&mut state, |s| ghost(s).is_some());
        let start = state.assist.row_starts[0].unwrap();
        let duration = Duration::from_millis(state.animations.assist_fade_ms);
        assert_eq!(state.assist_row_accent(0, start), 1.0);
        assert_eq!(state.assist_row_accent(0, start + duration / 2), 0.25);
        state.update_assist(start + duration);
        assert!(!state.assist_fading());

        model.release();
        update_until(&mut state, |s| s.assist_ghost_rows() == 2);
        let next = state.assist.row_starts[1].unwrap();
        assert_eq!(state.assist_row_accent(0, next), 0.0);
        assert_eq!(state.assist_row_accent(1, next), 1.0);
        let later = next + duration / 2;
        assert!(state.assist_row_accent(2, later) > state.assist_row_accent(1, later));
        assert_eq!(state.assist_indicator(), Some(AssistIndicator::Ready));
        press(&mut state, InputAction::SnippetNext);
        assert!(!state.assist_fading());
        assert_eq!(line(&state, 3), "    a + b");
    }

    #[test]
    fn the_accent_settles_to_the_theme_without_moving_text() {
        let mut state = insert_in_block(&FakeModel::new(&[THREE_LINES]));
        let start = Instant::now() + Duration::from_secs(1);
        state.assist.row_starts.fill(Some(start));
        let first = draw(&mut state, 60, 16);
        state.update_assist(start + Duration::from_millis(state.animations.assist_fade_ms));
        let last = draw(&mut state, 60, 16);
        let normal = crate::ui::UiStyle::default().completion_ghost.colors();
        for text in ["let a", "let b", "a + b"] {
            let (row, drawn) = row_with(&first, 16, text);
            assert_eq!(drawn, last.row_text(row));
            let x = drawn[..drawn.find(text).unwrap()].chars().count();
            assert_ne!(first.styles[row as usize][x].colors, Some(normal));
            assert_eq!(last.styles[row as usize][x].colors, Some(normal));
        }
    }

    #[test]
    fn reduced_motion_shows_all_lines_without_scheduling_a_fade() {
        for enabled in [true, false] {
            let model = SteppedModel::new(&[Step::Text(THREE_LINES)]);
            let mut state = insert_in_block_with(&model);
            state.animations.enabled = enabled;
            if enabled {
                state.animations.assist_fade_ms = 0;
            }
            settle(&mut state);
            assert_eq!(state.assist_ghost_rows(), 2);
            assert!(!state.assist_fading());
        }
    }

    #[test]
    fn typing_before_the_first_line_arrives_reuses_the_request() {
        let model = SteppedModel::new(&[Step::Stream("f", "f(é);")]);
        let mut state = start_slow_request(&model);
        for c in "f(é".chars() {
            press(&mut state, InputAction::InsertChar(c));
            state.update_assist(Instant::now());
        }
        assert_eq!(line(&state, 0), "let x = f(é)");
        assert!(
            state.assist.due_at.is_some(),
            "fallback if the answer differs"
        );
        model.release();
        update_until(&mut state, |state| ghost(state).is_some());
        assert_eq!(ghost(&state).as_deref(), Some(");"));
        assert!(state.assist.due_at.is_none());
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 0), "let x = f(é);");
    }

    #[test]
    fn a_late_answer_that_differs_leaves_the_new_request_scheduled() {
        let model = SteppedModel::new(&[Step::Stream("f", "foo();"), Step::Text("ar();")]);
        let mut state = start_slow_request(&model);
        press(&mut state, InputAction::InsertChar('b'));
        state.update_assist(Instant::now());
        let due = state.assist.due_at.unwrap();
        model.release();
        update_until(&mut state, |s| !s.assist.engine.as_ref().unwrap().is_busy());
        assert_eq!(ghost(&state), None);
        assert_eq!(state.assist.due_at, Some(due));
        state.update_assist(due);
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("ar();"));
    }

    #[test]
    fn a_backspace_breaks_the_chain_even_if_the_cursor_returns() {
        let model = SteppedModel::new(&[Step::Stream("f", "foo();")]);
        let mut state = start_slow_request(&model);
        press(&mut state, InputAction::InsertChar('f'));
        press(&mut state, InputAction::Backspace);
        state.update_assist(Instant::now());
        assert!(state.assist.arriving.is_none());
        assert!(!state.assist.engine.as_ref().unwrap().is_busy());
        model.release();
        state.update_assist(Instant::now());
        assert_eq!(ghost(&state), None);
    }

    #[test]
    fn asking_again_waits_for_the_same_answer_and_reports_an_empty_result() {
        let model = SteppedModel::new(&[Step::Stream("", "")]);
        let mut state = start_slow_request(&model);
        press(&mut state, InputAction::AssistRequest);
        state.update_assist(Instant::now());
        model.release();
        settle(&mut state);
        assert_eq!(model.requests(), 1);
        assert!(status_text(&state).contains("no inline suggestion"));
    }

    #[test]
    fn dismiss_cancels_a_stream_until_the_next_edit() {
        let model =
            SteppedModel::new(&[Step::Stream("let a = 1;\n", THREE_LINES), Step::Text("yz")]);
        let mut state = insert_in_block_with(&model);
        update_until(&mut state, |s| ghost(s).is_some());
        press(&mut state, InputAction::AssistDismiss);
        model.release();
        settle(&mut state);
        assert_eq!(state.mode, EditorMode::Insert);
        assert_eq!(ghost(&state), None);
        assert_eq!(model.requests(), 1);
        press(&mut state, InputAction::InsertChar('x'));
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("yz"));
    }

    #[test]
    fn manual_mode_waits_for_a_request_and_skips_speculative_work() {
        let model = FakeModel::new(&["42;"]);
        let mut state = editor_configured("let x = \n", model.clone(), 0, false);
        state.update_assist(Instant::now());
        assert_eq!(state.assist_wake_deadline(Instant::now()), None);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        settle(&mut state);
        assert_eq!(model.requests(), 0);
        state.open_test_completion(&["answer"]);
        settle(&mut state);
        assert_eq!(model.requests(), 0, "no popup lookahead");
        state.close_completion();
        press(&mut state, InputAction::AssistRequest);
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("42;"));
        press(&mut state, InputAction::AssistDismiss);
        settle(&mut state);
        assert_eq!(ghost(&state), None);
        press(&mut state, InputAction::AssistRequest);
        settle(&mut state);
        assert_eq!(ghost(&state).as_deref(), Some("42;"));
        press(&mut state, InputAction::SnippetNext);
        settle(&mut state);
        assert_eq!(line(&state, 0), "let x = 42;");
        assert_eq!(model.requests(), 1, "no warm-up, lookahead or prefetch");
    }

    #[test]
    fn disabling_assist_clears_scheduled_work_and_normal_mode_fixes() {
        let model = FakeModel::new(&["let x = 42;"]);
        let mut state = editor("let x=42;\n", &model);
        state.queue_assist_fix(0, true);
        settle(&mut state);
        assert!(state.assist_fix_view().is_some());
        assert!(state.assist.warm_at.is_some());
        state.command_assist("off");
        settle(&mut state);
        assert!(state.assist_fix_view().is_none());
        assert_eq!(state.assist_wake_deadline(Instant::now()), None);
    }

    #[test]
    fn lines_show_as_they_arrive_and_typing_keeps_up_with_them() {
        let model = SteppedModel::new(&[Step::Stream("let a = 1;\n    let b", THREE_LINES)]);
        let mut state = insert_in_block_with(&model);
        update_until(&mut state, |state| ghost(state).is_some());
        assert_eq!(ghost(&state).as_deref(), Some("let a = 1;"));
        assert!(
            state.assist_ghost_lines().is_empty(),
            "the unfinished line waits"
        );

        press(&mut state, InputAction::InsertChar('l'));
        press(&mut state, InputAction::InsertChar('e'));
        state.update_assist(Instant::now());
        assert_eq!(ghost(&state).as_deref(), Some("t a = 1;"));

        model.release();
        update_until(&mut state, |state| state.assist_ghost_lines().len() == 2);
        assert_eq!(ghost(&state).as_deref(), Some("t a = 1;"));
        assert_eq!(state.assist_ghost_lines(), ["    let b = 2;", "    a + b"]);
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 1), "    let a = 1;");
        assert_eq!(line(&state, 3), "    a + b");
        assert_eq!(model.requests(), 2, "the suggestion and the one after it");
    }

    #[test]
    fn accepting_a_suggestion_still_arriving_takes_what_shows() {
        let model = SteppedModel::new(&[Step::Stream("let a = 1;\n", THREE_LINES)]);
        let mut state = insert_in_block_with(&model);
        update_until(&mut state, |state| ghost(state).is_some());
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 1), "    let a = 1;");
        model.release();
        settle(&mut state);
        assert_eq!(line(&state, 2), "}", "the rest never arrives");
        assert!(!state.has_assist_suggestion());
    }

    #[test]
    fn lines_already_typed_differently_are_not_shown() {
        let model = SteppedModel::new(&[Step::Stream("let a = 1;\n", THREE_LINES)]);
        let mut state = insert_in_block_with(&model);
        update_until(&mut state, |state| ghost(state).is_some());
        press(&mut state, InputAction::InsertChar('x'));
        model.release();
        settle(&mut state);
        assert_eq!(line(&state, 1), "    x");
        assert!(
            state.assist_ghost_lines().is_empty(),
            "the rest of the old suggestion stays away"
        );
    }

    #[test]
    fn accepting_fills_only_inserted_cells_without_delaying_the_edit() {
        let mut state = insert_in_block(&FakeModel::new(&[THREE_LINES]));
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 3), "    a + b");
        assert_eq!(state.active_cursor_pos(), Pos::new(3, 9));
        let fill = state.one_shot_highlight().expect("accepted range");
        assert_eq!(fill.kind, crate::app::state::HighlightKind::Completion);
        assert_eq!(fill.selection.anchor, Pos::new(1, 4));
        assert_eq!(fill.selection.cursor, Pos::new(3, 8));

        let first = draw(&mut state, 60, 16);
        state.advance_one_shot_highlight(fill.started_at + fill.duration / 2);
        let mid = draw(&mut state, 60, 16);
        state.advance_one_shot_highlight(fill.started_at + fill.duration);
        let last = draw(&mut state, 60, 16);
        let (row, drawn) = row_with(&first, 16, "let a = 1;");
        assert_eq!(last.row_text(row), drawn);
        let x = drawn[..drawn.find("let a").unwrap()].chars().count();
        let y = row as usize;
        assert_ne!(first.styles[y][x], last.styles[y][x]);
        assert_eq!(mid.styles[y][x], last.styles[y][x]);
        assert_ne!(mid.styles[y + 2][x + 4], last.styles[y + 2][x + 4]);
        assert_eq!(first.styles[y][x - 1], last.styles[y][x - 1]);
        assert!(state.one_shot_highlight().is_none());
    }

    #[test]
    fn partial_acceptance_stops_animating_on_the_next_edit() {
        let mut state = insert_in_block(&FakeModel::new(&[THREE_LINES]));
        press(&mut state, InputAction::AssistAcceptWord);
        let fill = state.one_shot_highlight().unwrap();
        assert_eq!(fill.selection.cursor.col + 1, state.active_cursor_pos().col);
        assert!(state.has_assist_suggestion());
        press(&mut state, InputAction::InsertChar('!'));
        assert!(state.one_shot_highlight().is_none());
        assert!(line(&state, 1).ends_with('!'));
    }

    #[test]
    fn acceptance_respects_reduced_motion_and_zero_duration() {
        for enabled in [true, false] {
            let mut state = insert_in_block(&FakeModel::new(&[THREE_LINES]));
            state.animations.enabled = enabled;
            if enabled {
                state.animations.assist_accept_ms = 0;
            }
            press(&mut state, InputAction::AssistAcceptLine);
            assert!(state.one_shot_highlight().is_none());
            assert_eq!(line(&state, 1), "    let a = 1;");
        }
    }

    #[test]
    fn the_popup_can_sit_above_a_preview_that_exactly_fits() {
        let model = FakeModel::new(&[".len();\nshow(n);\nmore(n);\nlast(n);"]);
        let mut state = editor("a\nb\nc\nd\nlet n = na\n", &model);
        move_cursor(&mut state, Pos::new(4, 0));
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state.open_test_completion(&["name"]);
        settle(&mut state);
        let window = draw(&mut state, 60, 9);
        let (menu, _) = row_with(&window, 9, "name ");
        let (first, _) = row_with(&window, 9, "name.len();");
        assert!(menu < first);
        assert!(window.row_text(first + 3).contains("last(n);"));
        assert!((0..9).all(|row| !window.row_text(row).contains("… +")));
        press(&mut state, InputAction::CompletionAccept);
        let fill = state.one_shot_highlight().unwrap();
        assert_eq!(fill.selection.anchor, Pos::new(4, 10));
        assert_eq!(fill.selection.cursor, Pos::new(4, 11));
    }

    #[test]
    fn a_crowded_menu_leaves_space_for_the_prediction_in_a_lower_pane() {
        let model = FakeModel::new(&[".len();\nshow(n);\nmore(n);\nlast(n);"]);
        let mut state = editor("let n = na\nnext();\n", &model);
        state.split_active_pane(crate::app::state::SplitAxis::Horizontal);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state.open_test_completion(&[
            "name", "names", "nation", "narrow", "nap", "native", "nay", "navigate",
        ]);
        settle(&mut state);
        let window = draw(&mut state, 60, 22);
        let (first, _) = row_with(&window, 22, "name.len();");
        let (menu, _) = row_with(&window, 22, "names");
        assert!(first >= 10);
        assert!(menu > first + 3 && menu < 21);
        assert!(window.row_text(first + 3).contains("last(n);"));
        assert!((0..22).all(|row| !window.row_text(row).contains("… +")));
    }

    #[test]
    fn a_long_last_visible_line_keeps_the_count_inside_the_pane() {
        let model =
            FakeModel::new(&["go();\n    show(some_extremely_long_identifier);\n    finish();"]);
        let mut state = insert_in_block(&model);
        let window = draw(&mut state, 25, 4);
        row_with(&window, 4, "… +1 line");
        let taller = draw(&mut state, 25, 5);
        row_with(&taller, 5, "finish();");
        assert!((0..5).all(|row| !taller.row_text(row).contains("… +")));
        press(&mut state, InputAction::SnippetNext);
        assert_eq!(line(&state, 2), "    show(some_extremely_long_identifier);");
    }

    #[test]
    fn popup_and_inline_previews_share_the_available_rows_after_resize() {
        let model = FakeModel::new(&[".len();\nshow(n);\nmore(n);\nlast(n);"]);
        let mut state = editor("let n = na\nnext();\n", &model);
        press(
            &mut state,
            InputAction::EnterInsert(crate::input::InsertKind::AppendLineEnd),
        );
        state.open_test_completion(&["name"]);
        settle(&mut state);

        let tall = draw(&mut state, 60, 16);
        let (first, header) = row_with(&tall, 16, "name.len();");
        assert!(!header.contains("… +"), "{header}");
        assert!(tall.row_text(first + 3).contains("last(n);"));
        let (menu, _) = row_with(&tall, 16, "name ");
        assert!(menu > first + 3);

        let short = draw(&mut state, 60, 7);
        row_with(&short, 7, "more(n); … +1 line");
        let tall = draw(&mut state, 60, 16);
        assert!(tall.row_text(first + 3).contains("last(n);"));
        press(&mut state, InputAction::CompletionAccept);
        let inline = draw(&mut state, 60, 16);
        assert!(inline.row_text(first + 3).contains("last(n);"));
        assert!(inline.row_text(first + 4).contains("next();"));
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
        run_command(&mut state, "assist status");
        assert!(status_text(&state).contains("Inline suggestions (experimental)"));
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
