//! The todo list: every todo comment in the current project, in a popup.
//!
//! A background walk reads the project's files (respecting `.gitignore`) and
//! keeps the todo keywords that sit inside comments, using the same
//! highlighter as the editor. Unsaved buffers are searched as they are now.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use ignore::{WalkBuilder, WalkState};
use redox_core::{BufferKind, Pos};

use super::actions::{backspace_at_cursor, insert_at_cursor, move_cursor_left, move_cursor_right};
use super::{EditorMode, EditorState};
use crate::todo::{TodoKind, find_todo};
use crate::ui::style::SyntaxRole;
use crate::ui::syntax::{
    LineSyntaxSpan, SourceHighlighter, language_for_path, lexical_fallback_line_spans,
    line_spans_for_source,
};

/// Larger files are skipped: generated code and data, not hand-written todos.
const MAX_SCAN_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PREVIEW_BYTES: usize = 2 * 1024 * 1024;

/// One todo comment in the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub path: PathBuf,
    /// The path relative to the project root.
    pub label: String,
    /// Zero-based line and character column of the keyword.
    pub line: usize,
    pub col: usize,
    pub kind: TodoKind,
    /// The keyword as written, without its colon: `FIXME(jack)`.
    pub keyword: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub enum TodoPopupRow {
    File {
        label: String,
        path: PathBuf,
        count: usize,
    },
    Item {
        /// Position among the matching todos.
        index: usize,
        item: Arc<TodoItem>,
    },
    /// Space between one file's todos and the next file.
    Gap,
}

#[derive(Debug, Clone)]
pub struct TodoPreview {
    pub title: String,
    pub lines: Vec<String>,
    pub syntax_spans: Vec<Vec<LineSyntaxSpan>>,
    /// The line holding the todo.
    pub target_line: usize,
}

