use crate::ui::helpers::{clip_text_right_to_cells, text_width};
use crate::ui::text_style::TextStyle;
use minui::widgets::WindowView;
use minui::{Style, Window, window::CursorSpec};
use std::ops::Range;
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;

use crate::app::{FinderPopup, FinderPreview, PinSelectorPopup};
use crate::ui::UiStyle;
use crate::ui::helpers::clip_path_with_filename;
use crate::ui::icons::{PREFIX_WIDTH, PopupKind, file_icon, popup_title};
use crate::ui::render::LineViewport;
use crate::ui::syntax::draw_line_with_syntax;
use crate::ui::widgets::popup::{
    LIST_BADGE_COL, LIST_TEXT_COL, MousePopup, MouseRect, MouseScroll, MouseTarget, PopupChrome,
    PopupLayout, PopupMouseLayout, anchored_popup_origin, clip_text_to_cells,
    clip_with_leading_ellipsis, draw_empty_state, draw_list_row_background, draw_popup_frame_at,
    draw_popup_frame_with_meta, draw_popup_scrollbar, popup_inner_size, popup_window_view,
};

pub(crate) const PREVIEW_THRESHOLD_COLS: u16 = 130;
const QUERY_TITLE: &str = "Finder";
pub(crate) const PREVIEW_TITLE: &str = "Preview";
const PIN_SELECTOR_TITLE: &str = "Pinboard";
/// Marks pinned files, as the tab bar does without icons.
const PIN_MARKER: &str = "▪";
const PIN_ICON: &str = "\u{eba0}";
const VACANT_SLOT_LABEL: &str = "Empty";
const QUERY_GAP_ROWS: u16 = 0;
const ENTRY_PIN_COL: u16 = LIST_BADGE_COL;
const ENTRY_LABEL_COL: u16 = LIST_TEXT_COL;
/// Cells kept clear at the right of a row, after its hotkey or counter.
const ROW_END_PADDING: u16 = 1;
const QUERY_MIN_WIDTH: u16 = 5;
const PROMPT: &str = "❯";
/// Columns either side of a preview's line numbers.
const PREVIEW_GUTTER_PADDING: u16 = 1;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FinderFrameLayout {
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) inner_w: u16,
    pub(crate) inner_h: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FinderPopupLayout {
    pub(crate) results: FinderFrameLayout,
    pub(crate) query: FinderFrameLayout,
    pub(crate) preview: Option<FinderFrameLayout>,
}

struct HighlightedText<'a> {
    row: u16,
    col: u16,
    text: &'a str,
    highlights: &'a [Range<usize>],
    max_cells: usize,
    base: Style,
    highlighted: TextStyle,
    directory: TextStyle,
}

/// The match counter at the right of a query row, padded so its width holds
/// steady as the count changes.
struct FinderRightFooter {
    text: String,
}

impl FinderRightFooter {
    fn width(&self) -> u16 {
        text_width(&self.text) as u16 + ROW_END_PADDING
    }
}

