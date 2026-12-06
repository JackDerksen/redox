use crate::ui::helpers::text_width;
use crate::ui::text_style::TextStyle;
use minui::widgets::WindowView;
use minui::{TabPolicy, Window};

use crate::app::state::{
    CodeActionPopup, CodeActionPopupEntry, DiagnosticSeverity, DiagnosticsCodeActionsPane,
    DiagnosticsPopup, DiagnosticsPopupEntry, DiagnosticsPopupFocus, SymbolInfoBlock,
    SymbolInfoDisplayKind, SymbolInfoDisplayLine, SymbolInfoKind, SymbolInfoPopup,
};
use crate::ui::UiStyle;
use crate::ui::icons::{DIAGNOSTIC_FALLBACKS, DIAGNOSTIC_ICONS, PopupKind, popup_title};
use crate::ui::render::LineViewport;
use crate::ui::syntax::{
    LineSyntaxSpan, SyntaxLanguage, draw_line_with_syntax, language_for_name,
    lexical_fallback_line_spans, line_spans_for_source,
};
use crate::ui::widgets::popup::{
    LIST_BADGE_COL, LIST_TEXT_COL, MousePopup, MouseRect, MouseScroll, MouseTarget, PopupChrome,
    PopupMouseLayout, anchored_popup_origin, clip_text_to_cells, clip_with_ellipsis,
    draw_empty_state, draw_list_row_background, draw_popup_frame_with_meta, draw_popup_scrollbar,
    draw_popup_view_divider, frame_meta_room, popup_inner_size, popup_window_view,
    wrap_text_to_cells,
};

/// A scrollbar's track (top row, height) and window (first, visible, total).
type Scrollbar = ((u16, u16), (usize, usize, usize));

const DIAGNOSTICS_TITLE: &str = "Diagnostics";
const CODE_ACTIONS_TITLE: &str = "Code actions";
const QUICK_FIXES_TITLE: &str = "Quick fixes";
const QUICK_FIX_KEY: &str = "a";
const QUICK_FIX_HINT: &str = "quick fixes";
const PREFERRED_BADGE: &str = "★";
const DIAGNOSTIC_VISIBLE_ROWS: usize = 12;
const CODE_ACTION_VISIBLE_ROWS: u16 = 12;
/// Rows the code actions take below the diagnostics: a divider, a header and
/// four actions.
const CODE_ACTIONS_SPLIT_ROWS: usize = 6;
const COLUMN_GAP: u16 = 2;
/// A code action's kind gives way when its title would get fewer cells.
const CODE_ACTION_TITLE_MIN_WIDTH: u16 = 12;
const ROW_END_PADDING: u16 = 1;
const DIAGNOSTIC_DETAIL_MIN_HEIGHT: u16 = 8;
const DIAGNOSTIC_DETAIL_MAX_ROWS: usize = 6;
const SYMBOL_INFO_MAX_WIDTH: u16 = 72;
const SYMBOL_INFO_MAX_HEIGHT: u16 = 12;
/// Hover text sits a column in from either side of its frame.
const SYMBOL_INFO_PADDING: u16 = 1;

pub fn symbol_info_content_width_limit(term_w: u16) -> usize {
    let chrome = 2 + SYMBOL_INFO_PADDING * 2;
    SYMBOL_INFO_MAX_WIDTH.min(term_w.saturating_sub(chrome + 2)) as usize
}

/// Below the cursor where it fits, otherwise above; beside the cursor where
/// it fits, otherwise as far right as it can go, unless that would cover the
/// cursor and the left side has room.
fn symbol_info_position(
    term_w: u16,
    term_h: u16,
    inner_w: u16,
    inner_h: u16,
    cursor_x: u16,
    cursor_y: u16,
) -> (u16, u16) {
    let (outer_w, outer_h) = (inner_w.saturating_add(2), inner_h.saturating_add(2));
    let below_y = cursor_y.saturating_add(1);
    let y = if below_y.saturating_add(outer_h) <= term_h {
        below_y
    } else {
        cursor_y.saturating_sub(outer_h)
    };
    let x = cursor_x
        .saturating_add(1)
        .min(term_w.saturating_sub(outer_w));
    let covers_cursor = (x..x.saturating_add(outer_w)).contains(&cursor_x)
        && (y..y.saturating_add(outer_h)).contains(&cursor_y);
    if covers_cursor && cursor_x >= outer_w {
        (cursor_x - outer_w, y)
    } else {
        (x, y)
    }
}

