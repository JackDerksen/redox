//! The undo tree: a docked panel showing the active editor buffer's history.
//!
//! The panel follows the editor: switching tabs, opening a file from the
//! sidebar, or moving to another split shows that buffer's history, and the
//! panel stays open until it is toggled off. While the panel has focus, its
//! tree buffer becomes the active buffer for the length of each key, so the
//! usual motions and counts move the selection; then the editor's buffer is
//! restored, so panes, tabs, and the status bar keep showing it.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use minui::Event;
use redox_core::{
    BufferId, BufferKind, Pos, TextBuffer, TextDiff, UndoHistory, UndoNodeId, UndoRecord,
    UndoTreeEntry, motion::Motion,
};

use super::{EditorMode, EditorState};
use crate::config::MIN_SIDEBAR_WIDTH;
use crate::input::InputAction;
use crate::ui::style::UndoTreeStyle;
use crate::ui::widgets::panel::{PANEL_FRAME_COLUMNS, PanelSide};
use crate::ui::widgets::undo_tree::{UndoTreePanelLayout, undo_tree_preview_content_width};
use crate::view::buffer::visible_buffer_lines;

/// Columns left for the editor beside the panel.
const MIN_EDITOR_COLUMNS: u16 = 20;
const UNDO_TREE_BUFFER_NAME: &str = "[undo-tree]";
const UNDO_TREE_DIFF_BUFFER_NAME: &str = "[undo-tree-diff]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoTreeLineRole {
    Edge,
    Node,
    NodeLabel,
    RedoMarker,
    SelectedIndicator,
    Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoTreeLineSpan {
    pub range: Range<usize>,
    pub role: UndoTreeLineRole,
}

/// The part of the panel under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UndoTreeSection {
    Header,
    Tree,
    Preview,
}

#[derive(Debug, Clone)]
pub(super) struct UndoTreeState {
    /// The rendered tree, one line per row.
    pub(super) buffer_id: BufferId,
    /// The selected change's before and after text.
    pub(super) diff_buffer_id: BufferId,
    /// The editor buffer whose history is shown.
    pub(super) source_buffer_id: BufferId,
    focused: bool,
    /// The editor buffer to restore while the tree's buffer is active for a key.
    swap: Option<BufferId>,
    pub(super) selected_node: UndoNodeId,
    pub(super) display_rows: Vec<Option<UndoNodeId>>,
    diff_separator_row: Option<usize>,
    line_spans: Arc<[Vec<UndoTreeLineSpan>]>,
    rendered_at_ms: u128,
    /// The panel's sections as drawn last frame.
    layout: Option<UndoTreePanelLayout>,
}

/// What the undo tree widget needs for one frame.
pub(crate) struct UndoTreeFrame {
    /// The file whose history is shown.
    pub(crate) title: String,
    pub(crate) focused: bool,
    pub(crate) tree_lines: Vec<String>,
    pub(crate) tree_first_line: usize,
    pub(crate) selected_line: usize,
    pub(crate) line_spans: Arc<[Vec<UndoTreeLineSpan>]>,
    pub(crate) preview_lines: Vec<String>,
    pub(crate) preview_first_line: usize,
    pub(crate) preview_scroll_x: usize,
    pub(crate) preview_separator_row: Option<usize>,
}

impl EditorState {
    pub(crate) fn undo_tree_is_visible(&self) -> bool {
        self.undo_tree.is_some()
    }

    pub(crate) fn undo_tree_is_focused(&self) -> bool {
        self.undo_tree.as_ref().is_some_and(|tree| tree.focused)
    }

    /// The tree's buffer is active for the key being handled.
    pub(super) fn undo_tree_is_active(&self) -> bool {
        self.undo_tree
            .as_ref()
            .is_some_and(|tree| tree.buffer_id == self.session.active_id())
    }

    /// The undo tree docks opposite the sidebar, so both can stay open.
    pub(crate) fn undo_tree_side(&self) -> PanelSide {
        PanelSide::from(self.sidebar_position()).opposite()
    }

    /// How many changes the tree lists, the original included.
    #[cfg(test)]
    pub(crate) fn undo_tree_frame_rows_for_test(&self) -> usize {
        self.undo_tree.as_ref().map_or(0, |tree| {
            tree.display_rows.iter().filter(|row| row.is_some()).count()
        })
    }

    /// The editor buffer whose history the panel shows.
    #[cfg(test)]
    pub(crate) fn undo_tree_source(&self) -> Option<BufferId> {
        self.undo_tree.as_ref().map(|tree| tree.source_buffer_id)
    }

    /// Columns the panel occupies, frame included, in a `total`-wide area
    /// that other panels have already taken their share of. Zen shows it only
    /// while it has focus.
    pub(crate) fn undo_tree_width(&self, total: u16) -> u16 {
        if self.undo_tree.is_none() || (self.zen.enabled && !self.undo_tree_is_focused()) {
            return 0;
        }
        let available = total.saturating_sub(MIN_EDITOR_COLUMNS);
        if available < MIN_SIDEBAR_WIDTH {
            return 0;
        }
        let style = UndoTreeStyle::default();
        let preferred = self.undo_tree_width.unwrap_or_else(|| {
            let share = (u32::from(total) * u32::from(style.width_percent) / 100) as u16;
            share.clamp(style.min_width, style.max_width.max(style.min_width))
        });
        preferred.clamp(MIN_SIDEBAR_WIDTH, available)
    }

    /// Dragging the edge: narrower than the minimum closes the panel and
    /// forgets the width; dragging back out in the same drag reopens it.
    pub(crate) fn drag_undo_tree_width(&mut self, width: u16) {
        if width < MIN_SIDEBAR_WIDTH {
            if self.undo_tree.is_some() {
                self.close_undo_tree();
                self.undo_tree_width = None;
            }
            return;
        }
        if self.undo_tree.is_none() {
            self.open_undo_tree(false);
            if self.undo_tree.is_none() {
                return;
            }
        }
        self.undo_tree_width = Some(width);
        self.request_redraw();
    }

    /// `<leader>u` and `:undo-tree`: open and focus, focus, or close.
    pub(super) fn command_toggle_undo_tree(&mut self) {
        if self.undo_tree.is_none() {
            self.open_undo_tree(true);
        } else if self.undo_tree_is_focused() {
            self.close_undo_tree();
        } else {
            self.focus_undo_tree();
        }
    }

    fn open_undo_tree(&mut self, focus: bool) {
        if self.undo_tree.is_some() {
            if focus {
                self.focus_undo_tree();
            }
            return;
        }
        let Some(source_buffer_id) = self.undo_tree_editor_buffer() else {
            self.set_status("undo tree opens from an editor buffer");
            return;
        };
        let buffer_id = self
            .session
            .open_detached_ui_buffer(UNDO_TREE_BUFFER_NAME, "");
        let diff_buffer_id = self
            .session
            .open_detached_ui_buffer(UNDO_TREE_DIFF_BUFFER_NAME, "");
        for id in [buffer_id, diff_buffer_id] {
            let view = self.views.entry(id).or_default();
            view.cursor.follow.top_margin_rows = 0;
            view.cursor.follow.bottom_margin_rows = 0;
        }
        self.undo_tree = Some(UndoTreeState {
            buffer_id,
            diff_buffer_id,
            source_buffer_id,
            focused: false,
            swap: None,
            selected_node: self.undo_history_current(source_buffer_id),
            display_rows: Vec::new(),
            diff_separator_row: None,
            line_spans: Arc::new([]),
            rendered_at_ms: current_time_ms(),
            layout: None,
        });
        self.refresh_undo_tree_surface(true);
        if focus {
            self.focus_undo_tree();
        }
        self.clear_status();
        self.request_redraw();
    }

