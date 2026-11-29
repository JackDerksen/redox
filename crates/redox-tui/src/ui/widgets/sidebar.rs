//! Draws the docked project tree from its text.
//!
//! Each line is drawn from its own text, with guides in the indentation and an
//! icon before the name, so the tree takes its new shape as it is edited.

use std::path::Path;

use minui::window::CursorSpec;
use minui::{Color, Window};

use crate::app::state::sidebar::tree::ShapeLine;
use crate::app::state::sidebar::{SIDEBAR_HEADER_ROWS, SidebarSelection};
use crate::app::{EditorMode, EditorState};
use crate::config::SidebarPosition;
use crate::ui::UiStyle;
use crate::ui::helpers::text_width;
use crate::ui::icons::{DIAGNOSTIC_ERROR, DIAGNOSTIC_WARNING, file_icon, folder_icon};
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::popup::clip_text_to_cells;

const EDGE_LEFT: &str = "▏";
const EDGE_RIGHT: &str = "▕";
const MODIFIED_MARKER: &str = "●";
const ERROR_FALLBACK: &str = "!";
const WARNING_FALLBACK: &str = "△";

/// Draws the sidebar into `window`, edge included. Rows past the window's
/// height are skipped, so the caller can draw the tree in parts.
pub(crate) fn draw_sidebar(
    state: &mut EditorState,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<()> {
    let (width, height) = window.get_size();
    if width < 3 || height == 0 {
        return Ok(());
    }
    let current = state.current_editor_file();
    let diagnostics = state.open_file_diagnostics();
    let mode = state.mode;
    let tree_h = height.saturating_sub(SIDEBAR_HEADER_ROWS) as usize;
    // Git lookups need the state, which the frame borrows, so they come first.
    let Some((start, end, paths)) = state.sidebar_frame(tree_h).map(|frame| {
        let end = (frame.scroll + tree_h).min(frame.lines.len());
        let start = frame.scroll.min(end);
        let paths: Vec<_> = frame.lines[start..end]
            .iter()
            .map(|line| line.path.clone())
            .collect();
        (start, end, paths)
    }) else {
        return Ok(());
    };
    let git: Vec<Option<TextStyle>> = paths
        .iter()
        .map(|path| {
            state
                .sidebar_git_status(path)
                .map(|status| style.git.file_status(status))
        })
        .collect();
    let Some(frame) = state.sidebar_frame(tree_h) else {
        return Ok(());
    };

    // The edge glyph sits against the editor side of its cell, so its cell
    // already spaces it from the tree; a gap cell spaces it from the code.
    let (content_x, edge_x, gap_x, edge) = match frame.position {
        SidebarPosition::Left => (0, width - 2, width - 1, EDGE_RIGHT),
        SidebarPosition::Right => (2, 1, 0, EDGE_LEFT),
    };
    let content_w = width - 2;
    let blank = " ".repeat(content_w as usize);
    let gap = TextStyle {
        format: Default::default(),
        ..style.editor_text
    };
    for y in 0..height {
        window.write_str_styled(y, content_x, &blank, style.sidebar.text.into())?;
        window.write_str_styled(y, edge_x, edge, style.sidebar.border.into())?;
        window.write_str_styled(y, gap_x, " ", gap.into())?;
    }

    // Header: the project, and a dot while edits wait for `:w`.
    let marker_w = if frame.modified {
        text_width(MODIFIED_MARKER) + 1
    } else {
        0
    };
    let room = (content_w as usize).saturating_sub(marker_w);
    let mut title = format!(" {}", home_relative(frame.root));
    if text_width(&title) > room
        && let Some(name) = frame.root.file_name()
    {
        title = format!(" {}", name.to_string_lossy());
    }
    let title = clip_text_to_cells(&title, room);
    window.write_str_styled(0, content_x, &title, style.sidebar.title.into())?;
    if frame.modified {
        let x = content_x + text_width(&title) as u16 + 1;
        window.write_str_styled(0, x, MODIFIED_MARKER, style.sidebar.title.into())?;
    }

    let layout = RowLayout {
        x: content_x + 1,
        limit: content_x + content_w,
    };
    for (offset, line) in frame.lines[start..end].iter().enumerate() {
        let index = start + offset;
        let y = SIDEBAR_HEADER_ROWS + offset as u16;
        draw_line(
            window,
            style,
            &layout,
            LineDraw {
                line,
                y,
                selected: frame.focused && index == frame.cursor.line,
                current: !line.is_dir && current.as_deref() == Some(line.path.as_path()),
                git: git.get(offset).copied().flatten(),
                diagnostics: diagnostics.get(&line.path).copied(),
                selection: frame.selection.and_then(|selection| {
                    row_selection(&selection, index, line, style.icons_enabled)
                }),
            },
        )?;
    }

    let cursor_shown = matches!(
        mode,
        EditorMode::Normal
            | EditorMode::Insert
            | EditorMode::Visual
            | EditorMode::VisualLine
            | EditorMode::VisualBlock
    );
    if frame.focused
        && cursor_shown
        && (start..end).contains(&frame.cursor.line)
        && let Some(line) = frame.lines.get(frame.cursor.line)
    {
        let column =
            layout.x as usize + display_column(line, frame.cursor.col, style.icons_enabled);
        if column < layout.limit as usize {
            window.request_cursor(CursorSpec {
                x: column as u16,
                y: SIDEBAR_HEADER_ROWS + (frame.cursor.line - start) as u16,
                visible: true,
            });
        }
    }
    Ok(())
}

/// Where a line's text goes, in window columns.
struct RowLayout {
    x: u16,
    limit: u16,
}

struct LineDraw<'a> {
    line: &'a ShapeLine,
    y: u16,
    selected: bool,
    current: bool,
    git: Option<TextStyle>,
    diagnostics: Option<(usize, usize)>,
    selection: Option<RowSelection>,
}

