//! The optional buffer tab bar: one tab per open file buffer, pinned tabs
//! first, then in opening order unless reordered.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use redox_core::{BufferId, BufferKind};

use super::{EditorState, StatusMessageStyle, status_key};

/// Rows the tab bar occupies when shown.
pub(crate) const TABLINE_HEIGHT_ROWS: u16 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TabEntry {
    pub(crate) id: BufferId,
    pub(crate) label: String,
    pub(crate) path: Option<PathBuf>,
    pub(crate) active: bool,
    pub(crate) pinned: bool,
    pub(crate) dirty: bool,
    pub(crate) errors: usize,
    pub(crate) warnings: usize,
}

/// Tab order, pins, and pointer state that outlive a frame.
#[derive(Debug, Default)]
pub(crate) struct TabState {
    /// Tabs moved by hand, in their order. Tabs not listed follow, by opening order.
    order: Vec<BufferId>,
    pinned: HashSet<BufferId>,
    /// The first tab shown after scrolling the bar, while the active tab is the
    /// one that was active then.
    scroll: Option<(BufferId, usize)>,
    /// The tab being dragged to a new position.
    drag: Option<BufferId>,
    /// A pinned tab waiting for `y` before it closes or is unpinned.
    prompt: Option<(BufferId, TabPrompt)>,
}

/// What `y` does to a pinned tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabPrompt {
    Close,
    Unpin,
}

const TAB_USAGE: &str = "usage: tab <number>, tab pin, or tab close [number]";

impl EditorState {
    /// Open file buffers: pinned tabs first, then the rest, each in opening
    /// order unless moved. The empty startup buffer behind the dashboard is left out.
    pub(crate) fn tab_entries(&self) -> Vec<TabEntry> {
        let mut ids: Vec<BufferId> = self
            .session
            .buffer_ids()
            .filter(|id| {
                self.session
                    .meta(*id)
                    .is_some_and(|meta| meta.kind == BufferKind::File)
                    && !self.is_empty_unnamed_startup_buffer(*id)
            })
            .collect();
        // Surfaces such as the explorer popup sit on top of a file; keep its tab lit.
        let active = ids.first().copied();
        ids.sort_by_key(|id| {
            let moved = self.tabs.order.iter().position(|other| other == id);
            (
                !self.tabs.pinned.contains(id),
                moved.is_none(),
                moved.unwrap_or(0),
                *id,
            )
        });
        let paths: Vec<Option<&Path>> = ids
            .iter()
            .map(|id| self.session.meta(*id).and_then(|meta| meta.path.as_deref()))
            .collect();
        ids.iter()
            .zip(&paths)
            .filter_map(|(id, path)| {
                let meta = self.session.meta(*id)?;
                let label = match path {
                    Some(path) => tab_label(path, &paths),
                    None if meta.display_name.is_empty() => "[No Name]".to_string(),
                    None => meta.display_name.clone(),
                };
                let diagnostics = self.diagnostic_summary_for_buffer(*id);
                Some(TabEntry {
                    id: *id,
                    label,
                    path: meta.path.clone(),
                    active: Some(*id) == active,
                    pinned: self.tabs.pinned.contains(id),
                    dirty: meta.dirty,
                    errors: diagnostics.errors,
                    warnings: diagnostics.warnings,
                })
            })
            .collect()
    }

    /// Rows reserved for the tab bar this frame.
    pub(crate) fn tabline_height(&self) -> u16 {
        if !self.tabline.enabled || self.zen.enabled {
            return 0;
        }
        let count = self
            .session
            .buffer_ids()
            .filter(|id| {
                self.session
                    .meta(*id)
                    .is_some_and(|meta| meta.kind == BufferKind::File)
                    && !self.is_empty_unnamed_startup_buffer(*id)
            })
            .take(2)
            .count();
        let shown = match count {
            0 => false,
            1 => !self.tabline.hide_single_buffer,
            _ => true,
        };
        if shown { TABLINE_HEIGHT_ROWS } else { 0 }
    }