    pub(crate) fn close_undo_tree(&mut self) {
        let Some(tree) = self.undo_tree.as_ref() else {
            return;
        };
        if tree.swap.is_some() {
            self.restore_from_undo_tree_buffer();
        }
        if self.undo_tree_is_focused() {
            self.unfocus_undo_tree();
        }
        let Some(tree) = self.undo_tree.take() else {
            return;
        };
        for id in [tree.buffer_id, tree.diff_buffer_id] {
            if self.session.active_id() != id && self.session.close_buffer(id) {
                self.views.remove(&id);
            }
        }
        self.input.reset_prefixes();
        self.clear_status();
        self.request_redraw();
    }

    pub(crate) fn focus_undo_tree(&mut self) {
        if self.undo_tree.is_none() {
            return;
        }
        self.unfocus_sidebar();
        self.close_completion();
        self.terminal.set_focused(false);
        if self.mode != EditorMode::Normal {
            let (width, height) = self.viewport_size();
            self.apply_input(InputAction::SetMode(EditorMode::Normal), width, height);
        }
        self.sync_undo_tree();
        if let Some(tree) = self.undo_tree.as_mut() {
            tree.focused = true;
        }
        self.input.reset_prefixes();
        self.request_redraw();
    }

    pub(crate) fn unfocus_undo_tree(&mut self) {
        let Some(tree) = self.undo_tree.as_mut() else {
            return;
        };
        if !tree.focused {
            return;
        }
        tree.focused = false;
        self.input.reset_prefixes();
        self.request_redraw();
    }

    /// Whether the next event belongs to the tree.
    pub(crate) fn undo_tree_takes_event(&self, event: &Event) -> bool {
        self.undo_tree_is_focused()
            && !crate::input::is_mouse_event(event)
            && !matches!(event, Event::Resize { .. })
    }

    /// Makes the tree's buffer active for one key. Returns whether it was
    /// switched, so [`Self::leave_undo_tree_buffer`] knows to switch back.
    pub(crate) fn enter_undo_tree_buffer(&mut self) -> bool {
        self.sync_undo_tree();
        let Some(tree) = self.undo_tree.as_ref() else {
            return false;
        };
        let id = tree.buffer_id;
        let current = self.session.active_id();
        if tree.swap.is_some() || current == id {
            return false;
        }
        self.sync_active_pane_view();
        if let Some(tree) = self.undo_tree.as_mut() {
            tree.swap = Some(current);
        }
        let _ = self.session.activate(id);
        true
    }

    pub(crate) fn leave_undo_tree_buffer(&mut self, entered: bool) {
        if !entered {
            return;
        }
        let return_to = self.undo_tree.as_ref().and_then(|tree| tree.swap);
        self.restore_from_undo_tree_buffer();
        if return_to.is_some_and(|id| self.session.active_id() != id) {
            // The key opened another buffer, so the editor takes focus.
            self.unfocus_undo_tree();
        }
        self.sync_undo_tree();
        self.request_redraw();
    }

    /// Returns from the tree's buffer to the editor's. `close` also hides the
    /// panel, as `:q` does; otherwise the editor just takes focus.
    pub(super) fn leave_undo_tree_surface(&mut self, close: bool) -> bool {
        if !self.undo_tree_is_active() {
            return false;
        }
        self.restore_from_undo_tree_buffer();
        if close {
            self.close_undo_tree();
        } else {
            self.unfocus_undo_tree();
        }
        self.mode = EditorMode::Normal;
        true
    }

    fn restore_from_undo_tree_buffer(&mut self) {
        let Some(tree) = self.undo_tree.as_mut() else {
            return;
        };
        let Some(return_to) = tree.swap.take() else {
            return;
        };
        if tree.buffer_id == self.session.active_id() {
            let target = if self.session.buffer(return_to).is_some() {
                return_to
            } else {
                self.undo_tree_fallback_buffer()
            };
            let _ = self.session.activate(target);
            self.ensure_buffer_analysis(target);
        }
    }

    fn undo_tree_fallback_buffer(&self) -> BufferId {
        let tree = self.undo_tree.as_ref();
        self.session
            .buffer_ids()
            .find(|id| {
                tree.is_none_or(|tree| *id != tree.buffer_id && *id != tree.diff_buffer_id)
                    && self
                        .session
                        .meta(*id)
                        .is_some_and(|meta| meta.kind == BufferKind::File)
            })
            .unwrap_or_else(|| self.session.active_id())
    }

    /// The editor buffer the panel should show: the active buffer, when it
    /// is one you edit rather than a surface.
    fn undo_tree_editor_buffer(&self) -> Option<BufferId> {
        let id = self.session.active_id();
        (self.session.active_meta().kind == BufferKind::File
            && self.dashboard_selection().is_none())
        .then_some(id)
    }

    fn undo_history_current(&self, buffer_id: BufferId) -> UndoNodeId {
        self.views
            .get(&buffer_id)
            .map(|view| view.undo_history.current())
            .unwrap_or(0)
    }

    /// Follows the active editor buffer: a tab switch, a file opened from the
    /// sidebar, or a move to another split shows that buffer's history.
    pub(crate) fn sync_undo_tree(&mut self) {
        let Some(tree) = self.undo_tree.as_ref() else {
            return;
        };
        if tree.swap.is_some() || self.sidebar_buffer_is_active() {
            return;
        }
        if self.session.active_id() == tree.buffer_id {
            // The tree's buffer is only ever active for one key at a time.
            let fallback = self.undo_tree_fallback_buffer();
            let _ = self.session.activate(fallback);
        }
        let Some(tree) = self.undo_tree.as_ref() else {
            return;
        };
        let source = tree.source_buffer_id;
        match self.undo_tree_editor_buffer() {
            Some(active) if active != source => self.retarget_undo_tree(active),
            _ if self.session.buffer(source).is_none() => {
                // The shown buffer closed and no editor buffer replaced it.
                self.refresh_undo_tree_surface(true);
            }
            _ => {}
        }
    }

    fn retarget_undo_tree(&mut self, source_buffer_id: BufferId) {
        let current = self.undo_history_current(source_buffer_id);
        let Some(tree) = self.undo_tree.as_mut() else {
            return;
        };
        tree.source_buffer_id = source_buffer_id;
        tree.selected_node = current;
        let (buffer_id, diff_buffer_id) = (tree.buffer_id, tree.diff_buffer_id);
        for id in [buffer_id, diff_buffer_id] {
            let cursor = &mut self.views.entry(id).or_default().cursor;
            cursor.scroll_x_cells = 0;
            cursor.scroll_y_lines = 0;
        }
        self.refresh_undo_tree_surface(true);
        self.request_redraw();
    }