/// Shares the list's rows and preview, so building one each frame is cheap.
#[derive(Debug, Clone)]
pub struct TodoPopup {
    pub rows: Arc<[TodoPopupRow]>,
    pub selected_row: Option<usize>,
    /// The first row the mouse scrolled to, while it is in charge of the list.
    pub scroll_start: Option<usize>,
    pub query: String,
    pub query_cursor: usize,
    pub kind_filter: Option<TodoKind>,
    /// Todos matching the query, then each kind's share of them.
    pub query_match_count: usize,
    pub kind_counts: Vec<(TodoKind, usize)>,
    pub match_count: usize,
    pub total_count: usize,
    pub scanning: bool,
    pub preview: Option<Arc<TodoPreview>>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct TodoListState {
    query: String,
    query_cursor: usize,
    kind_filter: Option<TodoKind>,
    /// Indices into the project's todos that match the query and kind.
    matches: Vec<usize>,
    rows: Arc<[TodoPopupRow]>,
    /// Index into `matches`.
    selected: usize,
    /// Todos matching the query, whatever their kind.
    query_match_count: usize,
    /// How many todos of each kind match the query, for the kind tabs.
    kind_counts: Vec<(TodoKind, usize)>,
    scroll_start: Option<usize>,
    preview: Option<(PathBuf, Arc<TodoPreview>)>,
}

/// The project's todos and the walk that refreshes them.
#[derive(Debug, Default)]
pub(super) struct TodoIndex {
    items: Vec<Arc<TodoItem>>,
    worker: Option<TodoScanWorker>,
    /// Todos found by the running walk, shown once it finishes.
    pending: Vec<Arc<TodoItem>>,
    /// Whether `items` reflect a finished walk.
    scanned: bool,
}

#[derive(Debug)]
struct TodoScanWorker {
    results: Receiver<TodoScanMessage>,
}

enum TodoScanMessage {
    File(Vec<TodoItem>),
    Done,
}

impl TodoScanWorker {
    fn spawn(root: PathBuf, unsaved: HashMap<PathBuf, String>) -> Self {
        let (sender, results) = mpsc::channel();
        thread::Builder::new()
            .name("redox-todo-scan".to_string())
            .spawn(move || scan_project(&root, &unsaved, &sender))
            .expect("failed to spawn todo scan worker");
        Self { results }
    }
}

fn scan_project(root: &Path, unsaved: &HashMap<PathBuf, String>, sender: &Sender<TodoScanMessage>) {
    for (path, text) in unsaved {
        let items = scan_source(
            path,
            &label_for(path, root),
            text,
            &mut SourceHighlighter::default(),
        );
        if !items.is_empty() && sender.send(TodoScanMessage::File(items)).is_err() {
            return;
        }
    }
    WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .build_parallel()
        .run(|| {
            let mut highlighter = SourceHighlighter::default();
            Box::new(move |entry| {
                let Ok(entry) = entry else {
                    return WalkState::Continue;
                };
                let path = entry.path();
                let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
                if !is_file
                    || unsaved.contains_key(path)
                    || entry
                        .metadata()
                        .is_ok_and(|metadata| metadata.len() > MAX_SCAN_BYTES)
                {
                    return WalkState::Continue;
                }
                let Some(text) = read_text(path) else {
                    return WalkState::Continue;
                };
                let items = scan_source(path, &label_for(path, root), &text, &mut highlighter);
                if !items.is_empty() && sender.send(TodoScanMessage::File(items)).is_err() {
                    return WalkState::Quit;
                }
                WalkState::Continue
            })
        });
    let _ = sender.send(TodoScanMessage::Done);
}

/// The file's text, unless it is binary or not UTF-8.
fn read_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes[..bytes.len().min(8 * 1024)].contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn label_for(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// The todos in `text` that sit inside comments.
fn scan_source(
    path: &Path,
    label: &str,
    text: &str,
    highlighter: &mut SourceHighlighter,
) -> Vec<TodoItem> {
    let candidates = text
        .lines()
        .enumerate()
        .filter(|(_, line)| find_todo(line).is_some())
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Vec::new();
    }
    let parsed =
        language_for_path(Some(path)).and_then(|language| highlighter.line_spans(text, language));
    let mut items = Vec::new();
    for (line_index, line) in candidates {
        let fallback;
        let spans = match &parsed {
            Some(lines) => lines.get(line_index).map_or(&[][..], Vec::as_slice),
            None => {
                fallback = lexical_fallback_line_spans(line);
                &fallback
            }
        };
        for span in spans {
            let SyntaxRole::Todo(kind) = span.role else {
                continue;
            };
            let Some(todo) = line.get(span.start_byte..).and_then(find_todo) else {
                continue;
            };
            let keyword_start = span.start_byte + todo.keyword.start;
            let keyword = &line[keyword_start..span.start_byte + todo.keyword.end];
            items.push(TodoItem {
                path: path.to_path_buf(),
                label: label.to_string(),
                line: line_index,
                col: line[..keyword_start].chars().count(),
                kind,
                keyword: keyword.trim_end_matches(':').to_string(),
                message: line
                    [span.start_byte + todo.message.start..span.start_byte + todo.message.end]
                    .to_string(),
            });
        }
    }
    items
}

impl TodoListState {
    fn selected_item<'a>(&self, items: &'a [Arc<TodoItem>]) -> Option<&'a Arc<TodoItem>> {
        items.get(*self.matches.get(self.selected)?)
    }

    /// Rebuilds the matches and rows, keeping `keep` selected when it still matches.
    fn refresh(&mut self, items: &[Arc<TodoItem>], keep: Option<(PathBuf, usize)>) {
        let terms = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        let query_matches = items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                terms.is_empty() || {
                    let haystack =
                        format!("{} {} {}", item.keyword, item.message, item.label).to_lowercase();
                    terms.iter().all(|term| haystack.contains(term.as_str()))
                }
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        // The kind tabs count what the query matches, so each says what it would show.
        self.query_match_count = query_matches.len();
        self.kind_counts = TodoKind::ALL
            .into_iter()
            .map(|kind| {
                let count = query_matches
                    .iter()
                    .filter(|&&index| items[index].kind == kind)
                    .count();
                (kind, count)
            })
            .filter(|&(kind, count)| count > 0 || self.kind_filter == Some(kind))
            .collect();
        self.matches = query_matches
            .into_iter()
            .filter(|&index| {
                self.kind_filter
                    .is_none_or(|kind| items[index].kind == kind)
            })
            .collect();
        self.selected = keep
            .and_then(|(path, line)| {
                self.matches
                    .iter()
                    .position(|&index| items[index].path == path && items[index].line == line)
            })
            .unwrap_or(0);
        let mut rows = Vec::with_capacity(self.matches.len() * 2);
        for (index, &item_index) in self.matches.iter().enumerate() {
            let item = &items[item_index];
            let new_file = index == 0 || items[self.matches[index - 1]].path != item.path;
            if new_file {
                if index > 0 {
                    rows.push(TodoPopupRow::Gap);
                }
                let count = self.matches[index..]
                    .iter()
                    .take_while(|&&other| items[other].path == item.path)
                    .count();
                rows.push(TodoPopupRow::File {
                    label: item.label.clone(),
                    path: item.path.clone(),
                    count,
                });
            }
            rows.push(TodoPopupRow::Item {
                index,
                item: Arc::clone(item),
            });
        }
        self.rows = rows.into();
        self.scroll_start = None;
    }

    fn selected_row(&self) -> Option<usize> {
        self.rows.iter().position(
            |row| matches!(row, TodoPopupRow::Item { index, .. } if *index == self.selected),
        )
    }

    fn move_selection(&mut self, delta: isize) {
        if self.matches.is_empty() {
            return;
        }
        let last = self.matches.len() as isize - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
        self.scroll_start = None;
    }

    fn cycle_kind(&mut self, items: &[Arc<TodoItem>], forward: bool) {
        // The tabs on show: every kind, then each kind the query matches.
        let kinds = std::iter::once(None)
            .chain(self.kind_counts.iter().map(|&(kind, _)| Some(kind)))
            .collect::<Vec<_>>();
        let position = kinds
            .iter()
            .position(|kind| *kind == self.kind_filter)
            .unwrap_or(0);
        let next = if forward {
            (position + 1) % kinds.len()
        } else {
            (position + kinds.len() - 1) % kinds.len()
        };
        self.kind_filter = kinds[next];
        let keep = self
            .selected_item(items)
            .map(|item| (item.path.clone(), item.line));
        self.refresh(items, keep);
    }

    /// Loads the selected todo's file for the preview, reusing it within one file.
    fn refresh_preview(
        &mut self,
        items: &[Arc<TodoItem>],
        unsaved: impl Fn(&Path) -> Option<String>,
    ) {
        let Some(item) = self.selected_item(items) else {
            self.preview = None;
            return;
        };
        if let Some((path, preview)) = &mut self.preview
            && *path == item.path
        {
            if preview.target_line != item.line {
                Arc::make_mut(preview).target_line = item.line;
            }
            return;
        }
        let text = unsaved(&item.path).or_else(|| {
            let mut text = read_text(&item.path)?;
            if text.len() > MAX_PREVIEW_BYTES {
                text.truncate(text.floor_char_boundary(MAX_PREVIEW_BYTES));
            }
            Some(text)
        });
        let preview = match text {
            Some(text) => {
                let mut lines = text.lines().map(str::to_string).collect::<Vec<_>>();
                if lines.is_empty() {
                    lines.push(String::new());
                }
                TodoPreview {
                    title: item.label.clone(),
                    syntax_spans: line_spans_for_source(&text, language_for_path(Some(&item.path)))
                        .unwrap_or_default(),
                    lines,
                    target_line: item.line,
                }
            }
            None => TodoPreview {
                title: item.label.clone(),
                lines: vec!["<preview unavailable>".to_string()],
                syntax_spans: Vec::new(),
                target_line: 0,
            },
        };
        self.preview = Some((item.path.clone(), Arc::new(preview)));
    }
}

