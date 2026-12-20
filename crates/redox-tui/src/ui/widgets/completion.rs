use crate::ui::helpers::text_width;
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::popup::selection_aware_color;
use std::ops::Range;

use minui::Window;
use minui::widgets::WindowView;
use unicode_segmentation::UnicodeSegmentation;

use crate::app::{CompletionEntry, CompletionPopup};
use crate::ui::UiStyle;
use crate::ui::icons::completion_kind_icon;
use crate::ui::style::SyntaxRole;
use crate::ui::widgets::popup::{
    MousePopup, MouseRect, MouseScroll, MouseTarget, PopupChrome, PopupLayout, PopupMouseLayout,
    clip_text_to_cells, draw_list_row_background, draw_popup_frame_at, draw_popup_scrollbar,
    popup_window_view,
};

const COMPLETION_VISIBLE_ROWS: usize = 8;
const COMPLETION_MIN_WIDTH: u16 = 28;
const COMPLETION_MAX_WIDTH: u16 = 72;
const COMPLETION_SELECTOR_GAP: usize = 1;
const COMPLETION_TRAILING_PADDING: usize = 1;
const COMPLETION_KIND_GAP: usize = 2;
const COMPLETION_MIN_KEYWORD_WIDTH: usize = 8;

/// Vertical layout in pane-local rows. The preview and menu never overlap.
#[derive(Clone, Copy)]
pub(crate) struct CompletionRows {
    pub preview: usize,
    menu: Option<(u16, usize)>,
}

impl CompletionRows {
    pub(crate) fn new(
        width: u16,
        height: u16,
        cursor: u16,
        entries: usize,
        requested: Option<usize>,
    ) -> Self {
        let below = height.saturating_sub(cursor.saturating_add(1)) as usize;
        let mut rows = Self {
            preview: requested.unwrap_or_default().min(below),
            menu: None,
        };
        if width < COMPLETION_MIN_WIDTH || cursor >= height || entries == 0 {
            return rows;
        }
        let wanted = entries.min(COMPLETION_VISIBLE_ROWS);
        let above_capacity = (cursor as usize).saturating_sub(2).min(wanted);
        let below_capacity = below.saturating_sub(2).min(wanted);
        // Pick the side before the first streamed line arrives.
        if above_capacity > below_capacity || (requested.is_some() && above_capacity == wanted) {
            rows.menu = Some((cursor - above_capacity as u16 - 2, above_capacity));
        } else if below_capacity > 0 {
            // Keep at least three choices when possible. The remaining entries scroll.
            let reserved = below_capacity.min(3);
            rows.preview = rows.preview.min(below - reserved - 2);
            let capacity = below_capacity.min(below - rows.preview - 2);
            rows.menu = Some((cursor + 1 + rows.preview as u16, capacity));
        }
        rows
    }
}

pub(crate) fn draw_completion_popup(
    popup: &CompletionPopup,
    style: &UiStyle,
    window: &mut dyn Window,
    anchor_x: u16,
    pane_top: u16,
    rows: CompletionRows,
) -> minui::Result<Option<PopupMouseLayout>> {
    let Some((local_y, capacity)) = rows.menu else {
        return Ok(None);
    };
    let y = pane_top.saturating_add(local_y);
    let (term_w, _) = window.get_size();
    let layout = completion_layout(popup, term_w, style.icons_enabled);
    let width = layout.width;
    let x = anchor_x.min(term_w.saturating_sub(width));

    let frame = draw_popup_frame_at(
        window,
        x,
        y,
        width.saturating_sub(2),
        capacity as u16,
        "",
        PopupChrome::finder(style),
    )?;
    let mut mouse = PopupMouseLayout::new(MousePopup::Completion);
    mouse.add_frame(frame);
    mouse.scrolls.push((frame.into(), MouseScroll::List));
    let (clicks, first) = draw_entries(
        &mut popup_window_view(window, frame),
        popup,
        style,
        frame,
        layout,
        capacity,
    )?;
    mouse.clicks = clicks;
    draw_popup_scrollbar(
        window,
        frame,
        (0, capacity as u16),
        (first, capacity, popup.entries.len()),
        style,
    )?;
    Ok(Some(mouse))
}