    pub(super) fn refresh_undo_tree_for_buffer(&mut self, source_buffer_id: BufferId) {
        let Some(tree) = self.undo_tree.as_ref() else {
            return;
        };
        if tree.source_buffer_id != source_buffer_id {
            return;
        }
        self.refresh_undo_tree_surface(true);
    }

    pub(super) fn undo_tree_open_selected(&mut self, viewport_width_cells: usize, text_vh: usize) {
        let Some(tree) = self.undo_tree.clone() else {
            return;
        };
        let target = tree.selected_node;
        let source_buffer_id = tree.source_buffer_id;
        let cursor = {
            let Some(buffer) = self.session.buffer_mut(source_buffer_id) else {
                self.set_status("undo tree source is not available");
                return;
            };
            let view = self.views.entry(source_buffer_id).or_default();
            view.undo_history.restore(buffer, target)
        };
        let Some(cursor) = cursor else {
            self.set_status_error("undo tree node unavailable");
            return;
        };

        {
            let view = self.views.entry(source_buffer_id).or_default();
            let Some(buffer) = self.session.buffer(source_buffer_id) else {
                self.set_status("undo tree source is not available");
                return;
            };
            view.cursor.cursor = buffer.clamp_pos(cursor);
            view.cursor
                .reconcile_after_edit(buffer, viewport_width_cells, text_vh);
            view.visual_anchor = None;
            view.indent_width = None;
        }
        // The split showing the buffer picks up its restored cursor.
        let active_pane = self.active_pane;
        if let Some(view) = self.views.get(&source_buffer_id)
            && let Some(pane) = self
                .panes
                .iter_mut()
                .find(|pane| pane.id == active_pane && pane.buffer_id == source_buffer_id)
        {
            pane.view.copy_from(view);
        }
        self.mode = EditorMode::Normal;
        let _ = self.session.recompute_buffer_dirty(source_buffer_id);
        self.invalidate_buffer_render_caches(source_buffer_id);
        self.refresh_undo_tree_surface(false);
        self.clear_status();
    }

    pub(super) fn clamp_undo_tree_cursor(&mut self) {
        let Some(tree) = self.undo_tree.as_mut() else {
            return;
        };
        if tree.buffer_id != self.session.active_id() {
            return;
        }
        let row_count = tree.display_rows.len().max(1);
        let view = self.views.entry(tree.buffer_id).or_default();
        let line = view.cursor.cursor.line.min(row_count.saturating_sub(1));
        let selected = undo_tree_node_for_line(&tree.display_rows, line);
        if let Some((line, node)) = selected {
            view.cursor.cursor = Pos::new(line, 0);
            tree.selected_node = node;
        }
        self.refresh_undo_tree_surface(false);
    }

    pub(crate) fn set_undo_tree_layout(&mut self, layout: UndoTreePanelLayout) {
        if let Some(tree) = self.undo_tree.as_mut() {
            tree.layout = Some(layout);
        }
    }

    pub(crate) fn undo_tree_layout(&self) -> Option<UndoTreePanelLayout> {
        self.undo_tree.as_ref()?.layout
    }

    /// The panel's width last frame, frame included.
    pub(crate) fn undo_tree_drawn_width(&self) -> Option<u16> {
        let layout = self.undo_tree_layout()?;
        Some(layout.content.width + PANEL_FRAME_COLUMNS)
    }