/// How much of a row a visual selection covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowSelection {
    /// The whole row, as in linewise visual mode.
    Whole,
    /// Display cells from the text's start, end exclusive.
    Cells(usize, usize),
}

/// The display cell of buffer column `col`, counted from the text's start.
/// The icon sits between the indentation and the name.
fn display_column(line: &ShapeLine, col: usize, icons: bool) -> usize {
    if col < line.indent || line.blank {
        return col;
    }
    let before: String = line.name.chars().take(col - line.indent).collect();
    let name_chars = line.name.chars().count();
    let past_name = (col - line.indent).saturating_sub(name_chars);
    line.indent + line.glyph_cells(icons) + text_width(&before) + past_name
}

fn row_selection(
    selection: &SidebarSelection,
    index: usize,
    line: &ShapeLine,
    icons: bool,
) -> Option<RowSelection> {
    if selection.mode == EditorMode::VisualLine {
        return (selection.start.line..=selection.end.line)
            .contains(&index)
            .then_some(RowSelection::Whole);
    }
    let len = line.indent + line.name.chars().count() + usize::from(line.is_dir);
    let (from, to) = selection.columns(index, len)?;
    // A selection from the name's first character takes its icon too.
    let from = if from == line.indent && !line.blank {
        line.indent
    } else {
        display_column(line, from, icons)
    };
    let to = display_column(line, to, icons).max(from + 1);
    Some(RowSelection::Cells(from, to))
}