pub fn draw_symbol_info_popup(
    popup: &SymbolInfoPopup<'_>,
    style: &UiStyle,
    window: &mut dyn Window,
    cursor_x: u16,
    cursor_y: u16,
) -> minui::Result<Option<PopupMouseLayout>> {
    if popup.display_lines.is_empty() {
        return Ok(None);
    }
    let (term_w, term_h) = window.get_size();
    if term_w < 12 || term_h < 4 {
        return Ok(None);
    }
    let display_lines = &popup.display_lines;
    let content_width = display_lines
        .iter()
        .map(|line| text_width(&line.text) as u16)
        .max()
        .unwrap_or(24)
        .clamp(24, SYMBOL_INFO_MAX_WIDTH)
        .min(symbol_info_content_width_limit(term_w) as u16);
    let inner_w = content_width + SYMBOL_INFO_PADDING * 2;
    let inner_h = (display_lines.len() as u16).clamp(1, SYMBOL_INFO_MAX_HEIGHT);
    let max_scroll = display_lines.len().saturating_sub(inner_h as usize);
    let scroll = popup.scroll.min(max_scroll);
    let (x, y) = symbol_info_position(term_w, term_h, inner_w, inner_h, cursor_x, cursor_y);
    let title = popup_title(PopupKind::Information, popup.title, style.icons_enabled);
    let layout = draw_popup_frame_with_meta(
        window,
        x,
        y,
        inner_w,
        inner_h,
        &title,
        None,
        PopupChrome::finder(style),
    )?;
    let mut mouse = PopupMouseLayout::new(MousePopup::SymbolInfo);
    mouse.add_frame(layout);
    let mut view = popup_window_view(window, layout);
    mouse.scrolls.push((
        MouseRect {
            x: view.x_offset,
            y: view.y_offset,
            width: view.width,
            height: view.height,
        },
        MouseScroll::Text,
    ));
    for (idx, line) in display_lines
        .iter()
        .skip(scroll)
        .take(inner_h as usize)
        .enumerate()
    {
        draw_symbol_info_line(&mut view, idx as u16, line, content_width as usize, style)?;
    }
    draw_popup_scrollbar(
        window,
        layout,
        (0, inner_h),
        (scroll, inner_h as usize, display_lines.len()),
        style,
    )?;
    Ok(Some(mouse))
}

pub fn build_symbol_info_source_lines(blocks: &[SymbolInfoBlock]) -> Vec<SymbolInfoDisplayLine> {
    let mut display = Vec::new();
    for block in blocks {
        let mut block_lines = symbol_info_block_lines(block);
        if block_lines.is_empty() {
            continue;
        }
        if !display.is_empty()
            && display
                .last()
                .is_some_and(|line: &SymbolInfoDisplayLine| !line.text.is_empty())
        {
            display.push(SymbolInfoDisplayLine {
                text: String::new(),
                kind: SymbolInfoDisplayKind::PlainText,
                spans: Vec::new(),
            });
        }
        display.append(&mut block_lines);
    }
    while display.last().is_some_and(|line| line.text.is_empty()) {
        display.pop();
    }
    display
}

fn draw_symbol_info_line(
    window: &mut WindowView<'_>,
    row: u16,
    line: &SymbolInfoDisplayLine,
    max_width: usize,
    style: &UiStyle,
) -> minui::Result<()> {
    if line.text.is_empty() {
        return Ok(());
    }
    let clipped = clip_text_to_cells(&line.text, max_width);
    let base_color = symbol_info_base_color(style, &line.kind);
    draw_line_with_syntax(
        window,
        LineViewport {
            row,
            column: SYMBOL_INFO_PADDING,
            scroll_x: 0,
            width: max_width,
        },
        &clipped,
        base_color,
        None,
        style,
        &line.spans,
    )
}

fn symbol_info_block_lines(block: &SymbolInfoBlock) -> Vec<SymbolInfoDisplayLine> {
    match &block.kind {
        SymbolInfoKind::Code { language } => source_render_lines(
            &block.text,
            SymbolInfoDisplayKind::Code {
                language: language.as_deref().and_then(language_for_name),
            },
        ),
        SymbolInfoKind::Markdown => markdown_source_lines(&block.text),
        SymbolInfoKind::PlainText => plain_text_source_lines(&block.text),
    }
}

fn source_render_lines(text: &str, kind: SymbolInfoDisplayKind) -> Vec<SymbolInfoDisplayLine> {
    let language = match kind {
        SymbolInfoDisplayKind::Markdown => Some(SyntaxLanguage::Markdown),
        SymbolInfoDisplayKind::Code { language } => language,
        SymbolInfoDisplayKind::PlainText => None,
    };
    let spans = line_spans_for_source(text, language).unwrap_or_default();
    text.lines()
        .enumerate()
        .map(|(line_index, line)| {
            let mut line_spans = spans.get(line_index).cloned().unwrap_or_default();
            if line_spans.is_empty()
                && matches!(kind, SymbolInfoDisplayKind::Code { language: Some(_) })
            {
                line_spans = lexical_fallback_line_spans(line);
            }
            SymbolInfoDisplayLine {
                text: line.to_string(),
                kind: kind.clone(),
                spans: line_spans,
            }
        })
        .collect()
}

pub fn wrap_symbol_info_lines(
    source: &[SymbolInfoDisplayLine],
    width: usize,
) -> Vec<SymbolInfoDisplayLine> {
    let mut lines = Vec::new();
    for line in source {
        let mode = match line.kind {
            SymbolInfoDisplayKind::Code { .. } => minui::TextWrapMode::Wrap,
            _ => minui::TextWrapMode::WrapWords,
        };
        let wrapped = minui::wrap_ranges_to_cells(
            &line.text,
            width.min(u16::MAX as usize) as u16,
            mode,
            TabPolicy::Fixed(4),
        );
        lines.extend(wrapped.into_iter().map(|range| SymbolInfoDisplayLine {
            spans: clip_line_spans(&line.spans, range.start, range.end),
            text: line.text[range].to_owned(),
            kind: line.kind.clone(),
        }));
    }
    lines
}

fn clip_line_spans(
    spans: &[LineSyntaxSpan],
    start_byte: usize,
    end_byte: usize,
) -> Vec<LineSyntaxSpan> {
    spans
        .iter()
        .filter_map(|span| {
            if span.end_byte <= start_byte || span.start_byte >= end_byte {
                return None;
            }
            let mut clipped = *span;
            clipped.start_byte = clipped.start_byte.max(start_byte) - start_byte;
            clipped.end_byte = clipped.end_byte.min(end_byte) - start_byte;
            Some(clipped)
        })
        .collect()
}