    /// Prepares the rows shown in the panel's sections, as laid out.
    pub(crate) fn undo_tree_frame(&mut self, layout: UndoTreePanelLayout) -> Option<UndoTreeFrame> {
        self.set_undo_tree_layout(layout);
        let tree = self.undo_tree.as_ref()?;
        let title = self
            .session
            .meta(tree.source_buffer_id)
            .map(|meta| {
                meta.path
                    .as_deref()
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| meta.display_name.clone())
            })
            .unwrap_or_default();
        let tree_view = self.views.get(&tree.buffer_id)?;
        let tree_buffer = self.session.buffer(tree.buffer_id)?;
        let (tree_first_line, tree_lines) = visible_buffer_lines(
            tree_buffer,
            tree_view.cursor.scroll_y_lines,
            layout.tree_rows as usize,
        );
        let selected_line = tree
            .display_rows
            .iter()
            .position(|node| *node == Some(tree.selected_node))
            .unwrap_or(tree_view.cursor.cursor.line);
        let preview_view = self.views.get(&tree.diff_buffer_id)?;
        let preview_buffer = self.session.buffer(tree.diff_buffer_id)?;
        let (preview_first_line, preview_lines) = visible_buffer_lines(
            preview_buffer,
            preview_view.cursor.scroll_y_lines,
            layout.preview_rows as usize,
        );
        Some(UndoTreeFrame {
            title,
            focused: tree.focused,
            tree_lines,
            tree_first_line,
            selected_line,
            line_spans: tree.line_spans.clone(),
            preview_lines,
            preview_first_line,
            preview_scroll_x: preview_view.cursor.scroll_x_cells,
            preview_separator_row: tree.diff_separator_row,
        })
    }

    /// Scrolls a section of the panel by wheel rows or columns. Scrolling the
    /// tree moves the selection along to stay in view, without restoring it.
    pub(crate) fn scroll_undo_tree(
        &mut self,
        section: UndoTreeSection,
        rows: isize,
        columns: isize,
    ) {
        let Some(tree) = self.undo_tree.as_ref() else {
            return;
        };
        let Some(layout) = tree.layout else {
            return;
        };
        match section {
            UndoTreeSection::Header => {}
            UndoTreeSection::Preview => {
                let height = layout.preview_rows as usize;
                let width = layout.content.width as usize;
                if height == 0 || width == 0 {
                    return;
                }
                let separator_row = tree.diff_separator_row;
                let buffer_id = tree.diff_buffer_id;
                self.with_buffer_view_mut(buffer_id, |buffer, view| {
                    view.cursor.scroll_y_lines = view
                        .cursor
                        .scroll_y_lines
                        .saturating_add_signed(rows)
                        .min(buffer.len_lines().saturating_sub(height));
                    if columns != 0 {
                        let max_width = (2..buffer.len_lines())
                            .filter(|line| {
                                separator_row.is_some_and(|separator| *line != separator)
                            })
                            .map(|line| view.cursor.line_cell_width(buffer, line))
                            .max()
                            .unwrap_or(0);
                        view.cursor.scroll_x_cells = view
                            .cursor
                            .scroll_x_cells
                            .saturating_add_signed(columns)
                            .min(max_width.saturating_sub(undo_tree_preview_content_width(width)));
                    }
                });
            }
            UndoTreeSection::Tree if rows != 0 => {
                let height = layout.tree_rows as usize;
                if height == 0 {
                    return;
                }
                let buffer_id = tree.buffer_id;
                let view = self.views.entry(buffer_id).or_default();
                let top = view
                    .cursor
                    .scroll_y_lines
                    .saturating_add_signed(rows)
                    .min(tree.display_rows.len().saturating_sub(height));
                let bottom = top.saturating_add(height).min(tree.display_rows.len());
                let selected_line = tree
                    .display_rows
                    .iter()
                    .position(|node| *node == Some(tree.selected_node))
                    .unwrap_or(view.cursor.cursor.line);
                let target = selected_line.clamp(top, bottom.saturating_sub(1).max(top));
                let selected = tree.display_rows[top..bottom]
                    .iter()
                    .enumerate()
                    .filter_map(|(offset, node)| node.map(|node| (top + offset, node)))
                    .min_by_key(|(line, _)| line.abs_diff(target));
                view.cursor.scroll_y_lines = top;
                if let Some((_, node)) = selected {
                    self.select_undo_tree_node(node);
                }
            }
            UndoTreeSection::Tree => {}
        }
        self.request_redraw();
    }

    /// Selects the node on tree row `index`, or the nearest one, without
    /// restoring it.
    pub(crate) fn click_undo_tree_row(&mut self, index: usize) {
        self.focus_undo_tree();
        let Some(tree) = self.undo_tree.as_ref() else {
            return;
        };
        let line = index.min(tree.display_rows.len().saturating_sub(1));
        if let Some((_, node)) = undo_tree_node_for_line(&tree.display_rows, line) {
            self.select_undo_tree_node(node);
        }
    }

    pub(crate) fn undo_tree_scroll_offset(&self) -> usize {
        self.undo_tree
            .as_ref()
            .and_then(|tree| self.views.get(&tree.buffer_id))
            .map_or(0, |view| view.cursor.scroll_y_lines)
    }

    pub(super) fn apply_undo_tree_motion(&mut self, motion: Motion, count: usize) -> bool {
        if !self.undo_tree_is_active() {
            return false;
        }

        match motion {
            Motion::Up => {
                self.move_undo_tree_selection_by_rows(-(count.max(1) as isize));
                true
            }
            Motion::Down => {
                self.move_undo_tree_selection_by_rows(count.max(1) as isize);
                true
            }
            Motion::Left => {
                self.move_undo_tree_selection_to_parent(count.max(1));
                true
            }
            Motion::Right => {
                self.move_undo_tree_selection_to_newest_child(count.max(1));
                true
            }
            _ => false,
        }
    }

    /// The tree's own buffers, which take no edits.
    pub fn is_undo_tree_buffer(&self, buffer_id: BufferId) -> bool {
        self.undo_tree
            .as_ref()
            .is_some_and(|tree| tree.buffer_id == buffer_id || tree.diff_buffer_id == buffer_id)
    }

    fn refresh_undo_tree_surface(&mut self, update_clock: bool) {
        let Some(tree) = self.undo_tree.as_ref().cloned() else {
            return;
        };
        let rendered_at_ms = if update_clock {
            current_time_ms()
        } else {
            tree.rendered_at_ms
        };
        let (rendered, selected_node, diff_text, diff_separator_row) =
            match self.views.get(&tree.source_buffer_id) {
                Some(source_view) if self.session.buffer(tree.source_buffer_id).is_some() => {
                    let entries = source_view.undo_history.tree_entries();
                    let rendered = render_undo_tree(&entries, rendered_at_ms);
                    let selected_node = if update_clock {
                        source_view.undo_history.current()
                    } else if rendered.display_rows.contains(&Some(tree.selected_node)) {
                        tree.selected_node
                    } else {
                        source_view.undo_history.current()
                    };
                    let preview_change =
                        self.session
                            .buffer(tree.source_buffer_id)
                            .and_then(|buffer| {
                                undo_tree_preview_change(
                                    buffer,
                                    &source_view.undo_history,
                                    selected_node,
                                )
                            });
                    let (diff_text, diff_separator_row) =
                        undo_tree_diff_text(selected_node, preview_change.as_ref());
                    (rendered, selected_node, diff_text, diff_separator_row)
                }
                _ => (
                    RenderedUndoTree {
                        text: String::new(),
                        display_rows: Vec::new(),
                        line_spans: Vec::new(),
                    },
                    0,
                    String::new(),
                    None,
                ),
            };

        if let Some(buffer) = self.session.buffer_mut(tree.buffer_id) {
            *buffer = TextBuffer::from_text(&rendered.text);
        }
        if let Some(buffer) = self.session.buffer_mut(tree.diff_buffer_id) {
            if buffer.to_string() != diff_text {
                let cursor = &mut self.views.entry(tree.diff_buffer_id).or_default().cursor;
                cursor.scroll_x_cells = 0;
                cursor.scroll_y_lines = 0;
            }
            *buffer = TextBuffer::from_text(&diff_text);
        }
        let row_count = rendered.display_rows.len();
        let selected_row = rendered
            .display_rows
            .iter()
            .position(|node| *node == Some(selected_node))
            .unwrap_or(0);
        if let Some(tree) = self.undo_tree.as_mut() {
            tree.display_rows = rendered.display_rows;
            tree.diff_separator_row = diff_separator_row;
            tree.line_spans = rendered.line_spans.into();
            tree.selected_node = selected_node;
            tree.rendered_at_ms = rendered_at_ms;
        }
        let viewport_rows = tree.layout.map_or(self.editor_area_height_rows, |layout| {
            layout.tree_rows as usize
        });
        let view = self.views.entry(tree.buffer_id).or_default();
        let scroll_y = undo_tree_scroll_top_for_row(
            view.cursor.scroll_y_lines,
            selected_row,
            viewport_rows,
            row_count,
        );
        view.cursor.cursor = Pos::new(selected_row, 0);
        view.cursor.scroll_y_lines = scroll_y;
        self.request_redraw();
    }

    fn move_undo_tree_selection_by_rows(&mut self, delta: isize) {
        let Some(tree) = self.undo_tree.as_ref() else {
            return;
        };
        let selectable_rows = tree
            .display_rows
            .iter()
            .enumerate()
            .filter_map(|(row, node)| node.map(|node| (row, node)))
            .collect::<Vec<_>>();
        if selectable_rows.is_empty() {
            return;
        }
        let current_index = selectable_rows
            .iter()
            .position(|(_, node)| *node == tree.selected_node)
            .unwrap_or(0);
        let target_index = current_index
            .saturating_add_signed(delta)
            .min(selectable_rows.len().saturating_sub(1));
        self.select_undo_tree_node(selectable_rows[target_index].1);
    }

    fn move_undo_tree_selection_to_parent(&mut self, count: usize) {
        for _ in 0..count {
            let Some(target) = self.undo_tree_parent_of_selected() else {
                break;
            };
            self.select_undo_tree_node(target);
        }
    }

    fn move_undo_tree_selection_to_newest_child(&mut self, count: usize) {
        for _ in 0..count {
            let Some(target) = self.undo_tree_newest_child_of_selected() else {
                break;
            };
            self.select_undo_tree_node(target);
        }
    }

    fn undo_tree_parent_of_selected(&self) -> Option<UndoNodeId> {
        let tree = self.undo_tree.as_ref()?;
        let source_view = self.views.get(&tree.source_buffer_id)?;
        source_view
            .undo_history
            .tree_entries()
            .into_iter()
            .find(|entry| entry.id == tree.selected_node)?
            .parent
    }

    fn undo_tree_newest_child_of_selected(&self) -> Option<UndoNodeId> {
        let tree = self.undo_tree.as_ref()?;
        let source_view = self.views.get(&tree.source_buffer_id)?;
        source_view
            .undo_history
            .tree_entries()
            .into_iter()
            .filter(|entry| entry.parent == Some(tree.selected_node))
            .max_by_key(|entry| entry.sequence)
            .map(|entry| entry.id)
    }

    fn select_undo_tree_node(&mut self, node: UndoNodeId) {
        let Some(tree) = self.undo_tree.as_mut() else {
            return;
        };
        tree.selected_node = node;
        self.refresh_undo_tree_surface(false);
    }
}

