//! The docked project tree: an editable alternative to the explorer popup.
//!
//! The tree is a text buffer edited like the popup, with the usual motions and
//! operators, and `:w` applies the changes to disk. While the sidebar has focus,
//! its buffer becomes the active buffer for the length of each key, then the
//! editor's file is restored, so panes, tabs, and the status bar keep showing it.

mod edit;
mod plan;
pub(crate) mod tree;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use minui::Event;
use redox_core::{BufferId, BufferKind, Pos, TextBuffer};

use super::resize::DockedPanel;
use super::{EditorMode, EditorState, GitFileStatusKind, status_key};
use crate::config::{ExplorerConfig, ExplorerLayout, MIN_SIDEBAR_WIDTH, SidebarPosition};
use crate::input::{InputAction, macro_key_label};
use crate::ui::helpers::text_width;
use crate::ui::widgets::panel::PanelSide;
use plan::{Snapshot, TreeOp, TreePlan, applied_changes, delete_confirmation_lines, execute_plan};
use tree::{INDENT, ShapeLine, entry_line, parse_shape};

/// Rows kept visible above and below the cursor while it moves.
const SIDEBAR_SCROLLOFF: usize = 2;
/// Columns left for the editor; narrower terminals hide the sidebar.
const MIN_EDITOR_COLUMNS: u16 = 20;
/// Rows above the tree: the project name.
pub(crate) const SIDEBAR_HEADER_ROWS: u16 = 1;
const SIDEBAR_BUFFER_NAME: &str = "[sidebar]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SidebarEntry {
    pub(crate) name: String,
    pub(crate) is_dir: bool,
}

/// The tree's shape and pending changes, read from its text.
#[derive(Debug)]
struct SidebarAnalysis {
    text: String,
    revision: u64,
    shape: Vec<ShapeLine>,
    plan: Result<TreePlan, String>,
}

impl SidebarAnalysis {
    fn modified(&self) -> bool {
        self.plan.as_ref().map_or(true, |plan| !plan.ops.is_empty())
    }
}

#[derive(Debug, Default)]
pub(crate) struct SidebarState {
    visible: bool,
    focused: bool,
    root: PathBuf,
    buffer_id: Option<BufferId>,
    /// The editor buffer to restore while the tree's buffer is active for a key.
    swap: Option<BufferId>,
    /// The tree buffer's undo position and node count when the key began.
    undo_before: Option<(usize, usize)>,
    /// The tree's lines and selection when the key began.
    lines_before: Option<edit::Before>,
    /// The key opened or closed a directory, so its edit is already whole.
    structural_edit: bool,
    /// The register when the key began, to tell when the key yanked or cut.
    register_before: String,
    /// Linewise register text taken from the tree, with the existing entry
    /// each of its lines stood for.
    yanked: Option<(String, Vec<Option<PathBuf>>)>,
    /// Put lines that copy a yanked entry: its path, and the put line,
    /// followed through later edits, newest last. Cleared on rebuild.
    copies: Vec<(PathBuf, usize)>,
    /// Listings as they were put into the text.
    listings: HashMap<PathBuf, Vec<SidebarEntry>>,
    /// Existing directories whose entries are listed in the text.
    expanded: HashSet<PathBuf>,
    /// Bumped whenever `listings` or `expanded` change.
    revision: u64,
    analysis: Option<SidebarAnalysis>,
    scroll: usize,
    keep_cursor_visible: bool,
    viewport_rows: usize,
    /// Set by dragging the border, and kept from then on.
    width_override: Option<u16>,
    /// Fits the rows listed when the sidebar first opened.
    fit_width: Option<u16>,
    show_hidden: Option<bool>,
    /// The editor buffer seen by the last sync. When it changes, focus returns
    /// to the editor and the tree reveals the new file.
    synced_buffer: Option<BufferId>,
    /// `g` was just pressed in the tree, so `.` toggles hidden files.
    pending_g: bool,
    /// `z` was just pressed in the tree, so `z`, `t`, or `b` scrolls it.
    pending_z: bool,
    /// Where the tree was when it closed, to come back to on reopening.
    reopen: Option<SidebarReopen>,
    /// The delete confirmation on screen came from the tree.
    confirming_delete: bool,
    config: ExplorerConfig,
    /// Status bar columns under a left panel, for the frame being drawn.
    status_lead: u16,
    /// Status bar columns under a right panel, for the frame being drawn.
    status_trail: u16,
    /// The panel still to draw over the editor this frame.
    overlay: Option<PanelOverlay>,
}

/// The tree's place when it closed: the entry under the cursor, the scroll,
/// and the editor buffer then shown, which the tree would otherwise reveal.
#[derive(Debug, Clone)]
struct SidebarReopen {
    entry: Option<PathBuf>,
    scroll: usize,
    editor: BufferId,
}

/// A panel drawn over the editor, in the editor area's coordinates: a right
/// sidebar, or in zen whichever panel has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PanelOverlay {
    pub(crate) panel: DockedPanel,
    pub(crate) side: PanelSide,
    pub(crate) width: u16,
    /// The whole panel's height, header included.
    pub(crate) height: u16,
    /// Panel rows above the editor area, drawn beside the tab bar instead.
    pub(crate) skip_rows: u16,
}

/// A visual selection in the tree, in buffer positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SidebarSelection {
    pub(crate) mode: EditorMode,
    pub(crate) start: Pos,
    pub(crate) end: Pos,
}

impl SidebarSelection {
    /// Selected character columns of `line`, end exclusive.
    pub(crate) fn columns(&self, line: usize, line_len: usize) -> Option<(usize, usize)> {
        if line < self.start.line || line > self.end.line {
            return None;
        }
        match self.mode {
            EditorMode::VisualLine => Some((0, line_len.max(1))),
            EditorMode::VisualBlock => {
                let left = self.start.col.min(self.end.col);
                let right = self.start.col.max(self.end.col) + 1;
                Some((left, right))
            }
            _ => {
                let from = if line == self.start.line {
                    self.start.col
                } else {
                    0
                };
                let to = if line == self.end.line {
                    self.end.col + 1
                } else {
                    line_len.max(1)
                };
                Some((from, to))
            }
        }
    }
}

/// What the sidebar widget needs for one frame.
pub(crate) struct SidebarFrame<'a> {
    pub(crate) root: &'a Path,
    pub(crate) lines: &'a [ShapeLine],
    pub(crate) scroll: usize,
    pub(crate) cursor: Pos,
    pub(crate) focused: bool,
    pub(crate) selection: Option<SidebarSelection>,
    pub(crate) modified: bool,
    pub(crate) position: SidebarPosition,
}