fn markdown_source_lines(text: &str) -> Vec<SymbolInfoDisplayLine> {
    let mut display = Vec::new();
    let mut paragraph = Vec::new();
    let mut in_code_block = false;
    let mut in_indented_code_block = false;
    let mut code_language = None;
    let mut code_lines = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(language) = fenced_code_language(trimmed) {
            if !paragraph.is_empty() {
                display.extend(source_render_lines(
                    &paragraph.join("\n"),
                    SymbolInfoDisplayKind::Markdown,
                ));
                paragraph.clear();
            }
            if in_code_block {
                display.extend(source_render_lines(
                    &code_lines.join("\n"),
                    SymbolInfoDisplayKind::Code {
                        language: code_language,
                    },
                ));
                code_lines.clear();
                code_language = None;
                in_code_block = false;
            } else {
                in_code_block = true;
                code_language = language.and_then(language_for_name);
            }
            continue;
        }

        if !in_code_block && markdown_indented_code_line(line) {
            if !paragraph.is_empty() {
                display.extend(source_render_lines(
                    &paragraph.join("\n"),
                    SymbolInfoDisplayKind::Markdown,
                ));
                paragraph.clear();
            }
            in_indented_code_block = true;
            code_lines.push(strip_markdown_code_indent(line).to_string());
            continue;
        }

        if in_indented_code_block {
            if trimmed.is_empty() {
                code_lines.push(String::new());
                continue;
            }
            if markdown_indented_code_line(line) {
                code_lines.push(strip_markdown_code_indent(line).to_string());
                continue;
            }
            display.extend(source_render_lines(
                &code_lines.join("\n"),
                SymbolInfoDisplayKind::Code { language: None },
            ));
            code_lines.clear();
            in_indented_code_block = false;
        }

        if in_code_block {
            code_lines.push(line.to_string());
        } else {
            paragraph.push(line.to_string());
        }
    }

    if in_code_block {
        display.extend(source_render_lines(
            &code_lines.join("\n"),
            SymbolInfoDisplayKind::Code {
                language: code_language,
            },
        ));
    } else if in_indented_code_block {
        display.extend(source_render_lines(
            &code_lines.join("\n"),
            SymbolInfoDisplayKind::Code { language: None },
        ));
    } else if !paragraph.is_empty() {
        display.extend(source_render_lines(
            &paragraph.join("\n"),
            SymbolInfoDisplayKind::Markdown,
        ));
    }

    display
}

fn plain_text_source_lines(text: &str) -> Vec<SymbolInfoDisplayLine> {
    let mut display = Vec::new();
    let mut paragraph = Vec::new();
    let mut in_indented_code_block = false;
    let mut code_lines = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if !in_indented_code_block && plain_text_indented_code_line(line) {
            if !paragraph.is_empty() {
                display.extend(source_render_lines(
                    &paragraph.join("\n"),
                    SymbolInfoDisplayKind::PlainText,
                ));
                paragraph.clear();
            }
            in_indented_code_block = true;
            code_lines.push(strip_plain_text_code_indent(line).to_string());
            continue;
        }

        if in_indented_code_block {
            if trimmed.is_empty() {
                code_lines.push(String::new());
                continue;
            }
            if plain_text_indented_code_line(line) {
                code_lines.push(strip_plain_text_code_indent(line).to_string());
                continue;
            }
            display.extend(source_render_lines(
                &code_lines.join("\n"),
                SymbolInfoDisplayKind::Code { language: None },
            ));
            code_lines.clear();
            in_indented_code_block = false;
        }

        paragraph.push(line.to_string());
    }

    if in_indented_code_block {
        display.extend(source_render_lines(
            &code_lines.join("\n"),
            SymbolInfoDisplayKind::Code { language: None },
        ));
    } else if !paragraph.is_empty() {
        display.extend(source_render_lines(
            &paragraph.join("\n"),
            SymbolInfoDisplayKind::PlainText,
        ));
    }

    display
}

fn fenced_code_language(line: &str) -> Option<Option<&str>> {
    if !line.starts_with("```") {
        return None;
    }
    let language = line[3..].trim();
    if language.is_empty() {
        Some(None)
    } else {
        Some(Some(language))
    }
}

fn markdown_indented_code_line(line: &str) -> bool {
    line.starts_with("    ") || line.starts_with('\t')
}

fn strip_markdown_code_indent(line: &str) -> &str {
    line.strip_prefix("    ")
        .or_else(|| line.strip_prefix('\t'))
        .unwrap_or(line)
}

fn plain_text_indented_code_line(line: &str) -> bool {
    line.starts_with("    ")
}

fn strip_plain_text_code_indent(line: &str) -> &str {
    line.strip_prefix("    ").unwrap_or(line)
}

fn symbol_info_base_color(style: &UiStyle, kind: &SymbolInfoDisplayKind) -> TextStyle {
    match kind {
        SymbolInfoDisplayKind::PlainText => style.finder.dim,
        SymbolInfoDisplayKind::Markdown | SymbolInfoDisplayKind::Code { .. } => style.finder.text,
    }
}