pub fn draw_completion_preview(
    window: &mut dyn Window,
    style: &UiStyle,
    x: u16,
    y: u16,
    available_width: u16,
    text: &str,
    suffix: &str,
) -> minui::Result<()> {
    if text.is_empty() || available_width == 0 {
        return Ok(());
    }
    let preview = clip_text_to_cells(text, available_width as usize);
    if preview.is_empty() {
        return Ok(());
    }
    let color = style.completion_ghost;
    window.write_str_styled(y, x, &preview, color.into())?;

    let used_width = text_width(&preview) as u16;
    let remaining_width = available_width.saturating_sub(used_width);
    if remaining_width == 0 || suffix.is_empty() {
        return Ok(());
    }
    let suffix = clip_text_to_cells(suffix, remaining_width as usize);
    if suffix.is_empty() {
        return Ok(());
    }
    window.write_str_styled(
        y,
        x.saturating_add(used_width),
        &suffix,
        style.editor_text.into(),
    )
}

#[derive(Debug, Clone, Copy)]
struct CompletionLayout {
    width: u16,
    keyword_width: usize,
    kind_width: usize,
}

fn completion_layout(
    popup: &CompletionPopup,
    term_w: u16,
    icons_enabled: bool,
) -> CompletionLayout {
    let entries = popup.entries.iter();
    let keyword_width = entries
        .clone()
        .map(|entry| text_width(&entry.keyword))
        .max()
        .unwrap_or(12)
        .min(36);
    let kind_width = entries
        .filter_map(|entry| completion_kind_display(entry.kind.as_deref(), icons_enabled))
        .map(text_width)
        .max()
        .unwrap_or(0)
        .min(12);
    let kind_gap = usize::from(kind_width > 0) * COMPLETION_KIND_GAP;
    let content_width = 1
        + COMPLETION_SELECTOR_GAP
        + keyword_width
        + kind_gap
        + kind_width
        + COMPLETION_TRAILING_PADDING;
    let available = term_w.saturating_sub(2).max(1) as usize;
    let width = content_width
        .saturating_add(2)
        .clamp(COMPLETION_MIN_WIDTH as usize, COMPLETION_MAX_WIDTH as usize)
        .min(available)
        .max(COMPLETION_MIN_WIDTH.min(term_w) as usize) as u16;

    let inner_available = width.saturating_sub(2) as usize;
    let fixed_width = completion_fixed_width(kind_width);
    let keyword_width = keyword_width
        .min(inner_available.saturating_sub(fixed_width))
        .max(COMPLETION_MIN_KEYWORD_WIDTH);

    CompletionLayout {
        width,
        keyword_width,
        kind_width,
    }
}

fn completion_fixed_width(kind_width: usize) -> usize {
    1 + COMPLETION_SELECTOR_GAP
        + usize::from(kind_width > 0) * COMPLETION_KIND_GAP
        + kind_width
        + COMPLETION_TRAILING_PADDING
}

fn completion_kind_display(kind: Option<&str>, icons_enabled: bool) -> Option<&str> {
    if icons_enabled {
        kind.and_then(completion_kind_icon).or(kind)
    } else {
        kind
    }
}

/// Draws the visible completions and returns their click targets and the
/// index of the first one shown.
fn draw_entries(
    view: &mut WindowView<'_>,
    popup: &CompletionPopup,
    style: &UiStyle,
    frame: PopupLayout,
    layout: CompletionLayout,
    capacity: usize,
) -> minui::Result<(Vec<(MouseRect, MouseTarget)>, usize)> {
    let mut clicks = Vec::new();
    let entries: &[CompletionEntry] = &popup.entries;
    let selected = popup.selected.min(entries.len().saturating_sub(1));
    let start = popup
        .scroll
        .min(entries.len().saturating_sub(capacity))
        .min(selected)
        .max(selected.saturating_sub(capacity.saturating_sub(1)));
    let end = (start + capacity).min(entries.len());

    for (visible_idx, entry) in entries[start..end].iter().enumerate() {
        let idx = start + visible_idx;
        let row = visible_idx as u16;
        clicks.push((
            MouseRect {
                x: frame.x.saturating_add(1),
                y: frame.y.saturating_add(1 + row),
                width: frame.inner_w,
                height: 1,
            },
            MouseTarget::Entry {
                index: idx,
                identity: entry.keyword.clone(),
            },
        ));
        let is_selected = idx == selected;
        let base = draw_list_row_background(view, row, is_selected, true, style)?;
        let keyword_style = selection_aware_color(style.completion_keyword, base, is_selected);
        let match_style = selection_aware_color(style.completion_match, base, is_selected);

        let keyword_col = 1 + COMPLETION_SELECTOR_GAP as u16;
        let keyword = clip_text_to_cells(&entry.keyword, layout.keyword_width);
        draw_completion_keyword(
            view,
            row,
            keyword_col,
            &keyword,
            &entry.highlights,
            keyword_style,
            match_style,
        )?;

        if layout.kind_width > 0
            && let Some(kind) = completion_kind_display(entry.kind.as_deref(), style.icons_enabled)
        {
            let kind = clip_text_to_cells(kind, layout.kind_width);
            let kind_col = frame
                .inner_w
                .saturating_sub(COMPLETION_TRAILING_PADDING as u16 + layout.kind_width as u16);
            let kind_style = completion_kind_color(style, entry, base);
            view.write_str_styled(row, kind_col, &kind, kind_style.into())?;
        }
    }

    Ok((clicks, start))
}

