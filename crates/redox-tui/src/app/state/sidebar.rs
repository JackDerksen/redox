//! The docked project tree: an optional, read-only alternative to the oil-style
//! explorer popup. File management stays in the popup, which `e` opens at the
//! selected directory.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use minui::Event;
use redox_core::BufferId;
use redox_core::motion::Motion;

use super::{EditorMode, EditorState, GitFileStatusKind};
use crate::config::{ExplorerConfig, ExplorerLayout, MIN_SIDEBAR_WIDTH};
use crate::input::{InputAction, macro_key_label, map_event_with_context};

/// Entries never listed in the tree.
const ALWAYS_HIDDEN: &[&str] = &[".git"];
/// Rows kept visible above and below the selection while it moves.
const SIDEBAR_SCROLLOFF: usize = 2;
/// Columns left for the editor; narrower terminals hide the sidebar.
const MIN_EDITOR_COLUMNS: u16 = 20;
/// Rows above the tree: the project name.
pub(crate) const SIDEBAR_HEADER_ROWS: u16 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SidebarEntry {
    name: String,
    is_dir: bool,
}

/// One visible line of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SidebarRow {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    /// Zero for entries directly inside the project root.
    pub(crate) depth: usize,
    pub(crate) is_dir: bool,
    pub(crate) expanded: bool,
    /// Whether each ancestor between depth 1 and this row's parent has later
    /// siblings, so its indent guide continues past this row.
    pub(crate) guides: Vec<bool>,
    pub(crate) is_last: bool,
    pub(crate) hidden: bool,
}

#[derive(Debug, Default)]
pub(crate) struct SidebarState {
    visible: bool,
    focused: bool,
    root: PathBuf,
    expanded: HashSet<PathBuf>,
    listings: HashMap<PathBuf, Vec<SidebarEntry>>,
    rows: Vec<SidebarRow>,
    rows_valid: bool,
    selected: usize,
    scroll: usize,
    keep_selection_visible: bool,
    viewport_rows: usize,
    width_override: Option<u16>,
    show_hidden: Option<bool>,
    /// The editor buffer seen by the last sync. When it changes, focus returns
    /// to the editor and the tree reveals the new file.
    synced_buffer: Option<BufferId>,
    config: ExplorerConfig,
}

/// What the sidebar widget needs for one frame.
pub(crate) struct SidebarFrame<'a> {
    pub(crate) root: &'a Path,
    pub(crate) rows: &'a [SidebarRow],
    pub(crate) scroll: usize,
    pub(crate) selected: usize,
    pub(crate) focused: bool,
}

impl SidebarState {
    fn show_hidden(&self) -> bool {
        self.show_hidden.unwrap_or(self.config.sidebar_show_hidden)
    }

    fn invalidate_rows(&mut self) {
        self.rows_valid = false;
    }

    fn ensure_rows(&mut self) {
        if self.rows_valid {
            return;
        }
        let selected_path = self.rows.get(self.selected).map(|row| row.path.clone());
        let mut rows = Vec::new();
        let root = self.root.clone();
        self.push_children(&root, 0, &[], &mut rows);
        self.rows = rows;
        self.rows_valid = true;
        if let Some(index) =
            selected_path.and_then(|path| self.rows.iter().position(|row| row.path == path))
        {
            self.selected = index;
        }
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }

    fn push_children(
        &mut self,
        dir: &Path,
        depth: usize,
        guides: &[bool],
        rows: &mut Vec<SidebarRow>,
    ) {
        let show_hidden = self.show_hidden();
        let entries: Vec<SidebarEntry> = self
            .listing(dir)
            .into_iter()
            .filter(|entry| show_hidden || !entry.name.starts_with('.'))
            .collect();
        let count = entries.len();
        for (index, entry) in entries.into_iter().enumerate() {
            let path = dir.join(&entry.name);
            let is_last = index + 1 == count;
            let expanded = entry.is_dir && self.expanded.contains(&path);
            rows.push(SidebarRow {
                path: path.clone(),
                hidden: entry.name.starts_with('.'),
                name: entry.name,
                depth,
                is_dir: entry.is_dir,
                expanded,
                guides: guides.to_vec(),
                is_last,
            });
            if expanded {
                let mut child_guides = guides.to_vec();
                if depth > 0 {
                    child_guides.push(!is_last);
                }
                self.push_children(&path, depth + 1, &child_guides, rows);
            }
        }
    }

    fn listing(&mut self, dir: &Path) -> Vec<SidebarEntry> {
        self.listings
            .entry(dir.to_path_buf())
            .or_insert_with(|| read_directory(dir))
            .clone()
    }