    pub(crate) fn switch_to_tab(&mut self, id: BufferId) {
        if self.session.active_id() == id {
            return;
        }
        if self.active_buffer_is_surface() && !self.close_active_surfaces_for_command() {
            self.set_status_error("cannot return to an editor buffer");
            return;
        }
        self.command_buffer(&format!("#{}", id.get()));
    }

    pub(crate) fn close_tab(&mut self, id: BufferId) {
        self.command_delete_buffer(&format!("#{}", id.get()), false);
    }

    pub(super) fn tab_is_pinned(&self, id: BufferId) -> bool {
        self.tabs.pinned.contains(&id)
    }

    /// `:tab N`: switches to the Nth tab, counting from 1. `:tab close N`
    /// closes it instead.
    pub(super) fn command_tab(&mut self, argument: &str) {
        let argument = argument.trim();
        if let Some(number) = argument.strip_prefix("close!") {
            return self.command_close_tab(number, true);
        }
        if let Some(number) = argument.strip_prefix("close") {
            return self.command_close_tab(number, false);
        }
        let tabs = self.tab_entries();
        let Ok(number) = argument.parse::<usize>() else {
            self.set_status(TAB_USAGE);
            return;
        };
        match number.checked_sub(1).and_then(|index| tabs.get(index)) {
            Some(tab) => {
                let id = tab.id;
                self.switch_to_tab(id);
                self.input.reset_prefixes();
            }
            None if tabs.is_empty() => self.set_status("no tabs are open"),
            None => self.set_status(format!("no tab {number}; {} open", tabs.len())),
        }
    }

    /// `:tab close [N]`: closes the current tab, or the Nth, as `:bd` would; a
    /// pinned tab asks first unless `force`, which also drops unsaved changes.
    pub(super) fn command_close_tab(&mut self, number: &str, force: bool) {
        let tabs = self.tab_entries();
        let number = number.trim();
        let tab = if number.is_empty() {
            tabs.iter().find(|tab| tab.active)
        } else {
            let Ok(number) = number.parse::<usize>() else {
                self.set_status(TAB_USAGE);
                return;
            };
            let tab = number.checked_sub(1).and_then(|index| tabs.get(index));
            if tab.is_none() && !tabs.is_empty() {
                self.set_status(format!("no tab {number}; {} open", tabs.len()));
                return;
            }
            tab
        };
        let Some(tab) = tab else {
            self.set_status("no tab to close");
            return;
        };
        self.command_delete_buffer(&format!("#{}", tab.id.get()), force);
    }

    /// Asks for `y` before closing a pinned tab, as before deleting files.
    pub(super) fn request_tab_close(&mut self, id: BufferId) {
        self.request_tab_prompt(id, TabPrompt::Close);
    }

    /// Asks for `y` before unpinning a tab, from a click on its pin.
    pub(crate) fn request_tab_unpin(&mut self, id: BufferId) {
        self.request_tab_prompt(id, TabPrompt::Unpin);
    }

    fn request_tab_prompt(&mut self, id: BufferId, prompt: TabPrompt) {
        let label = self
            .tab_entries()
            .into_iter()
            .find(|tab| tab.id == id)
            .map_or_else(|| "this tab".to_string(), |tab| tab.label);
        let question = match prompt {
            TabPrompt::Close => "confirm closing pinned tab:",
            TabPrompt::Unpin => "confirm unpinning tab:",
        };
        self.tabs.prompt = Some((id, prompt));
        self.set_status_sticky_lines(vec![
            (question.to_string(), StatusMessageStyle::Normal),
            (format!(" {label}"), StatusMessageStyle::Normal),
            (
                format!("press {}", status_key("y")),
                StatusMessageStyle::Dim,
            ),
        ]);
    }

    pub(crate) fn tab_prompt_is_pending(&self) -> bool {
        self.tabs.prompt.is_some()
    }

    /// Any key but `y` leaves the pinned tab as it is.
    pub(crate) fn cancel_tab_prompt(&mut self) {
        if self.tabs.prompt.take().is_some() {
            self.clear_status();
        }
    }