impl EditorState {
    /// Where the todo list searches: the project, else the launch directory.
    fn todo_root(&self) -> PathBuf {
        let root = self
            .project
            .as_ref()
            .map_or(self.session.launch_dir(), |project| project.root());
        fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
    }

    /// Unsaved file buffers, by canonical path, so the list matches what is on screen.
    fn unsaved_file_texts(&self) -> HashMap<PathBuf, String> {
        self.session
            .buffer_ids()
            .filter_map(|id| {
                let meta = self.session.meta(id)?;
                if meta.kind != BufferKind::File || !meta.dirty {
                    return None;
                }
                let path = meta.path.as_ref()?;
                let path = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
                Some((path, self.session.buffer(id)?.to_string()))
            })
            .collect()
    }

    pub fn todo_popup(&self) -> Option<TodoPopup> {
        if self.mode != EditorMode::TodoList {
            return None;
        }
        let list = self.todo_list.as_ref()?;
        Some(TodoPopup {
            rows: Arc::clone(&list.rows),
            selected_row: list.selected_row(),
            scroll_start: list.scroll_start,
            query: list.query.clone(),
            query_cursor: list.query_cursor,
            kind_filter: list.kind_filter,
            query_match_count: list.query_match_count,
            kind_counts: list.kind_counts.clone(),
            match_count: list.matches.len(),
            total_count: self.todo_index.items.len(),
            scanning: self.todo_index.worker.is_some(),
            preview: list
                .preview
                .as_ref()
                .map(|(_, preview)| Arc::clone(preview)),
        })
    }

