//! The optional buffer tab bar: one tab per open file buffer, in opening order.

use std::path::{Path, PathBuf};

use redox_core::{BufferId, BufferKind};

use super::EditorState;

/// Rows the tab bar occupies when shown.
pub(crate) const TABLINE_HEIGHT_ROWS: u16 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TabEntry {
    pub(crate) id: BufferId,
    pub(crate) label: String,
    pub(crate) path: Option<PathBuf>,
    pub(crate) active: bool,
    pub(crate) dirty: bool,
    pub(crate) errors: usize,
    pub(crate) warnings: usize,
}

impl EditorState {
    /// Open file buffers in the order they were opened. The empty startup buffer
    /// behind the dashboard is left out.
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
        ids.sort();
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
            self.set_status("cannot return to an editor buffer");
            return;
        }
        self.command_buffer(&format!("#{}", id.get()));
    }

    pub(crate) fn close_tab(&mut self, id: BufferId) {
        self.command_delete_buffer(&format!("#{}", id.get()), false);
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
