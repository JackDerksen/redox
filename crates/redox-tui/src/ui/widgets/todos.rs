//! The todo list popup: todos grouped by file, a query row, and a preview of the selected one.

use std::path::Path;

use minui::widgets::WindowView;
use minui::{Color, Style, Window, window::CursorSpec};

use crate::app::{TodoItem, TodoPopup, TodoPopupRow, TodoPreview};
use crate::ui::UiStyle;
use crate::ui::helpers::{clip_text_right_to_cells, text_width};
use crate::ui::icons::{PREFIX_WIDTH, PopupKind, file_icon, popup_title};
use crate::ui::render::LineViewport;
use crate::ui::syntax::draw_line_with_syntax;
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::finder::{
    PREVIEW_THRESHOLD_COLS, compute_finder_popup_layout, draw_preview_frame, draw_query_prompt,
    finder_input_cursor_offset, finder_input_view, match_counter, preview_gutter,
};
use crate::ui::widgets::popup::{
    MousePopup, MouseRect, MouseScroll, MouseTarget, PopupChrome, PopupMouseLayout,
    clip_text_to_cells, draw_empty_state, draw_list_row_background, draw_popup_frame_at,
    draw_popup_scrollbar, popup_inner_size, popup_window_view,
};

const TITLE: &str = "Todos";
const GUIDE: &str = "│";
const ALL_TAB: &str = "All";
/// The kind tabs and a blank row sit above the list.
const LIST_HEADER_ROWS: u16 = 2;
const TAB_COL: u16 = 1;
const GUIDE_COL: u16 = 1;
const PILL_COL: u16 = 3;
/// The longest kind label with a space either side.
const PILL_WIDTH: u16 = 6;
const NO_MESSAGE: &str = "(no message)";

/// How many list rows fit in a list frame `outer_height` rows tall.
pub(crate) fn visible_list_rows(outer_height: u16) -> usize {
    usize::from(outer_height.saturating_sub(2 + LIST_HEADER_ROWS))
}

/// The first list row to show, keeping the selection in view unless the mouse scrolled.
pub(crate) fn list_window_start(
    row_count: usize,
    selected_row: Option<usize>,
    visible_rows: usize,
    scroll_start: Option<usize>,
) -> usize {
    let max_start = row_count.saturating_sub(visible_rows);
    if let Some(start) = scroll_start {
        return start.min(max_start);
    }
    let Some(selected) = selected_row else {
        return 0;
    };
    // Show the selection's file heading too when it sits just above.
    selected
        .saturating_sub(visible_rows.saturating_sub(1).min(visible_rows / 2))
        .min(max_start)
}