fn undo_tree_scroll_top_for_row(
    current_top: usize,
    selected_row: usize,
    viewport_height: usize,
    row_count: usize,
) -> usize {
    if viewport_height == 0 || row_count == 0 {
        return current_top;
    }
    let max_top = row_count.saturating_sub(viewport_height);
    let mut top = current_top.min(max_top);
    if selected_row < top {
        top = selected_row;
    } else if selected_row >= top.saturating_add(viewport_height) {
        top = selected_row.saturating_sub(viewport_height.saturating_sub(1));
    }
    top.min(max_top)
}

#[derive(Debug, Clone)]
struct RenderedUndoTree {
    text: String,
    display_rows: Vec<Option<UndoNodeId>>,
    line_spans: Vec<Vec<UndoTreeLineSpan>>,
}

#[derive(Debug, Clone)]
struct RenderTreeNode {
    entry: UndoTreeEntry,
    children: Vec<RenderTreeNode>,
}

#[derive(Debug, Clone)]
struct UndoTreePreviewChange {
    before: TextBuffer,
    after: TextBuffer,
    diff: TextDiff,
}

const UNDO_TREE_NODE_GLYPH: char = '○';
const UNDO_TREE_CURRENT_NODE_GLYPH: char = '●';
const UNDO_TREE_VERTICAL_GLYPH: char = '│';
const UNDO_TREE_HORIZONTAL_GLYPH: char = '─';
const UNDO_TREE_SLOT_SPACING: usize = 2;

#[derive(Debug, Clone)]
struct RenderGraphRow {
    entry: Option<UndoTreeEntry>,
}

#[derive(Debug, Clone, Copy, Default)]
struct RenderGraphCell {
    node: bool,
    up: bool,
    down: bool,
    left: bool,
    right: bool,
}

fn render_undo_tree(entries: &[UndoTreeEntry], rendered_at_ms: u128) -> RenderedUndoTree {
    let Some(mut root) = undo_tree_render_root(entries) else {
        return RenderedUndoTree {
            text: String::new(),
            display_rows: Vec::new(),
            line_spans: Vec::new(),
        };
    };
    order_undo_tree_render_node(&mut root);

    let mut columns = HashMap::new();
    let column_count = assign_undo_tree_columns(&root, 0, &mut columns).max(1);

    let rows = undo_tree_graph_rows(entries);
    let redo_target = undo_tree_redo_target(entries);
    let label_width = undo_tree_label_width(entries);

    let mut node_rows = HashMap::new();
    for (row_index, row) in rows.iter().enumerate() {
        if let Some(entry) = &row.entry {
            node_rows.insert(entry.id, row_index);
        }
    }

    let mut graph = vec![
        vec![RenderGraphCell::default(); undo_tree_graph_cell_width(column_count)];
        rows.len()
    ];
    draw_undo_tree_edges(&root, &columns, &node_rows, &mut graph);
    draw_undo_tree_nodes(&rows, &columns, &mut graph);

    let graph_rows = graph
        .into_iter()
        .map(undo_tree_graph_row_to_string)
        .collect::<Vec<_>>();
    let tree_width = graph_rows
        .iter()
        .map(|row| undo_tree_graph_width(row))
        .max()
        .unwrap_or(0);
    let mut lines = Vec::with_capacity(rows.len());
    let mut display_rows = Vec::with_capacity(rows.len());
    let mut line_spans = Vec::with_capacity(rows.len());
    for (row, graph_row) in rows.into_iter().zip(graph_rows) {
        match row.entry {
            Some(entry) => {
                let node_id = entry.id;
                let (line, spans) = undo_tree_node_line(
                    &entry,
                    rendered_at_ms,
                    &graph_row,
                    tree_width,
                    redo_target,
                    label_width,
                );
                lines.push(line);
                line_spans.push(spans);
                display_rows.push(Some(node_id));
            }
            None => {
                let (line, spans) = format_undo_tree_connector_line(&graph_row);
                lines.push(line);
                line_spans.push(spans);
                display_rows.push(None);
            }
        }
    }

    RenderedUndoTree {
        text: lines.join("\n") + if lines.is_empty() { "" } else { "\n" },
        display_rows,
        line_spans,
    }
}

fn undo_tree_render_root(entries: &[UndoTreeEntry]) -> Option<RenderTreeNode> {
    let entries_by_id = entries
        .iter()
        .map(|entry| (entry.id, entry.clone()))
        .collect::<HashMap<_, _>>();
    let mut children_by_parent: HashMap<UndoNodeId, Vec<UndoNodeId>> = HashMap::new();
    for entry in entries {
        if let Some(parent) = entry.parent {
            children_by_parent.entry(parent).or_default().push(entry.id);
        }
    }
    for children in children_by_parent.values_mut() {
        children.sort_by_key(|id| {
            entries_by_id
                .get(id)
                .map(|entry| entry.sequence)
                .unwrap_or(0)
        });
    }

    let root_id = entries.iter().find(|entry| entry.parent.is_none())?.id;
    build_undo_render_node(root_id, &entries_by_id, &children_by_parent)
}

fn build_undo_render_node(
    id: UndoNodeId,
    entries_by_id: &HashMap<UndoNodeId, UndoTreeEntry>,
    children_by_parent: &HashMap<UndoNodeId, Vec<UndoNodeId>>,
) -> Option<RenderTreeNode> {
    let entry = entries_by_id.get(&id)?.clone();
    let children = children_by_parent
        .get(&id)
        .into_iter()
        .flat_map(|children| children.iter())
        .filter_map(|child| build_undo_render_node(*child, entries_by_id, children_by_parent))
        .collect();
    Some(RenderTreeNode { entry, children })
}

fn order_undo_tree_branch_children(branch: &mut [RenderTreeNode]) {
    branch.sort_by_key(|node| std::cmp::Reverse(node.entry.sequence));
}

fn order_undo_tree_render_node(node: &mut RenderTreeNode) {
    for child in &mut node.children {
        order_undo_tree_render_node(child);
    }
    if node.children.len() > 1 {
        order_undo_tree_branch_children(&mut node.children);
    }
}