pub(crate) fn draw_finder_popup(
    popup: &FinderPopup,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<PopupMouseLayout> {
    let mut mouse = PopupMouseLayout::new(MousePopup::Finder);
    let (term_w, term_h) = window.get_size();
    let (combined_inner_w, combined_inner_h) = popup_inner_size(
        term_w,
        term_h,
        style.finder.width_percent,
        style.finder.height_percent,
        style.finder.min_width,
        style.finder.min_height,
    );
    let show_preview = term_w >= PREVIEW_THRESHOLD_COLS && combined_inner_w >= 64;
    let layout = compute_finder_popup_layout(
        term_w,
        term_h,
        combined_inner_w,
        combined_inner_h,
        show_preview,
    );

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
    let scroll = draw_entries(
        &mut list_view,
        popup,
        style,
        style.icons_enabled,
        &mut mouse,
        list_layout,
    )?;
    if let Some((track, window_rows)) = scroll {
        draw_popup_scrollbar(window, list_layout, track, window_rows, style)?;
    }

    if let Some(preview_frame) = layout.preview {
        let title = popup
            .preview
            .as_ref()
            .map_or(PREVIEW_TITLE, |preview| preview.title.as_str());
        let preview_layout = draw_preview_frame(window, preview_frame, title, style)?;
        mouse.add_frame(preview_layout);
        let mut preview_view = popup_window_view(window, preview_layout);
        if let Some(preview) = &popup.preview {
            let text_area = draw_preview(&mut preview_view, preview, style)?;
            mouse.scrolls.push((text_area, MouseScroll::Preview));
        }
    }

    let query_layout = draw_popup_frame_at(
        window,
        layout.query.x,
        layout.query.y,
        layout.query.inner_w,
        layout.query.inner_h,
        &popup_title(PopupKind::Finder, QUERY_TITLE, style.icons_enabled),
        PopupChrome::finder_query(style),
    )?;
    mouse.add_frame(query_layout);
    let mut query_view = popup_window_view(window, query_layout);
    let right_footer = finder_right_footer(popup);
    let input_col = draw_query_row(&mut query_view, popup, style, &right_footer)?;
    let right_w = visible_right_footer_width(&right_footer, layout.query.inner_w);
    let input_w = layout
        .query
        .inner_w
        .saturating_sub(right_w)
        .saturating_sub(input_col.saturating_add(1))
        .max(1) as usize;
    let cursor_offset = finder_input_cursor_offset(&popup.query, popup.query_cursor, input_w);
    let visible_query = finder_input_view(&popup.query, popup.query_cursor, input_w);
    let cursor = popup.query.floor_char_boundary(popup.query_cursor);
    let start_byte = cursor
        .saturating_sub(clip_text_right_to_cells(&popup.query[..cursor], cursor_offset).len());
    mouse.add_input(
        MouseRect {
            x: query_layout.x.saturating_add(1).saturating_add(input_col),
            y: query_layout.y.saturating_add(1),
            width: input_w.min(u16::MAX as usize) as u16,
            height: 1,
        },
        &visible_query,
        start_byte,
    );
    window.request_cursor(CursorSpec {
        x: query_layout
            .x
            .saturating_add(1)
            .saturating_add(input_col)
            .saturating_add(cursor_offset as u16),
        y: query_layout.y.saturating_add(1),
        visible: true,
    });

    Ok(mouse)
}

/// Draws a preview's frame, titled with the previewed file's path when it fits,
/// or its tail when it doesn't.
pub(crate) fn draw_preview_frame(
    window: &mut dyn Window,
    frame: FinderFrameLayout,
    path: &str,
    style: &UiStyle,
) -> minui::Result<PopupLayout> {
    let icon_w = if style.icons_enabled {
        PREFIX_WIDTH as usize
    } else {
        0
    };
    let room = (frame.inner_w as usize).saturating_sub(4 + icon_w);
    let title = popup_title(
        PopupKind::FilePreview,
        &clip_with_leading_ellipsis(path, room),
        style.icons_enabled,
    );
    draw_popup_frame_at(
        window,
        frame.x,
        frame.y,
        frame.inner_w,
        frame.inner_h,
        &title,
        PopupChrome::finder_preview(style),
    )
}

pub(crate) fn compute_finder_popup_layout(
    term_w: u16,
    term_h: u16,
    combined_inner_w: u16,
    combined_inner_h: u16,
    show_preview: bool,
) -> FinderPopupLayout {
    let query_inner_h = 1u16;
    let preview_gap = 0u16;
    let combined_outer_w = combined_inner_w.saturating_add(2);
    let combined_outer_h = combined_inner_h.saturating_add(2);
    let (x, y) = anchored_popup_origin(term_w, term_h, combined_inner_w, combined_inner_h);

    let left_total_inner_w = if show_preview {
        let split_inner_w = combined_outer_w
            .saturating_sub(preview_gap)
            .saturating_sub(4)
            .max(2);
        let preview_inner_w = (split_inner_w.saturating_mul(2) / 5).max(1);
        split_inner_w.saturating_sub(preview_inner_w).max(1)
    } else {
        combined_inner_w.max(1)
    };

    let left_total_outer_h = combined_outer_h;
    let results_inner_h = left_total_outer_h
        .saturating_sub(QUERY_GAP_ROWS)
        .saturating_sub(query_inner_h)
        .saturating_sub(4)
        .max(1);

    let results = FinderFrameLayout {
        x,
        y,
        inner_w: left_total_inner_w,
        inner_h: results_inner_h,
    };
    let query = FinderFrameLayout {
        x,
        y: y.saturating_add(results_inner_h)
            .saturating_add(2)
            .saturating_add(QUERY_GAP_ROWS),
        inner_w: left_total_inner_w,
        inner_h: query_inner_h,
    };

    let preview = if show_preview {
        let preview_x = x
            .saturating_add(left_total_inner_w)
            .saturating_add(2)
            .saturating_add(preview_gap);
        let preview_inner_w = combined_outer_w
            .saturating_sub(preview_x.saturating_sub(x))
            .saturating_sub(2)
            .max(1);
        Some(FinderFrameLayout {
            x: preview_x,
            y,
            inner_w: preview_inner_w,
            inner_h: combined_inner_h.max(1),
        })
    } else {
        None
    };

    FinderPopupLayout {
        results,
        query,
        preview,
    }
}

pub(crate) fn draw_pin_selector_popup(
    popup: &PinSelectorPopup,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<PopupMouseLayout> {
    let mut mouse = PopupMouseLayout::new(MousePopup::Pinboard);
    let (term_w, term_h) = window.get_size();
    let (inner_w, _) = popup_inner_size(
        term_w,
        term_h,
        style.finder.width_percent,
        style.finder.height_percent,
        style.finder.min_width,
        style.finder.min_height,
    );
    // A header row naming the file to pin, the slots, and a blank row below.
    let inner_h = popup.slots.len() as u16 + 2;
    let (x, y) = anchored_popup_origin(term_w, term_h, inner_w, inner_h);

    let layout = draw_popup_frame_with_meta(
        window,
        x,
        y,
        inner_w,
        inner_h,
        &popup_title(PopupKind::Pinboard, PIN_SELECTOR_TITLE, style.icons_enabled),
        Some((&format!("{} slots", popup.slots.len()), style.finder.dim)),
        PopupChrome::finder(style),
    )?;
    mouse.add_frame(layout);
    mouse.scrolls.push((layout.into(), MouseScroll::List));
    let mut view = popup_window_view(window, layout);
    let lead = "Pin ";
    let path_w = inner_w.saturating_sub(ENTRY_LABEL_COL + ROW_END_PADDING + lead.len() as u16);
    let path_label = clip_path_with_filename(&popup.path_label, path_w as usize);
    view.write_str_styled(0, ENTRY_LABEL_COL, lead, style.finder.dim.into())?;
    view.write_str_styled(
        0,
        ENTRY_LABEL_COL + lead.len() as u16,
        &path_label,
        style.finder.text.into(),
    )?;

    for (idx, slot) in popup.slots.iter().enumerate() {
        let row = idx as u16 + 1;
        mouse.add_row(
            layout,
            row,
            MouseTarget::Entry {
                index: idx,
                identity: slot.path_label.clone().unwrap_or_default(),
            },
        );
        let selected = idx == popup.selected;
        let base = draw_list_row_background(&mut view, row, selected, true, style)?;
        let muted = style.finder.dim.with_colors(style.finder.dim.fg, base.bg);
        let number = (slot.slot + 1).to_string();
        view.write_str_styled(row, ENTRY_PIN_COL, &number, muted.into())?;

        let hotkey = format!("Ctrl+{}", slot.slot + 1);
        let hotkey_w = text_width(&hotkey) as u16;
        let hotkey_col = inner_w
            .saturating_sub(ROW_END_PADDING)
            .saturating_sub(hotkey_w);
        let icon_w = if style.icons_enabled && slot.path_label.is_some() {
            PREFIX_WIDTH
        } else {
            0
        };
        let value_col = ENTRY_LABEL_COL.saturating_add(icon_w);
        let value_w = hotkey_col
            .saturating_sub(value_col)
            .saturating_sub(1)
            .max(1) as usize;
        if let Some(path) = slot.path_label.as_deref() {
            if style.icons_enabled {
                view.write_str_styled(
                    row,
                    ENTRY_LABEL_COL,
                    file_icon(Path::new(path)),
                    base.into(),
                )?;
            }
            draw_highlighted_text(
                &mut view,
                HighlightedText {
                    row,
                    col: value_col,
                    text: &clip_path_with_filename(path, value_w),
                    highlights: &[],
                    max_cells: value_w,
                    base: style.finder.pinned.overlay(Style::from(base)),
                    highlighted: base,
                    directory: style.finder.directory,
                },
            )?;
        } else {
            view.write_str_styled(
                row,
                value_col,
                &clip_text_to_cells(VACANT_SLOT_LABEL, value_w),
                style
                    .italic(style.finder.dim)
                    .with_colors(muted.fg, base.bg)
                    .into(),
            )?;
        }
        if hotkey_w.saturating_add(ENTRY_LABEL_COL + ROW_END_PADDING) < inner_w {
            view.write_str_styled(row, hotkey_col, &hotkey, muted.into())?;
        }
    }

    window.request_cursor(CursorSpec {
        x: 0,
        y: 0,
        visible: false,
    });
    Ok(mouse)
}

/// Draws the finder's rows. Returns the scrollbar's track and window when the
/// files don't all fit.
#[allow(clippy::type_complexity)]
fn draw_entries(
    view: &mut WindowView<'_>,
    popup: &FinderPopup,
    style: &UiStyle,
    icons_enabled: bool,
    mouse: &mut PopupMouseLayout,
    layout: PopupLayout,
) -> minui::Result<Option<((u16, u16), (usize, usize, usize))>> {
    let colors = style.finder;
    let pinned_count = popup
        .entries
        .iter()
        .take_while(|entry| entry.is_pinned)
        .count();
    if popup.result_count == 0 && pinned_count < view.height as usize {
        let label = if popup.indexing {
            "Searching…"
        } else if popup.query.is_empty() {
            "No files"
        } else {
            "No matches"
        };
        draw_empty_state(view, pinned_count as u16, label, style)?;
    }
    let rows = visible_entry_rows(
        popup.entries.len(),
        pinned_count,
        popup.selected,
        view.height as usize,
        popup.file_window_start,
    );
    for &(actual_index, screen_row) in &rows {
        let entry = &popup.entries[actual_index];
        let selected = actual_index == popup.selected;
        let row = screen_row as u16;
        mouse.add_row(layout, row, MouseTarget::FinderEntry(entry.path.clone()));
        let base = if entry.is_pinned && !selected {
            // A theme may give pinned rows a background of their own.
            let base = colors.pinned_bg;
            view.write_str_styled(row, 0, &" ".repeat(view.width as usize), base.into())?;
            base
        } else {
            draw_list_row_background(view, row, selected, true, style)?
        };
        let muted = colors.dim.with_colors(colors.dim.fg, base.bg);

        if entry.is_pinned {
            let pin = if icons_enabled { PIN_ICON } else { PIN_MARKER };
            let marker = colors
                .pinned_marker
                .with_colors(colors.pinned_marker.fg, base.bg);
            view.write_str_styled(row, ENTRY_PIN_COL, pin, marker.into())?;
        }

        let hotkey_w = entry
            .hotkey
            .as_ref()
            .map(|hotkey| text_width(hotkey) as u16 + ROW_END_PADDING)
            .unwrap_or(0);
        if let Some(hotkey) = &entry.hotkey
            && hotkey_w + ENTRY_LABEL_COL < view.width
        {
            let hotkey_style = colors.hotkey.with_colors(colors.hotkey.fg, base.bg);
            view.write_str_styled(
                row,
                view.width.saturating_sub(hotkey_w),
                hotkey,
                hotkey_style.into(),
            )?;
        }

        let icon_w = if icons_enabled { PREFIX_WIDTH } else { 0 };
        if icons_enabled {
            view.write_str_styled(row, ENTRY_LABEL_COL, file_icon(&entry.path), muted.into())?;
        }
        let label_col = ENTRY_LABEL_COL.saturating_add(icon_w);
        let text_w = view
            .width
            .saturating_sub(label_col)
            .saturating_sub(hotkey_w.max(ROW_END_PADDING))
            .max(1) as usize;
        let text_style = if entry.is_pinned {
            colors.pinned.overlay(Style::from(base))
        } else {
            Style::from(base)
        };
        draw_highlighted_text(
            view,
            HighlightedText {
                row,
                col: label_col,
                text: &entry.label,
                highlights: &entry.highlights,
                max_cells: text_w,
                base: text_style,
                directory: colors.directory,
                highlighted: colors
                    .match_highlight
                    .with_colors(colors.match_highlight.fg, base.bg),
            },
        )?;
    }

    // The scrollbar covers the files below the pins.
    let file_count = popup.entries.len().saturating_sub(pinned_count);
    let visible_pins = pinned_count.min(view.height as usize);
    let file_rows = (view.height as usize).saturating_sub(visible_pins);
    let first_file = rows
        .iter()
        .find(|(index, _)| *index >= pinned_count)
        .map(|(index, _)| index - pinned_count);
    Ok(first_file.map(|first| {
        (
            (visible_pins as u16, file_rows as u16),
            (first, file_rows, file_count),
        )
    }))
}

fn visible_entry_rows(
    entry_count: usize,
    pinned_count: usize,
    selected: usize,
    visible_rows: usize,
    file_window_start: Option<usize>,
) -> Vec<(usize, usize)> {
    if entry_count == 0 || visible_rows == 0 {
        return Vec::new();
    }

    let visible_pinned = pinned_count.min(visible_rows);
    let remaining_rows = visible_rows.saturating_sub(visible_pinned);
    let file_count = entry_count.saturating_sub(pinned_count);

    let mut rows = Vec::with_capacity(entry_count.min(visible_rows));

    for idx in 0..visible_pinned {
        rows.push((idx, idx));
    }

    if remaining_rows == 0 || file_count == 0 {
        return rows;
    }

    let selected_file_idx = selected.checked_sub(pinned_count);
    let file_window_start = match (file_window_start, selected_file_idx) {
        (Some(start), _) => start.min(file_count.saturating_sub(remaining_rows)),
        (None, Some(selected_file_idx)) if file_count > remaining_rows => {
            let max_start = file_count.saturating_sub(remaining_rows);
            selected_file_idx
                .saturating_sub(remaining_rows.saturating_sub(1).min(remaining_rows / 2))
                .min(max_start)
        }
        _ if file_count > remaining_rows => file_count.saturating_sub(remaining_rows),
        _ => 0,
    };

    let visible_file_count = file_count
        .saturating_sub(file_window_start)
        .min(remaining_rows);
    let file_row_start = visible_rows.saturating_sub(visible_file_count);

    for visible_idx in 0..visible_file_count {
        rows.push((
            pinned_count + file_window_start + visible_idx,
            file_row_start + visible_idx,
        ));
    }

    rows
}

/// Draws a file preview with line numbers, filling the whole view. Returns the
/// text's area, where the mouse scrolls it.
fn draw_preview(
    view: &mut WindowView<'_>,
    preview: &FinderPreview,
    style: &UiStyle,
) -> minui::Result<MouseRect> {
    let visible_rows = view.height as usize;
    let scroll_y = preview
        .scroll_y
        .min(preview.lines.len().saturating_sub(visible_rows));
    let last_line = (scroll_y + visible_rows).min(preview.lines.len());
    let gutter = preview_gutter(last_line);
    let width = view.width.saturating_sub(gutter.text_col + ROW_END_PADDING) as usize;
    let max_width = preview
        .lines
        .iter()
        .map(|line| text_width(line))
        .max()
        .unwrap_or(0);
    let scroll_x = preview.scroll_x.min(max_width.saturating_sub(width));
    for (idx, line) in preview
        .lines
        .iter()
        .skip(scroll_y)
        .take(visible_rows)
        .enumerate()
    {
        let row = idx as u16;
        gutter.draw_number(view, row, scroll_y + idx, style.gutter_line_number)?;
        draw_line_with_syntax(
            view,
            LineViewport {
                row,
                column: gutter.text_col,
                scroll_x,
                width,
            },
            line,
            style.finder.text,
            None,
            style,
            preview
                .syntax_spans
                .get(scroll_y + idx)
                .map_or(&[], Vec::as_slice),
        )?;
    }
    Ok(MouseRect {
        x: view.x_offset.saturating_add(gutter.text_col),
        y: view.y_offset,
        width: width as u16,
        height: view.height,
    })
}

/// A preview's line number column.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PreviewGutter {
    number_w: u16,
    /// Where the text starts, after the numbers and their padding.
    pub(crate) text_col: u16,
}

/// The gutter for a preview whose last visible line is `last_line`, counted from 1.
pub(crate) fn preview_gutter(last_line: usize) -> PreviewGutter {
    let number_w = last_line.max(1).to_string().len() as u16;
    PreviewGutter {
        number_w,
        text_col: PREVIEW_GUTTER_PADDING + number_w + PREVIEW_GUTTER_PADDING + 1,
    }
}

impl PreviewGutter {
    /// Draws the number of zero-based `line` on `row`.
    pub(crate) fn draw_number(
        self,
        view: &mut WindowView<'_>,
        row: u16,
        line: usize,
        style: TextStyle,
    ) -> minui::Result<()> {
        let number = format!("{:>width$}", line + 1, width = self.number_w as usize);
        view.write_str_styled(row, PREVIEW_GUTTER_PADDING, &number, style.into())
    }
}

fn draw_query_row(
    view: &mut WindowView<'_>,
    popup: &FinderPopup,
    style: &UiStyle,
    right_footer: &FinderRightFooter,
) -> minui::Result<u16> {
    let input_col = draw_query_prompt(view, style)?;
    let right_w = visible_right_footer_width(right_footer, view.width);
    if right_w > 0 {
        view.write_str_styled(
            0,
            view.width.saturating_sub(right_w),
            &right_footer.text,
            style.finder.dim.into(),
        )?;
    }
    let input_w = view
        .width
        .saturating_sub(right_w)
        .saturating_sub(input_col.saturating_add(1))
        .max(1) as usize;
    let clipped = finder_input_view(&popup.query, popup.query_cursor, input_w);
    view.write_str_styled(0, input_col, &clipped, style.command_line.text.into())?;
    Ok(input_col)
}

/// Draws a query row's prompt. Returns where the query text starts.
pub(crate) fn draw_query_prompt(view: &mut WindowView<'_>, style: &UiStyle) -> minui::Result<u16> {
    let prompt_col = 1u16.min(view.width.saturating_sub(1));
    view.write_str_styled(0, prompt_col, PROMPT, style.finder.prompt.into())?;
    Ok(prompt_col.saturating_add(2))
}

fn visible_right_footer_width(right_footer: &FinderRightFooter, available_w: u16) -> u16 {
    let right_w = right_footer.width();
    if right_w.saturating_add(QUERY_MIN_WIDTH) <= available_w {
        right_w
    } else {
        0
    }
}

fn draw_highlighted_text(
    view: &mut WindowView<'_>,
    spec: HighlightedText<'_>,
) -> minui::Result<()> {
    if spec.max_cells == 0 {
        return Ok(());
    }

    let clipped = clip_text_to_cells(spec.text, spec.max_cells);
    let directory_end = spec
        .text
        .rfind(std::path::is_separator)
        .map_or(0, |index| index + 1);
    if spec.highlights.is_empty() && directory_end == 0 {
        view.write_str_styled(spec.row, spec.col, &clipped, spec.base)?;
        return Ok(());
    }

    let mut cursor_col = spec.col;
    let mut byte_idx = 0usize;
    for grapheme in clipped.graphemes(true) {
        let next_byte = byte_idx.saturating_add(grapheme.len());
        let is_highlighted = spec
            .highlights
            .iter()
            .any(|range| byte_idx < range.end && next_byte > range.start);
        let mut text_style = spec.base;
        if byte_idx < directory_end {
            text_style = spec.directory.overlay(text_style);
        }
        if is_highlighted {
            text_style = spec.highlighted.overlay(text_style);
        }
        view.write_str_styled(spec.row, cursor_col, grapheme, text_style)?;
        cursor_col = cursor_col.saturating_add(text_width(grapheme) as u16);
        byte_idx = next_byte;
    }
    Ok(())
}

pub(crate) fn finder_input_view(text: &str, cursor: usize, max_cells: usize) -> String {
    if text_width(text) <= max_cells {
        return clip_text_to_cells(text, max_cells);
    }

    let cursor = text.floor_char_boundary(cursor);
    let (left, right) = text.split_at(cursor);
    let left_width = text_width(left);
    if left_width <= max_cells {
        return clip_text_to_cells(text, max_cells);
    }

    let visible_left_width = max_cells;
    let visible_left = clip_text_right_to_cells(left, visible_left_width);
    let cursor_offset = text_width(&visible_left);
    let visible_right = clip_text_to_cells(right, max_cells.saturating_sub(cursor_offset));
    format!("{visible_left}{visible_right}")
}

pub(crate) fn finder_input_cursor_offset(text: &str, cursor: usize, max_cells: usize) -> usize {
    if max_cells == 0 || text.is_empty() {
        return 0;
    }

    let cursor = text.floor_char_boundary(cursor);
    let left_width = text_width(&text[..cursor]);
    if text_width(text) <= max_cells || left_width <= max_cells {
        return left_width.min(max_cells);
    }

    let visible_left = clip_text_right_to_cells(&text[..cursor], max_cells);
    text_width(&visible_left)
}

/// The counter for `matches` of `total`, padded to the width of `total/total`.
pub(crate) fn match_counter(matches: usize, total: usize) -> String {
    format!(
        "{:>width$}/{}",
        matches,
        total,
        width = total.to_string().len()
    )
}

fn finder_right_footer(popup: &FinderPopup) -> FinderRightFooter {
    FinderRightFooter {
        text: match_counter(popup.result_count, popup.total_count),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FinderFrameLayout, QUERY_GAP_ROWS, compute_finder_popup_layout, draw_finder_popup,
        finder_input_cursor_offset, finder_input_view, finder_right_footer, text_width,
        visible_entry_rows, visible_right_footer_width,
    };
    use crate::app::{FinderPopup, FinderPreview};
    use crate::tests::TestWindow;
    use crate::ui::UiStyle;

    #[test]
    fn visible_entry_rows_bottom_justifies_files_below_pins() {
        let rows = visible_entry_rows(4, 2, 3, 8, None);

        assert_eq!(rows, vec![(0, 0), (1, 1), (2, 6), (3, 7)]);
    }

    #[test]
    fn visible_entry_rows_scrolls_file_region_under_pins() {
        let rows = visible_entry_rows(8, 2, 2, 5, None);

        assert_eq!(rows, vec![(0, 0), (1, 1), (2, 2), (3, 3), (4, 4)]);
    }

    #[test]
    fn mouse_file_window_stays_put_when_selection_changes_and_clamps_after_resize() {
        let rows = visible_entry_rows(30, 2, 4, 8, Some(10));
        assert_eq!(rows, visible_entry_rows(30, 2, 17, 8, Some(10)));
        assert_eq!(
            rows,
            vec![
                (0, 0),
                (1, 1),
                (12, 2),
                (13, 3),
                (14, 4),
                (15, 5),
                (16, 6),
                (17, 7)
            ]
        );
        let resized = visible_entry_rows(30, 2, 29, 12, Some(22));
        assert_eq!(&resized[..2], &[(0, 0), (1, 1)]);
        assert_eq!(resized[2], (20, 2));
        assert_eq!(resized.last(), Some(&(29, 11)));
    }

    #[test]
    fn finder_layout_with_preview_keeps_query_under_results_and_preview_full_height() {
        let layout = compute_finder_popup_layout(160, 40, 96, 24, true);
        let preview = layout.preview.expect("preview layout");

        assert_eq!(layout.query.x, layout.results.x);
        assert_eq!(layout.query.inner_w, layout.results.inner_w);
        assert_eq!(preview.y, layout.results.y);
        assert_eq!(preview.inner_h, 24);
        assert_eq!(
            layout.query.y,
            layout.results.y + layout.results.inner_h + 2 + QUERY_GAP_ROWS
        );
        assert_eq!(preview.x, layout.results.x + layout.results.inner_w + 2);
    }

    #[test]
    fn finder_layout_without_preview_uses_single_column_width() {
        let layout = compute_finder_popup_layout(100, 30, 70, 18, false);

        assert_eq!(layout.preview, None);
        assert_eq!(
            layout.results,
            FinderFrameLayout {
                x: 14,
                y: 5,
                inner_w: 70,
                inner_h: 15,
            }
        );
        assert_eq!(
            layout.query,
            FinderFrameLayout {
                x: 14,
                y: 22,
                inner_w: 70,
                inner_h: 1,
            }
        );
    }

    #[test]
    fn finder_footer_pads_the_counter_to_a_steady_width() {
        let mut popup = FinderPopup {
            entries: Vec::new().into(),
            query: "main".to_string(),
            query_cursor: 4,
            selected: 0,
            file_window_start: None,
            result_count: 84,
            total_count: 84,
            indexing: false,
            preview: None,
        };
        let footer = finder_right_footer(&popup);

        assert_eq!(footer.width(), text_width("84/84") as u16 + 1);
        for count in [0, 1, 9, 10, 84] {
            popup.result_count = count;
            assert_eq!(finder_right_footer(&popup).width(), footer.width());
        }
        for width in 0..footer.width() + 5 {
            assert_eq!(visible_right_footer_width(&footer, width), 0);
        }
    }

    #[test]
    fn finder_empty_states_preserve_frames_and_center_messages() {
        let mut popup = FinderPopup {
            entries: Vec::new().into(),
            query: "missing".into(),
            query_cursor: 7,
            selected: 0,
            file_window_start: None,
            result_count: 0,
            total_count: 84,
            indexing: false,
            preview: None,
        };
        for width in [100, 160] {
            for icons_enabled in [false, true] {
                let style = UiStyle {
                    icons_enabled,
                    ..UiStyle::default()
                };
                let mut window = TestWindow::new(width, 40);
                let empty = draw_finder_popup(&popup, &style, &mut window).unwrap();
                let results = empty.frames[0];
                let row = results.y + 1 + (results.height - 3) / 2;
                let column = results.x + 1 + (results.width - 2 - 10) / 2;
                let text = window.row_text(row);
                assert_eq!(
                    text.find("No matches")
                        .map(|start| text[..start].chars().count()),
                    Some(column as usize)
                );
                assert_eq!(empty.frames.len(), if width >= 130 { 3 } else { 2 });

                popup.preview = Some(
                    FinderPreview {
                        title: "main.rs".into(),
                        lines: vec!["fn main() {}".into()],
                        syntax_spans: Vec::new(),
                        scroll_x: 0,
                        scroll_y: 0,
                    }
                    .into(),
                );
                let populated = draw_finder_popup(&popup, &style, &mut window).unwrap();
                assert_eq!(populated.frames, empty.frames);
                popup.preview = None;
                popup.indexing = true;
                draw_finder_popup(&popup, &style, &mut window).unwrap();
                assert!(window.row_text(row).contains("Searching…"));
                popup.indexing = false;
                popup.query.clear();
                popup.query_cursor = 0;
                draw_finder_popup(&popup, &style, &mut window).unwrap();
                let text = window.row_text(row);
                assert_eq!(
                    text.find("No files")
                        .map(|start| text[..start].chars().count()),
                    Some((results.x + 1 + (results.width - 2 - 8) / 2) as usize)
                );
                popup.query = "missing".into();
                popup.query_cursor = 7;
            }
        }
    }

    #[test]
    fn finder_footer_does_not_reserve_width_when_it_cannot_fit() {
        let popup = FinderPopup {
            entries: Vec::new().into(),
            query: "abcdef".to_string(),
            query_cursor: 6,
            selected: 0,
            file_window_start: None,
            result_count: 84,
            total_count: 84,
            indexing: false,
            preview: None,
        };
        let footer = finder_right_footer(&popup);
        let prompt_col = 1u16;
        let input_col = prompt_col + 2;
        let query_w = footer.width();
        let right_w = visible_right_footer_width(&footer, query_w);
        let input_w = query_w
            .saturating_sub(right_w)
            .saturating_sub(input_col.saturating_add(1))
            .max(1) as usize;
        let incorrectly_reserved_input_w = query_w
            .saturating_sub(footer.width())
            .saturating_sub(input_col.saturating_add(1))
            .max(1) as usize;

        assert_eq!(right_w, 0);
        assert!(input_w > incorrectly_reserved_input_w);
        assert_eq!(
            finder_input_view(&popup.query, popup.query_cursor, input_w),
            "ef"
        );
        assert_eq!(
            finder_input_view(
                &popup.query,
                popup.query_cursor,
                incorrectly_reserved_input_w
            ),
            "f"
        );
        assert_eq!(
            finder_input_cursor_offset(&popup.query, popup.query_cursor, input_w),
            2
        );
    }
}