    fn select(&mut self, index: usize) {
        self.ensure_rows();
        self.selected = index.min(self.rows.len().saturating_sub(1));
        self.keep_selection_visible = true;
    }

    fn move_selection(&mut self, delta: isize) {
        self.ensure_rows();
        let index = self.selected.saturating_add_signed(delta);
        self.select(index);
    }

    fn selected_row(&mut self) -> Option<SidebarRow> {
        self.ensure_rows();
        self.rows.get(self.selected).cloned()
    }

    fn set_expanded(&mut self, path: &Path, expanded: bool) {
        let changed = if expanded {
            self.expanded.insert(path.to_path_buf())
        } else {
            self.expanded.remove(path)
        };
        if changed {
            self.invalidate_rows();
        }
    }

    /// Expands every directory between the root and `path`, then selects it.
    fn reveal(&mut self, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(&self.root) else {
            return false;
        };
        let mut dir = self.root.clone();
        let components: Vec<_> = relative.components().collect();
        for component in components.iter().take(components.len().saturating_sub(1)) {
            dir.push(component);
            if self.expanded.insert(dir.clone()) {
                self.invalidate_rows();
            }
        }
        self.ensure_rows();
        let Some(index) = self.rows.iter().position(|row| row.path == path) else {
            return false;
        };
        self.select(index);
        true
    }

    fn refresh(&mut self) {
        self.listings.clear();
        self.expanded.retain(|path| path.is_dir());
        self.invalidate_rows();
    }

    fn scroll_by(&mut self, rows: isize) {
        self.ensure_rows();
        let max_scroll = self.rows.len().saturating_sub(self.viewport_rows.max(1));
        self.scroll = self.scroll.saturating_add_signed(rows).min(max_scroll);
        self.keep_selection_visible = false;
    }

    fn page_rows(&self) -> isize {
        (self.viewport_rows / 2).max(1) as isize
    }
}

