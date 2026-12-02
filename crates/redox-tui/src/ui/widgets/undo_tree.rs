//! Draws the undo tree panel: the history graph above, and a preview of the
//! selected change below a rule.

use minui::widgets::WindowView;
use minui::{Color, Result, Style, TabPolicy, Window, cell_width};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::EditorState;
use crate::app::state::{UndoTreeLineRole, UndoTreeLineSpan, UndoTreeSection};
use crate::ui::UiStyle;
use crate::ui::icons::UNDO_TREE;
use crate::ui::render::LineViewport;
use crate::ui::style::UndoTreeStyle;
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::panel::{
    PanelContent, PanelSide, PanelStyle, draw_panel_frame, draw_panel_rule, draw_panel_title,
    panel_content,
};
use crate::ui::widgets::popup::clip_text_to_cells;

// Credit to https://github.com/mbbill/undotree for the inspiration here.

const UNDO_TREE_TAB_POLICY: TabPolicy = TabPolicy::Fixed(4);
const PREVIEW_HEADER_ROWS: usize = 2;
/// Rows above the tree: the title.
pub const UNDO_TREE_HEADER_ROWS: u16 = 1;
const UNDO_TREE_TITLE: &str = "Undo tree";
const PREVIEW_CONTENT_COL: u16 = 4;
/// The tree keeps at least this many rows before the preview takes any.
const MIN_TREE_ROWS: u16 = 4;

pub(crate) fn undo_tree_preview_content_width(width: usize) -> usize {
    width.saturating_sub(PREVIEW_CONTENT_COL as usize + 1)
}

/// Where the panel's sections sit, in the panel's own rows and columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UndoTreePanelLayout {
    pub(crate) content: PanelContent,
    pub(crate) tree_top: u16,
    pub(crate) tree_rows: u16,
    /// The preview's first row; a rule sits just above it.
    pub(crate) preview_top: u16,
    /// No rows when the panel is too short to show a preview.
    pub(crate) preview_rows: u16,
}

impl UndoTreePanelLayout {
    /// The section on panel row `row`. The rule belongs to the preview.
    pub(crate) fn section_at(&self, row: u16) -> UndoTreeSection {
        if row < self.tree_top {
            UndoTreeSection::Header
        } else if row < self.tree_top + self.tree_rows || self.preview_rows == 0 {
            UndoTreeSection::Tree
        } else {
            UndoTreeSection::Preview
        }
    }
}

/// Splits a `width` × `height` panel into its title, tree, and preview.
pub(crate) fn undo_tree_panel_layout(
    width: u16,
    height: u16,
    side: PanelSide,
    style: &UndoTreeStyle,
) -> UndoTreePanelLayout {
    let content = panel_content(width, side);
    let body = height.saturating_sub(UNDO_TREE_HEADER_ROWS);
    let share = (u32::from(body) * u32::from(style.preview_height_percent) / 100) as u16;
    let preview = share.clamp(
        style.preview_min_height,
        style.preview_max_height.max(style.preview_min_height),
    );
    let (tree_rows, preview_rows) = if body >= preview + 1 + MIN_TREE_ROWS {
        (body - preview - 1, preview)
    } else {
        (body, 0)
    };
    UndoTreePanelLayout {
        content,
        tree_top: UNDO_TREE_HEADER_ROWS,
        tree_rows,
        preview_top: UNDO_TREE_HEADER_ROWS + tree_rows + 1,
        preview_rows,
    }
}

/// Draws the panel into `window`, its frame included.
pub(crate) fn draw_undo_tree_panel(
    state: &mut EditorState,
    style: &UiStyle,
    window: &mut dyn Window,
) -> Result<()> {
    let (width, height) = window.get_size();
    let side = state.undo_tree_side();
    let colors = style.undo_tree;
    let layout = undo_tree_panel_layout(width, height, side, &colors);
    let Some(frame) = state.undo_tree_frame(layout) else {
        return Ok(());
    };
    let panel = PanelStyle {
        surface: colors.text,
        border: colors.border,
        gap: TextStyle {
            format: Default::default(),
            ..style.editor_text
        },
    };
    let Some(content) = draw_panel_frame(window, &panel, side)? else {
        return Ok(());
    };

    // Header: what the panel is, then the file whose history it shows.
    let title = if style.icons_enabled {
        format!(" {UNDO_TREE} {UNDO_TREE_TITLE}")
    } else {
        format!(" {UNDO_TREE_TITLE}")
    };
    let room = content.width as usize;
    let title_w = draw_panel_title(window, content, 0, &title, room, colors.title)?;
    if !frame.title.is_empty() && title_w + 3 < room {
        let file = format!(" · {}", frame.title);
        let x = content.x + title_w as u16;
        draw_panel_title(
            window,
            PanelContent {
                x,
                width: content.width - title_w as u16,
            },
            0,
            &file,
            room - title_w,
            colors.timestamp,
        )?;
    }

    let mut tree = WindowView {
        window: &mut *window,
        x_offset: content.x,
        y_offset: layout.tree_top,
        scroll_x: 0,
        scroll_y: 0,
        width: content.width,
        height: layout.tree_rows,
    };
    draw_undo_tree_lines(
        &mut tree,
        content.width,
        colors,
        &frame.tree_lines,
        &frame.line_spans,
        (frame.tree_first_line, frame.selected_line),
        frame.focused,
    )?;

    if layout.preview_rows > 0 {
        draw_panel_rule(window, content, layout.preview_top - 1, colors.border)?;
        let mut preview = WindowView {
            window: &mut *window,
            x_offset: content.x,
            y_offset: layout.preview_top,
            scroll_x: 0,
            scroll_y: 0,
            width: content.width,
            height: layout.preview_rows,
        };
        draw_undo_tree_preview_lines(
            &mut preview,
            content.width,
            frame.preview_scroll_x,
            colors,
            &frame.preview_lines,
            (frame.preview_first_line, frame.preview_separator_row),
        )?;
    }
    Ok(())
}