    pub(super) fn confirm_tab_prompt(&mut self) {
        let Some((id, prompt)) = self.tabs.prompt.take() else {
            return;
        };
        self.clear_status();
        match prompt {
            TabPrompt::Close => {
                // Unpinned only while it closes; closing forgets the saved pin.
                self.tabs.pinned.remove(&id);
                self.command_delete_buffer(&format!("#{}", id.get()), false);
                if self.session.buffer(id).is_some() {
                    // It stayed open, for unsaved changes say, so it stays pinned.
                    self.tabs.pinned.insert(id);
                }
            }
            TabPrompt::Unpin => {
                if let Some(label) = self.set_tab_pinned(id, false) {
                    self.set_status(format!("unpinned {label}"));
                }
            }
        }
    }

    /// `:tab pin`: pins the current tab to the start of the bar, or unpins it.
    pub(super) fn command_toggle_tab_pin(&mut self) {
        let Some(tab) = self.tab_entries().into_iter().find(|tab| tab.active) else {
            self.set_status("no tab to pin");
            return;
        };
        let pin = !tab.pinned;
        if let Some(label) = self.set_tab_pinned(tab.id, pin) {
            let verb = if pin { "pinned" } else { "unpinned" };
            self.set_status(format!("{verb} {label}"));
        }
    }

    /// Pins or unpins `id`, returning its label if it has a tab.
    fn set_tab_pinned(&mut self, id: BufferId, pinned: bool) -> Option<String> {
        let tabs = self.tab_entries();
        let label = tabs.iter().find(|tab| tab.id == id)?.label.clone();
        // Keep the visible order as the starting point for later moves.
        self.tabs.order = tabs.iter().map(|tab| tab.id).collect();
        if pinned {
            self.tabs.pinned.insert(id);
        } else {
            self.tabs.pinned.remove(&id);
        }
        self.save_pinned_tabs();
        self.request_redraw();
        Some(label)
    }

    /// Keeps per-project state for `project` from now on: its pinboard, its
    /// session, and its pinned tabs, which reopen behind the current buffer.
    pub(crate) fn attach_project(&mut self, project: crate::project::Project) {
        self.pinned_files = super::finder::PinnedFilesState::load_for_project(&project);
        let saved = match project.load_pinned_tabs() {
            Ok(saved) => saved,
            Err(error) => {
                self.set_status_error(format!("could not read pinned tabs: {error}"));
                Vec::new()
            }
        };
        self.project = Some(project);
        if !self.tabline.enabled || saved.is_empty() {
            return;
        }
        let previous = self.session.active_id();
        let mut pinned = Vec::new();
        for path in saved.iter().filter(|path| path.is_file()) {
            if let Ok(id) = self.session.open_file(path) {
                self.ensure_buffer_analysis(id);
                pinned.push(id);
            }
        }
        let _ = self.session.activate(previous);
        self.sync_active_pane_view();
        self.tabs.pinned.extend(pinned.iter().copied());
        self.tabs.order = pinned;
        if self.tabs.pinned.len() < saved.len() {
            // Drop pins for files that are gone.
            self.save_pinned_tabs();
        }
    }