fn read_directory(dir: &Path) -> Vec<SidebarEntry> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<SidebarEntry> = read
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (!ALWAYS_HIDDEN.contains(&name.as_str())).then(|| SidebarEntry {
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
        if self.sidebar.config.sidebar_show_hidden != config.sidebar_show_hidden {
            self.sidebar.show_hidden = None;
            self.sidebar.invalidate_rows();
        }
        if self.sidebar.config.sidebar_width != config.sidebar_width {
            self.sidebar.width_override = None;
        }
        self.sidebar.config = config;
        if config.style == ExplorerLayout::Popup && self.sidebar.visible {
            self.close_sidebar();
        }
    }

    pub(crate) fn explorer_layout(&self) -> ExplorerLayout {
        self.sidebar.config.style
    }

    pub(crate) fn sidebar_is_visible(&self) -> bool {
        self.sidebar.visible
    }

    pub(crate) fn sidebar_is_focused(&self) -> bool {
        self.sidebar.visible && self.sidebar.focused
    }

    /// Columns the sidebar occupies, including its border, in a `total`-wide area.
    pub(crate) fn sidebar_width(&self, total: u16) -> u16 {
        if !self.sidebar.visible || self.zen.enabled {
            return 0;
        }
        let available = total.saturating_sub(MIN_EDITOR_COLUMNS);
        if available < MIN_SIDEBAR_WIDTH {
            return 0;
        }
        self.sidebar
            .width_override
            .unwrap_or(self.sidebar.config.sidebar_width)
            .clamp(MIN_SIDEBAR_WIDTH, available)
    }

    pub(crate) fn resize_sidebar(&mut self, width: u16) {
        self.sidebar.width_override = Some(width.max(MIN_SIDEBAR_WIDTH));
        self.request_redraw();
    }

    pub(crate) fn open_sidebar(&mut self, focus: bool) {
        if self.sidebar.root.as_os_str().is_empty() {
            self.sidebar.root = self.session.launch_dir().to_path_buf();
        }
        if !self.sidebar.visible {
            self.sidebar.visible = true;
            self.sidebar.refresh();
            self.sidebar.synced_buffer = None;
            self.sync_sidebar();
        }
        if focus {
            self.focus_sidebar();
        }
        self.request_redraw();
    }

    pub(crate) fn close_sidebar(&mut self) {
        self.sidebar.visible = false;
        self.sidebar.focused = false;
        self.input.reset_prefixes();
        self.request_redraw();
    }

    pub(crate) fn focus_sidebar(&mut self) {
        if !self.sidebar.visible {
            return;
        }
        self.close_completion();
        self.terminal.set_focused(false);
        if self.mode != EditorMode::Normal {
            let (width, height) = self.viewport_size();
            self.apply_input(InputAction::SetMode(EditorMode::Normal), width, height);
        }
        self.sidebar.focused = true;
        self.sidebar.synced_buffer = Some(self.session.active_id());
        self.sidebar.keep_selection_visible = true;
        self.input.reset_prefixes();
        self.request_redraw();
    }

    pub(crate) fn unfocus_sidebar(&mut self) {
        if self.sidebar.focused {
            self.sidebar.focused = false;
            self.input.reset_prefixes();
            self.request_redraw();
        }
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
            self.sidebar.reveal(&path);
        }
    }

    /// Drops cached listings after files change on disk through Redox.
    pub(crate) fn refresh_sidebar_listings(&mut self) {
        if self.sidebar.visible {
            self.sidebar.refresh();
            self.request_redraw();
        } else {
            self.sidebar.listings.clear();
            self.sidebar.invalidate_rows();
        }
    }

    pub(crate) fn sidebar_root(&self) -> Option<&Path> {
        (self.sidebar.visible && !self.sidebar.root.as_os_str().is_empty())
            .then_some(self.sidebar.root.as_path())
    }

    /// Prepares the rows shown in a tree area `height` rows tall.
    pub(crate) fn sidebar_frame(&mut self, height: usize) -> SidebarFrame<'_> {
        let sidebar = &mut self.sidebar;
        sidebar.ensure_rows();
        sidebar.viewport_rows = height;
        let len = sidebar.rows.len();
        if sidebar.keep_selection_visible && height > 0 {
            let margin = SIDEBAR_SCROLLOFF.min(height.saturating_sub(1) / 2);
            if sidebar.selected < sidebar.scroll + margin {
                sidebar.scroll = sidebar.selected.saturating_sub(margin);
            } else if sidebar.selected + margin >= sidebar.scroll + height {
                sidebar.scroll = sidebar.selected + margin + 1 - height;
            }
        }
        sidebar.scroll = sidebar.scroll.min(len.saturating_sub(height.max(1)));
        SidebarFrame {
            root: &sidebar.root,
            rows: &sidebar.rows,
            scroll: sidebar.scroll,
            selected: sidebar.selected,
            focused: sidebar.focused,
        }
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
            (meta.kind == redox_core::BufferKind::File)
                .then(|| meta.path.clone())
                .flatten()
        })
    }

    pub(crate) fn sidebar_scroll_offset(&self) -> usize {
        self.sidebar.scroll
    }

    /// Opens the selected file or toggles the selected directory.
    fn sidebar_activate_selected(&mut self) {
        let Some(row) = self.sidebar.selected_row() else {
            return;
        };
        if row.is_dir {
            self.sidebar.set_expanded(&row.path, !row.expanded);
            self.sidebar.keep_selection_visible = true;
        } else {
            self.sidebar_open_file(&row.path);
        }
    }

    fn sidebar_expand_selected(&mut self) {
        let Some(row) = self.sidebar.selected_row() else {
            return;
        };
        if !row.is_dir {
            self.sidebar_open_file(&row.path);
        } else if row.expanded {
            let next = self.sidebar.selected + 1;
            if self
                .sidebar
                .rows
                .get(next)
                .is_some_and(|child| child.depth > row.depth)
            {
                self.sidebar.select(next);
            }
        } else {
            self.sidebar.set_expanded(&row.path, true);
            self.sidebar.keep_selection_visible = true;
        }
    }

    fn sidebar_collapse_selected(&mut self) {
        let Some(row) = self.sidebar.selected_row() else {
            return;
        };
        if row.is_dir && row.expanded {
            self.sidebar.set_expanded(&row.path, false);
            self.sidebar.keep_selection_visible = true;
            return;
        }
        let parent = self.sidebar.rows[..self.sidebar.selected]
            .iter()
            .rposition(|candidate| candidate.depth < row.depth);
        if let Some(parent) = parent {
            self.sidebar.select(parent);
        }
    }

    pub(crate) fn sidebar_open_file(&mut self, path: &Path) {
        if self.active_buffer_is_surface() && !self.close_active_surfaces_for_command() {
            self.set_status("cannot return to an editor buffer");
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
                self.unfocus_sidebar();
            }
            Err(error) => self.set_status(format!("open failed: {error}")),
        }
    }

    /// Opens the editable explorer popup in the selected directory.
    fn sidebar_edit_directory(&mut self) {
        let dir = match self.sidebar.selected_row() {
            Some(row) if row.is_dir => row.path,
            Some(row) => row
                .path
                .parent()
                .map_or_else(|| self.sidebar.root.clone(), Path::to_path_buf),
            None => self.sidebar.root.clone(),
        };
        self.unfocus_sidebar();
        match self.open_explorer_at_path(dir) {
            Ok(()) => {
                self.mode = EditorMode::Normal;
                self.clear_status();
            }
            Err(error) => self.set_status(format!("explorer open failed: {error}")),
        }
    }

    /// Handles a key while the sidebar has focus. Navigation keys drive the tree;
    /// commands, the finder, and other global actions still work, while editing
    /// actions are ignored.
    pub(crate) fn handle_sidebar_key(&mut self, event: &Event) -> bool {
        if !self.sidebar_is_focused()
            || self.mode != EditorMode::Normal
            || crate::input::is_mouse_event(event)
            || matches!(event, Event::Paste(_) | Event::Resize { .. })
        {
            return false;
        }
        if !self.input.has_pending_input() {
            let handled = match macro_key_label(event).as_str() {
                "<Enter>" | "o" => {
                    self.sidebar_activate_selected();
                    true
                }
                "l" | "<Right>" => {
                    self.sidebar_expand_selected();
                    true
                }
                "h" | "<Left>" => {
                    self.sidebar_collapse_selected();
                    true
                }
                "H" => {
                    let show = !self.sidebar.show_hidden();
                    self.sidebar.show_hidden = Some(show);
                    self.sidebar.invalidate_rows();
                    self.set_status(if show {
                        "showing hidden files"
                    } else {
                        "hiding hidden files"
                    });
                    true
                }
                "R" => {
                    self.mark_git_repo_statuses_stale();
                    self.set_status("explorer refreshed");
                    true
                }
                "e" => {
                    self.sidebar_edit_directory();
                    true
                }
                "q" => {
                    self.close_sidebar();
                    true
                }
                "<Esc>" => {
                    self.unfocus_sidebar();
                    true
                }
                _ => false,
            };
            if handled {
                self.request_redraw();
                return true;
            }
        }

        let action = map_event_with_context(&mut self.input, EditorMode::Normal, false, event);
        match action {
            InputAction::Motion { motion, count } => {
                let count = count.max(1) as isize;
                match motion {
                    Motion::Down => self.sidebar.move_selection(count),
                    Motion::Up => self.sidebar.move_selection(-count),
                    Motion::FileStart => self.sidebar.select(0),
                    Motion::FileEnd => self.sidebar.select(usize::MAX),
                    Motion::LineNumber => self.sidebar.select(count as usize - 1),
                    _ => {}
                }
            }
            InputAction::ScrollHalfPage { down, count } => {
                let rows = count.map_or(self.sidebar.page_rows(), |count| count as isize);
                self.sidebar.move_selection(if down { rows } else { -rows });
            }
            InputAction::SplitFocusRight => self.unfocus_sidebar(),
            InputAction::SplitFocusDown if self.terminal.is_visible() => {
                self.unfocus_sidebar();
                self.terminal.set_focused(true);
            }
            InputAction::OpenExplorer => self.command_toggle_sidebar(),
            action @ (InputAction::EnterCommand
            | InputAction::OpenFinder
            | InputAction::ToggleDiagnosticsList
            | InputAction::ToggleZen
            | InputAction::RunCommand(_)
            | InputAction::OpenPinnedSlot { .. }
            | InputAction::WriteQuitIfDirty
            | InputAction::TogglePaneZoom
            | InputAction::ToggleUndoTree) => {
                let (width, height) = self.viewport_size();
                self.apply_input(action, width, height);
            }
            _ => {}
        }
        self.request_redraw();
        true
    }

    /// Scrolls the tree under the mouse wheel without moving the selection.
    pub(crate) fn scroll_sidebar(&mut self, rows: isize) {
        self.sidebar.scroll_by(rows);
        self.request_redraw();
    }

    /// Selects tree row `index` from a click; files open and directories toggle.
    pub(crate) fn click_sidebar_row(&mut self, index: usize) {
        if self.mode != EditorMode::Normal {
            let (width, height) = self.viewport_size();
            self.apply_input(InputAction::SetMode(EditorMode::Normal), width, height);
        }
        self.focus_sidebar();
        self.sidebar.ensure_rows();
        if index >= self.sidebar.rows.len() {
            return;
        }
        self.sidebar.select(index);
        self.sidebar.keep_selection_visible = false;
        self.sidebar_activate_selected();
    }

    #[cfg(test)]
    pub(crate) fn sidebar_rows_for_test(&mut self) -> Vec<(usize, String, bool)> {
        self.sidebar.ensure_rows();
        self.sidebar
            .rows
            .iter()
            .map(|row| (row.depth, row.name.clone(), row.expanded))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn sidebar_selected_name_for_test(&mut self) -> Option<String> {
        self.sidebar.selected_row().map(|row| row.name)
    }

    #[cfg(test)]
    pub(crate) fn set_sidebar_root_for_test(&mut self, root: PathBuf) {
        self.sidebar.root = root;
        self.sidebar.refresh();
    }
}