impl SidebarState {
    fn show_hidden(&self) -> bool {
        self.show_hidden.unwrap_or(self.config.sidebar_show_hidden)
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn listing(&mut self, dir: &Path) -> Vec<SidebarEntry> {
        let entries = read_directory(dir, self.show_hidden());
        self.listings.insert(dir.to_path_buf(), entries.clone());
        self.bump();
        entries
    }

    /// Lines for the entries of `dir` at `depth`, descending into expanded
    /// directories, with each line's path.
    fn push_listing(
        &mut self,
        dir: &Path,
        depth: usize,
        lines: &mut Vec<String>,
        paths: &mut Vec<PathBuf>,
    ) {
        for entry in self.listing(dir) {
            let path = dir.join(&entry.name);
            lines.push(entry_line(depth, &entry.name, entry.is_dir));
            paths.push(path.clone());
            if entry.is_dir && self.expanded.contains(&path) {
                self.push_listing(&path, depth + 1, lines, paths);
            }
        }
    }

    /// The whole tree from disk, keeping expanded directories open.
    fn build(&mut self) -> (String, Vec<PathBuf>) {
        self.listings.clear();
        let show_hidden = self.show_hidden();
        self.expanded
            .retain(|path| path.is_dir() && (show_hidden || !is_hidden_path(path)));
        let mut lines = Vec::new();
        let mut paths = Vec::new();
        let root = self.root.clone();
        self.push_listing(&root, 0, &mut lines, &mut paths);
        (lines.join("\n"), paths)
    }
}

fn is_hidden_path(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
}

fn read_directory(dir: &Path, show_hidden: bool) -> Vec<SidebarEntry> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<SidebarEntry> = read
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let listed = show_hidden || !name.starts_with('.');
            listed.then(|| SidebarEntry {
                is_dir: entry.path().is_dir(),
                name,
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        (!a.is_dir)
            .cmp(&!b.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    entries
}

impl EditorState {
    pub(crate) fn configure_explorer(&mut self, config: ExplorerConfig) {
        let hidden_changed = self.sidebar.config.sidebar_show_hidden != config.sidebar_show_hidden;
        if self.sidebar.config.sidebar_width != config.sidebar_width {
            self.sidebar.width_override = None;
        }
        self.sidebar.config = config;
        if hidden_changed {
            self.sidebar.show_hidden = None;
            self.refresh_sidebar_listings();
        }
        if config.style == ExplorerLayout::Popup && self.sidebar.visible {
            self.close_sidebar();
        }
    }

    pub(crate) fn explorer_layout(&self) -> ExplorerLayout {
        self.sidebar.config.style
    }

    pub(crate) fn sidebar_position(&self) -> SidebarPosition {
        self.sidebar.config.sidebar_position
    }

    pub(crate) fn sidebar_is_visible(&self) -> bool {
        self.sidebar.visible
    }

    /// Sets how this frame lays the panels out against the editor area:
    /// the status bar columns under a left and a right panel, and the panel
    /// to draw over the editor.
    pub(crate) fn set_panel_layout(
        &mut self,
        status_lead: u16,
        status_trail: u16,
        overlay: Option<PanelOverlay>,
    ) {
        self.sidebar.status_lead = status_lead;
        self.sidebar.status_trail = status_trail;
        self.sidebar.overlay = overlay;
    }

    pub(crate) fn sidebar_status_lead(&self) -> u16 {
        self.sidebar.status_lead
    }

    pub(crate) fn panel_status_trail(&self) -> u16 {
        self.sidebar.status_trail
    }

    /// The panel to draw over the editor, if it has not been drawn yet this frame.
    pub(crate) fn take_panel_overlay(&mut self) -> Option<PanelOverlay> {
        self.sidebar.overlay.take()
    }

    pub(crate) fn sidebar_is_focused(&self) -> bool {
        self.sidebar.visible && self.sidebar.focused
    }

    /// Columns the sidebar occupies, including its edge, in a `total`-wide area.
    /// Zen shows it only while it has focus.
    pub(crate) fn sidebar_width(&self, total: u16) -> u16 {
        if !self.sidebar.visible || (self.zen.enabled && !self.sidebar.focused) {
            return 0;
        }
        let available = total.saturating_sub(MIN_EDITOR_COLUMNS);
        if available < MIN_SIDEBAR_WIDTH {
            return 0;
        }
        let configured = self.sidebar.config.sidebar_width;
        self.sidebar
            .width_override
            .or(self.sidebar.fit_width.map(|fit| fit.min(configured)))
            .unwrap_or(configured)
            .clamp(MIN_SIDEBAR_WIDTH, available)
    }

    pub(crate) fn resize_sidebar(&mut self, width: u16) {
        self.sidebar.width_override = Some(width.max(MIN_SIDEBAR_WIDTH));
        self.request_redraw();
    }

    /// Dragging the border: narrower than the minimum closes the sidebar,
    /// and it forgets its width, so the next open fits its rows again.
    /// Dragging back out in the same drag reopens it.
    pub(crate) fn drag_sidebar_width(&mut self, width: u16) {
        if width < MIN_SIDEBAR_WIDTH {
            if self.sidebar.visible {
                self.close_sidebar();
                self.sidebar.width_override = None;
                self.sidebar.fit_width = None;
            }
            return;
        }
        if !self.sidebar.visible {
            self.open_sidebar(false);
        }
        self.resize_sidebar(width);
    }

    /// Roots the tree at `dir`, as when Redox is launched on a directory.
    pub(crate) fn set_sidebar_root(&mut self, dir: PathBuf) {
        let dir = fs::canonicalize(&dir).unwrap_or(dir);
        if self.sidebar.root != dir {
            self.sidebar.root = dir;
            self.sidebar.expanded.clear();
            self.sidebar.reopen = None;
            self.discard_sidebar_buffer();
        }
    }

    pub(crate) fn open_sidebar(&mut self, focus: bool) {
        if self.sidebar.root.as_os_str().is_empty() {
            self.sidebar.root = self.session.launch_dir().to_path_buf();
        }
        if !self.sidebar.visible {
            self.sidebar.visible = true;
            self.sidebar.synced_buffer = None;
            self.ensure_sidebar_buffer();
            let reopen = self.sidebar.reopen.take();
            match reopen {
                // Back on the same file: the tree is where it was left.
                Some(reopen) if reopen.editor == self.session.active_id() => {
                    self.sidebar.synced_buffer = Some(reopen.editor);
                    let line = reopen.entry.and_then(|entry| {
                        let analysis = self.sidebar_analysis()?;
                        analysis.shape.iter().position(|line| line.path == entry)
                    });
                    if let Some(line) = line {
                        self.set_sidebar_cursor(line);
                    }
                    self.sidebar.scroll = reopen.scroll;
                    self.sidebar.keep_cursor_visible = false;
                }
                _ => {
                    self.sync_sidebar();
                    // Opening starts on the current file; later switches don't scroll.
                    self.sidebar.keep_cursor_visible = true;
                }
            }
            if self.sidebar.width_override.is_none() && self.sidebar.fit_width.is_none() {
                self.sidebar.fit_width = self.sidebar_fit_width();
            }
        }
        if focus {
            self.focus_sidebar();
        }
        self.request_redraw();
    }

    pub(crate) fn close_sidebar(&mut self) {
        // Closing from a key in the tree hands the editor its buffer back first.
        self.restore_from_sidebar_buffer();
        self.unfocus_sidebar();
        let cursor = self.sidebar_cursor_line();
        let entry = self
            .sidebar_analysis()
            .and_then(|analysis| Some(analysis.shape.get(cursor)?.path.clone()));
        self.sidebar.reopen = Some(SidebarReopen {
            entry,
            scroll: self.sidebar.scroll,
            editor: self.session.active_id(),
        });
        self.sidebar.visible = false;
        // Unsaved edits wait for the next open; a clean tree is rebuilt then.
        if !self.sidebar_has_unsaved_changes() {
            self.discard_sidebar_buffer();
        }
        self.input.reset_prefixes();
        self.request_redraw();
    }

    pub(crate) fn focus_sidebar(&mut self) {
        if !self.sidebar.visible {
            return;
        }
        self.unfocus_undo_tree();
        self.close_completion();
        self.terminal.set_focused(false);
        if self.mode != EditorMode::Normal {
            let (width, height) = self.viewport_size();
            self.apply_input(InputAction::SetMode(EditorMode::Normal), width, height);
        }
        if !self.sidebar.focused && !self.sidebar_has_unsaved_changes() {
            // Pick up changes made outside Redox.
            self.rebuild_sidebar(None);
            self.git.mark_repo_file_statuses_stale();
        }
        self.sidebar.focused = true;
        self.sidebar.synced_buffer = Some(self.session.active_id());
        self.sidebar.keep_cursor_visible = true;
        self.input.reset_prefixes();
        self.request_redraw();
    }

    pub(crate) fn unfocus_sidebar(&mut self) {
        if !self.sidebar.focused {
            return;
        }
        if self.mode != EditorMode::Normal {
            // Leave insert or visual mode in the tree, not in the editor.
            let entered = self.enter_sidebar_buffer();
            let (width, height) = self.viewport_size();
            self.apply_input(InputAction::SetMode(EditorMode::Normal), width, height);
            self.leave_sidebar_buffer(entered);
        }
        self.sidebar.focused = false;
        self.sidebar.pending_g = false;
        if self.sidebar.confirming_delete {
            self.sidebar.confirming_delete = false;
            self.explorer_delete_confirmation_token = None;
        }
        self.input.reset_prefixes();
        self.request_redraw();
    }

    /// `<leader>e` in sidebar mode: open and focus, focus, or close.
    pub(super) fn command_toggle_sidebar(&mut self) {
        if !self.sidebar.visible {
            self.open_sidebar(true);
        } else if self.sidebar.focused {
            self.close_sidebar();
        } else {
            self.focus_sidebar();
        }
        self.clear_status();
    }

    /// Follows the active editor buffer: reveals its file and, when it changes,
    /// hands focus back to the editor.
    pub(crate) fn sync_sidebar(&mut self) {
        if self.sidebar.swap.is_none() && self.sidebar.buffer_id == Some(self.session.active_id()) {
            // The tree's buffer is only ever active for one key at a time.
            let fallback = self.sidebar_fallback_buffer();
            let _ = self.session.activate(fallback);
        }
        if !self.sidebar.visible {
            return;
        }
        let active = self.session.active_id();
        if self.sidebar.synced_buffer == Some(active) {
            return;
        }
        self.sidebar.synced_buffer = Some(active);
        self.unfocus_sidebar();
        if self.sidebar.config.sidebar_follow_current_file
            && let Some(path) = self.session.active_meta().path.clone()
        {
            self.reveal_in_sidebar(&path);
        }
    }

    /// Re-reads the tree after files change on disk through Redox, unless it
    /// holds unsaved edits.
    pub(crate) fn refresh_sidebar_listings(&mut self) {
        if self.sidebar.swap.is_some() || self.sidebar.buffer_id.is_none() {
            return;
        }
        if !self.sidebar_has_unsaved_changes() {
            self.rebuild_sidebar(None);
            self.request_redraw();
        }
    }

    pub(crate) fn sidebar_root(&self) -> Option<&Path> {
        (self.sidebar.visible && !self.sidebar.root.as_os_str().is_empty())
            .then_some(self.sidebar.root.as_path())
    }

    /// The tree's buffer is active for the key being handled.
    pub(crate) fn sidebar_buffer_is_active(&self) -> bool {
        self.sidebar.swap.is_some() && self.sidebar.buffer_id == Some(self.session.active_id())
    }

    /// The tree's buffer was edited since it was last written or rebuilt.
    pub(crate) fn sidebar_buffer_is_dirty(&self) -> bool {
        self.sidebar
            .buffer_id
            .and_then(|id| self.session.meta(id))
            .is_some_and(|meta| meta.dirty)
    }

    pub(super) fn sidebar_delete_confirmation_is_pending(&self) -> bool {
        self.sidebar.confirming_delete
            && self.explorer_delete_confirmation_token.is_some()
            && self.sidebar_buffer_is_active()
    }

    /// The tree has edits that `:w` would apply, or that cannot be applied.
    pub(crate) fn sidebar_has_unsaved_changes(&mut self) -> bool {
        self.sidebar_analysis()
            .is_some_and(SidebarAnalysis::modified)
    }

    /// Prepares the lines shown in a tree area `height` rows tall.
    pub(crate) fn sidebar_frame(&mut self, height: usize) -> Option<SidebarFrame<'_>> {
        let id = self.sidebar.buffer_id?;
        let view = self.views.get(&id);
        let cursor = view.map_or(Pos::new(0, 0), |view| view.cursor.cursor);
        let selection = view
            .and_then(|view| view.visual_anchor)
            .filter(|_| {
                self.sidebar.focused
                    && matches!(
                        self.mode,
                        EditorMode::Visual | EditorMode::VisualLine | EditorMode::VisualBlock
                    )
            })
            .map(|anchor| {
                let (start, end) = if anchor <= cursor {
                    (anchor, cursor)
                } else {
                    (cursor, anchor)
                };
                SidebarSelection {
                    mode: self.mode,
                    start,
                    end,
                }
            });
        self.sidebar_analysis()?;
        let sidebar = &mut self.sidebar;
        sidebar.viewport_rows = height;
        let analysis = sidebar.analysis.as_ref()?;
        let len = analysis.shape.len();
        if sidebar.keep_cursor_visible && height > 0 {
            let margin = SIDEBAR_SCROLLOFF.min(height.saturating_sub(1) / 2);
            if cursor.line < sidebar.scroll + margin {
                sidebar.scroll = cursor.line.saturating_sub(margin);
            } else if cursor.line + margin >= sidebar.scroll + height {
                sidebar.scroll = cursor.line + margin + 1 - height;
            }
        }
        sidebar.scroll = sidebar.scroll.min(len.saturating_sub(height.max(1)));
        Some(SidebarFrame {
            root: &sidebar.root,
            lines: &analysis.shape,
            scroll: sidebar.scroll,
            cursor,
            focused: sidebar.focused,
            selection,
            modified: analysis.modified(),
            position: sidebar.config.sidebar_position,
        })
    }

    pub(crate) fn sidebar_git_status(&self, path: &Path) -> Option<GitFileStatusKind> {
        self.git.status_for_path(path)
    }

    /// Error and warning counts for every open file, keyed by path.
    pub(crate) fn open_file_diagnostics(&self) -> HashMap<PathBuf, (usize, usize)> {
        self.session
            .buffer_ids()
            .filter_map(|id| {
                let path = self.session.meta(id)?.path.clone()?;
                let summary = self.diagnostic_summary_for_buffer(id);
                (summary.errors + summary.warnings > 0)
                    .then_some((path, (summary.errors, summary.warnings)))
            })
            .collect()
    }

    /// The file shown in the editor, even while a surface covers it.
    pub(crate) fn current_editor_file(&self) -> Option<PathBuf> {
        self.session.buffer_ids().find_map(|id| {
            let meta = self.session.meta(id)?;
            (meta.kind == BufferKind::File)
                .then(|| meta.path.clone())
                .flatten()
        })
    }

    /// Whether the next event belongs to the tree.
    pub(crate) fn sidebar_takes_event(&self, event: &Event) -> bool {
        self.sidebar_is_focused()
            && !crate::input::is_mouse_event(event)
            && !matches!(event, Event::Resize { .. })
    }

    /// Makes the tree's buffer active for one key. Returns whether it was
    /// switched, so [`Self::leave_sidebar_buffer`] knows to switch back.
    pub(crate) fn enter_sidebar_buffer(&mut self) -> bool {
        if self.sidebar.swap.is_some() {
            return false;
        }
        let id = self.ensure_sidebar_buffer();
        let current = self.session.active_id();
        if current == id {
            return false;
        }
        self.sync_active_pane_view();
        self.sidebar.swap = Some(current);
        let _ = self.session.activate(id);
        self.sidebar.undo_before = Some(self.sidebar_undo_position(id));
        self.sidebar.lines_before = Some(edit::Before {
            lines: self
                .session
                .active_buffer()
                .to_string()
                .split('\n')
                .map(str::to_string)
                .collect(),
            cursor_line: self.active_cursor_pos().line,
            visual: self.sidebar_visual_lines(),
            inserting: self.mode == EditorMode::Insert,
        });
        self.sidebar.structural_edit = false;
        self.sidebar
            .register_before
            .clone_from(&self.private_register);
        true
    }

    /// The visual selection's anchor and cursor lines, in visual mode.
    fn sidebar_visual_lines(&self) -> Option<(usize, usize)> {
        let (selection, _) = self.active_visual_selection()?;
        Some((selection.anchor.line, selection.cursor.line))
    }

    pub(crate) fn leave_sidebar_buffer(&mut self, entered: bool) {
        if !entered {
            return;
        }
        let return_to = self.sidebar.swap;
        self.restore_from_sidebar_buffer();
        if return_to.is_some_and(|id| self.session.active_id() != id) {
            // The key opened another buffer, so the editor takes focus.
            self.sidebar.synced_buffer = Some(self.session.active_id());
            self.sidebar.focused = false;
        }
        self.sidebar.keep_cursor_visible = true;
        self.request_redraw();
    }

    /// Returns from the tree's buffer to the editor's. `close` also hides the
    /// sidebar, as `:q` does; otherwise the editor just takes focus.
    pub(super) fn leave_sidebar_surface(&mut self, close: bool) -> bool {
        if !self.sidebar_buffer_is_active() {
            return false;
        }
        if close && self.sidebar_has_unsaved_changes() {
            self.set_status(format!(
                "sidebar has unsaved changes ({} applies them, {} undoes them)",
                status_key(":w"),
                status_key("u")
            ));
            return false;
        }
        self.restore_from_sidebar_buffer();
        if close {
            self.close_sidebar();
        } else {
            self.unfocus_sidebar();
        }
        true
    }

    fn restore_from_sidebar_buffer(&mut self) {
        let Some(return_to) = self.sidebar.swap else {
            return;
        };
        if self.sidebar_buffer_is_active() {
            self.reconcile_sidebar_after_key();
        }
        self.sidebar.swap = None;
        if self.sidebar.buffer_id == Some(self.session.active_id()) {
            let target = if self.session.buffer(return_to).is_some() {
                return_to
            } else {
                self.sidebar_fallback_buffer()
            };
            let _ = self.session.activate(target);
            self.ensure_buffer_analysis(target);
        }
    }

    fn sidebar_fallback_buffer(&mut self) -> BufferId {
        let file = self.session.buffer_ids().find(|id| {
            self.session
                .meta(*id)
                .is_some_and(|meta| meta.kind == BufferKind::File)
        });
        file.unwrap_or_else(|| {
            let id = self.session.open_unnamed_buffer();
            let _ = self.views.entry(id).or_default();
            id
        })
    }

    fn sidebar_undo_position(&self, id: BufferId) -> (usize, usize) {
        self.views.get(&id).map_or((0, 0), |view| {
            (
                view.undo_history.current(),
                view.undo_history.tree_entries().len(),
            )
        })
    }

    /// Runs after each key in the tree, with its buffer still active: keeps the
    /// expanded set in step with undo, and the buffer's modified flag in step
    /// with whether anything would change on disk.
    fn reconcile_sidebar_after_key(&mut self) {
        let Some(id) = self.sidebar.buffer_id else {
            return;
        };
        let after = self.sidebar_undo_position(id);
        let structural = std::mem::take(&mut self.sidebar.structural_edit);
        if let Some(lines_before) = self.sidebar.lines_before.take() {
            let edited = self
                .sidebar
                .undo_before
                .is_some_and(|before| after.1 == before.1 + 1);
            let change = (edited && !structural)
                .then(|| self.make_sidebar_edit_whole(id, &lines_before))
                .flatten();
            self.follow_sidebar_copies(&lines_before, change.as_ref());
            if let Some(edit::Change::Pasted { start, end, .. }) = change {
                self.note_sidebar_copies(start, end);
            }
            self.note_sidebar_yank(&lines_before);
        }
        if let Some(before) = self.sidebar.undo_before.take()
            && after.0 != before.0
            && after.1 == before.1
        {
            // Undo and redo bring directory contents back or take them away.
            let text = self.session.active_buffer().to_string();
            let shape = parse_shape(&text, &self.sidebar.root);
            self.sidebar.expanded = shape
                .iter()
                .filter(|line| line.is_dir && line.has_children)
                .map(|line| line.path.clone())
                .filter(|path| self.sidebar.listings.contains_key(path))
                .collect();
            self.sidebar.bump();
        }
        if self.sidebar_has_unsaved_changes() {
            let _ = self.session.recompute_active_dirty();
        } else {
            self.session.mark_active_clean();
        }
    }

    /// A key that deleted, pasted, or moved whole lines: a directory's line
    /// takes its contents along, and the lines are reindented to where they
    /// landed. The fix joins the key's own undo step, and a put leaves the
    /// cursor on the first entry it put.
    fn make_sidebar_edit_whole(
        &mut self,
        id: BufferId,
        before: &edit::Before,
    ) -> Option<edit::Change> {
        if before.inserting || self.mode == EditorMode::Insert {
            return None;
        }
        let current = self.session.active_buffer().clone();
        let after: Vec<String> = current
            .to_string()
            .split('\n')
            .map(str::to_string)
            .collect();
        let fixed = edit::fix_lines(before, &after, self.sidebar_visual_lines())?;
        if let edit::Change::Deleted { start, end } = fixed.change {
            // The register holds what was cut, so a put brings the contents too.
            let cut = before.lines.len().saturating_sub(after.len());
            let register = |lines: &[String]| format!("{}\n", lines.join("\n"));
            if self.private_register_kind == super::RegisterKind::Line
                && self.private_register == register(&before.lines[start..start + cut])
            {
                self.private_register = register(&before.lines[start..end]);
            }
        }
        let fixed_buffer = TextBuffer::from_text(&fixed.lines.join("\n"));
        let line_start = |line: usize| {
            let line = line.min(fixed.lines.len().saturating_sub(1));
            Pos::new(line, edit::indent(&fixed.lines[line]))
        };
        let view = self.views.entry(id).or_default();
        let cursor = match fixed.change {
            edit::Change::Deleted { start, .. } => line_start(start),
            edit::Change::Pasted { start, .. } => line_start(start),
            edit::Change::Indented { .. } => view.cursor.cursor,
            edit::Change::Moved { shift, .. } => {
                let shifted = |old_line: usize, pos: Pos| {
                    let line = fixed.change.moved_line(old_line).unwrap_or(pos.line);
                    let column = pos.col.saturating_add_signed(shift);
                    Pos::new(line, column)
                };
                if let (Some((anchor_line, cursor_line)), Some(anchor)) =
                    (before.visual, view.visual_anchor)
                {
                    view.visual_anchor = Some(shifted(anchor_line, anchor));
                    shifted(cursor_line, view.cursor.cursor)
                } else {
                    view.cursor.cursor
                }
            }
        };
        let cursor = fixed_buffer.clamp_pos(cursor);
        view.cursor.cursor = cursor;
        let _ = view
            .undo_history
            .amend_current(&current, &fixed_buffer, cursor);
        view.invalidate_render_caches();
        *self.session.active_buffer_mut() = fixed_buffer;
        self.invalidate_active_render_caches();
        self.sidebar.keep_cursor_visible = true;
        Some(fixed.change)
    }

    /// The existing entry each line of `lines` stands for, as planned now.
    fn sidebar_origins(&self, lines: &[String]) -> Vec<Option<PathBuf>> {
        let shape = parse_shape(&lines.join("\n"), &self.sidebar.root);
        plan::plan_tree(
            &shape,
            &Snapshot {
                root: &self.sidebar.root,
                listings: &self.sidebar.listings,
                expanded: &self.sidebar.expanded,
            },
        )
        .map_or_else(|_| vec![None; lines.len()], |plan| plan.origins)
    }

    /// After a key that yanked or cut whole lines of the tree, remembers
    /// which entries they stood for, so putting them copies those entries.
    fn note_sidebar_yank(&mut self, before: &edit::Before) {
        if self.private_register == self.sidebar.register_before {
            return;
        }
        self.sidebar.yanked = None;
        if self.private_register_kind != super::RegisterKind::Line {
            return;
        }
        let Some(text) = self.private_register.strip_suffix('\n') else {
            return;
        };
        let yanked: Vec<String> = text.split('\n').map(str::to_string).collect();
        let count = yanked.len();
        let matches = |start: usize| before.lines.get(start..start + count) == Some(&yanked[..]);
        let near = [
            Some(before.cursor_line),
            before.visual.map(|(a, c)| a.min(c)),
        ];
        let Some(start) = near
            .into_iter()
            .flatten()
            .find(|start| matches(*start))
            .or_else(|| (0..before.lines.len()).find(|start| matches(*start)))
        else {
            return;
        };
        // A yank leaves the text as it was; a cut was already made whole.
        let yank = self.session.active_buffer().to_string() == before.lines.join("\n");
        let end = if yank {
            // A yanked directory takes its listed contents, as a cut one does.
            edit::subtree_end(&before.lines, start, start + count)
        } else {
            start + count
        };
        if end > start + count {
            self.private_register = format!("{}\n", before.lines[start..end].join("\n"));
        }
        let mut origins = self.sidebar_origins(&before.lines);
        if yank {
            // Lines that are themselves unwritten copies stand for their source.
            for (from, line) in &self.sidebar.copies {
                if let Some(origin @ None) = origins.get_mut(*line) {
                    *origin = Some(from.clone());
                }
            }
        }
        self.sidebar.yanked = Some((self.private_register.clone(), origins[start..end].to_vec()));
    }

    /// Lines `start..end` of `lines` were put from the register: each one
    /// yanked from an existing entry becomes a copy of it.
    fn note_sidebar_copies(&mut self, start: usize, end: usize) {
        let Some((text, origins)) = &self.sidebar.yanked else {
            return;
        };
        if *text != self.private_register || origins.len() != end - start {
            return;
        }
        let copies: Vec<(PathBuf, usize)> = origins
            .iter()
            .zip(start..end)
            .filter_map(|(origin, line)| Some((origin.clone()?, line)))
            .collect();
        if !copies.is_empty() {
            self.sidebar.copies.extend(copies);
            self.sidebar.bump();
        }
    }

    /// Keeps each put copy on its line as lines around it come and go.
    fn follow_sidebar_copies(&mut self, before: &edit::Before, change: Option<&edit::Change>) {
        if self.sidebar.copies.is_empty() {
            return;
        }
        let text = self.session.active_buffer().to_string();
        let after: Vec<String> = text.split('\n').map(str::to_string).collect();
        if after == before.lines {
            return;
        }
        self.sidebar.copies.retain_mut(|(_, line)| {
            match edit::follow_line(&before.lines, &after, change, *line) {
                Some(moved) => {
                    *line = moved;
                    true
                }
                None => false,
            }
        });
        self.sidebar.bump();
    }

    fn ensure_sidebar_buffer(&mut self) -> BufferId {
        if let Some(id) = self.sidebar.buffer_id
            && self.session.buffer(id).is_some()
        {
            return id;
        }
        if self.sidebar.root.as_os_str().is_empty() {
            self.sidebar.root = self.session.launch_dir().to_path_buf();
        }
        let (text, _) = self.sidebar.build();
        // Kept out of the buffer list, so cycling and pickers never land on it.
        let id = self
            .session
            .open_detached_ui_buffer(SIDEBAR_BUFFER_NAME, &text);
        let view = self.views.entry(id).or_default();
        view.cursor.follow.top_margin_rows = 0;
        view.cursor.follow.bottom_margin_rows = 0;
        self.sidebar.buffer_id = Some(id);
        self.sidebar.analysis = None;
        self.sidebar.scroll = 0;
        id
    }

    fn discard_sidebar_buffer(&mut self) {
        if let Some(id) = self.sidebar.buffer_id.take()
            && self.session.active_id() != id
            && self.session.close_buffer(id)
        {
            self.views.remove(&id);
        }
        self.sidebar.analysis = None;
        self.sidebar.scroll = 0;
    }

    /// Replaces the tree with what is on disk and puts the cursor on `select`,
    /// or keeps it on the entry it was on. Clears the tree's undo history.
    fn rebuild_sidebar(&mut self, select: Option<&Path>) {
        let id = self.ensure_sidebar_buffer();
        let cursor = self.views.get(&id).map(|view| view.cursor.cursor);
        let keep = select.map(Path::to_path_buf).or_else(|| {
            let line = cursor?.line;
            let analysis = self.sidebar_analysis()?;
            analysis.shape.get(line).map(|line| line.path.clone())
        });
        let (text, paths) = self.sidebar.build();
        let line = keep
            .and_then(|keep| paths.iter().position(|path| *path == keep))
            .or(cursor.map(|cursor| cursor.line))
            .unwrap_or(0);
        let entered = self.enter_sidebar_buffer();
        *self.session.active_buffer_mut() = TextBuffer::from_text(&text);
        self.session.mark_active_clean();
        self.clear_buffer_undo_history(id);
        self.sidebar.undo_before = None;
        self.sidebar.lines_before = None;
        self.sidebar.copies.clear();
        self.leave_sidebar_buffer(entered);
        self.sidebar.analysis = None;
        self.set_sidebar_cursor(line);
    }

    /// Puts the tree's cursor at the start of `line`'s name.
    fn set_sidebar_cursor(&mut self, line: usize) {
        let Some(id) = self.sidebar.buffer_id else {
            return;
        };
        let Some(buffer) = self.session.buffer(id) else {
            return;
        };
        let line = line.min(buffer.len_lines().saturating_sub(1));
        let column = buffer
            .line_string(line)
            .chars()
            .take_while(|character| *character == ' ' || *character == '\t')
            .count();
        let view = self.views.entry(id).or_default();
        view.cursor.place_cursor(Pos::new(line, column));
        view.invalidate_render_caches();
        self.sidebar.keep_cursor_visible = true;
    }

    /// Expands every directory between the root and `path`, then puts the
    /// cursor on it, scrolling only while the tree has focus. Does nothing
    /// while the tree holds unsaved edits.
    fn reveal_in_sidebar(&mut self, path: &Path) {
        let Ok(relative) = path.strip_prefix(&self.sidebar.root) else {
            return;
        };
        if self.sidebar.buffer_id.is_none() || self.sidebar_has_unsaved_changes() {
            return;
        }
        let mut dir = self.sidebar.root.clone();
        let components: Vec<_> = relative.components().collect();
        for component in components.iter().take(components.len().saturating_sub(1)) {
            dir.push(component);
            self.sidebar.expanded.insert(dir.clone());
        }
        self.rebuild_sidebar(Some(path));
        // The tree marks the file without scrolling to it; focusing the
        // sidebar brings the cursor into view.
        self.sidebar.keep_cursor_visible = self.sidebar.focused;
    }

    /// Columns that hug the widest listed row: a leading space, guides, icon,
    /// name and `/`, then the edge and the gap beside it. The edge glyph
    /// already sits apart from the text, so no space precedes it.
    fn sidebar_fit_width(&mut self) -> Option<u16> {
        let title = self
            .sidebar
            .root
            .file_name()
            .map_or(0, |name| text_width(&name.to_string_lossy()));
        let icons = self.icons_enabled;
        let widest = self
            .sidebar_analysis()?
            .shape
            .iter()
            .filter(|line| !line.blank)
            .map(|line| {
                line.indent
                    + line.glyph_cells(icons)
                    + text_width(&line.name)
                    + usize::from(line.is_dir)
            })
            .max()
            .unwrap_or(0);
        u16::try_from(1 + widest.max(title) + 2).ok()
    }

    fn sidebar_analysis(&mut self) -> Option<&SidebarAnalysis> {
        let id = self.sidebar.buffer_id?;
        let text = self.session.buffer(id)?.to_string();
        let current = self.sidebar.analysis.as_ref().is_some_and(|analysis| {
            analysis.text == text && analysis.revision == self.sidebar.revision
        });
        if !current {
            let shape = parse_shape(&text, &self.sidebar.root);
            let plan = plan::plan_tree(
                &shape,
                &Snapshot {
                    root: &self.sidebar.root,
                    listings: &self.sidebar.listings,
                    expanded: &self.sidebar.expanded,
                },
            )
            .map(|mut plan| {
                let copies: Vec<(PathBuf, PathBuf)> = self
                    .sidebar
                    .copies
                    .iter()
                    .filter_map(|(from, line)| {
                        let line = shape.get(*line).filter(|line| !line.blank)?;
                        Some((from.clone(), line.path.clone()))
                    })
                    .collect();
                plan::apply_copies(&mut plan, &copies);
                plan
            })
            .map_err(|error| format!("{error:#}"));
            self.sidebar.analysis = Some(SidebarAnalysis {
                text,
                revision: self.sidebar.revision,
                shape,
                plan,
            });
        }
        self.sidebar.analysis.as_ref()
    }

    fn sidebar_cursor_line(&self) -> usize {
        self.sidebar
            .buffer_id
            .and_then(|id| self.views.get(&id))
            .map_or(0, |view| view.cursor.cursor.line)
    }

    /// The line at `index` and the existing entry it stands for.
    fn sidebar_line(&mut self, index: usize) -> Option<(ShapeLine, Option<PathBuf>)> {
        let analysis = self.sidebar_analysis()?;
        let line = analysis.shape.get(index)?.clone();
        let origin = match &analysis.plan {
            Ok(plan) => plan.origins.get(index).cloned().flatten(),
            // Edits elsewhere cannot be written yet: go by what the text names.
            Err(_) => fs::symlink_metadata(&line.path)
                .is_ok()
                .then(|| line.path.clone()),
        };
        Some((line, origin))
    }

    /// `Enter` in the tree: opens a file, or expands or collapses a directory.
    pub(super) fn sidebar_activate_line(&mut self) {
        let index = self.sidebar_cursor_line();
        let Some((line, origin)) = self.sidebar_line(index) else {
            return;
        };
        if line.blank {
            return;
        }
        if !line.is_dir {
            match origin {
                Some(path) if path.is_file() => self.sidebar_open_file(&path),
                _ => self.set_status(format!(
                    "{} does not exist yet; {} creates it",
                    line.name,
                    status_key(":w")
                )),
            }
            return;
        }
        if line.has_children {
            self.collapse_sidebar_line(index);
            return;
        }
        let Some(origin) = origin.filter(|path| path.is_dir()) else {
            self.set_status(format!(
                "{}/ does not exist yet; {} creates it",
                line.name,
                status_key(":w")
            ));
            return;
        };
        self.sidebar.expanded.insert(origin.clone());
        let mut lines = Vec::new();
        let mut paths = Vec::new();
        self.sidebar
            .push_listing(&origin, line.depth + 1, &mut lines, &mut paths);
        if lines.is_empty() {
            self.set_status(format!("{}/ is empty", line.name));
            return;
        }
        // Children sit one level inside the directory, whatever its indentation.
        let shift = line.indent.saturating_sub(line.depth * INDENT.len());
        let lines: Vec<String> = lines
            .into_iter()
            .map(|text| format!("{}{text}", " ".repeat(shift)))
            .collect();
        self.edit_sidebar_lines(index + 1, 0, &lines);
        self.set_sidebar_cursor(index);
    }

    /// `-` in the tree: moves to the containing directory and collapses it.
    pub(super) fn sidebar_go_parent(&mut self) {
        let index = self.sidebar_cursor_line();
        let Some((line, _)) = self.sidebar_line(index) else {
            return;
        };
        let Some(parent) = line.parent else {
            return;
        };
        self.set_sidebar_cursor(parent);
        self.collapse_sidebar_line(parent);
    }

    fn collapse_sidebar_line(&mut self, index: usize) {
        let Some((line, origin)) = self.sidebar_line(index) else {
            return;
        };
        let Some(analysis) = self.sidebar_analysis() else {
            return;
        };
        let shape = &analysis.shape;
        let subtree_end = shape[index + 1..]
            .iter()
            .position(|later| !later.blank && later.indent <= line.indent)
            .map_or(shape.len(), |offset| index + 1 + offset);
        // Blank lines just before the next entry belong to it, not this subtree.
        let end = (index + 1..subtree_end)
            .rev()
            .find(|row| !shape[*row].blank)
            .map_or(index + 1, |row| row + 1);
        let inside = |path: &Path| {
            path != line.path
                && (path.starts_with(&line.path)
                    || origin
                        .as_deref()
                        .is_some_and(|origin| path != origin && path.starts_with(origin)))
        };
        let pending = match &analysis.plan {
            Ok(plan) => plan.ops.iter().any(|op| match op {
                TreeOp::Move { from, to, .. } => inside(from) || inside(to),
                TreeOp::Copy { to, .. } => inside(to),
                TreeOp::Delete { path, .. } | TreeOp::Create { path, .. } => inside(path),
            }),
            Err(_) => true,
        };
        if pending {
            self.set_status(format!(
                "{}/ has unsaved changes; {} or {} before collapsing it",
                line.name,
                status_key(":w"),
                status_key("u")
            ));
            return;
        }
        if let Some(origin) = origin {
            self.sidebar
                .expanded
                .retain(|path| !path.starts_with(&origin));
            self.sidebar.bump();
        }
        self.edit_sidebar_lines(index + 1, end - index - 1, &[]);
        self.set_sidebar_cursor(index);
    }

    /// Replaces `remove` lines from `start` with `insert`, as one undo step.
    fn edit_sidebar_lines(&mut self, start: usize, remove: usize, insert: &[String]) {
        let entered = self.enter_sidebar_buffer();
        self.sidebar.structural_edit = true;
        let before = self.capture_active_undo_checkpoint();
        let text = self.session.active_buffer().to_string();
        let mut lines: Vec<&str> = text.split('\n').collect();
        let start = start.min(lines.len());
        let end = (start + remove).min(lines.len());
        lines.splice(start..end, insert.iter().map(String::as_str));
        *self.session.active_buffer_mut() = TextBuffer::from_text(&lines.join("\n"));
        self.invalidate_active_render_caches();
        let _ = self.record_active_undo_if_changed(before);
        let _ = self.session.recompute_active_dirty();
        self.leave_sidebar_buffer(entered);
    }

    /// `o` and `O` in the tree: a new line at the depth the new entry belongs.
    /// Below an expanded directory, that is inside it.
    fn sidebar_open_line(&mut self, above: bool) {
        let index = self.sidebar_cursor_line();
        let indent = match self.sidebar_line(index) {
            Some((line, _)) if !above && line.is_dir && line.has_children => {
                line.indent + INDENT.len()
            }
            Some((line, _)) => line.indent,
            None => 0,
        };
        let before = self.capture_active_undo_checkpoint();
        self.mode = EditorMode::Insert;
        self.clear_status();
        self.input.reset_prefixes();
        let padding = " ".repeat(indent);
        let buffer = self.session.active_buffer_mut();
        let line = buffer.clamp_line(index);
        let cursor = if above {
            let _ = buffer.insert(Pos::new(line, 0), &format!("{padding}\n"));
            Pos::new(line, indent)
        } else {
            let end = buffer.line_len_chars(line);
            let _ = buffer.insert(Pos::new(line, end), &format!("\n{padding}"));
            Pos::new(line + 1, indent)
        };
        let id = self.session.active_id();
        self.views
            .entry(id)
            .or_default()
            .cursor
            .place_cursor(cursor);
        self.invalidate_active_render_caches();
        let _ = self.record_active_undo_if_changed(before);
        let _ = self.session.recompute_active_dirty();
    }

    pub(crate) fn sidebar_open_file(&mut self, path: &Path) {
        if self.sidebar_buffer_is_active() {
            self.restore_from_sidebar_buffer();
        }
        if self.active_buffer_is_surface() && !self.close_active_surfaces_for_command() {
            self.set_status_error("cannot return to an editor buffer");
            return;
        }
        self.sync_active_pane_view();
        self.transient_origin_buffer_id = None;
        self.transient_origin_dir = None;
        let previous_id = self.session.active_id();
        let close_placeholder = self.is_empty_unnamed_startup_buffer(previous_id);
        match self.session.open_file(path) {
            Ok(id) => {
                let _ = self.views.entry(id).or_default();
                if close_placeholder && previous_id != id {
                    let _ = self.close_inactive_empty_unnamed_startup_buffer(previous_id);
                }
                self.mode = EditorMode::Normal;
                self.finish_buffer_switch(id);
                self.sidebar.synced_buffer = Some(id);
                self.sidebar.focused = false;
                self.input.reset_prefixes();
            }
            Err(error) => self.set_status_error(format!("open failed: {error}")),
        }
    }

    /// Keys with a meaning of their own in the tree, ahead of the usual
    /// mappings. Runs with the tree's buffer active.
    pub(crate) fn handle_sidebar_key(&mut self, event: &Event) -> bool {
        let label = macro_key_label(event);
        let normal = self.mode == EditorMode::Normal;
        if normal && self.sidebar.pending_g && label == "." {
            self.sidebar.pending_g = false;
            self.input.reset_prefixes();
            self.toggle_sidebar_hidden();
            return true;
        }
        if normal && self.sidebar.pending_z && matches!(label.as_str(), "z" | "t" | "b") {
            self.sidebar.pending_z = false;
            self.input.reset_prefixes();
            self.scroll_sidebar_to_cursor(&label);
            return true;
        }
        let idle = normal && !self.input.has_pending_input();
        self.sidebar.pending_g = idle && label == "g";
        self.sidebar.pending_z = idle && label == "z";
        if idle && (label == "o" || label == "O") {
            self.sidebar_open_line(label == "O");
            return true;
        }
        false
    }

    /// `zz`, `zt`, and `zb`: puts the cursor line in the middle, at the top,
    /// or at the bottom of the tree, as far as the tree's length allows.
    fn scroll_sidebar_to_cursor(&mut self, place: &str) {
        let line = self.sidebar_cursor_line();
        let rows = self.sidebar.viewport_rows.max(1);
        self.sidebar.scroll = match place {
            "t" => line,
            "b" => (line + 1).saturating_sub(rows),
            _ => line.saturating_sub(rows / 2),
        };
        self.sidebar.keep_cursor_visible = false;
        self.request_redraw();
    }

    fn toggle_sidebar_hidden(&mut self) {
        if self.sidebar_has_unsaved_changes() {
            self.set_status(format!(
                "sidebar has unsaved changes; {} or {} before toggling hidden files",
                status_key(":w"),
                status_key("u")
            ));
            return;
        }
        let show = !self.sidebar.show_hidden();
        self.sidebar.show_hidden = Some(show);
        self.rebuild_sidebar(None);
        self.set_status(if show {
            "showing hidden files"
        } else {
            "hiding hidden files"
        });
    }

    /// `:w` in the tree. Deletions wait for `y`, as in the explorer popup.
    pub(super) fn write_sidebar_tree(&mut self, confirm_delete: bool) -> bool {
        let Some(analysis) = self.sidebar_analysis() else {
            return false;
        };
        let token = analysis.text.clone();
        let shape = analysis.shape.clone();
        let plan = match analysis.plan.clone() {
            Ok(plan) => plan,
            Err(error) => {
                self.sidebar.confirming_delete = false;
                self.explorer_delete_confirmation_token = None;
                self.set_status_error(format!("sidebar: {error}"));
                return false;
            }
        };
        let root = self.sidebar.root.clone();
        if plan.deletions().next().is_some() {
            if !confirm_delete {
                self.sidebar.confirming_delete = true;
                self.explorer_delete_confirmation_token = Some(token);
                self.set_status_sticky_lines(delete_confirmation_lines(&plan, &root));
                return false;
            }
            if self.explorer_delete_confirmation_token.as_deref() != Some(token.as_str()) {
                self.set_status(format!(
                    "delete target changed; run {} again",
                    status_key(":w")
                ));
                return false;
            }
        } else if confirm_delete {
            return false;
        }
        self.sidebar.confirming_delete = false;
        self.explorer_delete_confirmation_token = None;
        if plan.ops.is_empty() {
            self.session.mark_active_clean();
            self.set_status("no sidebar changes");
            return true;
        }

        let unfinished = match execute_plan(&plan, &root) {
            Ok(unfinished) => unfinished,
            Err(error) => {
                self.set_status_error(format!("sidebar write failed: {error}"));
                return false;
            }
        };
        let changes = applied_changes(&plan, &root, &unfinished);
        let result = self
            .session
            .sync_file_buffers_with_paths(&changes.renamed_paths(), &changes.deleted_paths());
        for id in result.closed_ids {
            self.views.remove(&id);
        }
        let pin_error = self.sync_pinned_files_after_explorer_write(&changes);
        self.mark_git_repo_statuses_stale();

        // The text's paths are real now, so its open directories stay open.
        let cursor = shape
            .get(self.sidebar_cursor_line())
            .map(|line| line.path.clone());
        self.sidebar.expanded = shape
            .iter()
            .filter(|line| line.is_dir && line.has_children)
            .map(|line| line.path.clone())
            .collect();
        self.rebuild_sidebar(cursor.as_deref());
        let mut status = super::explorer::format_explorer_write_summary(&changes);
        for unfinished in &unfinished {
            status.push_str("; ");
            status.push_str(&unfinished.message);
        }
        if let Some(error) = pin_error {
            status.push_str(&format!("; pin save failed: {error}"));
        }
        self.set_status(status);
        true
    }

    /// Scrolls the tree under the mouse wheel without moving the cursor.
    pub(crate) fn scroll_sidebar(&mut self, rows: isize) {
        let len = self
            .sidebar_analysis()
            .map_or(0, |analysis| analysis.shape.len());
        let max_scroll = len.saturating_sub(self.sidebar.viewport_rows.max(1));
        self.sidebar.scroll = self
            .sidebar
            .scroll
            .saturating_add_signed(rows)
            .min(max_scroll);
        self.sidebar.keep_cursor_visible = false;
        self.request_redraw();
    }

    pub(crate) fn sidebar_scroll_offset(&self) -> usize {
        self.sidebar.scroll
    }

    /// Moves the cursor to tree line `index` from a click; files open and
    /// directories toggle.
    pub(crate) fn click_sidebar_row(&mut self, index: usize) {
        self.focus_sidebar();
        let len = self
            .sidebar_analysis()
            .map_or(0, |analysis| analysis.shape.len());
        if index >= len {
            return;
        }
        let entered = self.enter_sidebar_buffer();
        if self.mode != EditorMode::Normal {
            let (width, height) = self.viewport_size();
            self.apply_input(InputAction::SetMode(EditorMode::Normal), width, height);
        }
        self.set_sidebar_cursor(index);
        self.sidebar_activate_line();
        self.leave_sidebar_buffer(entered);
        self.sidebar.keep_cursor_visible = false;
    }

    #[cfg(test)]
    pub(crate) fn sidebar_rows_for_test(&mut self) -> Vec<(usize, String, bool)> {
        self.sidebar_analysis().map_or_else(Vec::new, |analysis| {
            analysis
                .shape
                .iter()
                .map(|line| (line.depth, line.name.clone(), line.has_children))
                .collect()
        })
    }

    #[cfg(test)]
    pub(crate) fn sidebar_selected_name_for_test(&mut self) -> Option<String> {
        let line = self.sidebar_cursor_line();
        self.sidebar_analysis()?
            .shape
            .get(line)
            .map(|line| line.name.clone())
    }

    #[cfg(test)]
    pub(crate) fn sidebar_text_for_test(&self) -> String {
        self.sidebar
            .buffer_id
            .and_then(|id| self.session.buffer(id))
            .map(|buffer| buffer.to_string())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn set_sidebar_root_for_test(&mut self, root: PathBuf) {
        self.set_sidebar_root(root);
    }
}