fn draw_line(
    window: &mut dyn Window,
    style: &UiStyle,
    layout: &RowLayout,
    draw: LineDraw<'_>,
) -> minui::Result<()> {
    let LineDraw {
        line,
        y,
        selected,
        current,
        git,
        diagnostics,
        selection,
    } = draw;
    let sidebar = &style.sidebar;
    let background = if selection == Some(RowSelection::Whole) {
        style.theme.selection_bg
    } else if selected && sidebar.selected.bg != Color::Transparent {
        sidebar.selected.bg
    } else if current && sidebar.current.bg != Color::Transparent {
        sidebar.current.bg
    } else {
        sidebar.text.bg
    };
    let on_row = |text: TextStyle| TextStyle {
        bg: background,
        ..text
    };
    let row_x = layout.x.saturating_sub(1);
    if background != sidebar.text.bg {
        let width = layout.limit.saturating_sub(row_x) as usize;
        window.write_str_styled(y, row_x, &" ".repeat(width), on_row(sidebar.text).into())?;
    }

    let mut writer = RowWriter {
        window,
        y,
        x: layout.x,
        limit: layout.limit,
        origin: layout.x,
        selection: match selection {
            Some(RowSelection::Cells(from, to)) => Some((from, to)),
            _ => None,
        },
        selection_bg: style.theme.selection_bg,
    };
    // Indentation, with the guides at their columns, left to right.
    let mut column = 0;
    for (guide_col, glyph) in &line.guides {
        if *guide_col > column {
            writer.write(&" ".repeat(guide_col - column), on_row(sidebar.text))?;
        }
        writer.write(&glyph.to_string(), on_row(sidebar.guide))?;
        column = guide_col + 1;
    }
    if line.indent > column {
        writer.write(&" ".repeat(line.indent - column), on_row(sidebar.text))?;
    }
    if line.blank {
        return Ok(());
    }

    // Icons stay muted; the name carries git status, then focus and current file.
    let base = if line.hidden() {
        sidebar.hidden
    } else {
        sidebar.text
    };
    let mut name_style = base;
    for (active, role) in [(current, sidebar.current), (selected, sidebar.selected)] {
        if active {
            if role.fg != Color::Transparent {
                name_style.fg = role.fg;
            }
            name_style.format = name_style.format.merge(role.format);
        }
    }
    if let Some(git) = git {
        name_style.fg = git.fg;
    }
    let expanded = line.has_children;
    let glyph = match (line.is_dir, style.icons_enabled) {
        (true, true) => Some(folder_icon(expanded)),
        (true, false) if expanded => Some("▾"),
        (true, false) => Some("▸"),
        (false, true) => Some(file_icon(&line.path)),
        (false, false) => None,
    };
    if let Some(glyph) = glyph {
        writer.write(glyph, on_row(base))?;
        writer.write(" ", on_row(base))?;
    }

    let mut markers: Vec<(String, TextStyle)> = Vec::new();
    if let Some((errors, warnings)) = diagnostics {
        let (icon, count, color) = if errors > 0 {
            (
                if style.icons_enabled {
                    DIAGNOSTIC_ERROR
                } else {
                    ERROR_FALLBACK
                },
                errors,
                style.diagnostic_inline.error.fg,
            )
        } else {
            (
                if style.icons_enabled {
                    DIAGNOSTIC_WARNING
                } else {
                    WARNING_FALLBACK
                },
                warnings,
                style.diagnostic_inline.warning.fg,
            )
        };
        markers.push((format!("{icon}{count}"), TextStyle::new(color, background)));
    }
    let markers_w: usize = markers
        .iter()
        .map(|(text, _)| text_width(text) + 1)
        .sum::<usize>();

    let name_room = (writer.limit as usize)
        .saturating_sub(writer.x as usize)
        .saturating_sub(markers_w);
    let name = clip_text_to_cells(&line.name, name_room);
    writer.write(&name, on_row(name_style))?;
    if line.is_dir && text_width(&name) == text_width(&line.name) {
        writer.write("/", on_row(sidebar.hidden))?;
    }

    let mut x = writer.limit.saturating_sub(markers_w as u16);
    if x > writer.x {
        for (text, colors) in markers {
            writer.window.write_str_styled(y, x, &text, colors.into())?;
            x = x.saturating_add(text_width(&text) as u16 + 1);
        }
    }
    Ok(())
}

/// Writes left to right, clipping at the row's right edge. Cells under a
/// visual selection keep their colour on the selection's background.
struct RowWriter<'a> {
    window: &'a mut dyn Window,
    y: u16,
    x: u16,
    limit: u16,
    /// Column of the text's first cell.
    origin: u16,
    selection: Option<(usize, usize)>,
    selection_bg: Color,
}

impl RowWriter<'_> {
    fn write(&mut self, text: &str, colors: TextStyle) -> minui::Result<()> {
        let Some((from, to)) = self.selection else {
            return self.write_plain(text, colors);
        };
        let selected = TextStyle {
            bg: self.selection_bg,
            ..colors
        };
        for character in text.chars() {
            let cell = (self.x - self.origin) as usize;
            let style = if (from..to).contains(&cell) {
                selected
            } else {
                colors
            };
            self.write_plain(&character.to_string(), style)?;
        }
        Ok(())
    }

    fn write_plain(&mut self, text: &str, colors: TextStyle) -> minui::Result<()> {
        let room = self.limit.saturating_sub(self.x) as usize;
        if room == 0 {
            return Ok(());
        }
        let text = clip_text_to_cells(text, room);
        let width = text_width(&text) as u16;
        self.window
            .write_str_styled(self.y, self.x, &text, colors.into())?;
        self.x = self.x.saturating_add(width);
        Ok(())
    }
}

fn home_relative(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from)
        && let Ok(relative) = path.strip_prefix(&home)
    {
        if relative.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", relative.display());
    }
    path.display().to_string()
}