pub fn draw_undo_tree_lines(
    window: &mut dyn Window,
    width: u16,
    style: UndoTreeStyle,
    lines: &[String],
    line_spans: &[Vec<UndoTreeLineSpan>],
    (first_line, selected_line): (usize, usize),
    focused: bool,
) -> Result<()> {
    for (row, line) in lines.iter().enumerate() {
        let is_selected = first_line.saturating_add(row) == selected_line;
        let spans = line_spans
            .get(first_line.saturating_add(row))
            .map(Vec::as_slice)
            .unwrap_or_default();
        draw_undo_tree_line(
            window,
            width,
            row as u16,
            line,
            spans,
            style,
            (is_selected, focused),
        )?;
    }
    Ok(())
}

pub fn draw_undo_tree_preview_lines(
    window: &mut dyn Window,
    width: u16,
    scroll_x: usize,
    style: UndoTreeStyle,
    lines: &[String],
    (first_line, separator_row): (usize, Option<usize>),
) -> Result<()> {
    for (row, line) in lines.iter().enumerate() {
        draw_preview_line(
            window,
            width,
            scroll_x,
            (row, first_line + row),
            line,
            style,
            separator_row,
        )?;
    }
    Ok(())
}

fn draw_undo_tree_line(
    window: &mut dyn Window,
    width: u16,
    row: u16,
    line: &str,
    spans: &[UndoTreeLineSpan],
    style: UndoTreeStyle,
    (is_selected, focused): (bool, bool),
) -> Result<()> {
    let bg = if is_selected {
        style.selected.bg
    } else {
        style.text.bg
    };
    fill_row(
        window,
        width,
        row,
        style.text.with_colors(style.text.fg, bg),
    )?;

    let line = clip_text_to_cells(line, width as usize);
    let mut col = 0u16;
    for (byte_idx, ch) in line.char_indices() {
        let role = spans
            .iter()
            .find(|span| span.range.contains(&byte_idx))
            .map(|span| span.role);
        let colors = match role {
            Some(UndoTreeLineRole::Timestamp) => with_bg(style.timestamp, bg),
            Some(UndoTreeLineRole::Edge) => with_bg(style.edge, bg),
            Some(UndoTreeLineRole::RedoMarker) => with_bg(style.redo_marker, bg),
            Some(UndoTreeLineRole::NodeLabel) => with_bg(style.node_label, bg),
            Some(UndoTreeLineRole::SelectedIndicator) => with_bg(style.selected_indicator, bg),
            Some(UndoTreeLineRole::Node) => with_bg(style.node, bg),
            None => with_bg(style.text, bg),
        };
        let colors = if is_selected {
            colors.selected(style.selected)
        } else {
            colors
        };
        col = write_grapheme(window, width, row, col, &ch.to_string(), colors)?;
    }
    // The bar marks where keys move the selection, so only with focus.
    if is_selected && focused && width > 0 {
        window.write_str_styled(
            row,
            0,
            "▎",
            with_bg(style.selected_indicator, bg)
                .selected(style.selected)
                .into(),
        )?;
    }
    Ok(())
}

fn draw_preview_line(
    window: &mut dyn Window,
    width: u16,
    scroll_x: usize,
    (row, source_row): (usize, usize),
    line: &str,
    style: UndoTreeStyle,
    separator_row: Option<usize>,
) -> Result<()> {
    let row_u16 = row as u16;
    fill_row(window, width, row_u16, style.preview_text)?;
    let marker = if separator_row
        .is_some_and(|separator| source_row >= PREVIEW_HEADER_ROWS && source_row < separator)
    {
        Some(("− ", style.preview_deleted))
    } else if separator_row.is_some_and(|separator| source_row > separator) {
        Some(("+ ", style.preview_inserted))
    } else {
        None
    };
    let colors = if source_row == 0 {
        style.preview_title
    } else if source_row == 1 {
        style.preview_label
    } else if separator_row == Some(source_row) {
        style.preview_separator
    } else if let Some((_, colors)) = marker {
        colors
    } else if line == "No changes to preview." {
        style.preview_dim
    } else {
        style.preview_text
    };
    let column = if let Some((marker, colors)) = marker {
        write_preview_text(
            window,
            LineViewport {
                row: row_u16,
                column: 2,
                scroll_x: 0,
                width: width.saturating_sub(2).min(2) as usize,
            },
            marker,
            colors.into(),
        )?;
        PREVIEW_CONTENT_COL
    } else {
        2
    };
    let clipped = write_preview_text(
        window,
        LineViewport {
            row: row_u16,
            column,
            scroll_x: if marker.is_some() { scroll_x } else { 0 },
            width: if marker.is_some() {
                undo_tree_preview_content_width(width as usize)
            } else {
                width.saturating_sub(column + 1) as usize
            },
        },
        line,
        colors.into(),
    )?;
    if clipped && width > column {
        window.write_str_styled(row_u16, width - 1, "›", style.preview_dim.into())?;
    }
    Ok(())
}