pub fn draw_diagnostics_popup(
    popup: &DiagnosticsPopup,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<PopupMouseLayout> {
    let (term_w, term_h) = window.get_size();
    let (inner_w, inner_h) = popup_inner_size(
        term_w,
        term_h,
        style.finder.width_percent,
        style.finder.height_percent,
        style.finder.min_width,
        style.finder.min_height,
    );
    let (x, y) = anchored_popup_origin(term_w, term_h, inner_w, inner_h);
    let title = popup_title(
        PopupKind::Diagnostics,
        DIAGNOSTICS_TITLE,
        style.icons_enabled,
    );
    let summary = diagnostics_summary(
        popup.entries.iter().map(|entry| entry.severity),
        frame_meta_room(inner_w, &title),
    );
    let layout = draw_popup_frame_with_meta(
        window,
        x,
        y,
        inner_w,
        inner_h,
        &title,
        Some((&summary, style.finder.dim)),
        PopupChrome::finder(style),
    )?;
    let mut mouse = PopupMouseLayout::new(MousePopup::Diagnostics);
    mouse.add_frame(layout);
    let mut scrollbars = Vec::new();
    let mut view = popup_window_view(window, layout);
    if popup.entries.is_empty() {
        draw_empty_state(&mut view, 0, "No diagnostics", style)?;
        return Ok(mouse);
    }
    let diagnostics_active = popup.focus == DiagnosticsPopupFocus::Diagnostics;

    let detail_rows = if popup.code_actions.is_some() {
        0
    } else if view.height >= DIAGNOSTIC_DETAIL_MIN_HEIGHT {
        ((view.height as usize) / 3).clamp(3, DIAGNOSTIC_DETAIL_MAX_ROWS)
    } else {
        0
    };
    let reserved_rows = if popup.code_actions.is_some() {
        CODE_ACTIONS_SPLIT_ROWS
    } else if detail_rows > 0 {
        detail_rows.saturating_add(1)
    } else {
        0
    };
    let list_capacity = (view.height as usize)
        .saturating_sub(reserved_rows)
        .clamp(1, DIAGNOSTIC_VISIBLE_ROWS);
    let mut start = popup.scroll.min(popup.entries.len());
    if popup.selected < start {
        start = popup.selected;
    }
    if popup.selected >= start.saturating_add(list_capacity) {
        start = popup
            .selected
            .saturating_add(1)
            .saturating_sub(list_capacity);
    }
    let end = (start + list_capacity).min(popup.entries.len());
    let list_rows = (end - start).min(view.height as usize) as u16;
    mouse.scrolls.push((
        MouseRect {
            x: view.x_offset,
            y: view.y_offset,
            width: view.width,
            height: (list_capacity as u16).min(view.height),
        },
        MouseScroll::List,
    ));
    scrollbars.push((
        (0, list_rows),
        (start, list_rows as usize, popup.entries.len()),
    ));
    let location_width = popup.entries[start..end]
        .iter()
        .map(|entry| text_width(&diagnostic_location(entry.line, entry.col)))
        .max()
        .unwrap_or(0) as u16;
    for (visible_idx, entry) in popup.entries[start..end].iter().enumerate() {
        let row = visible_idx as u16;
        if row >= view.height {
            break;
        }
        let idx = start + visible_idx;
        mouse.add_row(
            layout,
            row,
            MouseTarget::Entry {
                index: idx,
                identity: format!("{}:{}:{}", entry.line, entry.col, entry.message),
            },
        );
        let selected = idx == popup.selected;
        let base = draw_list_row_background(&mut view, row, selected, diagnostics_active, style)?;
        let muted = style.finder.dim.with_colors(style.finder.dim.fg, base.bg);
        let severity = severity_color(style, entry.severity);
        view.write_str_styled(
            row,
            LIST_BADGE_COL,
            severity_glyph(entry.severity, style.icons_enabled),
            severity.with_colors(severity.fg, base.bg).into(),
        )?;

        let location_col = view
            .width
            .saturating_sub(location_width.saturating_add(ROW_END_PADDING));
        let message_w = location_col.saturating_sub(LIST_TEXT_COL + COLUMN_GAP) as usize;
        view.write_str_styled(
            row,
            LIST_TEXT_COL,
            &clip_with_ellipsis(&entry.summary, message_w),
            base.into(),
        )?;
        if message_w > 0 {
            let location = diagnostic_location(entry.line, entry.col);
            let location = format!("{location:>width$}", width = location_width as usize);
            view.write_str_styled(row, location_col, &location, muted.into())?;
        }
    }

    let separator_row = list_rows;
    if let Some(code_actions) = popup.code_actions.as_ref() {
        let (actions, scrollbar) = draw_diagnostics_code_actions_split(
            &mut view,
            separator_row,
            code_actions,
            popup.focus == DiagnosticsPopupFocus::CodeActions,
            style,
        )?;
        mouse.clicks.extend(actions.clicks);
        mouse.scrolls.extend(actions.scrolls);
        scrollbars.extend(scrollbar);
    } else if detail_rows > 0
        && let Some(selected) = popup.entries.get(popup.selected)
    {
        scrollbars.extend(draw_diagnostic_detail(
            &mut view,
            separator_row,
            selected,
            popup.detail_scroll,
            &mut mouse,
            style,
        )?);
    }

    for (track, rows) in scrollbars {
        draw_popup_scrollbar(window, layout, track, rows, style)?;
    }
    Ok(mouse)
}

/// Draws the selected diagnostic in full below the list: its severity and
/// position, with the quick-fix key at the right, then the wrapped message.
/// Returns the message's scrollbar.
fn draw_diagnostic_detail(
    view: &mut WindowView<'_>,
    separator_row: u16,
    entry: &DiagnosticsPopupEntry,
    detail_scroll: usize,
    mouse: &mut PopupMouseLayout,
    style: &UiStyle,
) -> minui::Result<Option<Scrollbar>> {
    let header_row = separator_row.saturating_add(1);
    if header_row >= view.height {
        return Ok(None);
    }
    draw_popup_view_divider(view, separator_row, style.finder.border)?;

    let severity = severity_color(style, entry.severity);
    view.write_str_styled(
        header_row,
        LIST_BADGE_COL,
        severity_glyph(entry.severity, style.icons_enabled),
        severity.into(),
    )?;
    let name = severity_name(entry.severity);
    view.write_str_styled(
        header_row,
        LIST_TEXT_COL,
        name,
        severity.overlay(style.section_title.into()),
    )?;
    let location_col = LIST_TEXT_COL + text_width(name) as u16 + COLUMN_GAP;
    let location = diagnostic_location(entry.line, entry.col);
    view.write_str_styled(header_row, location_col, &location, style.finder.dim.into())?;
    let hint_w = text_width(QUICK_FIX_KEY) + 1 + text_width(QUICK_FIX_HINT);
    let hint_col = view.width.saturating_sub(hint_w as u16 + ROW_END_PADDING);
    if hint_col > location_col + text_width(&location) as u16 + COLUMN_GAP {
        view.write_str_styled(
            header_row,
            hint_col,
            QUICK_FIX_KEY,
            style.bold(style.finder.text).into(),
        )?;
        view.write_str_styled(
            header_row,
            hint_col + text_width(QUICK_FIX_KEY) as u16 + 1,
            QUICK_FIX_HINT,
            style.finder.dim.into(),
        )?;
    }

    let body_row = header_row.saturating_add(1);
    let body_rows = view.height.saturating_sub(body_row);
    let body_width = view.width.saturating_sub(LIST_TEXT_COL + ROW_END_PADDING) as usize;
    if body_rows == 0 || body_width == 0 {
        return Ok(None);
    }
    let wrapped = wrap_text_to_cells(&entry.message, body_width);
    mouse.scrolls.push((
        MouseRect {
            x: view.x_offset + LIST_TEXT_COL,
            y: view.y_offset + body_row,
            width: body_width as u16,
            height: body_rows,
        },
        MouseScroll::Details,
    ));
    let first = detail_scroll.min(wrapped.len().saturating_sub(usize::from(body_rows)));
    for (idx, line) in wrapped
        .iter()
        .skip(first)
        .take(usize::from(body_rows))
        .enumerate()
    {
        view.write_str_styled(
            body_row + idx as u16,
            LIST_TEXT_COL,
            &clip_text_to_cells(line, body_width),
            style.finder.text.into(),
        )?;
    }
    Ok(Some((
        (body_row, body_rows),
        (first, usize::from(body_rows), wrapped.len()),
    )))
}

pub fn draw_code_actions_popup(
    popup: &CodeActionPopup,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<PopupMouseLayout> {
    let (term_w, term_h) = window.get_size();
    let (inner_w, max_inner_h) = popup_inner_size(
        term_w,
        term_h,
        style.finder.width_percent,
        style.finder.height_percent,
        style.finder.min_width,
        style.finder.min_height,
    );
    // The popup fits its actions, below a line naming what they fix.
    let context_rows = if popup.title.is_empty() { 0 } else { 2 };
    let inner_h = (context_rows
        + popup
            .entries
            .len()
            .clamp(1, usize::from(CODE_ACTION_VISIBLE_ROWS)) as u16)
        .min(max_inner_h);
    let (x, y) = anchored_popup_origin(term_w, term_h, inner_w, inner_h);
    let title = popup_title(
        PopupKind::CodeActions,
        CODE_ACTIONS_TITLE,
        style.icons_enabled,
    );
    let count = match popup.entries.len() {
        1 => "1 action".to_string(),
        count => format!("{count} actions"),
    };
    let layout = draw_popup_frame_with_meta(
        window,
        x,
        y,
        inner_w,
        inner_h,
        &title,
        Some((&count, style.finder.dim)),
        PopupChrome::finder(style),
    )?;
    let mut view = popup_window_view(window, layout);
    let list_start_row = if context_rows > 0 && view.height > context_rows {
        view.write_str_styled(
            0,
            LIST_BADGE_COL,
            &clip_with_ellipsis(
                &popup.title,
                view.width.saturating_sub(LIST_BADGE_COL + ROW_END_PADDING) as usize,
            ),
            style.finder.dim.into(),
        )?;
        draw_popup_view_divider(&mut view, 1, style.finder.border)?;
        context_rows
    } else {
        0
    };
    let (mut mouse, scrollbar) = draw_code_action_entries(
        &mut view,
        list_start_row,
        popup.entries.as_slice(),
        popup.selected,
        popup.scroll,
        true,
        style,
    )?;
    if let Some((track, rows)) = scrollbar {
        draw_popup_scrollbar(window, layout, track, rows, style)?;
    }
    mouse.add_frame(layout);
    Ok(mouse)
}

fn draw_diagnostics_code_actions_split(
    view: &mut WindowView<'_>,
    separator_row: u16,
    pane: &DiagnosticsCodeActionsPane,
    active: bool,
    style: &UiStyle,
) -> minui::Result<(PopupMouseLayout, Option<Scrollbar>)> {
    let empty = PopupMouseLayout::new(MousePopup::Diagnostics);
    let header_row = separator_row.saturating_add(1);
    if header_row >= view.height {
        return Ok((empty, None));
    }
    draw_popup_view_divider(view, separator_row, style.finder.border)?;
    let header_style = if active {
        style.finder.query_title
    } else {
        style.finder.dim
    };
    view.write_str_styled(
        header_row,
        LIST_BADGE_COL,
        QUICK_FIXES_TITLE,
        style.section_title.overlay(header_style.into()),
    )?;
    // What the fixes are for follows the header, muted, then their count.
    let count = if pane.loading || pane.entries.is_empty() {
        String::new()
    } else {
        pane.entries.len().to_string()
    };
    let count_w = text_width(&count) as u16;
    let count_col = view.width.saturating_sub(count_w + ROW_END_PADDING);
    let context_col = LIST_BADGE_COL + text_width(QUICK_FIXES_TITLE) as u16 + COLUMN_GAP;
    let context_w = count_col
        .saturating_sub(context_col)
        .saturating_sub(if count.is_empty() { 0 } else { COLUMN_GAP });
    if context_w > 0 {
        view.write_str_styled(
            header_row,
            context_col,
            &clip_with_ellipsis(&pane.title, usize::from(context_w)),
            style.finder.dim.into(),
        )?;
        view.write_str_styled(header_row, count_col, &count, style.finder.dim.into())?;
    }
    let list_start_row = header_row.saturating_add(1);
    if pane.loading || pane.entries.is_empty() {
        let message = if pane.loading {
            "Loading quick fixes…"
        } else {
            "No quick fixes"
        };
        if list_start_row < view.height {
            view.write_str_styled(
                list_start_row,
                LIST_TEXT_COL,
                &clip_text_to_cells(message, view.width.saturating_sub(LIST_TEXT_COL) as usize),
                style.italic(style.finder.dim).into(),
            )?;
        }
        return Ok((empty, None));
    }
    let (mut mouse, scrollbar) = draw_code_action_entries(
        view,
        list_start_row,
        pane.entries.as_slice(),
        pane.selected,
        pane.scroll,
        active,
        style,
    )?;
    mouse.kind = MousePopup::Diagnostics;
    for (_, target) in &mut mouse.clicks {
        if let MouseTarget::Entry { index, identity } = target {
            *target = MouseTarget::DiagnosticAction {
                index: *index,
                identity: std::mem::take(identity),
            };
        }
    }
    for (_, scroll) in &mut mouse.scrolls {
        *scroll = MouseScroll::Actions;
    }
    Ok((mouse, scrollbar))
}

/// Draws code actions from `list_start_row` down: a star marks the preferred
/// fix, and each action's kind sits muted at the right. Returns the list's
/// scrollbar.
fn draw_code_action_entries(
    view: &mut WindowView<'_>,
    list_start_row: u16,
    entries: &[CodeActionPopupEntry],
    selected_index: usize,
    scroll: usize,
    active: bool,
    style: &UiStyle,
) -> minui::Result<(PopupMouseLayout, Option<Scrollbar>)> {
    let mut mouse = PopupMouseLayout::new(MousePopup::CodeActions);
    let available_rows = view.height.saturating_sub(list_start_row);
    mouse.scrolls.push((
        MouseRect {
            x: view.x_offset,
            y: view.y_offset.saturating_add(list_start_row),
            width: view.width,
            height: available_rows,
        },
        MouseScroll::List,
    ));
    let list_capacity = available_rows.clamp(1, CODE_ACTION_VISIBLE_ROWS) as usize;
    let mut start = scroll.min(entries.len());
    if selected_index < start {
        start = selected_index;
    }
    if selected_index >= start.saturating_add(list_capacity) {
        start = selected_index
            .saturating_add(1)
            .saturating_sub(list_capacity);
    }
    let end = (start + list_capacity).min(entries.len());

    for (visible_idx, entry) in entries[start..end].iter().enumerate() {
        let row = list_start_row.saturating_add(visible_idx as u16);
        if row >= view.height {
            break;
        }
        let idx = start + visible_idx;
        mouse.clicks.push((
            MouseRect {
                x: view.x_offset,
                y: view.y_offset.saturating_add(row),
                width: view.width,
                height: 1,
            },
            MouseTarget::Entry {
                index: idx,
                identity: entry.title.clone(),
            },
        ));
        let selected = idx == selected_index;
        let base = draw_list_row_background(view, row, selected, active, style)?;
        if entry.preferred {
            let badge = style.popup.marker;
            view.write_str_styled(
                row,
                LIST_BADGE_COL,
                PREFERRED_BADGE,
                badge.with_colors(badge.fg, base.bg).into(),
            )?;
        }

        // The title comes first: the kind shows only beside enough of it.
        let available = view.width.saturating_sub(LIST_TEXT_COL + ROW_END_PADDING);
        let kind = entry.kind.as_deref().unwrap_or_default();
        let kind_w = text_width(kind) as u16;
        let title_min = (text_width(&entry.title) as u16).min(CODE_ACTION_TITLE_MIN_WIDTH);
        let kind = if kind_w + COLUMN_GAP + title_min <= available {
            kind
        } else {
            ""
        };
        let kind_col = view.width.saturating_sub(kind_w + ROW_END_PADDING);
        let title_end = if kind.is_empty() {
            view.width.saturating_sub(ROW_END_PADDING)
        } else {
            kind_col.saturating_sub(COLUMN_GAP)
        };
        let title_w = title_end.saturating_sub(LIST_TEXT_COL) as usize;
        view.write_str_styled(
            row,
            LIST_TEXT_COL,
            &clip_with_ellipsis(&entry.title, title_w),
            base.into(),
        )?;
        if !kind.is_empty() {
            let muted = style.finder.dim.with_colors(style.finder.dim.fg, base.bg);
            view.write_str_styled(row, kind_col, kind, muted.into())?;
        }
    }

    let shown = (end - start).min(usize::from(available_rows));
    Ok((
        mouse,
        Some((
            (list_start_row, shown as u16),
            (start, shown, entries.len()),
        )),
    ))
}

/// Counts diagnostics by severity, most severe first, such as
/// "2 errors · 1 warning", or gives just the total when that is wider than
/// `max_width`.
fn diagnostics_summary(
    severities: impl Iterator<Item = DiagnosticSeverity>,
    max_width: usize,
) -> String {
    const NAMES: [(&str, &str); 4] = [
        ("error", "errors"),
        ("warning", "warnings"),
        ("info", "info"),
        ("hint", "hints"),
    ];
    let mut counts = [0usize; 4];
    for severity in severities {
        counts[severity.sort_rank() as usize] += 1;
    }
    let summary = counts
        .iter()
        .zip(NAMES)
        .filter(|(count, _)| **count > 0)
        .map(|(&count, (one, many))| format!("{count} {}", if count == 1 { one } else { many }))
        .collect::<Vec<_>>()
        .join(" · ");
    if text_width(&summary) <= max_width {
        summary
    } else {
        format!("{} total", counts.iter().sum::<usize>())
    }
}

fn diagnostic_location(line: usize, col: usize) -> String {
    format!("{}:{}", line + 1, col + 1)
}

fn severity_name(severity: DiagnosticSeverity) -> &'static str {
    match severity {
        DiagnosticSeverity::Error => "Error",
        DiagnosticSeverity::Warning => "Warning",
        DiagnosticSeverity::Information => "Info",
        DiagnosticSeverity::Hint => "Hint",
    }
}

fn severity_glyph(severity: DiagnosticSeverity, icons_enabled: bool) -> &'static str {
    let glyphs = if icons_enabled {
        DIAGNOSTIC_ICONS
    } else {
        DIAGNOSTIC_FALLBACKS
    };
    glyphs[severity.sort_rank() as usize]
}