fn assign_undo_tree_columns(
    node: &RenderTreeNode,
    next_column: usize,
    columns: &mut HashMap<UndoNodeId, usize>,
) -> usize {
    if node.children.is_empty() {
        columns.insert(node.entry.id, next_column);
        return next_column.saturating_add(1);
    }

    let node_column = next_column;
    let mut next_column = next_column;
    for child in &node.children {
        next_column = assign_undo_tree_columns(child, next_column, columns);
    }
    columns.insert(node.entry.id, node_column);
    next_column
}

fn undo_tree_graph_rows(entries: &[UndoTreeEntry]) -> Vec<RenderGraphRow> {
    let mut entries = entries.to_vec();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.sequence));

    let mut rows = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.child_count > 1 {
            rows.push(RenderGraphRow { entry: None });
        }
        rows.push(RenderGraphRow { entry: Some(entry) });
    }
    rows
}

fn undo_tree_redo_target(entries: &[UndoTreeEntry]) -> Option<UndoNodeId> {
    let current = entries.iter().find(|entry| entry.is_current)?.id;
    entries
        .iter()
        .filter(|entry| entry.parent == Some(current))
        .max_by_key(|entry| entry.sequence)
        .map(|entry| entry.id)
}

fn undo_tree_label_width(entries: &[UndoTreeEntry]) -> usize {
    entries
        .iter()
        .filter(|entry| entry.id != 0)
        .map(|entry| entry.sequence.to_string().len())
        .max()
        .unwrap_or(1)
}

fn draw_undo_tree_edges(
    node: &RenderTreeNode,
    columns: &HashMap<UndoNodeId, usize>,
    node_rows: &HashMap<UndoNodeId, usize>,
    graph: &mut [Vec<RenderGraphCell>],
) {
    for child in &node.children {
        draw_undo_tree_edge(node.entry.id, child.entry.id, columns, node_rows, graph);
        draw_undo_tree_edges(child, columns, node_rows, graph);
    }
}

fn draw_undo_tree_edge(
    parent: UndoNodeId,
    child: UndoNodeId,
    columns: &HashMap<UndoNodeId, usize>,
    node_rows: &HashMap<UndoNodeId, usize>,
    graph: &mut [Vec<RenderGraphCell>],
) {
    let (Some(parent_row), Some(child_row), Some(parent_column), Some(child_column)) = (
        node_rows.get(&parent).copied(),
        node_rows.get(&child).copied(),
        columns.get(&parent).copied(),
        columns.get(&child).copied(),
    ) else {
        return;
    };
    if child_row >= parent_row {
        return;
    }

    let parent_col = undo_tree_slot_col(parent_column);
    let child_col = undo_tree_slot_col(child_column);
    if parent_col == child_col {
        for row in child_row.saturating_add(1)..parent_row {
            add_undo_tree_vertical(graph, row, child_col);
        }
        return;
    }

    let connector_row = parent_row.saturating_sub(1);
    for row in child_row.saturating_add(1)..connector_row {
        add_undo_tree_vertical(graph, row, child_col);
    }
    add_undo_tree_branch(graph, connector_row, parent_col, child_col);
}

fn draw_undo_tree_nodes(
    rows: &[RenderGraphRow],
    columns: &HashMap<UndoNodeId, usize>,
    graph: &mut [Vec<RenderGraphCell>],
) {
    for (row_index, row) in rows.iter().enumerate() {
        let Some(entry) = &row.entry else {
            continue;
        };
        let Some(column) = columns.get(&entry.id).copied() else {
            continue;
        };
        if let Some(cell) = graph
            .get_mut(row_index)
            .and_then(|row| row.get_mut(undo_tree_slot_col(column)))
        {
            cell.node = true;
        }
    }
}

fn add_undo_tree_vertical(graph: &mut [Vec<RenderGraphCell>], row: usize, col: usize) {
    if let Some(cell) = graph.get_mut(row).and_then(|row| row.get_mut(col)) {
        cell.up = true;
        cell.down = true;
    }
}

fn add_undo_tree_branch(
    graph: &mut [Vec<RenderGraphCell>],
    row: usize,
    parent_col: usize,
    child_col: usize,
) {
    let (start, end) = if parent_col <= child_col {
        (parent_col, child_col)
    } else {
        (child_col, parent_col)
    };
    for col in start..=end {
        let Some(cell) = graph.get_mut(row).and_then(|row| row.get_mut(col)) else {
            continue;
        };
        if col > start {
            cell.left = true;
        }
        if col < end {
            cell.right = true;
        }
        if col == parent_col {
            cell.up = true;
            cell.down = true;
        }
        if col == child_col {
            cell.up = true;
        }
    }
}

fn undo_tree_graph_cell_width(column_count: usize) -> usize {
    undo_tree_slot_col(column_count.saturating_sub(1)).saturating_add(1)
}

fn undo_tree_slot_col(slot_index: usize) -> usize {
    slot_index.saturating_mul(UNDO_TREE_SLOT_SPACING)
}