fn write_preview_text(
    window: &mut dyn Window,
    viewport: LineViewport,
    text: &str,
    style: Style,
) -> Result<bool> {
    let LineViewport {
        row,
        column,
        scroll_x,
        width,
    } = viewport;
    let mut cell = 0usize;
    let visible_end = scroll_x.saturating_add(width);
    for grapheme in text.graphemes(true) {
        let start = cell;
        cell = cell.saturating_add((cell_width(grapheme, UNDO_TREE_TAB_POLICY) as usize).max(1));
        if cell <= scroll_x {
            continue;
        }
        if start >= visible_end {
            return Ok(true);
        }
        let column = column.saturating_add(start.saturating_sub(scroll_x) as u16);
        if grapheme == "\t" || start < scroll_x || cell > visible_end {
            let padding = cell.min(visible_end) - start.max(scroll_x);
            window.write_str_styled(row, column, &" ".repeat(padding), style)?;
            if cell > visible_end {
                return Ok(true);
            }
        } else {
            window.write_str_styled(row, column, grapheme, style)?;
        }
    }
    Ok(false)
}

fn write_grapheme(
    window: &mut dyn Window,
    width_limit: u16,
    row: u16,
    col: u16,
    grapheme: &str,
    colors: TextStyle,
) -> Result<u16> {
    let width = (cell_width(grapheme, UNDO_TREE_TAB_POLICY) as u16).max(1);
    if col.saturating_add(width) > width_limit {
        return Ok(width_limit);
    }
    window.write_str_styled(row, col, grapheme, colors.into())?;
    Ok(col.saturating_add(width))
}

fn fill_row(window: &mut dyn Window, width: u16, row: u16, colors: TextStyle) -> Result<()> {
    if width == 0 {
        return Ok(());
    }
    window.write_str_styled(row, 0, &" ".repeat(width as usize), colors.into())
}

fn with_bg(colors: TextStyle, bg: Color) -> TextStyle {
    colors.with_colors(colors.fg, bg)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::tests::TestWindow;

    #[test]
    fn narrow_preview_keeps_semantic_colours() {
        let style = UndoTreeStyle::default();
        let lines = [
            "Original state".to_string(),
            String::new(),
            "No changes to preview.".to_string(),
        ];
        let mut window = TestWindow::new(4, lines.len() as u16);

        draw_undo_tree_preview_lines(&mut window, 4, 0, style, &lines, (0, None))
            .expect("preview should render");

        assert_eq!(
            window.styles[0][2].colors,
            Some(style.preview_title.colors())
        );
        assert_eq!(window.styles[2][2].colors, Some(style.preview_dim.colors()));
        assert_eq!(window.row_text(0), "  O›");
    }

    #[test]
    fn preview_diff_lines_use_explicit_separator_colours() {
        let style = UndoTreeStyle {
            preview_separator: TextStyle::new(Color::Yellow, Color::Blue),
            ..UndoTreeStyle::default()
        };
        let lines = [
            "Change 12".to_string(),
            "Before · line 1".to_string(),
            "context".to_string(),
            "old".to_string(),
            "After · line 1".to_string(),
            "new".to_string(),
        ];
        let mut window = TestWindow::new(12, lines.len() as u16);

        assert_ne!(style.preview_deleted, style.preview_text);
        for (first_line, scroll_x) in [(0, 0), (2, 0), (4, 0), (5, 0), (2, 1)] {
            draw_undo_tree_preview_lines(
                &mut window,
                12,
                scroll_x,
                style,
                &lines[first_line..],
                (first_line, Some(4)),
            )
            .expect("preview should render");
            for (source_row, color) in [
                (2, style.preview_deleted),
                (3, style.preview_deleted),
                (4, style.preview_separator),
                (5, style.preview_inserted),
            ] {
                if source_row >= first_line {
                    assert_eq!(
                        window.styles[source_row - first_line][2].colors,
                        Some(color.colors())
                    );
                }
            }
            if first_line <= 3 {
                assert_eq!(
                    window.row_text((3 - first_line) as u16).chars().nth(2),
                    Some('−')
                );
            }
            if first_line <= 5 {
                assert_eq!(
                    window.row_text((5 - first_line) as u16).chars().nth(2),
                    Some('+')
                );
            }
        }
    }
}