fn draw_completion_keyword(
    window: &mut WindowView<'_>,
    row: u16,
    start_col: u16,
    keyword: &str,
    highlights: &[Range<usize>],
    base: TextStyle,
    highlighted: TextStyle,
) -> minui::Result<()> {
    let highlighted = TextStyle {
        format: base.format.merge(highlighted.format),
        ..highlighted
    };
    let mut segment_start = 0usize;
    let mut segment_highlighted = None;
    let mut column = start_col;
    for (byte_index, grapheme) in keyword.grapheme_indices(true) {
        let grapheme_end = byte_index.saturating_add(grapheme.len());
        let is_highlighted = highlights
            .iter()
            .any(|range| byte_index < range.end && grapheme_end > range.start);
        if let Some(current) = segment_highlighted
            && current != is_highlighted
        {
            let segment = &keyword[segment_start..byte_index];
            window.write_str_styled(
                row,
                column,
                segment,
                (if current { highlighted } else { base }).into(),
            )?;
            column = column.saturating_add(text_width(segment) as u16);
            segment_start = byte_index;
        }
        segment_highlighted = Some(is_highlighted);
    }
    if let Some(is_highlighted) = segment_highlighted {
        window.write_str_styled(
            row,
            column,
            &keyword[segment_start..],
            (if is_highlighted { highlighted } else { base }).into(),
        )?;
    }
    Ok(())
}

/// Icons take their kind's syntax colour; spelled-out kinds stay muted.
fn completion_kind_color(style: &UiStyle, entry: &CompletionEntry, base: TextStyle) -> TextStyle {
    let color = if style.icons_enabled
        && entry
            .kind
            .as_deref()
            .and_then(completion_kind_icon)
            .is_some()
    {
        style
            .syntax
            .color_for(completion_keyword_role(entry.kind.as_deref()))
    } else {
        style.finder.dim
    };
    color.with_colors(color.fg, base.bg)
}

fn completion_keyword_role(kind: Option<&str>) -> SyntaxRole {
    match kind {
        Some("keyword") | Some("operator") => SyntaxRole::Keyword,
        Some("class") | Some("interface") | Some("struct") | Some("type") => SyntaxRole::Type,
        Some("constructor") => SyntaxRole::Constructor,
        Some("function") => SyntaxRole::Function,
        Some("method") => SyntaxRole::FunctionMethod,
        Some("field") | Some("property") => SyntaxRole::Property,
        Some("constant") => SyntaxRole::Constant,
        Some("variable") => SyntaxRole::VariableParameter,
        Some("snippet") => SyntaxRole::FunctionMacro,
        Some("module") => SyntaxRole::KeywordImport,
        _ => SyntaxRole::VariableParameter,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn popup_with_kind() -> CompletionPopup {
        CompletionPopup {
            entries: vec![CompletionEntry {
                kind: Some("function".to_string()),
                keyword: "very_long_completion_keyword".to_string(),
                highlights: std::iter::once(0..4).collect(),
            }],
            selected: 0,
            scroll: 0,
        }
    }

    #[test]
    fn completion_kind_display_falls_back_to_text_for_unknown_kinds() {
        assert_eq!(
            completion_kind_display(Some("unknown"), true),
            Some("unknown")
        );
        assert_eq!(completion_kind_display(Some("function"), true), Some("󰊕"));
        assert_eq!(
            completion_kind_display(Some("function"), false),
            Some("function")
        );
        assert_eq!(completion_kind_display(None, true), None);
    }

    #[test]
    fn completion_layout_keeps_keyword_and_kind_columns_separate() {
        let layout = completion_layout(&popup_with_kind(), COMPLETION_MIN_WIDTH, false);
        let inner_available = layout.width.saturating_sub(2) as usize;
        let used = layout.keyword_width + completion_fixed_width(layout.kind_width);

        assert!(layout.keyword_width >= COMPLETION_MIN_KEYWORD_WIDTH);
        assert!(layout.kind_width > 0);
        assert!(used <= inner_available);
    }
}