    pub(super) fn toggle_todo_list(&mut self) {
        if self.mode == EditorMode::TodoList {
            self.close_todo_list();
        } else {
            self.open_todo_list();
        }
    }

    pub(super) fn open_todo_list(&mut self) {
        if self.active_buffer_is_surface()
            || self.perf_visible
            || matches!(self.mode, EditorMode::Command | EditorMode::Search)
        {
            return;
        }
        let root = self.todo_root();
        let unsaved = self.unsaved_file_texts();
        self.todo_index.pending.clear();
        self.todo_index.worker = Some(TodoScanWorker::spawn(root, unsaved));
        let mut list = TodoListState::default();
        list.refresh(&self.todo_index.items, None);
        self.todo_list = Some(list);
        self.refresh_todo_preview();
        self.mode = EditorMode::TodoList;
        self.clear_status();
        self.input.reset_prefixes();
    }

    pub(super) fn close_todo_list(&mut self) {
        self.todo_list = None;
        if self.mode == EditorMode::TodoList {
            self.mode = EditorMode::Normal;
        }
        self.clear_status();
        self.input.reset_prefixes();
    }

    /// Collects the scan's results. Before the first scan finishes they show as they arrive;
    /// later scans replace the list in one go so it does not flicker.
    pub fn poll_todo_scan(&mut self) {
        let Some(worker) = self.todo_index.worker.as_ref() else {
            return;
        };
        let mut found = Vec::new();
        let mut done = false;
        while let Ok(message) = worker.results.try_recv() {
            match message {
                TodoScanMessage::File(items) => found.extend(items.into_iter().map(Arc::new)),
                TodoScanMessage::Done => {
                    done = true;
                    break;
                }
            }
        }
        if found.is_empty() && !done {
            return;
        }
        self.request_redraw();
        let index = &mut self.todo_index;
        index.pending.extend(found);
        if done {
            index.worker = None;
            index.items = std::mem::take(&mut index.pending);
            index.scanned = true;
        } else if !index.scanned {
            index.items.clone_from(&index.pending);
        } else {
            return;
        }
        index
            .items
            .sort_by(|left, right| (&left.label, left.line).cmp(&(&right.label, right.line)));
        let items = &self.todo_index.items;
        if let Some(list) = self.todo_list.as_mut() {
            let keep = list
                .selected_item(items)
                .map(|item| (item.path.clone(), item.line));
            list.refresh(items, keep);
            // The file may have changed since its preview was read.
            list.preview = None;
        }
        self.refresh_todo_preview();
    }