    /// Writes the pinned tabs, in order, for the project.
    fn save_pinned_tabs(&mut self) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let pinned: Vec<PathBuf> = self
            .tab_entries()
            .into_iter()
            .filter(|tab| tab.pinned)
            .filter_map(|tab| tab.path)
            .collect();
        if let Err(error) = project.save_pinned_tabs(&pinned) {
            self.set_status_error(format!("could not save pinned tabs: {error}"));
        }
    }

    /// Drops a closed buffer's pin and place in the order.
    pub(super) fn forget_closed_tab(&mut self, id: BufferId) {
        self.tabs.order.retain(|other| *other != id);
        if self.tabs.pinned.remove(&id) {
            self.save_pinned_tabs();
        }
    }

    /// The first tab to draw when the bar was scrolled by hand.
    pub(crate) fn tab_scroll(&self) -> Option<usize> {
        let (active, first) = self.tabs.scroll?;
        (self.session.active_id() == active).then_some(first)
    }

    /// Scrolls the tab bar by `tabs`, starting from the first tab shown.
    pub(crate) fn scroll_tabs(&mut self, first_shown: usize, tabs: isize) {
        let count = self.tab_entries().len();
        let first = first_shown
            .saturating_add_signed(tabs)
            .min(count.saturating_sub(1));
        self.tabs.scroll = Some((self.session.active_id(), first));
        self.request_redraw();
    }

    pub(crate) fn begin_tab_drag(&mut self, id: BufferId) {
        self.tabs.drag = Some(id);
    }

    pub(crate) fn tab_drag(&self) -> Option<BufferId> {
        self.tabs.drag
    }

    pub(crate) fn end_tab_drag(&mut self) {
        self.tabs.drag = None;
    }

    /// Moves `id` to just before `before`, or to the end of its group when
    /// `before` is `None`. Pinned tabs stay among pinned tabs, and the rest
    /// after them.
    pub(crate) fn move_tab(&mut self, id: BufferId, before: Option<BufferId>) {
        let mut order: Vec<BufferId> = self.tab_entries().iter().map(|tab| tab.id).collect();
        let Some(from) = order.iter().position(|other| *other == id) else {
            return;
        };
        order.remove(from);
        let pinned = self.tabs.pinned.contains(&id);
        let group_start = if pinned {
            0
        } else {
            order
                .iter()
                .take_while(|other| self.tabs.pinned.contains(other))
                .count()
        };
        let group_end = if pinned {
            order
                .iter()
                .take_while(|other| self.tabs.pinned.contains(other))
                .count()
        } else {
            order.len()
        };
        let target = before
            .and_then(|before| order.iter().position(|other| *other == before))
            .unwrap_or(group_end)
            .clamp(group_start, group_end);
        order.insert(target, id);
        if target != from {
            self.tabs.order = order;
            if pinned {
                self.save_pinned_tabs();
            }
            self.request_redraw();
        }
    }

    /// `:bn` / `:bp` follow the visible tab order while the tab bar is enabled.
    pub(super) fn cycle_tab(&mut self, forward: bool) -> bool {
        if !self.tabline.enabled {
            return false;
        }
        let tabs = self.tab_entries();
        if tabs.len() <= 1 {
            return false;
        }
        let current = tabs.iter().position(|tab| tab.active).unwrap_or(0);
        let next = if forward {
            (current + 1) % tabs.len()
        } else {
            (current + tabs.len() - 1) % tabs.len()
        };
        let id = tabs[next].id;
        if self.active_buffer_is_surface() && !self.close_active_surfaces_for_command() {
            return false;
        }
        self.sync_active_pane_view();
        let _ = self.session.activate(id);
        self.finish_buffer_switch(id);
        true
    }
}

/// The file name, prefixed by just enough parent directories to tell it apart
/// from other open files with the same name.
fn tab_label(path: &Path, all: &[Option<&Path>]) -> String {
    let Some(file_name) = path.file_name() else {
        return path.to_string_lossy().into_owned();
    };
    let mut label = PathBuf::from(file_name);
    let mut parent = path.parent();
    for _ in 0..3 {
        let duplicate = all
            .iter()
            .flatten()
            .any(|other| *other != path && other.ends_with(&label));
        if !duplicate {
            break;
        }
        let Some(directory) = parent.and_then(Path::file_name) else {
            break;
        };
        label = PathBuf::from(directory).join(label);
        parent = parent.and_then(Path::parent);
    }
    label.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_labels_add_parents_only_for_duplicate_names() {
        let a = Path::new("/p/src/app/mod.rs");
        let b = Path::new("/p/src/ui/mod.rs");
        let c = Path::new("/p/src/main.rs");
        let all = [Some(a), Some(b), Some(c)];
        assert_eq!(tab_label(a, &all), "app/mod.rs");
        assert_eq!(tab_label(b, &all), "ui/mod.rs");
        assert_eq!(tab_label(c, &all), "main.rs");
    }
}