fn undo_tree_graph_row_to_string(row: Vec<RenderGraphCell>) -> String {
    row.into_iter()
        .map(undo_tree_graph_cell_to_char)
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn undo_tree_graph_cell_to_char(cell: RenderGraphCell) -> char {
    if cell.node {
        return UNDO_TREE_NODE_GLYPH;
    }

    match (cell.up, cell.down, cell.left, cell.right) {
        (false, false, false, false) => ' ',
        (_, _, false, false) => UNDO_TREE_VERTICAL_GLYPH,
        (false, false, _, _) => UNDO_TREE_HORIZONTAL_GLYPH,
        (false, true, false, true) => '┌',
        (true, false, true, false) => '┘',
        (true, false, false, true) => '└',
        (false, true, true, false) => '┐',
        (true, true, false, true) => '├',
        (true, true, true, false) => '┤',
        (true, false, true, true) => '┴',
        (false, true, true, true) => '┬',
        (true, true, true, true) => '┼',
    }
}

fn undo_tree_graph_width(tree: &str) -> usize {
    tree.trim_end().chars().count()
}

fn undo_tree_node_line(
    entry: &UndoTreeEntry,
    rendered_at_ms: u128,
    tree: &str,
    tree_width: usize,
    redo_target: Option<UndoNodeId>,
    label_width: usize,
) -> (String, Vec<UndoTreeLineSpan>) {
    let tree = if entry.is_current {
        tree.replace(
            UNDO_TREE_NODE_GLYPH,
            &UNDO_TREE_CURRENT_NODE_GLYPH.to_string(),
        )
    } else {
        tree.to_string()
    };
    let tree = tree.trim_end();
    let label_gap = tree_width.saturating_sub(undo_tree_graph_width(tree)) + 2;
    let mut line = format!("  {tree}{}", " ".repeat(label_gap));
    let mut spans = undo_tree_graph_spans(tree, 2);
    let label_start = line.len();
    if entry.id == 0 {
        line.push_str("original");
    } else {
        line.push_str(&format!("{:>label_width$}", entry.sequence));
    }
    spans.push(UndoTreeLineSpan {
        range: label_start..line.len(),
        role: UndoTreeLineRole::NodeLabel,
    });
    if entry.id != 0 {
        line.push_str("  ");
        let timestamp_start = line.len();
        line.push_str(&relative_time_at(entry.created_at_ms, rendered_at_ms));
        spans.push(UndoTreeLineSpan {
            range: timestamp_start..line.len(),
            role: UndoTreeLineRole::Timestamp,
        });
    }
    let marker = if entry.is_current {
        Some(("current", UndoTreeLineRole::SelectedIndicator))
    } else if redo_target == Some(entry.id) {
        Some(("redo", UndoTreeLineRole::RedoMarker))
    } else {
        None
    };
    if let Some((label, role)) = marker {
        line.push_str("  ");
        let marker_start = line.len();
        line.push_str(label);
        spans.push(UndoTreeLineSpan {
            range: marker_start..line.len(),
            role,
        });
    }
    (line, spans)
}

fn undo_tree_graph_spans(tree: &str, offset: usize) -> Vec<UndoTreeLineSpan> {
    tree.char_indices()
        .filter_map(|(start, ch)| {
            let role = if ch == UNDO_TREE_CURRENT_NODE_GLYPH {
                UndoTreeLineRole::SelectedIndicator
            } else if ch == UNDO_TREE_NODE_GLYPH {
                UndoTreeLineRole::Node
            } else if ch != ' ' {
                UndoTreeLineRole::Edge
            } else {
                return None;
            };
            Some(UndoTreeLineSpan {
                range: offset + start..offset + start + ch.len_utf8(),
                role,
            })
        })
        .collect()
}

fn format_undo_tree_connector_line(tree: &str) -> (String, Vec<UndoTreeLineSpan>) {
    let tree = tree.trim_end();
    (format!("  {tree}"), undo_tree_graph_spans(tree, 2))
}

fn undo_tree_preview_change(
    current_buffer: &TextBuffer,
    history: &UndoHistory,
    selected_node: UndoNodeId,
) -> Option<UndoTreePreviewChange> {
    let entries = history.tree_entries();
    let entry = undo_tree_entry(&entries, selected_node)?;
    let record = history.record_for_node(selected_node)?;
    let (before_node, diff) = coalesced_preview_diff(&entries, history, entry, record)
        .unwrap_or_else(|| {
            (
                entry.parent.unwrap_or(0),
                TextDiff {
                    start_char: record.diff.start_char,
                    deleted: record.diff.deleted.clone(),
                    inserted: record.diff.inserted.clone(),
                },
            )
        });
    let (before, after) =
        materialize_undo_preview_nodes(current_buffer, history, before_node, selected_node)?;
    Some(UndoTreePreviewChange {
        before,
        after,
        diff,
    })
}

fn coalesced_preview_diff(
    entries: &[UndoTreeEntry],
    history: &UndoHistory,
    entry: &UndoTreeEntry,
    record: &UndoRecord,
) -> Option<(UndoNodeId, TextDiff)> {
    let parent_id = entry.parent?;
    let parent = undo_tree_entry(entries, parent_id)?;
    let grandparent_id = parent.parent?;
    let parent_record = history.record_for_node(parent_id)?;
    if !parent_record.diff.inserted.is_empty()
        || parent_record.diff.deleted.is_empty()
        || !record.diff.deleted.is_empty()
        || record.diff.inserted.is_empty()
        || parent_record.diff.start_char != record.diff.start_char
    {
        return None;
    }

    Some((
        grandparent_id,
        TextDiff {
            start_char: parent_record.diff.start_char,
            deleted: parent_record.diff.deleted.clone(),
            inserted: record.diff.inserted.clone(),
        },
    ))
}

fn undo_tree_entry(entries: &[UndoTreeEntry], node_id: UndoNodeId) -> Option<&UndoTreeEntry> {
    entries.iter().find(|entry| entry.id == node_id)
}

fn materialize_undo_preview_nodes(
    current_buffer: &TextBuffer,
    history: &UndoHistory,
    before_node: UndoNodeId,
    after_node: UndoNodeId,
) -> Option<(TextBuffer, TextBuffer)> {
    let mut history = history.clone();
    let mut buffer = current_buffer.clone();
    history.restore(&mut buffer, before_node)?;
    let before = buffer.clone();
    history.restore(&mut buffer, after_node)?;
    Some((before, buffer))
}

fn undo_tree_diff_text(
    selected_node: UndoNodeId,
    preview_change: Option<&UndoTreePreviewChange>,
) -> (String, Option<usize>) {
    let mut text = String::new();
    if let Some(change) = preview_change {
        let (deleted_lines, inserted_lines) =
            diff_preview_lines(&change.before, &change.after, &change.diff);
        let before_line = change.before.char_to_line(change.diff.start_char) + 1;
        let after_line = change.after.char_to_line(change.diff.start_char) + 1;
        text.push_str(&format!(
            "Change {selected_node}\nBefore · line {before_line}\n"
        ));
        push_preview_lines(&mut text, &deleted_lines);
        let separator_row = 2 + deleted_lines.len();
        text.push_str(&format!("After · line {after_line}\n"));
        push_preview_lines(&mut text, &inserted_lines);
        text.pop();
        return (text, Some(separator_row));
    } else {
        text.push_str("Original state\n\nNo changes to preview.\n");
    }
    (text, None)
}

fn diff_preview_lines(
    before: &TextBuffer,
    after: &TextBuffer,
    diff: &TextDiff,
) -> (Vec<String>, Vec<String>) {
    let mut deleted_lines =
        preview_lines_for_buffer(before, diff.start_char, diff.deleted.chars().count());
    let mut inserted_lines =
        preview_lines_for_buffer(after, diff.start_char, diff.inserted.chars().count());
    let trim = matching_preview_indent(&deleted_lines, &inserted_lines).unwrap_or(0);
    if trim > 0 {
        strip_preview_indent(&mut deleted_lines, trim);
        strip_preview_indent(&mut inserted_lines, trim);
    }
    (
        empty_preview_lines(deleted_lines),
        empty_preview_lines(inserted_lines),
    )
}

fn preview_lines_for_buffer(
    buffer: &TextBuffer,
    start_char: usize,
    changed_len: usize,
) -> Vec<String> {
    let (start_line, end_line) = preview_line_span(buffer, start_char, changed_len);
    (start_line..=end_line)
        .map(|line| buffer.line_string(line))
        .collect()
}

fn empty_preview_lines(lines: Vec<String>) -> Vec<String> {
    if lines.is_empty() || lines.iter().all(|line| line.is_empty()) {
        vec!["<empty>".to_string()]
    } else {
        lines
    }
}

fn preview_line_span(buffer: &TextBuffer, start_char: usize, changed_len: usize) -> (usize, usize) {
    let max_chars = buffer.len_chars();
    let start = start_char.min(max_chars);
    let end = start.saturating_add(changed_len).min(max_chars);
    let start_line = buffer.char_to_line(start);
    let end_char = if end > start {
        end.saturating_sub(1)
    } else {
        start
    };
    let end_line = buffer.char_to_line(end_char);
    (start_line.min(end_line), start_line.max(end_line))
}

fn matching_preview_indent(deleted_lines: &[String], inserted_lines: &[String]) -> Option<usize> {
    let deleted_indent = minimum_preview_indent(deleted_lines);
    let inserted_indent = minimum_preview_indent(inserted_lines);
    match (deleted_indent, inserted_indent) {
        (Some(deleted), Some(inserted)) if deleted == inserted => Some(deleted),
        (Some(deleted), None) => Some(deleted),
        (None, Some(inserted)) => Some(inserted),
        _ => None,
    }
}

fn minimum_preview_indent(lines: &[String]) -> Option<usize> {
    lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            line.chars()
                .take_while(|ch| matches!(ch, ' ' | '\t'))
                .count()
        })
        .min()
}