    fn refresh_todo_preview(&mut self) {
        let unsaved = |path: &Path| {
            self.session.buffer_ids().find_map(|id| {
                let meta = self.session.meta(id)?;
                let own = meta.path.as_ref()?;
                (meta.dirty && fs::canonicalize(own).unwrap_or_else(|_| own.clone()) == path)
                    .then(|| self.session.buffer(id).map(ToString::to_string))
                    .flatten()
            })
        };
        if let Some(list) = self.todo_list.as_mut() {
            list.refresh_preview(&self.todo_index.items, unsaved);
        }
    }

    fn edit_todo_query(&mut self, edit: impl FnOnce(&mut String, &mut usize)) {
        let items = &self.todo_index.items;
        if let Some(list) = self.todo_list.as_mut() {
            edit(&mut list.query, &mut list.query_cursor);
            list.refresh(items, None);
        }
        self.refresh_todo_preview();
    }

    pub(super) fn todo_list_insert_text(&mut self, text: &str) {
        self.edit_todo_query(|query, cursor| insert_at_cursor(query, cursor, text));
    }

    pub(super) fn todo_list_backspace(&mut self) {
        self.edit_todo_query(backspace_at_cursor);
    }

    pub(super) fn todo_list_move_query_cursor(&mut self, forward: bool) {
        if let Some(list) = self.todo_list.as_mut() {
            if forward {
                move_cursor_right(&list.query, &mut list.query_cursor);
            } else {
                move_cursor_left(&list.query, &mut list.query_cursor);
            }
        }
    }

    pub(super) fn todo_list_position_query_cursor(&mut self, cursor: usize) {
        if let Some(list) = self.todo_list.as_mut() {
            list.query_cursor = list.query.floor_char_boundary(cursor);
        }
    }

    pub(super) fn todo_list_move_selection(&mut self, delta: isize) {
        if let Some(list) = self.todo_list.as_mut() {
            list.move_selection(delta);
        }
        self.refresh_todo_preview();
    }

    pub(super) fn todo_list_cycle_kind(&mut self, forward: bool) {
        if let Some(list) = self.todo_list.as_mut() {
            list.cycle_kind(&self.todo_index.items, forward);
        }
        self.refresh_todo_preview();
    }

    /// Scrolls the list without moving the selection, as the mouse wheel does.
    pub(super) fn todo_list_scroll(&mut self, rows: isize, visible_rows: usize) {
        let Some(list) = self.todo_list.as_mut() else {
            return;
        };
        let max_start = list.rows.len().saturating_sub(visible_rows);
        let start = list.scroll_start.unwrap_or_else(|| {
            crate::ui::widgets::todos::list_window_start(
                list.rows.len(),
                list.selected_row(),
                visible_rows,
                None,
            )
        });
        list.scroll_start = Some((start as isize + rows).clamp(0, max_start as isize) as usize);
    }

    /// Selects the todo at `index` among the matches, keeping the list where it is.
    pub(super) fn todo_list_select(&mut self, index: usize, scroll_start: Option<usize>) -> bool {
        let Some(list) = self.todo_list.as_mut() else {
            return false;
        };
        if index >= list.matches.len() {
            return false;
        }
        list.selected = index;
        list.scroll_start = scroll_start;
        self.refresh_todo_preview();
        true
    }