fn severity_color(style: &UiStyle, severity: DiagnosticSeverity) -> TextStyle {
    let popup_bg = style.finder.text.bg;
    match severity {
        DiagnosticSeverity::Error => style
            .diagnostic_inline
            .error
            .with_colors(style.diagnostic_inline.error.fg, popup_bg),
        DiagnosticSeverity::Warning => style
            .diagnostic_inline
            .warning
            .with_colors(style.diagnostic_inline.warning.fg, popup_bg),
        DiagnosticSeverity::Information => style
            .diagnostic_inline
            .information
            .with_colors(style.diagnostic_inline.information.fg, popup_bg),
        DiagnosticSeverity::Hint => style
            .diagnostic_inline
            .hint
            .with_colors(style.diagnostic_inline.hint.fg, popup_bg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_code_actions_keep_their_titles() {
        use crate::app::state::{CodeActionPopup, CodeActionPopupEntry};
        let popup = CodeActionPopup {
            title: String::new(),
            entries: vec![CodeActionPopupEntry {
                title: "Organize imports".into(),
                kind: Some("source.organizeImports".into()),
                preferred: false,
            }],
            selected: 0,
            scroll: 0,
        };
        let style = UiStyle {
            finder: crate::ui::style::FinderStyle {
                width_percent: 1,
                min_width: 28,
                ..UiStyle::default().finder
            },
            ..UiStyle::default()
        };
        let mut window = crate::tests::TestWindow::new(60, 20);
        draw_code_actions_popup(&popup, &style, &mut window).unwrap();
        let text: String = (0..20).map(|row| window.row_text(row) + "\n").collect();
        assert!(text.contains("Organize imports"), "{text}");
        assert!(!text.contains("organizeImports"), "{text}");
    }

    #[test]
    fn hover_moves_left_rather_than_cover_the_cursor() {
        // Too tall for above or below, and too wide for the right.
        let (x, y) = symbol_info_position(80, 18, 26, 12, 74, 8);
        assert_eq!((x, y), (46, 0));
        // Room on the right keeps it beside the cursor.
        assert_eq!(symbol_info_position(80, 18, 26, 12, 10, 8), (11, 0));
        // Room below keeps it as far right as it goes, off the cursor's row.
        assert_eq!(symbol_info_position(80, 40, 26, 12, 74, 8), (52, 9));
    }

    fn build_symbol_info_display_lines(
        blocks: &[SymbolInfoBlock],
        width: usize,
    ) -> Vec<SymbolInfoDisplayLine> {
        wrap_symbol_info_lines(&build_symbol_info_source_lines(blocks), width)
    }

    fn markdown_render_lines(text: &str, width: usize) -> Vec<SymbolInfoDisplayLine> {
        wrap_symbol_info_lines(&markdown_source_lines(text), width)
    }

    fn plain_text_render_lines(text: &str, width: usize) -> Vec<SymbolInfoDisplayLine> {
        wrap_symbol_info_lines(&plain_text_source_lines(text), width)
    }

    fn symbol_info_line_spans(text: &str, kind: &SymbolInfoDisplayKind) -> Vec<LineSyntaxSpan> {
        source_render_lines(text, kind.clone()).remove(0).spans
    }
    use crate::app::state::{SymbolInfoBlock, SymbolInfoDisplayKind, SymbolInfoKind};
    use crate::ui::syntax::SyntaxLanguage;

    #[test]
    fn hover_highlighting_keeps_multiline_context_when_rewrapped() {
        let blocks = [SymbolInfoBlock {
            kind: SymbolInfoKind::Code {
                language: Some("rust".to_string()),
            },
            text: "/* a comment\nwith 雪 across lines */\nfn main() {}".to_string(),
        }];
        let source = build_symbol_info_source_lines(&blocks);
        let comment = source[1].spans[0].role;
        assert_eq!(comment, crate::ui::style::SyntaxRole::Comment);
        for width in [12, 72, 18] {
            let wrapped = wrap_symbol_info_lines(&source, width);
            assert!(wrapped.iter().any(|line| line.text.contains("雪")));
            for line in &wrapped {
                assert!(
                    line.spans
                        .iter()
                        .all(|span| span.end_byte <= line.text.len())
                );
            }
            let continued = wrapped
                .iter()
                .find(|line| line.text.contains("with"))
                .unwrap();
            assert!(continued.spans.iter().all(|span| span.role == comment));
        }
    }

    #[test]
    fn markdown_render_lines_keeps_untyped_fenced_code_blocks_separate() {
        let lines = markdown_render_lines("Before\n```\nlet value = 1;\n```\nAfter", 80);

        assert_eq!(lines.len(), 3);
        assert!(matches!(lines[0].kind, SymbolInfoDisplayKind::Markdown));
        assert_eq!(lines[0].text, "Before");
        assert!(matches!(
            lines[1].kind,
            SymbolInfoDisplayKind::Code { language: None }
        ));
        assert_eq!(lines[1].text, "let value = 1;");
        assert!(matches!(lines[2].kind, SymbolInfoDisplayKind::Markdown));
        assert_eq!(lines[2].text, "After");
    }

    #[test]
    fn markdown_render_lines_treats_indented_blocks_as_code() {
        let lines =
            markdown_render_lines("Use mod.\n\n    mod foo {\n        mod bar {\n    }\n", 80);

        assert!(matches!(lines[0].kind, SymbolInfoDisplayKind::Markdown));
        assert_eq!(lines[0].text, "Use mod.");
        let code_lines = lines
            .iter()
            .filter(|line| matches!(line.kind, SymbolInfoDisplayKind::Code { language: None }))
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(code_lines, vec!["mod foo {", "    mod bar {", "}"]);
    }

    #[test]
    fn wrapped_markdown_segments_keep_spans_within_segment_bounds() {
        let lines = build_symbol_info_display_lines(
            &[SymbolInfoBlock {
                kind: SymbolInfoKind::Markdown,
                text: "Organize code into [modules](https://doc.rust-lang.org/stable/reference/items/modules.html).".to_string(),
            }],
            32,
        );

        let wrapped_markdown = lines
            .into_iter()
            .filter(|line| matches!(line.kind, SymbolInfoDisplayKind::Markdown))
            .collect::<Vec<_>>();
        assert!(wrapped_markdown.len() > 1);
        for line in wrapped_markdown {
            for span in line.spans {
                assert!(span.end_byte <= line.text.len());
            }
        }
    }

    #[test]
    fn wrapped_code_comment_tails_preserve_comment_colouring() {
        let lines = build_symbol_info_display_lines(
            &[SymbolInfoBlock {
                kind: SymbolInfoKind::Code {
                    language: Some("go".to_string()),
                },
                text: "position int // 👩🏽‍💻 current position in input (points to current char)"
                    .to_string(),
            }],
            36,
        );

        let wrapped_code = lines
            .into_iter()
            .filter(|line| matches!(line.kind, SymbolInfoDisplayKind::Code { .. }))
            .collect::<Vec<_>>();
        assert!(wrapped_code.len() > 1);
        assert!(!wrapped_code[1].spans.is_empty());
        let first_role = wrapped_code[1].spans[0].role;
        assert!(
            wrapped_code[1]
                .spans
                .iter()
                .all(|span| span.role == first_role)
        );
        assert!(
            wrapped_code[1]
                .spans
                .iter()
                .any(|span| span.start_byte == 0 && span.end_byte == wrapped_code[1].text.len())
        );
    }

    #[test]
    fn plain_text_render_lines_treats_indented_blocks_as_code() {
        let lines =
            plain_text_render_lines("Use mod.\n\n    mod foo {\n        mod bar {\n    }\n", 80);
        let code_lines = lines
            .iter()
            .filter(|line| matches!(line.kind, SymbolInfoDisplayKind::Code { language: None }))
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(code_lines, vec!["mod foo {", "    mod bar {", "}"]);
    }

    #[test]
    fn untyped_code_blocks_render_monochromatically() {
        let spans = symbol_info_line_spans(
            "fn baz() {}",
            &SymbolInfoDisplayKind::Code { language: None },
        );
        assert!(spans.is_empty());

        let typed_spans = symbol_info_line_spans(
            "fn baz() {}",
            &SymbolInfoDisplayKind::Code {
                language: Some(SyntaxLanguage::Rust),
            },
        );
        assert!(!typed_spans.is_empty());
    }
}