fn strip_preview_indent(lines: &mut [String], indent: usize) {
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        *line = strip_leading_preview_indent(line, indent);
    }
}

fn strip_leading_preview_indent(line: &str, indent: usize) -> String {
    let mut skipped = 0usize;
    for (byte_index, ch) in line.char_indices() {
        if skipped < indent && matches!(ch, ' ' | '\t') {
            skipped += 1;
            continue;
        }
        return line[byte_index..].to_string();
    }
    String::new()
}

fn push_preview_lines(text: &mut String, lines: &[String]) {
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
}

fn undo_tree_node_for_line(
    display_rows: &[Option<UndoNodeId>],
    line: usize,
) -> Option<(usize, UndoNodeId)> {
    if let Some(Some(node)) = display_rows.get(line) {
        return Some((line, *node));
    }
    for (next, node) in display_rows.iter().enumerate().skip(line.saturating_add(1)) {
        if let Some(node) = node {
            return Some((next, *node));
        }
    }
    (0..line.min(display_rows.len()))
        .rev()
        .find_map(|previous| display_rows[previous].map(|node| (previous, node)))
}

fn relative_time_at(created_at_ms: u128, rendered_at_ms: u128) -> String {
    let elapsed_seconds = rendered_at_ms.saturating_sub(created_at_ms) / 1000;
    match elapsed_seconds {
        0 | 1 => "now".to_string(),
        2..=59 => format!("{elapsed_seconds}s ago"),
        60..=3599 => format!("{}m ago", elapsed_seconds / 60),
        3600..=86_399 => format!("{}h ago", elapsed_seconds / 3600),
        _ => format!("{}d ago", elapsed_seconds / 86_400),
    }
}

fn current_time_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod render_tests {
    use super::*;
    use redox_core::Edit;

    #[test]
    fn slot_renderer_keeps_newest_first_rows_with_connected_branch() {
        let entries = vec![
            test_entry(0, None, 0, false, 1),
            test_entry(1, Some(0), 1, false, 1),
            test_entry(2, Some(1), 2, false, 2),
            test_entry(3, Some(2), 3, false, 0),
            test_entry(4, Some(2), 4, true, 0),
        ];

        let rendered = render_undo_tree(&entries, 1_000);
        let lines = rendered.text.lines().collect::<Vec<_>>();

        assert_eq!(
            rendered.display_rows,
            vec![Some(4), Some(3), None, Some(2), Some(1), Some(0)]
        );
        assert!(lines[0].contains("4  now  current"), "{lines:?}");
        assert!(lines[2].contains("├─┘"), "{lines:?}");
        assert!(lines.iter().all(|line| !line.contains('\\')), "{lines:?}");
        assert!(lines.iter().all(|line| !line.contains('/')), "{lines:?}");
    }

    #[test]
    fn slot_renderer_marks_redo_target_and_aligns_wide_labels() {
        let entries = (0..=11)
            .map(|id| {
                test_entry(
                    id,
                    if id == 0 { None } else { Some(id - 1) },
                    id as u64,
                    id == 8,
                    if id == 11 { 0 } else { 1 },
                )
            })
            .collect::<Vec<_>>();

        let rendered = render_undo_tree(&entries, 1_000);
        let lines = rendered.text.lines().collect::<Vec<_>>();

        assert!(lines[0].contains("11"), "{lines:?}");
        assert!(lines[1].contains("10"), "{lines:?}");
        assert!(
            lines.iter().any(|line| line.contains("9  now  redo")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("8  now  current")),
            "{lines:?}"
        );
        let timestamp_columns = rendered
            .line_spans
            .iter()
            .take(4)
            .map(|spans| {
                spans
                    .iter()
                    .find(|span| span.role == UndoTreeLineRole::Timestamp)
                    .unwrap()
                    .range
                    .start
            })
            .collect::<Vec<_>>();
        assert!(
            timestamp_columns
                .iter()
                .all(|column| *column == timestamp_columns[0])
        );
    }

    #[test]
    fn original_preview_separates_title_from_empty_message() {
        assert_eq!(
            undo_tree_diff_text(0, None),
            (
                "Original state\n\nNo changes to preview.\n".to_string(),
                None
            )
        );
    }

    #[test]
    fn diff_preview_trims_shared_indent_and_expands_changed_line() {
        let before = TextBuffer::from_text("        word");
        let after = TextBuffer::from_text("        wordasdf");
        let diff = TextDiff::between(&before, &after).expect("missing diff");
        let (deleted, inserted) = diff_preview_lines(&before, &after, &diff);

        assert_eq!(deleted, vec!["word"]);
        assert_eq!(inserted, vec!["wordasdf"]);
        let change = UndoTreePreviewChange {
            before,
            after,
            diff,
        };
        assert_eq!(
            undo_tree_diff_text(1, Some(&change)),
            (
                "Change 1\nBefore · line 1\nword\nAfter · line 1\nwordasdf".to_string(),
                Some(3)
            )
        );
    }

    #[test]
    fn undo_tree_preview_coalesces_delete_then_insert_at_same_position() {
        let mut history = UndoHistory::default();
        let mut buffer = TextBuffer::from_text("word old tail");

        let checkpoint = history.checkpoint(buffer.clone(), Pos::new(0, 5));
        let _ = buffer.apply_edit(Edit::delete(5..8));
        assert!(history.record_if_changed(checkpoint, &buffer, Pos::new(0, 5)));

        let checkpoint = history.checkpoint(buffer.clone(), Pos::new(0, 5));
        let _ = buffer.apply_edit(Edit::insert(5, "new"));
        assert!(history.record_if_changed(checkpoint, &buffer, Pos::new(0, 8)));

        let preview = undo_tree_preview_change(&buffer, &history, history.current())
            .expect("missing preview");
        let (deleted, inserted) =
            diff_preview_lines(&preview.before, &preview.after, &preview.diff);

        assert_eq!(deleted, vec!["word old tail"]);
        assert_eq!(inserted, vec!["word new tail"]);
    }

    fn test_entry(
        id: UndoNodeId,
        parent: Option<UndoNodeId>,
        sequence: u64,
        is_current: bool,
        child_count: usize,
    ) -> UndoTreeEntry {
        UndoTreeEntry {
            id,
            parent,
            sequence,
            created_at_ms: 0,
            is_current,
            child_count,
        }
    }
}