    pub(super) fn open_selected_todo(&mut self) {
        let Some(item) = self
            .todo_list
            .as_ref()
            .and_then(|list| list.selected_item(&self.todo_index.items))
            .cloned()
        else {
            return;
        };
        self.close_todo_list();
        self.transient_origin_buffer_id = None;
        self.transient_origin_dir = None;
        let buffer_id = match self.session.open_file(&item.path) {
            Ok(id) => id,
            Err(error) => {
                self.set_status_error(format!("open failed: {error}"));
                return;
            }
        };
        let _ = self.views.entry(buffer_id).or_default();
        self.ensure_buffer_analysis(buffer_id);
        if let Err(error) = self.session.ensure_buffer_fully_loaded(buffer_id) {
            self.set_status_error(format!("open failed: {error}"));
            return;
        }
        let (width, height) = self.viewport_size();
        let text_height = height.saturating_sub(crate::ui::STATUS_BAR_HEIGHT_ROWS);
        let _ = self.with_buffer_view_mut(buffer_id, |buffer, view| {
            view.cursor.cursor = buffer.clamp_pos(Pos::new(item.line, item.col));
            view.cursor.reconcile_after_edit(buffer, width, text_height);
        });
        self.start_jump_highlight(text_height);
    }

    #[cfg(test)]
    pub(crate) fn todo_items_for_test(&self) -> Vec<TodoItem> {
        self.todo_index
            .items
            .iter()
            .map(|item| TodoItem::clone(item))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(name: &str, text: &str) -> Vec<(usize, usize, TodoKind, String, String)> {
        scan_source(
            Path::new(name),
            name,
            text,
            &mut SourceHighlighter::default(),
        )
        .into_iter()
        .map(|item| (item.line, item.col, item.kind, item.keyword, item.message))
        .collect()
    }

    #[test]
    fn only_todos_inside_comments_are_listed() {
        let source = "\
fn main() {
    // TODO: wire this up
    let text = \"FIX: not a comment\";
    /* HACK(jack): temporary */
}
";
        assert_eq!(
            scan("main.rs", source),
            vec![
                (1, 7, TodoKind::Todo, "TODO".into(), "wire this up".into()),
                (
                    3,
                    7,
                    TodoKind::Hack,
                    "HACK(jack)".into(),
                    "temporary".into()
                ),
            ]
        );
    }

    #[test]
    fn files_without_a_grammar_use_lexical_comments() {
        assert_eq!(
            scan(
                "notes.conf",
                "key = value # NOTE: tuned by hand\nTODO: prose\n"
            ),
            vec![(0, 14, TodoKind::Note, "NOTE".into(), "tuned by hand".into())]
        );
    }

    #[test]
    fn the_list_filters_by_query_and_kind_and_groups_by_file() {
        let item = |label: &str, line, kind, message: &str| {
            Arc::new(TodoItem {
                path: PathBuf::from(label),
                label: label.into(),
                line,
                col: 0,
                kind,
                keyword: kind.label().into(),
                message: message.into(),
            })
        };
        let items = vec![
            item("a.rs", 1, TodoKind::Todo, "add tests"),
            item("a.rs", 4, TodoKind::Fix, "leaks memory"),
            item("b.rs", 2, TodoKind::Todo, "rename"),
        ];
        let mut list = TodoListState::default();
        list.refresh(&items, None);
        // Two files, with a gap between them.
        assert_eq!(list.rows.len(), 6);
        assert_eq!(
            list.kind_counts,
            vec![(TodoKind::Fix, 1), (TodoKind::Todo, 2)]
        );
        assert_eq!(list.selected_row(), Some(1));

        list.query = "a.rs".into();
        list.refresh(&items, None);
        assert_eq!(list.matches, vec![0, 1]);

        list.query.clear();
        list.refresh(&items, None);
        list.move_selection(2);
        list.cycle_kind(&items, true);
        assert_eq!(list.kind_filter, Some(TodoKind::Fix));
        assert_eq!(list.matches, vec![1]);
        list.cycle_kind(&items, true);
        assert_eq!(list.kind_filter, Some(TodoKind::Todo));
        assert_eq!(list.matches, vec![0, 2]);
        // Back to every kind: the selection stays on the todo it was on.
        list.move_selection(1);
        list.cycle_kind(&items, true);
        assert_eq!(list.kind_filter, None);
        assert_eq!(list.selected_item(&items), Some(&items[2]));
    }
}