pub(crate) fn draw_todo_popup(
    popup: &TodoPopup,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<PopupMouseLayout> {
    let mut mouse = PopupMouseLayout::new(MousePopup::Todos);
    let (term_w, term_h) = window.get_size();
    let (inner_w, inner_h) = popup_inner_size(
        term_w,
        term_h,
        style.finder.width_percent,
        style.finder.height_percent,
        style.finder.min_width,
        style.finder.min_height,
    );
    let show_preview = term_w >= PREVIEW_THRESHOLD_COLS && inner_w >= 64;
    let layout = compute_finder_popup_layout(term_w, term_h, inner_w, inner_h, show_preview);

    let list_layout = draw_popup_frame_at(
        window,
        layout.results.x,
        layout.results.y,
        layout.results.inner_w,
        layout.results.inner_h,
        "",
        PopupChrome::finder(style),
    )?;
    mouse.add_frame(list_layout);
    mouse.scrolls.push((list_layout.into(), MouseScroll::List));
    let mut list_view = popup_window_view(window, list_layout);
    draw_kind_tabs(&mut list_view, popup, style)?;
    let visible_rows = visible_list_rows(list_layout.outer_h());
    let start = list_window_start(
        popup.rows.len(),
        popup.selected_row,
        visible_rows,
        popup.scroll_start,
    );
    if popup.rows.is_empty() {
        let label = if popup.scanning && popup.total_count == 0 {
            "Searching…"
        } else if popup.total_count == 0 {
            "No todos"
        } else {
            "No matches"
        };
        draw_empty_state(&mut list_view, LIST_HEADER_ROWS, label, style)?;
    }
    for (offset, row) in popup.rows.iter().skip(start).take(visible_rows).enumerate() {
        let row_index = start + offset;
        let screen_row = offset as u16 + LIST_HEADER_ROWS;
        let selected = popup.selected_row == Some(row_index);
        // A file's heading selects its first todo.
        let target = match row {
            TodoPopupRow::Item { index, item } => Some((*index, item)),
            TodoPopupRow::File { .. } => match popup.rows.get(row_index + 1) {
                Some(TodoPopupRow::Item { index, item }) => Some((*index, item)),
                _ => None,
            },
            TodoPopupRow::Gap => None,
        };
        if let Some((index, item)) = target {
            mouse.add_row(
                list_layout,
                screen_row,
                MouseTarget::Entry {
                    index,
                    identity: format!("{}:{}", item.path.display(), item.line),
                },
            );
        }
        match row {
            TodoPopupRow::File { label, path, count } => {
                draw_file_row(&mut list_view, screen_row, label, path, *count, style)?;
            }
            TodoPopupRow::Item { item, .. } => {
                draw_item_row(&mut list_view, screen_row, item, selected, style)?;
            }
            TodoPopupRow::Gap => {}
        }
    }
    draw_popup_scrollbar(
        window,
        list_layout,
        (LIST_HEADER_ROWS, visible_rows as u16),
        (start, visible_rows, popup.rows.len()),
        style,
    )?;

    if let Some(preview_frame) = layout.preview {
        let title = popup.preview.as_ref().map_or_else(
            || crate::ui::widgets::finder::PREVIEW_TITLE.to_owned(),
            |preview| format!("{}:{}", preview.title, preview.target_line + 1),
        );
        let preview_layout = draw_preview_frame(window, preview_frame, &title, style)?;
        mouse.add_frame(preview_layout);
        if let Some(preview) = &popup.preview {
            let mut preview_view = popup_window_view(window, preview_layout);
            draw_preview(&mut preview_view, preview, style)?;
        }
    }

    let query_layout = draw_popup_frame_at(
        window,
        layout.query.x,
        layout.query.y,
        layout.query.inner_w,
        layout.query.inner_h,
        &popup_title(PopupKind::Todos, TITLE, style.icons_enabled),
        PopupChrome::finder_query(style),
    )?;
    mouse.add_frame(query_layout);
    let mut query_view = popup_window_view(window, query_layout);
    let input_col = draw_query_prompt(&mut query_view, style)?;
    let counter = match_counter(popup.match_count, popup.total_count);
    let counter_w = text_width(&counter) as u16 + 1;
    let fits_counter = input_col + counter_w + 5 <= query_view.width;
    if fits_counter {
        query_view.write_str_styled(
            0,
            query_view.width - counter_w,
            &counter,
            style.finder.dim.into(),
        )?;
    }
    let input_w = query_view
        .width
        .saturating_sub(if fits_counter { counter_w } else { 0 })
        .saturating_sub(input_col + 1)
        .max(1) as usize;
    let visible_query = finder_input_view(&popup.query, popup.query_cursor, input_w);
    query_view.write_str_styled(0, input_col, &visible_query, style.command_line.text.into())?;
    let cursor_offset = finder_input_cursor_offset(&popup.query, popup.query_cursor, input_w);
    let cursor = popup.query.floor_char_boundary(popup.query_cursor);
    let start_byte = cursor
        .saturating_sub(clip_text_right_to_cells(&popup.query[..cursor], cursor_offset).len());
    mouse.add_input(
        MouseRect {
            x: query_layout.x + 1 + input_col,
            y: query_layout.y + 1,
            width: input_w.min(u16::MAX as usize) as u16,
            height: 1,
        },
        &visible_query,
        start_byte,
    );
    window.request_cursor(CursorSpec {
        x: query_layout.x + 1 + input_col + cursor_offset as u16,
        y: query_layout.y + 1,
        visible: true,
    });
    Ok(mouse)
}

/// Tabs for every kind, then each kind the query matches, with the active one filled in.
fn draw_kind_tabs(
    view: &mut WindowView<'_>,
    popup: &TodoPopup,
    style: &UiStyle,
) -> minui::Result<()> {
    let tabs = std::iter::once((None, popup.query_match_count)).chain(
        popup
            .kind_counts
            .iter()
            .map(|&(kind, count)| (Some(kind), count)),
    );
    let tabs = tabs
        .map(|(kind, count)| {
            let label = format!(" {} {count} ", kind.map_or(ALL_TAB, |kind| kind.label()));
            (kind, label)
        })
        .collect::<Vec<_>>();
    // Each tab's padding separates it from the next. When they overflow, drop tabs from the
    // left until the active one fits.
    let active = tabs
        .iter()
        .position(|(kind, _)| *kind == popup.kind_filter)
        .unwrap_or(0);
    let available = view.width.saturating_sub(TAB_COL) as usize;
    let first = (0..=active)
        .find(|&first| {
            tabs[first..=active]
                .iter()
                .map(|(_, label)| text_width(label))
                .sum::<usize>()
                <= available
        })
        .unwrap_or(active);
    let inactive = style
        .finder
        .dim
        .with_colors(style.finder.dim.fg, Color::Transparent);
    let mut col = TAB_COL;
    for (kind, label) in &tabs[first..] {
        let width = text_width(label) as u16;
        if col + width > view.width {
            break;
        }
        let tab_style = match *kind {
            kind if kind != popup.kind_filter => inactive,
            Some(kind) => style.syntax.todo_badge(kind),
            None => TextStyle::new(style.theme.black, style.theme.light_gray).bold(),
        };
        view.write_str_styled(0, col, label, tab_style.into())?;
        col += width;
    }
    Ok(())
}

fn draw_file_row(
    view: &mut WindowView<'_>,
    row: u16,
    label: &str,
    path: &Path,
    count: usize,
    style: &UiStyle,
) -> minui::Result<()> {
    let mut col = GUIDE_COL;
    if style.icons_enabled {
        view.write_str_styled(row, col, file_icon(path), style.finder.dim.into())?;
        col += PREFIX_WIDTH;
    }
    let count = format!(" {count} ");
    let count_w = text_width(&count) as u16;
    let label = clip_text_to_cells(label, view.width.saturating_sub(col + count_w + 2) as usize);
    // The directory is quieter than the file name.
    let split = label
        .rfind(std::path::is_separator)
        .map_or(0, |index| index + 1);
    let (directory, name) = label.split_at(split);
    view.write_str_styled(row, col, directory, style.finder.dim.into())?;
    col += text_width(directory) as u16;
    view.write_str_styled(row, col, name, style.finder.text.bold().into())?;
    col += text_width(name) as u16 + 1;
    let count_style = TextStyle::new(style.finder.dim.fg, style.theme.dark_gray);
    view.write_str_styled(row, col, &count, count_style.into())
}

fn draw_item_row(
    view: &mut WindowView<'_>,
    row: u16,
    item: &TodoItem,
    selected: bool,
    style: &UiStyle,
) -> minui::Result<()> {
    let base = draw_list_row_background(view, row, selected, true, style)?;
    let dim = style.finder.dim.with_colors(style.finder.dim.fg, base.bg);
    let guide = TextStyle::new(style.theme.mid_gray, base.bg);
    view.write_str_styled(row, GUIDE_COL, GUIDE, guide.into())?;
    let pill = format!(
        " {:<width$} ",
        item.kind.label(),
        width = PILL_WIDTH as usize - 2
    );
    view.write_str_styled(
        row,
        PILL_COL,
        &pill,
        style.syntax.todo_badge(item.kind).into(),
    )?;

    let line = (item.line + 1).to_string();
    let line_w = text_width(&line) as u16 + 1;
    let message_col = PILL_COL + PILL_WIDTH + 1;
    let message_w = view.width.saturating_sub(message_col + line_w + 1) as usize;
    let (message, message_style) = if item.message.is_empty() {
        (NO_MESSAGE, dim)
    } else {
        (item.message.as_str(), base)
    };
    view.write_str_styled(
        row,
        message_col,
        &clip_text_to_cells(message, message_w),
        Style::from(message_style),
    )?;
    if message_col + line_w < view.width {
        view.write_str_styled(row, view.width - line_w, &line, dim.into())?;
    }
    Ok(())
}

fn draw_preview(
    view: &mut WindowView<'_>,
    preview: &TodoPreview,
    style: &UiStyle,
) -> minui::Result<()> {
    let visible_rows = view.height as usize;
    // The todo sits a third of the way down, with what leads up to it above.
    let first_line = preview
        .target_line
        .saturating_sub(visible_rows / 3)
        .min(preview.lines.len().saturating_sub(visible_rows));
    let last_line = (first_line + visible_rows).min(preview.lines.len());
    let gutter = preview_gutter(last_line);
    let text_col = gutter.text_col;
    let width = view.width.saturating_sub(text_col + 1) as usize;
    // The todo's line sits on a band, like the selection in the list.
    let band = style.finder.selected.bg;
    let mut band_style = *style;
    for (_, role) in band_style.syntax_roles_mut() {
        if role.bg == style.theme.bg {
            role.bg = band;
        }
    }
    for (offset, line) in preview.lines[first_line..last_line].iter().enumerate() {
        let line_index = first_line + offset;
        let row = offset as u16;
        let is_target = line_index == preview.target_line;
        let (number_style, line_style, text) = if is_target {
            let text = style.finder.text.with_colors(style.finder.text.fg, band);
            view.write_str_styled(row, 0, &" ".repeat(view.width as usize), text.into())?;
            (style.gutter_current_line_number, &band_style, text)
        } else {
            (style.gutter_line_number, style, style.finder.text)
        };
        let number_bg = if is_target { band } else { Color::Transparent };
        gutter.draw_number(
            view,
            row,
            line_index,
            number_style.with_colors(number_style.fg, number_bg),
        )?;
        draw_line_with_syntax(
            view,
            LineViewport {
                row,
                column: text_col,
                scroll_x: 0,
                width,
            },
            line,
            text,
            None,
            line_style,
            preview
                .syntax_spans
                .get(line_index)
                .map_or(&[], Vec::as_slice),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TestWindow;
    use crate::todo::TodoKind;

    #[test]
    fn the_window_keeps_the_selection_in_view() {
        assert_eq!(list_window_start(5, Some(4), 10, None), 0);
        assert_eq!(list_window_start(30, Some(1), 10, None), 0);
        assert_eq!(list_window_start(30, Some(20), 10, None), 15);
        assert_eq!(list_window_start(30, Some(29), 10, None), 20);
        assert_eq!(list_window_start(30, Some(29), 10, Some(3)), 3);
        assert_eq!(list_window_start(30, None, 10, Some(25)), 20);
    }

    #[test]
    fn the_active_kind_tab_stays_in_view_when_tabs_overflow() {
        let popup = TodoPopup {
            rows: Vec::new().into(),
            selected_row: None,
            scroll_start: None,
            query: String::new(),
            query_cursor: 0,
            kind_filter: Some(TodoKind::Test),
            query_match_count: 70,
            kind_counts: TodoKind::ALL.into_iter().map(|kind| (kind, 10)).collect(),
            match_count: 10,
            total_count: 70,
            scanning: false,
            preview: None,
        };
        let mut window = TestWindow::new(80, 30);
        let mouse = draw_todo_popup(&popup, &UiStyle::default(), &mut window).unwrap();
        let tabs = window.row_text(mouse.frames[0].y + 1);
        assert!(tabs.contains(" TEST 10 "), "{tabs}");
        assert!(!tabs.contains(" All 70 "), "{tabs}");
    }
}
