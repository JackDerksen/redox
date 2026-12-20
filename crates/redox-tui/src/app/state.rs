//! Editor state and action application for `redox-tui`.
//!
//! This module keeps UI-facing state (mode, command line, status, cursor viewport
//! reconciliation) while delegating text editing primitives to `redox-core`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use minui::{TabPolicy, cell_width};
use redox_core::{
    BufferId, BufferKind, EditorSession, ExternalFileChangeKind, Pos, Selection, TextBuffer,
    UndoCheckpoint, UndoHistory, VisualModeKind,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::input::cursor::CursorController;
use crate::input::{DEFAULT_WHICH_KEY_DELAY, InputState, WhichKeyPopup};
pub use crate::mode::EditorMode;
use crate::storage;
use crate::ui::overlays::DelimiterPairCache;
use crate::ui::syntax::IndentParser;
use crate::ui::{
    RainAnimation, RenderLineCache, STATUS_BAR_HEIGHT_ROWS, SyntaxHighlighter, language_for_path,
};
mod about;
mod assist;
pub(crate) use assist::{AssistFixView, AssistIndicator};
pub(crate) mod dashboard;
pub use about::AboutPopup;
use about::AboutState;
#[cfg(test)]
pub(crate) use about::take_opened_links;
mod analysis;
use analysis::AnalysisWorker;
mod explorer;
mod finder;
mod git;
mod logging;
mod lsp;
pub(crate) mod mouse;
mod rain_mode;
mod resize;
mod runtime;
pub(crate) mod sidebar;
pub(crate) mod tabline;
pub use explorer::ExplorerPopup;
use explorer::ExplorerState;
pub(crate) use explorer::{ExplorerRenderRow, ExplorerRenderRowKind};
use finder::{FinderIndexWorker, FinderState, PinSelectorState, PinnedFilesState};
pub use finder::{FinderPopup, FinderPreview, PinSelectorPopup};
pub use git::{GitDiffSnapshot, GitFileStatusKind, GitGutterKind};
pub use lsp::{
    CodeActionPopup, CodeActionPopupEntry, CompletionEntry, CompletionPopup, CompletionPreview,
    DiagnosticLine, DiagnosticSeverity, DiagnosticsCodeActionsPane, DiagnosticsPopup,
    DiagnosticsPopupEntry, DiagnosticsPopupFocus, LspEntryStatusKind, LspMarketplacePopup,
    SymbolInfoBlock, SymbolInfoDisplayKind, SymbolInfoDisplayLine, SymbolInfoKind, SymbolInfoPopup,
};
pub use todos::{TodoItem, TodoPopup, TodoPopupRow, TodoPreview};
mod perf;
pub use perf::{FramePerfSample, FramePerfStats, PerfPopup};
mod actions;
mod calculator;
mod commands;
mod editing;
mod replay;
mod search;
pub(crate) mod substitute;
mod surface;
mod todos;
mod undo_tree;
mod updates;
use crate::ui::widgets::panel::PanelSide;
pub(crate) use resize::DockedPanel;
pub(crate) use undo_tree::UndoTreeSection;
use undo_tree::UndoTreeState;
pub use undo_tree::{UndoTreeLineRole, UndoTreeLineSpan};

const PREFETCH_PER_FRAME_BYTES: usize = 64 * 1024;
const DEMAND_LOAD_BUDGET_BYTES: usize = 256 * 1024;
const VIEWPORT_PREFETCH_MULTIPLIER: usize = 3;
const STATUS_MESSAGE_TIMEOUT: Duration = Duration::from_secs(5);
const EXTERNAL_FILE_CHECK_INTERVAL: Duration = Duration::from_millis(500);

#[cfg(test)]
pub(crate) fn global_test_state_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegisterKind {
    Char,
    Line,
    /// A visual block: one row per line, pasted back into the same columns.
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HighlightKind {
    Yank,
    Jump,
    UndoRedo,
    Completion,
    Delimiter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OneShotHighlight {
    buffer_id: BufferId,
    pane_id: PaneId,
    pub selection: Selection,
    pub mode: VisualModeKind,
    pub kind: HighlightKind,
    started_at: Instant,
    pub elapsed: Duration,
    duration: Duration,
    version: u64,
}

impl OneShotHighlight {
    pub(crate) fn yank_lines(self) -> Option<(usize, usize)> {
        (self.kind == HighlightKind::Yank).then(|| self.selection.line_range())
    }

    pub(crate) fn progress(self) -> f32 {
        crate::ui::helpers::animation_progress(self.elapsed, self.duration)
    }
}

#[derive(Debug, Clone, Copy)]
struct SaveConfirmation {
    buffer_id: BufferId,
    version: u64,
    expires_at: Instant,
}

#[derive(Debug)]
struct PaneFocusTransition {
    started_at: Instant,
    duration: Duration,
    from: Vec<(PaneId, f32)>,
    terminal_from: f32,
    popup_from: f32,
}

impl PaneFocusTransition {
    fn interpolate(&self, from: f32, target: f32, now: Instant) -> f32 {
        let progress = crate::ui::helpers::smoothstep(crate::ui::helpers::animation_progress(
            now.saturating_duration_since(self.started_at),
            self.duration,
        ));
        from + (target - from) * progress
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchLanding {
    On,
    Before,
    After,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SearchQuery {
    term: String,
    landing: SearchLanding,
    regex: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SearchMatch {
    start: Pos,
    end: Pos,
}

#[derive(Debug, Clone)]
struct SearchState {
    query: SearchQuery,
    buffer_id: BufferId,
    matches: Vec<SearchMatch>,
    active_match: Option<usize>,
    visible: bool,
    dirty: bool,
    error: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct SearchLineHighlights {
    pub ranges: Vec<std::ops::Range<usize>>,
    pub active: Option<std::ops::Range<usize>>,
}

#[derive(Debug)]
struct SearchOrigin {
    buffer_id: BufferId,
    cursor: CursorController,
    search: Option<SearchState>,
}

#[derive(Debug)]
struct SearchSource {
    buffer_id: BufferId,
    version: u64,
    text: String,
}

#[derive(Debug, Default, Clone)]
struct CommandHistoryState {
    entries: Vec<String>,
    nav_index: Option<usize>,
    draft: String,
}

/// Per-buffer UI/view state that is not persisted in `redox-core`.
#[derive(Debug)]
pub struct BufferViewState {
    pub cursor: CursorController,
    pub render_line_cache: RenderLineCache,
    pub syntax_highlighter: SyntaxHighlighter,
    pub delimiter_pair_cache: DelimiterPairCache,
    pub visual_anchor: Option<Pos>,
    /// Kind of the selection `gv` restores; its ends live in the buffer so they follow edits.
    last_visual_mode: Option<VisualModeKind>,
    analysis_version: u64,
    indent_width: Option<usize>,
    undo_history: UndoHistory,
    pending_insert_undo: Option<UndoCheckpoint>,
}

impl Default for BufferViewState {
    fn default() -> Self {
        Self {
            cursor: CursorController::new(),
            render_line_cache: RenderLineCache::new(512),
            syntax_highlighter: SyntaxHighlighter::default(),
            delimiter_pair_cache: DelimiterPairCache::default(),
            visual_anchor: None,
            last_visual_mode: None,
            analysis_version: 0,
            indent_width: None,
            undo_history: UndoHistory::default(),
            pending_insert_undo: None,
        }
    }
}

/// The part of a buffer's view that each split pane keeps for itself.
///
/// Panes showing the same buffer share its `BufferViewState` (undo history,
/// render caches) and only differ in where they are looking, so swapping a
/// pane in or out copies just these fields.
#[derive(Debug, Clone, Default)]
pub struct PaneView {
    pub cursor: CursorController,
    pub visual_anchor: Option<Pos>,
}

impl PaneView {
    fn copy_from(&mut self, view: &BufferViewState) {
        self.cursor.clone_from(&view.cursor);
        self.visual_anchor = view.visual_anchor;
    }

    fn reset_position(&mut self) {
        let follow = self.cursor.follow;
        self.cursor = CursorController::new();
        self.cursor.follow = follow;
        self.visual_anchor = None;
    }
}

impl BufferViewState {
    pub(crate) fn copy_pane_state_from(&mut self, source: &PaneView) {
        self.cursor.clone_from(&source.cursor);
        self.visual_anchor = source.visual_anchor;
    }

    pub(crate) fn analysis_version(&self) -> u64 {
        self.analysis_version
    }

    fn invalidate_render_caches(&mut self) {
        self.syntax_highlighter.mark_cache_stale();
        self.delimiter_pair_cache.mark_stale();
        self.analysis_version = self.analysis_version.wrapping_add(1);
    }

    fn reset_render_caches(&mut self) {
        self.indent_width = None;
        self.render_line_cache.clear();
        self.syntax_highlighter.clear_cache();
        self.delimiter_pair_cache.clear();
        self.analysis_version = self.analysis_version.wrapping_add(1);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusMessageStyle {
    Normal,
    Dim,
    /// A failure: the toast's frame takes the error colour.
    Error,
}

/// Brackets a key, command, or register in a status message, which the toast
/// shows as one to type. Messages mark keys with these rather than with
/// backticks, so a backtick in a file name or a recorded macro stays as it is.
pub(crate) const STATUS_KEY_START: char = '\u{1}';
pub(crate) const STATUS_KEY_END: char = '\u{2}';

/// A key, command, or register for a status message to show as one to type.
pub(crate) fn status_key(key: &str) -> String {
    format!("{STATUS_KEY_START}{key}{STATUS_KEY_END}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    Left,
    Down,
    Up,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneOptions {
    pub resizable: bool,
    pub accessible: bool,
    pub has_line_numbers: bool,
}

impl PaneOptions {
    pub const fn editor() -> Self {
        Self {
            resizable: true,
            accessible: true,
            has_line_numbers: true,
        }
    }
}

impl Default for PaneOptions {
    fn default() -> Self {
        Self::editor()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SplitSize {
    pub first: Option<u16>,
    pub second: Option<u16>,
    pub first_percent: Option<u16>,
    pub second_percent: Option<u16>,
    pub min: Option<u16>,
    pub max: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneId(usize);

#[derive(Debug, Clone)]
pub struct EditorPane {
    pub id: PaneId,
    pub buffer_id: BufferId,
    pub view: PaneView,
    pub last_used: u64,
    pub options: PaneOptions,
    half_page_rows: Option<usize>,
}

#[derive(Debug, Clone)]
enum SplitNode {
    Pane(PaneId),
    Split {
        axis: SplitAxis,
        size: SplitSize,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct PaneRect {
    pub pane_id: PaneId,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// Multi-buffer editor state for the TUI frontend.
#[derive(Debug)]
pub struct EditorState {
    event_log: Option<logging::EventLog>,
    log_key: Option<String>,
    runtime: runtime::RuntimeState,
    pub(crate) mouse: mouse::MouseState,
    pub(crate) terminal: crate::terminal::TerminalPanel,
    update_check: Option<updates::UpdateCheck>,
    pub session: EditorSession,
    pub views: HashMap<BufferId, BufferViewState>,
    about: Option<AboutState>,
    dashboard: Option<dashboard::DashboardState>,
    explorer: Option<ExplorerState>,
    sidebar: sidebar::SidebarState,
    pub(crate) tabline: crate::config::TablineConfig,
    tabs: tabline::TabState,
    /// Where pinned tabs, the pinboard, and the session are kept, once known.
    project: Option<crate::project::Project>,
    undo_tree: Option<UndoTreeState>,
    /// Set by dragging the undo tree's edge, and kept for the session.
    undo_tree_width: Option<u16>,
    finder: Option<FinderState>,
    todo_list: Option<todos::TodoListState>,
    todo_index: todos::TodoIndex,
    finder_index_worker: Option<FinderIndexWorker>,
    finder_index_files: Vec<finder::FinderFileCandidate>,
    finder_index_cache: HashMap<PathBuf, Vec<finder::FinderFileCandidate>>,
    pin_selector: Option<PinSelectorState>,
    pinned_files: PinnedFilesState,
    lsp: lsp::LspState,
    assist: assist::AssistState,
    pub mode: EditorMode,
    pub input: InputState,
    replay: replay::ReplayState,
    pub command_line: String,
    pub command_line_cursor: usize,
    command_completion_index: usize,
    configured_command_completions: Vec<String>,
    command_argument_completions: commands::CommandArgumentCompletions,
    pub status_msg: Option<String>,
    pub status_msg_line_styles: Vec<StatusMessageStyle>,
    status_msg_expires_at: Option<Instant>,
    save_confirmation: Option<SaveConfirmation>,
    command_history: CommandHistoryState,
    substitution: substitute::SubstituteState,
    pub should_quit: bool,
    pub(crate) icons_enabled: bool,
    pub zen: crate::config::ZenConfig,
    pub(crate) save: crate::config::SaveConfig,
    pub(crate) animations: crate::config::AnimationConfig,
    rain_animation: Option<RainAnimation>,
    rain_pending_start: bool,
    viewport_width_cells: usize,
    viewport_height_rows: usize,
    editor_area_width_cells: usize,
    editor_area_height_rows: usize,
    private_register: String,
    private_register_kind: RegisterKind,
    one_shot_highlight: Option<OneShotHighlight>,
    search_state: Option<SearchState>,
    search_origin: Option<SearchOrigin>,
    search_preview_due: Option<Instant>,
    search_source: Option<SearchSource>,
    pending_system_clipboard: Option<String>,
    /// Shown once the pending copy succeeds, in place of the yank message.
    pending_clipboard_message: Option<String>,
    explorer_delete_confirmation_token: Option<String>,
    transient_origin_buffer_id: Option<BufferId>,
    transient_origin_dir: Option<PathBuf>,
    analysis_worker: AnalysisWorker,
    indent_parser: IndentParser,
    git: git::GitState,
    perf_visible: bool,
    perf_stats: Option<FramePerfStats>,
    panes: Vec<EditorPane>,
    split_root: SplitNode,
    active_pane: PaneId,
    pane_zoomed: bool,
    pane_focus_transition: Option<PaneFocusTransition>,
    terminal_focused: bool,
    popup_background_dimmed: bool,
    next_pane_id: usize,
    pane_use_tick: u64,
    next_external_file_check_at: Instant,
    undo_history_load_attempted: HashSet<BufferId>,
    undo_history_size: usize,
    scrolloff_rows: usize,
    which_key_enabled: bool,
    which_key_delay: Duration,
    config_open_requested: bool,
    config_reload_requested: bool,
    colorscheme_request: Option<String>,
}

impl EditorState {
    pub fn new(session: EditorSession) -> Self {
        let active = session.active_id();
        let mut views = HashMap::new();
        views.insert(active, BufferViewState::default());

        let initial_view = PaneView::default();
        let initial_pane = EditorPane {
            id: PaneId(0),
            buffer_id: active,
            view: initial_view.clone(),
            last_used: 1,
            options: PaneOptions::editor(),
            half_page_rows: None,
        };
        let state = Self {
            event_log: None,
            log_key: None,
            runtime: runtime::RuntimeState::default(),
            mouse: mouse::MouseState::default(),
            terminal: crate::terminal::TerminalPanel::default(),
            update_check: None,
            session,
            views,
            about: None,
            dashboard: None,
            explorer: None,
            sidebar: sidebar::SidebarState::default(),
            tabline: crate::config::TablineConfig::default(),
            tabs: tabline::TabState::default(),
            project: None,
            undo_tree: None,
            undo_tree_width: None,
            finder: None,
            todo_list: None,
            todo_index: todos::TodoIndex::default(),
            finder_index_worker: None,
            finder_index_files: Vec::new(),
            finder_index_cache: HashMap::new(),
            pin_selector: None,
            pinned_files: PinnedFilesState::load(),
            lsp: lsp::LspState::default(),
            assist: assist::AssistState::default(),
            mode: EditorMode::Normal,
            input: InputState::new(),
            replay: replay::ReplayState::default(),
            command_line: String::new(),
            command_line_cursor: 0,
            command_completion_index: 0,
            configured_command_completions: vec!["colorscheme default".to_string()],
            command_argument_completions: commands::CommandArgumentCompletions::default(),
            status_msg: None,
            status_msg_line_styles: Vec::new(),
            status_msg_expires_at: None,
            save_confirmation: None,
            command_history: CommandHistoryState::default(),
            substitution: substitute::SubstituteState::default(),
            should_quit: false,
            icons_enabled: false,
            zen: crate::config::ZenConfig::default(),
            save: crate::config::SaveConfig::default(),
            animations: crate::config::AnimationConfig::default(),
            rain_animation: None,
            rain_pending_start: false,
            viewport_width_cells: 80,
            viewport_height_rows: 24,
            editor_area_width_cells: 80,
            editor_area_height_rows: 23,
            private_register: String::new(),
            private_register_kind: RegisterKind::Char,
            one_shot_highlight: None,
            search_state: None,
            search_origin: None,
            search_preview_due: None,
            search_source: None,
            pending_system_clipboard: None,
            pending_clipboard_message: None,
            explorer_delete_confirmation_token: None,
            transient_origin_buffer_id: None,
            transient_origin_dir: None,
            analysis_worker: AnalysisWorker::new(),
            indent_parser: IndentParser::default(),
            git: git::GitState::default(),
            perf_visible: false,
            perf_stats: None,
            panes: vec![initial_pane],
            split_root: SplitNode::Pane(PaneId(0)),
            active_pane: PaneId(0),
            pane_zoomed: false,
            pane_focus_transition: None,
            terminal_focused: false,
            popup_background_dimmed: false,
            next_pane_id: 1,
            pane_use_tick: 1,
            next_external_file_check_at: Instant::now() + EXTERNAL_FILE_CHECK_INTERVAL,
            undo_history_load_attempted: HashSet::new(),
            undo_history_size: usize::MAX,
            scrolloff_rows: crate::input::cursor::DEFAULT_SCROLLOFF_ROWS,
            which_key_enabled: true,
            which_key_delay: DEFAULT_WHICH_KEY_DELAY,
            config_open_requested: false,
            config_reload_requested: false,
            colorscheme_request: None,
        };
        let mut state = state;
        state.ensure_buffer_undo_history_loaded(active);
        state.sync_active_pane_view();
        state.request_analysis(active, 0);
        state.initialise_lsp_state();
        state
    }

    pub(crate) fn configure_animations(&mut self, animations: crate::config::AnimationConfig) {
        if self.animations == animations {
            return;
        }
        self.animations = animations;
        self.reset_animation_deadlines();
        self.one_shot_highlight = None;
        self.save_confirmation = None;
        self.pane_focus_transition = None;
        if let Some(dashboard) = &mut self.dashboard {
            dashboard.logo_started_at = None;
        }
        if !animations.enabled || animations.rain_fps == 0 {
            self.rain_animation = None;
            self.rain_pending_start = false;
        }
        self.request_redraw();
    }

    pub fn configure(
        &mut self,
        input: InputState,
        undo_history_size: usize,
        scrolloff_rows: usize,
        which_key_enabled: bool,
        which_key_delay: Duration,
    ) {
        self.input = input;
        self.undo_history_size = undo_history_size.max(1);
        self.scrolloff_rows = scrolloff_rows;
        self.which_key_enabled = which_key_enabled;
        self.which_key_delay = which_key_delay;
        let buffer_ids = self.views.keys().copied().collect::<Vec<_>>();
        for buffer_id in buffer_ids {
            self.apply_configured_scrolloff(buffer_id);
        }
        let pane_scrolloffs = self
            .panes
            .iter()
            .map(|pane| self.configured_scrolloff_for_buffer(pane.buffer_id))
            .collect::<Vec<_>>();
        for (pane, scrolloff_rows) in self.panes.iter_mut().zip(pane_scrolloffs) {
            pane.view.cursor.set_scrolloff_rows(scrolloff_rows);
        }
        self.enforce_undo_history_size();
    }

    pub fn which_key_popup(&self, now: Instant) -> Option<WhichKeyPopup> {
        if (!self.which_key_enabled && !self.input.which_key_is_forced())
            || !matches!(
                self.mode,
                EditorMode::Normal
                    | EditorMode::Insert
                    | EditorMode::Visual
                    | EditorMode::VisualLine
                    | EditorMode::VisualBlock
            )
            || self.explorer.is_some()
            || self.about.is_some()
            || self.dashboard_selection().is_some()
            || self.rain_animation.is_some()
            || self.perf_visible
            || self.terminal.is_focused()
        {
            return None;
        }
        self.input
            .which_key_popup(self.mode, now, self.which_key_delay)
    }

    fn configured_scrolloff_for_buffer(&self, buffer_id: BufferId) -> usize {
        if self
            .about
            .as_ref()
            .is_some_and(|about| about.buffer_id == buffer_id)
            || self
                .explorer
                .as_ref()
                .is_some_and(|explorer| explorer.buffer_id == buffer_id)
            || self.is_undo_tree_buffer(buffer_id)
        {
            0
        } else {
            self.scrolloff_rows
        }
    }

    fn apply_configured_scrolloff(&mut self, buffer_id: BufferId) {
        let rows = self.configured_scrolloff_for_buffer(buffer_id);
        self.views
            .entry(buffer_id)
            .or_default()
            .cursor
            .set_scrolloff_rows(rows);
    }

    pub fn request_config_reload(&mut self) {
        self.config_reload_requested = true;
    }

    pub fn request_config_open(&mut self) {
        self.config_open_requested = true;
    }

    pub fn take_config_open_request(&mut self) -> bool {
        std::mem::take(&mut self.config_open_requested)
    }

    pub fn take_config_reload_request(&mut self) -> bool {
        std::mem::take(&mut self.config_reload_requested)
    }

    pub fn request_colorscheme(&mut self, name: impl Into<String>) {
        self.colorscheme_request = Some(name.into());
    }

    pub fn take_colorscheme_request(&mut self) -> Option<String> {
        self.colorscheme_request.take()
    }

    pub fn open_config_file(&mut self, path: &std::path::Path) {
        self.command_edit(&path.to_string_lossy());
    }

    pub fn enforce_undo_history_size(&mut self) {
        let mut pruned = Vec::new();
        for (buffer_id, view) in &mut self.views {
            if view.undo_history.set_max_records(self.undo_history_size) {
                view.pending_insert_undo = None;
                pruned.push(*buffer_id);
            }
        }
        // Pruning renumbers nodes, so the undo tree must not keep an old selection.
        for buffer_id in pruned {
            self.refresh_undo_tree_for_buffer(buffer_id);
        }
    }

    pub fn set_status(&mut self, message: impl Into<String>) {
        self.request_redraw();
        self.status_msg = Some(message.into());
        self.status_msg_line_styles.clear();
        self.status_msg_expires_at = Some(Instant::now() + STATUS_MESSAGE_TIMEOUT);
    }

    /// Reports a failure, which the toast frames in the error colour.
    pub fn set_status_error(&mut self, message: impl Into<String>) {
        self.set_status(message);
        self.status_msg_line_styles.push(StatusMessageStyle::Error);
    }

    pub fn set_status_sticky_lines(&mut self, lines: Vec<(String, StatusMessageStyle)>) {
        self.request_redraw();
        let (lines, styles): (Vec<_>, Vec<_>) = lines.into_iter().unzip();
        self.status_msg = Some(lines.join("\n"));
        self.status_msg_line_styles = styles;
        self.status_msg_expires_at = None;
    }

    pub fn set_status_lines(&mut self, lines: Vec<(String, StatusMessageStyle)>) {
        self.request_redraw();
        let (lines, styles): (Vec<_>, Vec<_>) = lines.into_iter().unzip();
        self.status_msg = Some(lines.join("\n"));
        self.status_msg_line_styles = styles;
        self.status_msg_expires_at = Some(Instant::now() + STATUS_MESSAGE_TIMEOUT);
    }

    pub fn clear_status(&mut self) {
        if self.status_msg.is_some() {
            self.request_redraw();
        }
        self.status_msg = None;
        self.status_msg_line_styles.clear();
        self.status_msg_expires_at = None;
    }

    pub fn expire_status_message(&mut self, now: Instant) {
        if self
            .status_msg_expires_at
            .is_some_and(|expires_at| now >= expires_at)
        {
            self.clear_status();
        }
    }

    pub(super) fn status_message_fade_start(&self) -> Option<Instant> {
        if self.status_msg.is_none() || self.recording_macro_register().is_some() {
            return None;
        }
        let fade = self
            .animations
            .duration(self.animations.toast_fade_ms)
            .min(STATUS_MESSAGE_TIMEOUT);
        if fade.is_zero() {
            return None;
        }
        self.status_msg_expires_at?.checked_sub(fade)
    }

    pub(crate) fn status_message_opacity(&self, now: Instant) -> f32 {
        let Some((start, expiry)) = self
            .status_message_fade_start()
            .zip(self.status_msg_expires_at)
        else {
            return 1.0;
        };
        crate::ui::helpers::animation_progress(
            expiry.saturating_duration_since(now),
            expiry.duration_since(start),
        )
    }

    #[cfg(test)]
    pub(crate) fn status_message_is_sticky(&self) -> bool {
        self.status_msg.is_some() && self.status_msg_expires_at.is_none()
    }

    pub(crate) fn confirm_yank(&mut self, message: &str) {
        if self
            .animations
            .duration(self.animations.yank_highlight_ms)
            .is_zero()
        {
            self.set_status(message);
        } else {
            self.clear_status();
        }
    }

    fn confirm_active_save(&mut self) {
        self.clear_status();
        let duration = self
            .animations
            .duration(self.animations.save_confirmation_ms);
        self.save_confirmation = (!duration.is_zero()).then(|| SaveConfirmation {
            buffer_id: self.session.active_id(),
            version: self
                .views
                .entry(self.session.active_id())
                .or_default()
                .analysis_version(),
            expires_at: Instant::now() + duration,
        });
        self.request_redraw();
    }

    pub(crate) fn save_confirmation_opacity(
        &self,
        buffer_id: BufferId,
        now: Instant,
    ) -> Option<f32> {
        let confirmation = self.save_confirmation?;
        let meta = self.session.meta(buffer_id)?;
        if confirmation.buffer_id != buffer_id
            || meta.dirty
            || meta.external_changed
            || self.views.get(&buffer_id)?.analysis_version() != confirmation.version
        {
            return None;
        }
        let remaining = confirmation.expires_at.checked_duration_since(now)?;
        let fade = self.animations.duration(
            self.animations
                .save_fade_ms
                .min(self.animations.save_confirmation_ms),
        );
        Some(crate::ui::helpers::animation_progress(remaining, fade))
    }

    pub fn toggle_zen(&mut self) {
        self.zen.enabled = !self.zen.enabled;
        self.request_redraw();
        if self.zen.show_toast {
            self.set_status(if self.zen.enabled { "zen" } else { "standard" });
        }
    }

    pub fn set_viewport_size(&mut self, width_cells: usize, height_rows: usize) {
        // Layout changes preserve the document position and scroll offsets.
        self.viewport_width_cells = width_cells;
        self.viewport_height_rows = height_rows;
    }

    pub fn set_editor_area_size(&mut self, width_cells: usize, height_rows: usize) {
        self.editor_area_width_cells = width_cells;
        self.editor_area_height_rows = height_rows;
    }

    pub fn viewport_size(&self) -> (usize, usize) {
        (self.viewport_width_cells, self.viewport_height_rows)
    }

    /// Let smart indent start from the active buffer's highlight tree.
    fn seed_indent_parser(&mut self) {
        if let Some(view) = self.views.get(&self.session.active_id()) {
            self.indent_parser.seed_from(&view.syntax_highlighter);
        }
    }

    pub fn sync_active_pane_view(&mut self) {
        let active_id = self.session.active_id();
        self.apply_configured_scrolloff(active_id);
        if self.dashboard_selection().is_some()
            || self
                .session
                .meta(active_id)
                .is_some_and(|meta| meta.kind == BufferKind::Ui)
        {
            return;
        }
        if let Some(view) = self.views.get(&active_id)
            && let Some(pane) = self
                .panes
                .iter_mut()
                .find(|pane| pane.id == self.active_pane)
        {
            pane.buffer_id = active_id;
            pane.view.copy_from(view);
        }
    }

    pub fn sync_rendered_pane_view(&mut self, pane_id: PaneId, buffer_id: BufferId) {
        if let Some(view) = self.views.get(&buffer_id)
            && let Some(pane) = self.panes.iter_mut().find(|pane| pane.id == pane_id)
        {
            pane.view.copy_from(view);
        }
    }

    pub fn restore_active_pane_view(&mut self) {
        let Some(pane) = self.panes.iter().find(|pane| pane.id == self.active_pane) else {
            return;
        };
        let buffer_id = pane.buffer_id;
        self.views
            .entry(buffer_id)
            .or_default()
            .copy_pane_state_from(&pane.view);
        let _ = self.session.activate(buffer_id);
    }

    fn activate_pane(&mut self, pane_id: PaneId) -> bool {
        self.activate_pane_with_recent(pane_id, true)
    }

    fn activate_pane_with_recent(&mut self, pane_id: PaneId, mark_recent: bool) -> bool {
        if pane_id == self.active_pane {
            return true;
        }
        self.sync_active_pane_view();
        let Some(pane) = self.panes.iter().find(|pane| pane.id == pane_id) else {
            return false;
        };
        let buffer_id = pane.buffer_id;
        if !self.session.activate(buffer_id) {
            return false;
        }
        self.views
            .entry(buffer_id)
            .or_default()
            .copy_pane_state_from(&pane.view);
        self.start_pane_focus_transition(Instant::now());
        self.active_pane = pane_id;
        self.request_redraw();
        if mark_recent {
            self.pane_use_tick = self.pane_use_tick.saturating_add(1);
            if let Some(pane) = self.panes.iter_mut().find(|pane| pane.id == pane_id) {
                pane.last_used = self.pane_use_tick;
            }
        }
        self.clear_active_visual_anchor();
        self.close_completion();
        true
    }

    pub fn split_active_pane(&mut self, axis: SplitAxis) {
        let _ =
            self.split_active_pane_with_options(axis, PaneOptions::editor(), SplitSize::default());
    }

    pub fn split_active_pane_with_options(
        &mut self,
        axis: SplitAxis,
        new_pane_options: PaneOptions,
        size: SplitSize,
    ) -> Option<PaneId> {
        self.pane_zoomed = false;
        self.sync_active_pane_view();
        let active = self
            .panes
            .iter()
            .find(|pane| pane.id == self.active_pane)
            .cloned()?;
        let new_id = PaneId(self.next_pane_id);
        self.next_pane_id = self.next_pane_id.saturating_add(1);
        let mut new_view = active.view.clone();
        new_view.reset_position();
        self.panes.push(EditorPane {
            id: new_id,
            buffer_id: active.buffer_id,
            view: new_view,
            last_used: 0,
            options: new_pane_options,
            half_page_rows: active.half_page_rows,
        });
        if replace_pane_with_split(&mut self.split_root, self.active_pane, axis, size, new_id) {
            let _ = self.activate_pane(new_id);
            self.refresh_active_split_viewport_size();
            self.log_event(
                "split_created",
                serde_json::json!({"axis": format!("{axis:?}")}),
            );
            Some(new_id)
        } else {
            self.panes.retain(|pane| pane.id != new_id);
            None
        }
    }

    pub fn close_active_split(&mut self) {
        if self.panes.len() <= 1 {
            self.set_status_error("cannot close the last split");
            return;
        }
        let closing = self.active_pane;
        let next = self
            .panes
            .iter()
            .filter(|pane| pane.id != closing)
            .max_by_key(|pane| pane.last_used)
            .map(|pane| pane.id);
        if remove_pane_from_split(&mut self.split_root, closing) {
            let next = next.unwrap_or_else(|| first_pane_id(&self.split_root));
            let _ = self.activate_pane(next);
            self.panes.retain(|pane| pane.id != closing);
            self.pane_zoomed &= self.panes.len() > 1;
            self.refresh_active_split_viewport_size();
            self.log_event("split_closed", serde_json::json!({"pane": closing.0}));
        }
    }

    pub(super) fn close_other_splits(&mut self) {
        self.sync_active_pane_view();
        self.panes.retain(|pane| pane.id == self.active_pane);
        self.split_root = SplitNode::Pane(self.active_pane);
        self.pane_zoomed = false;
        self.pane_focus_transition = None;
        self.refresh_active_split_viewport_size();
        self.clear_status();
        self.request_redraw();
    }

    pub fn focus_split(&mut self, direction: SplitDirection) {
        if self.terminal.is_focused() {
            if direction == SplitDirection::Up {
                self.terminal.set_focused(false);
            }
            return;
        }
        let toward = |side: PanelSide| match side {
            PanelSide::Left => SplitDirection::Left,
            PanelSide::Right => SplitDirection::Right,
        };
        let sidebar_side = PanelSide::from(self.sidebar_position());
        let undo_tree_side = self.undo_tree_side();
        let focused_panel = if self.sidebar_is_focused() {
            Some(sidebar_side)
        } else if self.undo_tree_is_focused() {
            Some(undo_tree_side)
        } else {
            None
        };
        if let Some(side) = focused_panel {
            if direction == SplitDirection::Down && self.terminal.is_visible() {
                self.unfocus_sidebar();
                self.unfocus_undo_tree();
                self.terminal.set_focused(true);
            } else if direction == toward(side.opposite()) {
                self.unfocus_sidebar();
                self.unfocus_undo_tree();
            }
            return;
        }
        let rects = self.split_layout_rects(
            self.editor_area_width_cells as u16,
            self.editor_area_height_rows as u16,
        );
        let Some(current) = rects
            .iter()
            .find(|rect| rect.pane_id == self.active_pane)
            .copied()
        else {
            return;
        };
        let current_left = i32::from(current.x);
        let current_top = i32::from(current.y);
        let current_right = current_left + i32::from(current.width);
        let current_bottom = current_top + i32::from(current.height);
        let candidate = rects
            .iter()
            .filter(|rect| rect.pane_id != self.active_pane)
            .filter(|rect| {
                self.panes
                    .iter()
                    .find(|pane| pane.id == rect.pane_id)
                    .is_some_and(|pane| pane.options.accessible)
            })
            .filter_map(|rect| {
                let left = i32::from(rect.x);
                let top = i32::from(rect.y);
                let right = left + i32::from(rect.width);
                let bottom = top + i32::from(rect.height);
                let primary_gap = match direction {
                    SplitDirection::Left => (right <= current_left).then_some(current_left - right),
                    SplitDirection::Right => {
                        (left >= current_right).then_some(left - current_right)
                    }
                    SplitDirection::Up => (bottom <= current_top).then_some(current_top - bottom),
                    SplitDirection::Down => (top >= current_bottom).then_some(top - current_bottom),
                }?;
                let overlap = match direction {
                    SplitDirection::Left | SplitDirection::Right => {
                        current_bottom.min(bottom) - current_top.max(top)
                    }
                    SplitDirection::Up | SplitDirection::Down => {
                        current_right.min(right) - current_left.max(left)
                    }
                };
                let secondary_gap = match direction {
                    SplitDirection::Left | SplitDirection::Right if overlap > 0 => 0,
                    SplitDirection::Left | SplitDirection::Right => {
                        if bottom <= current_top {
                            current_top - bottom
                        } else {
                            top - current_bottom
                        }
                    }
                    SplitDirection::Up | SplitDirection::Down if overlap > 0 => 0,
                    SplitDirection::Up | SplitDirection::Down => {
                        if right <= current_left {
                            current_left - right
                        } else {
                            left - current_right
                        }
                    }
                };
                let last_used = self
                    .panes
                    .iter()
                    .find(|pane| pane.id == rect.pane_id)
                    .map(|pane| pane.last_used)
                    .unwrap_or(0);
                let geometry_bias = i32::from(rect.y) * 10_000 + i32::from(rect.x);
                Some((
                    primary_gap,
                    secondary_gap,
                    std::cmp::Reverse(last_used),
                    -overlap,
                    geometry_bias,
                    rect.pane_id,
                ))
            })
            .min_by_key(|(primary, secondary, recent, overlap, geometry, _)| {
                (*primary, *recent, *secondary, *overlap, *geometry)
            })
            .map(|(_, _, _, _, _, pane_id)| pane_id);
        if let Some(pane_id) = candidate {
            let _ = self.activate_pane(pane_id);
            self.refresh_active_split_viewport_size();
        } else if direction == SplitDirection::Down && self.terminal.is_visible() {
            self.close_completion();
            self.unfocus_sidebar();
            self.unfocus_undo_tree();
            self.terminal.set_focused(true);
        } else if direction == toward(sidebar_side) && self.sidebar_is_visible() {
            self.focus_sidebar();
        } else if direction == toward(undo_tree_side) && self.undo_tree_is_visible() {
            self.focus_undo_tree();
        }
    }

    fn refresh_active_split_viewport_size(&mut self) {
        if self.panes.len() <= 1 {
            self.viewport_width_cells = self.editor_area_width_cells;
            self.viewport_height_rows = self
                .editor_area_height_rows
                .saturating_add(STATUS_BAR_HEIGHT_ROWS);
            return;
        }

        let Some(rect) = self
            .pane_rects(
                self.editor_area_width_cells as u16,
                self.editor_area_height_rows as u16,
            )
            .into_iter()
            .find(|rect| rect.pane_id == self.active_pane)
        else {
            return;
        };
        self.viewport_width_cells = rect.width as usize;
        self.viewport_height_rows = (rect.height as usize).saturating_add(STATUS_BAR_HEIGHT_ROWS);
    }

    pub fn pane_rects(&self, width: u16, height: u16) -> Vec<PaneRect> {
        if self.pane_zoomed {
            return vec![PaneRect {
                pane_id: self.active_pane,
                x: 0,
                y: 0,
                width,
                height,
            }];
        }
        self.split_layout_rects(width, height)
    }

    fn split_layout_rects(&self, width: u16, height: u16) -> Vec<PaneRect> {
        let mut rects = Vec::new();
        collect_pane_rects(&self.split_root, 0, 0, width, height, &mut rects);
        rects
    }

    pub fn pane_is_zoomed(&self) -> bool {
        self.pane_zoomed
    }

    pub(super) fn toggle_pane_zoom(&mut self) {
        self.pane_zoomed = !self.pane_zoomed && self.panes.len() > 1;
        self.pane_focus_transition = None;
        self.refresh_active_split_viewport_size();
        self.clear_status();
        self.request_redraw();
    }

    pub fn active_pane_id(&self) -> PaneId {
        self.active_pane
    }

    pub(crate) fn pane_focus_dimming(&self, pane_id: PaneId, now: Instant) -> f32 {
        let target = self.resting_pane_focus_dimming(pane_id);
        let Some(transition) = self.pane_focus_transition.as_ref() else {
            return target;
        };
        let from = transition
            .from
            .iter()
            .find(|(id, _)| *id == pane_id)
            .map_or(target, |(_, amount)| *amount);
        transition.interpolate(from, target, now)
    }

    /// The dimming a pane settles at once any focus fade has finished.
    pub(crate) fn resting_pane_focus_dimming(&self, pane_id: PaneId) -> f32 {
        if !self.terminal_focused && !self.popup_background_dimmed && pane_id == self.active_pane {
            0.0
        } else {
            1.0
        }
    }

    pub(crate) fn terminal_focus_dimming(&self, now: Instant) -> f32 {
        let target = if self.terminal_focused { 0.0 } else { 1.0 };
        self.pane_focus_transition
            .as_ref()
            .map_or(target, |transition| {
                transition.interpolate(transition.terminal_from, target, now)
            })
    }

    fn start_pane_focus_transition(&mut self, now: Instant) {
        let duration = self.animations.duration(self.animations.focus_fade_ms);
        self.pane_focus_transition = (!duration.is_zero()).then(|| PaneFocusTransition {
            started_at: now,
            duration,
            from: self
                .panes
                .iter()
                .map(|pane| (pane.id, self.pane_focus_dimming(pane.id, now)))
                .collect(),
            terminal_from: self.terminal_focus_dimming(now),
            popup_from: self.popup_background_dimming(now),
        });
    }

    /// A docked panel's dimming, for the sidebar and the undo tree: panels
    /// recede behind popups and while the terminal has focus, but not when an
    /// editor pane takes focus from them.
    pub(crate) fn panel_dimming(&self, now: Instant) -> f32 {
        let behind_terminal = if self.terminal.is_visible() {
            1.0 - self.terminal_focus_dimming(now)
        } else {
            0.0
        };
        self.popup_background_dimming(now).max(behind_terminal)
    }

    pub(crate) fn popup_background_dimming(&self, now: Instant) -> f32 {
        let target = if self.popup_background_dimmed {
            1.0
        } else {
            0.0
        };
        self.pane_focus_transition
            .as_ref()
            .map_or(target, |transition| {
                transition.interpolate(transition.popup_from, target, now)
            })
    }

    pub(crate) fn sync_focus(&mut self, now: Instant) {
        let focused = self.terminal.is_focused();
        let popup_dimmed = (self.mode.has_popup_overlay() && self.substitute_preview().is_none())
            || self.explorer_is_active()
            || self.about_is_active()
            || self.which_key_popup(now).is_some();
        if focused != self.terminal_focused || popup_dimmed != self.popup_background_dimmed {
            self.start_pane_focus_transition(now);
            self.terminal_focused = focused;
            self.popup_background_dimmed = popup_dimmed;
            self.request_redraw();
        }
    }

    pub fn panes(&self) -> &[EditorPane] {
        &self.panes
    }

    pub fn pane_options(&self, pane_id: PaneId) -> PaneOptions {
        self.panes
            .iter()
            .find(|pane| pane.id == pane_id)
            .map(|pane| pane.options)
            .unwrap_or_default()
    }

    /// Copies `text` to the system clipboard after the event, then shows `message`.
    pub(crate) fn copy_to_system_clipboard(&mut self, text: String, message: String) {
        self.pending_system_clipboard = Some(text);
        self.pending_clipboard_message = Some(message);
    }

    /// What a successful copy should say, if not the yank message.
    pub(crate) fn take_pending_clipboard_message(&mut self) -> Option<String> {
        self.pending_clipboard_message.take()
    }

    pub fn take_pending_system_clipboard(&mut self) -> Option<String> {
        self.pending_system_clipboard.take()
    }

    /// `y` confirms a pending deletion, or closing a pinned tab.
    pub fn has_pending_explorer_delete_confirmation(&self) -> bool {
        self.explorer_delete_confirmation_token.is_some() || self.tab_prompt_is_pending()
    }

    pub fn one_shot_highlight(&self) -> Option<OneShotHighlight> {
        let highlight = self.one_shot_highlight?;
        (highlight.buffer_id == self.session.active_id()
            && highlight.pane_id == self.active_pane_id()
            && (highlight.kind != HighlightKind::Jump
                || highlight.selection.cursor.line == self.active_cursor_pos().line)
            && self.views.get(&highlight.buffer_id)?.analysis_version() == highlight.version)
            .then_some(highlight)
    }

    pub fn advance_one_shot_highlight(&mut self, now: Instant) {
        let Some(mut highlight) = self.one_shot_highlight.take() else {
            return;
        };
        if self.session.buffer(highlight.buffer_id).is_none() {
            return;
        }
        highlight.elapsed = now.saturating_duration_since(highlight.started_at);
        if highlight.elapsed < highlight.duration {
            self.one_shot_highlight = Some(highlight);
        }
    }

    fn set_one_shot_highlight(
        &mut self,
        selection: Selection,
        mode: VisualModeKind,
        kind: HighlightKind,
    ) {
        let duration = self.animations.duration(match kind {
            HighlightKind::Yank => self.animations.yank_highlight_ms,
            HighlightKind::Jump => self.animations.jump_highlight_ms,
            HighlightKind::UndoRedo => self.animations.undo_redo_highlight_ms,
            HighlightKind::Completion => self.animations.assist_accept_ms,
            HighlightKind::Delimiter => self.animations.delimiter_blink_ms,
        });
        self.one_shot_highlight = (!duration.is_zero()).then(|| OneShotHighlight {
            buffer_id: self.session.active_id(),
            pane_id: self.active_pane_id(),
            selection,
            mode,
            kind,
            started_at: Instant::now(),
            elapsed: Duration::ZERO,
            duration,
            version: self
                .views
                .entry(self.session.active_id())
                .or_default()
                .analysis_version(),
        });
    }

    fn start_jump_highlight(&mut self, text_vh: usize) {
        if self.mode != EditorMode::Normal || self.session.active_meta().kind != BufferKind::File {
            return;
        }
        self.center_active_cursor_line(text_vh);
        self.set_one_shot_highlight(
            Selection::empty(self.active_cursor_pos()),
            VisualModeKind::Line,
            HighlightKind::Jump,
        );
        self.request_redraw();
    }

    pub fn pump_active_loading(&mut self, viewport_height_rows: usize) {
        let active_id = self.session.active_id();
        let loading_buffers = self
            .views
            .keys()
            .filter_map(|id| {
                let status = self.session.buffer_load_status(*id)?;
                if status.phase != redox_core::BufferLoadPhase::Loading {
                    return None;
                }
                Some((
                    *id,
                    self.session.buffer(*id).map(TextBuffer::len_chars),
                    status,
                ))
            })
            .collect::<Vec<_>>();
        let scroll_y = self
            .views
            .get(&active_id)
            .map(|v| v.cursor.scroll_y_lines)
            .unwrap_or(0);
        let target_line = scroll_y
            .saturating_add(viewport_height_rows.saturating_mul(VIEWPORT_PREFETCH_MULTIPLIER));

        let active_was_loading =
            self.session.active_buffer_load_status().phase == redox_core::BufferLoadPhase::Loading;
        let _ = self.session.poll_loading(PREFETCH_PER_FRAME_BYTES);
        if active_was_loading
            && let Err(error) = self.session.ensure_buffer_loaded_through_line(
                active_id,
                target_line,
                DEMAND_LOAD_BUDGET_BYTES,
            )
        {
            self.set_status_error(format!("load failed: {error}"));
        }
        for (buffer_id, previous_length, previous_status) in loading_buffers {
            if self.session.buffer(buffer_id).map(TextBuffer::len_chars) != previous_length {
                self.invalidate_buffer_render_caches(buffer_id);
            }
            if self.session.buffer_load_status(buffer_id).as_ref() != Some(&previous_status) {
                self.request_redraw();
            }
        }
        self.ensure_buffer_undo_history_loaded(active_id);
    }

    pub fn poll_external_file_changes(&mut self, now: Instant) {
        if now < self.next_external_file_check_at {
            return;
        }
        self.next_external_file_check_at = now + EXTERNAL_FILE_CHECK_INTERVAL;

        let changes = self.session.poll_external_file_changes();
        if changes.is_empty() {
            return;
        }

        let mut reloaded = 0usize;
        let mut conflict: Option<String> = None;
        let mut deleted: Option<String> = None;
        let mut failed: Option<String> = None;
        let mut diagnostics_error = None;

        for change in changes {
            self.log_event(
                "external_file_change",
                serde_json::json!({
                    "buffer": change.id.get(), "kind": format!("{:?}", change.kind),
                }),
            );
            match change.kind {
                ExternalFileChangeKind::Reloaded => {
                    reloaded = reloaded.saturating_add(1);
                    self.record_external_reload(change.id, change.previous_buffer);
                    self.reset_buffer_render_caches(change.id);
                    if let Err(error) = self.notify_lsp_did_save(change.id) {
                        diagnostics_error = Some(error);
                    }
                }
                ExternalFileChangeKind::Conflict => {
                    conflict = Some(change.display_name);
                }
                ExternalFileChangeKind::Deleted => {
                    deleted = Some(change.display_name);
                }
                ExternalFileChangeKind::Failed => {
                    failed = Some(change.display_name);
                }
            }
        }

        self.mark_git_repo_statuses_stale();
        if let Some(name) = conflict {
            self.set_status_error(format!("file changed on disk: {name} (write blocked)"));
        } else if let Some(name) = deleted {
            self.set_status(format!("file deleted on disk: {name}"));
        } else if let Some(name) = failed {
            self.set_status_error(format!("failed to reload changed file: {name}"));
        } else if let Some(error) = diagnostics_error {
            self.set_status_error(format!(
                "diagnostics refresh failed: {error} (reloaded anyway)"
            ));
        } else if reloaded == 1 {
            self.set_status("reloaded from disk");
        } else {
            self.set_status(format!("reloaded {reloaded} files from disk"));
        }
    }

    /// Record a reload from disk as one undoable change, so `git checkout` or an
    /// external formatter never costs the buffer its history.
    fn record_external_reload(&mut self, buffer_id: BufferId, previous: Option<TextBuffer>) {
        let Some(previous) = previous else {
            self.clear_buffer_undo_history(buffer_id);
            return;
        };
        let Some(current) = self.session.buffer(buffer_id).cloned() else {
            return;
        };
        let view = self.views.entry(buffer_id).or_default();
        view.pending_insert_undo = None;
        view.undo_history.clear_coalesce();
        view.undo_history.set_max_records(self.undo_history_size);
        let cursor = view.cursor.cursor;
        let checkpoint = view.undo_history.checkpoint(previous, cursor);
        if view
            .undo_history
            .record_if_changed(checkpoint, &current, current.clamp_pos(cursor))
        {
            self.refresh_undo_tree_for_buffer(buffer_id);
        }
    }

    fn ensure_active_fully_loaded_for_edit_or_save(&mut self) -> bool {
        let active_id = self.session.active_id();
        let before_len_chars = self.session.active_buffer().len_chars();
        match self.session.ensure_buffer_fully_loaded(active_id) {
            Ok(()) => {
                if self.session.active_buffer().len_chars() != before_len_chars {
                    self.invalidate_active_render_caches();
                }
                self.ensure_buffer_undo_history_loaded(active_id);
                true
            }
            Err(error) => {
                self.set_status_error(format!("load failed: {error}"));
                false
            }
        }
    }

    pub fn active_git_diff(&self) -> Option<&GitDiffSnapshot> {
        self.git.diff_for(self.session.active_id())
    }

    pub fn git_diff_for_buffer(&self, buffer_id: BufferId) -> Option<&GitDiffSnapshot> {
        self.git.diff_for(buffer_id)
    }

    pub fn active_cursor_pos(&self) -> Pos {
        let id = self.session.active_id();
        self.views
            .get(&id)
            .map(|view| view.cursor.cursor)
            .unwrap_or(Pos::zero())
    }

    pub fn cursor_pos_for_buffer(&self, buffer_id: BufferId) -> Pos {
        self.views
            .get(&buffer_id)
            .map(|view| view.cursor.cursor)
            .unwrap_or(Pos::zero())
    }

    pub fn statusline_buffer_id(&self) -> BufferId {
        self.explorer_background_buffer_id()
            .or_else(|| self.about_background_buffer_id())
            .unwrap_or_else(|| self.session.active_id())
    }

    pub fn statusline_mode(&self) -> EditorMode {
        match self.mode {
            EditorMode::Finder
            | EditorMode::PinSelect
            | EditorMode::LspMarketplace
            | EditorMode::DiagnosticsList
            | EditorMode::TodoList => EditorMode::Normal,
            EditorMode::CodeActions | EditorMode::SymbolInfo => self
                .lsp_statusline_return_mode()
                .unwrap_or(EditorMode::Normal),
            mode => mode,
        }
    }

    pub fn statusline_popup_label(&self) -> Option<&'static str> {
        if matches!(self.mode, EditorMode::Command) {
            Some("command")
        } else if matches!(self.mode, EditorMode::Search) {
            Some("search")
        } else if self.finder_popup().is_some() {
            Some("finder")
        } else if self.pin_selector_popup().is_some() {
            Some("pinboard")
        } else if self.todo_popup().is_some() {
            Some("todos")
        } else if self.code_actions_popup().is_some() {
            Some("actions")
        } else if self.diagnostics_popup().is_some() {
            Some("diagnostics")
        } else if self.lsp_marketplace_popup().is_some() {
            Some("lsp")
        } else if self.symbol_info_popup_is_visible() {
            Some("info")
        } else if self.about_popup().is_some() {
            Some("about")
        } else if self.explorer_popup().is_some() {
            Some("explorer")
        } else if self.perf_popup().is_some() {
            Some("performance")
        } else {
            None
        }
    }

    pub fn active_visual_selection(&self) -> Option<(Selection, VisualModeKind)> {
        let is_visual = matches!(
            self.mode,
            EditorMode::Visual | EditorMode::VisualLine | EditorMode::VisualBlock
        );
        if !is_visual {
            return None;
        }

        let id = self.session.active_id();
        let view = self.views.get(&id)?;
        let anchor = view.visual_anchor?;
        let mode = match self.mode {
            EditorMode::Visual => VisualModeKind::Char,
            EditorMode::VisualLine => VisualModeKind::Line,
            EditorMode::VisualBlock => VisualModeKind::Block,
            EditorMode::Normal
            | EditorMode::Insert
            | EditorMode::Command
            | EditorMode::Search
            | EditorMode::Finder
            | EditorMode::PinSelect
            | EditorMode::LspMarketplace => return None,
            EditorMode::DiagnosticsList
            | EditorMode::TodoList
            | EditorMode::CodeActions
            | EditorMode::SymbolInfo => {
                return None;
            }
        };
        Some((Selection::new(anchor, view.cursor.cursor), mode))
    }

    pub fn with_active_buffer_view_mut<R>(
        &mut self,
        f: impl FnOnce(&TextBuffer, &mut BufferViewState) -> R,
    ) -> R {
        let active_id = self.session.active_id();
        let scrolloff_rows = self.configured_scrolloff_for_buffer(active_id);
        let buffer = self
            .session
            .buffer(active_id)
            .expect("active buffer must exist in session map");
        let view = self.views.entry(active_id).or_default();
        view.cursor.set_scrolloff_rows(scrolloff_rows);
        f(buffer, view)
    }

    pub fn with_buffer_view_mut<R>(
        &mut self,
        id: BufferId,
        f: impl FnOnce(&TextBuffer, &mut BufferViewState) -> R,
    ) -> Option<R> {
        let scrolloff_rows = self.configured_scrolloff_for_buffer(id);
        let buffer = self.session.buffer(id)?;
        let view = self.views.entry(id).or_default();
        view.cursor.set_scrolloff_rows(scrolloff_rows);
        Some(f(buffer, view))
    }

    fn set_active_visual_anchor_if_missing(&mut self) {
        let active_id = self.session.active_id();
        let view = self.views.entry(active_id).or_default();
        if view.visual_anchor.is_none() {
            view.visual_anchor = Some(view.cursor.cursor);
        }
    }

    fn clear_active_visual_anchor(&mut self) {
        let active_id = self.session.active_id();
        let view = self.views.entry(active_id).or_default();
        view.visual_anchor = None;
    }

    fn capture_active_undo_checkpoint(&mut self) -> UndoCheckpoint {
        self.capture_buffer_undo_checkpoint(self.session.active_id())
    }

    fn capture_buffer_undo_checkpoint(&mut self, buffer_id: BufferId) -> UndoCheckpoint {
        let cursor = self.views.entry(buffer_id).or_default().cursor.cursor;
        let buffer = self
            .session
            .buffer(buffer_id)
            .expect("loaded edit buffer")
            .clone();
        let view = self.views.entry(buffer_id).or_default();
        view.undo_history.set_max_records(self.undo_history_size);
        view.undo_history.checkpoint(buffer, cursor)
    }

    fn capture_active_insert_coalesced_checkpoint(&mut self) -> UndoCheckpoint {
        let active_id = self.session.active_id();
        if let Some(checkpoint) = self
            .views
            .entry(active_id)
            .or_default()
            .pending_insert_undo
            .clone()
        {
            return checkpoint;
        }
        let cursor = self.views.entry(active_id).or_default().cursor.cursor;
        let buffer = self.session.active_buffer().clone();
        let view = self.views.entry(active_id).or_default();
        view.undo_history.set_max_records(self.undo_history_size);
        let checkpoint = view.undo_history.coalesced_checkpoint(buffer, cursor);
        view.pending_insert_undo = Some(checkpoint.clone());
        checkpoint
    }

    fn clear_active_insert_undo_coalesce(&mut self) {
        let active_id = self.session.active_id();
        let view = self.views.entry(active_id).or_default();
        view.pending_insert_undo = None;
        view.undo_history.clear_coalesce();
    }

    fn finalize_active_insert_undo_if_changed(&mut self) -> bool {
        self.finalize_buffer_insert_undo_if_changed(self.session.active_id())
    }

    fn finalize_buffer_insert_undo_if_changed(&mut self, buffer_id: BufferId) -> bool {
        let Some(before) = self
            .views
            .entry(buffer_id)
            .or_default()
            .pending_insert_undo
            .take()
        else {
            return false;
        };
        if !self.session.meta(buffer_id).is_some_and(|meta| meta.dirty) {
            self.views
                .entry(buffer_id)
                .or_default()
                .undo_history
                .clear_coalesce();
            return false;
        }
        let Some(after_buffer) = self.session.buffer(buffer_id).cloned() else {
            return false;
        };
        let after_cursor = self.views.entry(buffer_id).or_default().cursor.cursor;
        let view = self.views.entry(buffer_id).or_default();
        view.undo_history.set_max_records(self.undo_history_size);
        let changed = view
            .undo_history
            .record_if_changed(before, &after_buffer, after_cursor);
        view.undo_history.clear_coalesce();
        if changed {
            self.refresh_undo_tree_for_buffer(buffer_id);
        }
        changed
    }

    fn clear_buffer_undo_history(&mut self, buffer_id: BufferId) {
        if let Some(path) = self
            .session
            .meta(buffer_id)
            .and_then(|meta| meta.path.as_deref())
        {
            let _ = storage::remove_undo_history(path);
        }
        let view = self.views.entry(buffer_id).or_default();
        view.undo_history.clear();
        view.pending_insert_undo = None;
        self.refresh_undo_tree_for_buffer(buffer_id);
    }

    fn ensure_buffer_undo_history_loaded(&mut self, buffer_id: BufferId) {
        if self.undo_history_load_attempted.contains(&buffer_id)
            || !self
                .session
                .buffer_is_fully_loaded(buffer_id)
                .unwrap_or(false)
        {
            return;
        }
        self.undo_history_load_attempted.insert(buffer_id);

        let Some(meta) = self.session.meta(buffer_id) else {
            return;
        };
        if meta.kind != BufferKind::File || meta.dirty || meta.is_new_file {
            return;
        }
        let Some(path) = meta.path.clone() else {
            return;
        };
        let Some(buffer) = self.session.buffer(buffer_id) else {
            return;
        };
        let Ok(Some(history)) = storage::load_undo_history(&path, buffer, self.undo_history_size)
        else {
            return;
        };
        self.views.entry(buffer_id).or_default().undo_history = history;
        self.refresh_undo_tree_for_buffer(buffer_id);
    }

    fn persist_active_undo_history(&self) -> std::io::Result<()> {
        let active_id = self.session.active_id();
        let meta = self.session.active_meta();
        if meta.kind != BufferKind::File || meta.dirty {
            return Ok(());
        }
        let Some(path) = meta.path.as_deref() else {
            return Ok(());
        };
        let Some(view) = self.views.get(&active_id) else {
            return Ok(());
        };
        storage::save_undo_history(path, self.session.active_buffer(), &view.undo_history)
    }

    fn active_indent_width(&mut self) -> usize {
        // Keep a detected style stable while typing; bulk edits clear it so the
        // next indentation action samples the new contents.
        let view = self.views.entry(self.session.active_id()).or_default();
        if view.indent_width.is_none() {
            view.indent_width =
                crate::indentation::detect_buffer_width(self.session.active_buffer());
        }
        view.indent_width
            .unwrap_or(crate::indentation::DEFAULT_WIDTH)
    }

    fn refresh_active_indentation(&mut self) {
        self.views
            .entry(self.session.active_id())
            .or_default()
            .indent_width = None;
    }

    fn invalidate_active_render_caches(&mut self) {
        let active_id = self.session.active_id();
        self.invalidate_buffer_render_caches(active_id);
    }

    fn reset_active_render_caches(&mut self) {
        let active_id = self.session.active_id();
        self.reset_buffer_render_caches(active_id);
    }

    fn request_analysis(&self, buffer_id: BufferId, version: u64) {
        let Some(meta) = self.session.meta(buffer_id) else {
            return;
        };
        if meta.kind != BufferKind::File {
            return;
        }
        let Some(buffer) = self.session.buffer(buffer_id).cloned() else {
            return;
        };
        let syntax_language = language_for_path(meta.path.as_deref());
        self.analysis_worker
            .request(buffer_id, version, buffer, syntax_language);
    }

    pub(super) fn ensure_buffer_analysis(&mut self, buffer_id: BufferId) {
        self.log_event(
            "buffer_activated",
            serde_json::json!({"buffer": buffer_id.get()}),
        );
        let Some(meta) = self.session.meta(buffer_id) else {
            return;
        };
        if meta.kind != BufferKind::File {
            return;
        }

        let syntax_language = language_for_path(meta.path.as_deref());
        let version = {
            let view = self.views.entry(buffer_id).or_default();
            let needs_delimiters = !view.delimiter_pair_cache.has_fresh_analysis();
            let needs_syntax = syntax_language
                .map(|language| !view.syntax_highlighter.has_cache_for(language))
                .unwrap_or(false);
            if !needs_delimiters && !needs_syntax {
                return;
            }
            view.analysis_version
        };
        self.request_analysis(buffer_id, version);
    }

    fn invalidate_buffer_render_caches(&mut self, buffer_id: BufferId) {
        self.request_redraw();
        let version = {
            let view = self.views.entry(buffer_id).or_default();
            view.invalidate_render_caches();
            if let Some(buffer) = self.session.buffer(buffer_id) {
                view.syntax_highlighter.rebase_cache(buffer);
                view.delimiter_pair_cache.rebase(buffer);
            }
            view.analysis_version
        };
        self.git.mark_stale(buffer_id);
        self.request_analysis(buffer_id, version);
        if let Some(search) = self.search_state.as_mut()
            && search.buffer_id == buffer_id
        {
            search.dirty = true;
        }
    }

    fn reset_buffer_render_caches(&mut self, buffer_id: BufferId) {
        self.request_redraw();
        let version = {
            let view = self.views.entry(buffer_id).or_default();
            if let Some(buffer) = self.session.buffer(buffer_id) {
                view.cursor.cursor = buffer.clamp_pos(view.cursor.cursor);
            }
            view.reset_render_caches();
            view.analysis_version
        };
        self.git.mark_stale(buffer_id);
        self.request_analysis(buffer_id, version);
        if let Some(search) = self.search_state.as_mut()
            && search.buffer_id == buffer_id
        {
            search.dirty = true;
        }
    }

    pub fn poll_analysis_results(&mut self) {
        while let Some(result) = self.analysis_worker.try_recv() {
            self.request_redraw();
            self.apply_analysis_result(result);
        }
    }

    /// Called after Redox writes to disk: saves, reloads, and explorer edits.
    pub fn mark_git_repo_statuses_stale(&mut self) {
        self.git.mark_all_repo_statuses_stale();
        self.refresh_sidebar_listings();
    }

    fn apply_analysis_result(&mut self, result: analysis::AnalysisResult) {
        match result {
            analysis::AnalysisResult::Syntax {
                buffer_id,
                version,
                syntax_cache,
                ..
            } => {
                let Some(view) = self.views.get_mut(&buffer_id) else {
                    return;
                };
                if view.analysis_version != version {
                    return;
                }

                view.syntax_highlighter.replace_cache(syntax_cache);
            }
            analysis::AnalysisResult::Delimiters {
                buffer_id,
                version,
                delimiter_analysis,
                ..
            } => {
                let Some(view) = self.views.get_mut(&buffer_id) else {
                    return;
                };
                if view.analysis_version != version {
                    return;
                }

                view.delimiter_pair_cache.install(delimiter_analysis);
            }
        }
    }

    fn record_active_undo_if_changed(&mut self, before: UndoCheckpoint) -> bool {
        self.record_buffer_undo_if_changed(self.session.active_id(), before)
    }

    fn record_buffer_undo_if_changed(
        &mut self,
        buffer_id: BufferId,
        before: UndoCheckpoint,
    ) -> bool {
        if before.is_coalesced() {
            return false;
        }
        let Some(after_buffer) = self.session.buffer(buffer_id).cloned() else {
            return false;
        };
        let after_cursor = self.views.entry(buffer_id).or_default().cursor.cursor;
        let view = self.views.entry(buffer_id).or_default();
        let changed = view
            .undo_history
            .record_if_changed(before, &after_buffer, after_cursor);
        if changed {
            self.refresh_undo_tree_for_buffer(buffer_id);
        }
        changed
    }

    fn undo_active(&mut self, viewport_width_cells: usize, text_vh: usize) {
        if !self.ensure_active_fully_loaded_for_edit_or_save() {
            return;
        }

        let active_id = self.session.active_id();
        let (cursor, changed_range) = {
            let buffer = self.session.active_buffer_mut();
            let view = self.views.entry(active_id).or_default();
            let changed_range = view.undo_history.last_undo_record().map(|record| {
                record.diff.start_char..record.diff.start_char + record.diff.deleted.chars().count()
            });
            (view.undo_history.undo(buffer), changed_range)
        };

        let Some(cursor) = cursor else {
            self.one_shot_highlight = None;
            self.set_status("nothing to undo");
            return;
        };

        self.reconcile_active_after_undo_restore(cursor, viewport_width_cells, text_vh);
        if let Some(range) = changed_range {
            self.highlight_undo_redo(range);
        }
    }

    fn redo_active(&mut self, viewport_width_cells: usize, text_vh: usize) {
        if !self.ensure_active_fully_loaded_for_edit_or_save() {
            return;
        }

        let active_id = self.session.active_id();
        let (cursor, changed_range) = {
            let buffer = self.session.active_buffer_mut();
            let view = self.views.entry(active_id).or_default();
            let cursor = view.undo_history.redo(buffer);
            let changed_range = view.undo_history.last_undo_record().map(|record| {
                record.diff.start_char
                    ..record.diff.start_char + record.diff.inserted.chars().count()
            });
            (cursor, changed_range)
        };

        let Some(cursor) = cursor else {
            self.one_shot_highlight = None;
            self.set_status("nothing to redo");
            return;
        };

        self.reconcile_active_after_undo_restore(cursor, viewport_width_cells, text_vh);
        if let Some(range) = changed_range {
            self.highlight_undo_redo(range);
        }
    }

    fn highlight_undo_redo(&mut self, range: std::ops::Range<usize>) {
        let buffer = self.session.active_buffer();
        let selection = Selection::new(
            buffer.char_to_pos(range.start),
            buffer.char_to_pos(range.end.saturating_sub(1).max(range.start)),
        );
        self.set_one_shot_highlight(selection, VisualModeKind::Char, HighlightKind::UndoRedo);
    }

    fn reconcile_active_after_undo_restore(
        &mut self,
        cursor: Pos,
        viewport_width_cells: usize,
        text_vh: usize,
    ) {
        {
            let active_id = self.session.active_id();
            let view = self.views.entry(active_id).or_default();
            let buffer = self.session.active_buffer();
            view.cursor.cursor = buffer.clamp_pos(cursor);
            view.cursor
                .reconcile_after_edit(buffer, viewport_width_cells, text_vh);
            view.visual_anchor = None;
            view.undo_history.clear_coalesce();
            view.indent_width = None;
        }

        self.mode = EditorMode::Normal;
        let _ = self.session.recompute_active_dirty();
        self.invalidate_active_render_caches();
        self.refresh_undo_tree_for_buffer(self.session.active_id());
        self.clear_status();
    }
}

fn replace_pane_with_split(
    node: &mut SplitNode,
    target: PaneId,
    axis: SplitAxis,
    size: SplitSize,
    new_id: PaneId,
) -> bool {
    match node {
        SplitNode::Pane(id) if *id == target => {
            *node = SplitNode::Split {
                axis,
                size,
                first: Box::new(SplitNode::Pane(target)),
                second: Box::new(SplitNode::Pane(new_id)),
            };
            true
        }
        SplitNode::Pane(_) => false,
        SplitNode::Split { first, second, .. } => {
            replace_pane_with_split(first, target, axis, size, new_id)
                || replace_pane_with_split(second, target, axis, size, new_id)
        }
    }
}

fn remove_pane_from_split(node: &mut SplitNode, target: PaneId) -> bool {
    match node {
        SplitNode::Pane(_) => false,
        SplitNode::Split { first, second, .. } => {
            if matches!(first.as_ref(), SplitNode::Pane(id) if *id == target) {
                *node = (**second).clone();
                return true;
            }
            if matches!(second.as_ref(), SplitNode::Pane(id) if *id == target) {
                *node = (**first).clone();
                return true;
            }
            remove_pane_from_split(first, target) || remove_pane_from_split(second, target)
        }
    }
}

fn first_pane_id(node: &SplitNode) -> PaneId {
    match node {
        SplitNode::Pane(id) => *id,
        SplitNode::Split { first, .. } => first_pane_id(first),
    }
}

fn collect_pane_rects(
    node: &SplitNode,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    rects: &mut Vec<PaneRect>,
) {
    match node {
        SplitNode::Pane(pane_id) => rects.push(PaneRect {
            pane_id: *pane_id,
            x,
            y,
            width,
            height,
        }),
        SplitNode::Split { first, second, .. } => {
            let area = minui::widgets::WidgetArea {
                x,
                y,
                width,
                height,
            };
            let (first_area, second_area) =
                node.child_rects(area).expect("split has child rectangles");
            for (child, area) in [(first, first_area), (second, second_area)] {
                collect_pane_rects(child, area.x, area.y, area.width, area.height, rects);
            }
        }
    }
}

fn split_lengths(total: u16, size: SplitSize) -> (u16, u16) {
    let available = total.saturating_sub(1);
    if let Some(first) = size.first {
        let first = first.min(available);
        return (first, available.saturating_sub(first));
    }
    if let Some(second) = size.second {
        let second = second.min(available);
        return (available.saturating_sub(second), second);
    }
    if let Some(percent) = size.first_percent {
        let first = split_percent_len(available, percent, size.min, size.max);
        return (first, available.saturating_sub(first));
    }
    if let Some(percent) = size.second_percent {
        let second = split_percent_len(available, percent, size.min, size.max);
        return (available.saturating_sub(second), second);
    }

    let first = total / 2;
    let second = total.saturating_sub(first).saturating_sub(1);
    (first, second)
}

fn split_percent_len(available: u16, percent: u16, min: Option<u16>, max: Option<u16>) -> u16 {
    let percent = percent.min(100);
    let rounded = (u32::from(available) * u32::from(percent) + 50) / 100;
    let min = min.unwrap_or(0).min(available);
    let max = max.unwrap_or(available).min(available).max(min);
    (rounded as u16).clamp(min, max)
}

fn char_col_at_or_before_cell(line: &str, target_cell: usize) -> usize {
    let mut cells = 0usize;
    let mut chars = 0usize;
    for grapheme in line.graphemes(true) {
        let width = (cell_width(grapheme, TabPolicy::Fixed(4)) as usize).max(1);
        if cells.saturating_add(width) > target_cell {
            return chars;
        }
        cells = cells.saturating_add(width);
        chars = chars.saturating_add(grapheme.chars().count());
    }
    chars
}

#[cfg(test)]
mod tests;
