use minui::Window;
use minui::widgets::WindowView;

use crate::app::{FramePerfStats, PerfPopup};
use crate::ui::helpers::text_width;
use crate::ui::icons::{PopupKind, popup_title};
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::popup::{
    PopupChrome, PopupLayout, draw_empty_state, draw_popup_frame_with_meta,
    draw_popup_view_divider, popup_inner_size, popup_window_view,
};
use crate::ui::{STATUS_BAR_HEIGHT_CELLS, UiStyle};

const PERF_TITLE: &str = "Performance";
const PERF_FRAME_BUDGET_MS: f32 = 1_000.0 / 60.0;
const PERF_LABEL_COL: u16 = 1;
const PERF_LABEL_WIDTH: u16 = 8;
const PERF_VALUE_WIDTH: u16 = 5;
const PERF_VALUE_COL: u16 = PERF_LABEL_COL + PERF_LABEL_WIDTH + 1;
const PERF_BAR_COL: u16 = PERF_VALUE_COL + PERF_VALUE_WIDTH + 2;
const PERF_END_PADDING: u16 = 1;
const BAR_FILLED: &str = "━";
const BAR_TRACK: &str = "─";

struct PerfRow {
    label: &'static str,
    value_ms: f32,
    warn_ms: f32,
    hot_ms: f32,
}

pub type PerfPopupLayout = PopupLayout;

/// Draws frame timings: the whole frame first, then a divider and its parts,
/// each with its average in milliseconds and a bar that fills as it nears its
/// limit.
pub fn draw_perf_popup_view(
    style: &UiStyle,
    window: &mut dyn Window,
    popup: PerfPopup,
) -> minui::Result<()> {
    let (vw, vh) = window.get_size();
    let frame = perf_popup_layout(vw, vh, style);
    let title = popup_title(PopupKind::Performance, PERF_TITLE, style.icons_enabled);
    let budget = format!("{PERF_FRAME_BUDGET_MS:.1} ms budget");
    let layout = draw_popup_frame_with_meta(
        window,
        frame.x,
        frame.y,
        frame.inner_w,
        frame.inner_h,
        &title,
        Some((&budget, style.perf.dim)),
        PopupChrome::perf(style),
    )?;
    let mut view = popup_window_view(window, layout);
    if layout.inner_w == 0 || layout.inner_h == 0 {
        return Ok(());
    }
    let Some(stats) = popup.stats else {
        return draw_empty_state(&mut view, 0, "Collecting frame stats…", style);
    };

    let rows = perf_rows(stats);
    let (frame_row, parts) = rows.split_first().expect("perf rows include the frame");
    draw_metric(&mut view, 0, frame_row, true, style)?;
    draw_popup_view_divider(&mut view, 1, style.perf.border)?;
    let mut row = 2;
    for part in parts {
        if row >= view.height {
            return Ok(());
        }
        draw_metric(&mut view, row, part, false, style)?;
        row += 1;
    }
    if row < view.height {
        let events = stats.event_count.to_string();
        draw_label_value(
            &mut view,
            row,
            ("events", style.perf.dim),
            (&events, style.perf.dim),
        )?;
    }
    Ok(())
}

fn draw_metric(
    view: &mut WindowView<'_>,
    row: u16,
    metric: &PerfRow,
    total: bool,
    style: &UiStyle,
) -> minui::Result<()> {
    let value = format!("{:.1}", metric.value_ms);
    let value_style = if total {
        style.bold(style.perf.value)
    } else {
        style.perf.value
    };
    let label_style = if total {
        style.perf.text
    } else {
        style.perf.label
    };
    draw_label_value(
        view,
        row,
        (metric.label, label_style),
        (&value, value_style),
    )?;
    let bar_w = view.width.saturating_sub(PERF_BAR_COL + PERF_END_PADDING);
    draw_bar(view, row, PERF_BAR_COL, bar_w, metric, style)
}

/// Writes a label and its value, right-aligned in the value column.
fn draw_label_value(
    view: &mut WindowView<'_>,
    row: u16,
    (label, label_style): (&str, TextStyle),
    (value, value_style): (&str, TextStyle),
) -> minui::Result<()> {
    view.write_str_styled(row, PERF_LABEL_COL, label, label_style.into())?;
    let value_w = text_width(value) as u16;
    let value_col = (PERF_VALUE_COL + PERF_VALUE_WIDTH).saturating_sub(value_w);
    view.write_str_styled(row, value_col, value, value_style.into())
}

pub fn perf_popup_inner_size(term_w: u16, term_h: u16, style: &UiStyle) -> (u16, u16) {
    let max_h = term_h.saturating_sub(STATUS_BAR_HEIGHT_CELLS);
    popup_inner_size(
        term_w,
        max_h,
        style.perf.width_percent,
        style.perf.height_percent,
        style.perf.min_width,
        style.perf.min_height,
    )
}

pub fn perf_popup_layout(term_w: u16, term_h: u16, style: &UiStyle) -> PerfPopupLayout {
    let (inner_w, inner_h) = perf_popup_inner_size(term_w, term_h, style);
    let x = term_w.saturating_sub(inner_w.saturating_add(2));
    PerfPopupLayout {
        x,
        y: 0,
        inner_w,
        inner_h,
    }
}

fn perf_rows(stats: FramePerfStats) -> [PerfRow; 10] {
    [
        PerfRow {
            label: "frame",
            value_ms: stats.frame_ms,
            warn_ms: PERF_FRAME_BUDGET_MS * 0.5,
            hot_ms: PERF_FRAME_BUDGET_MS * 0.85,
        },
        PerfRow {
            label: "flush",
            value_ms: stats.flush_ms,
            warn_ms: 1.0,
            hot_ms: 2.0,
        },
        PerfRow {
            label: "load",
            value_ms: stats.load_ms,
            warn_ms: 1.0,
            hot_ms: 3.0,
        },
        PerfRow {
            label: "snapshot",
            value_ms: stats.snapshot_ms,
            warn_ms: 1.0,
            hot_ms: 3.0,
        },
        PerfRow {
            label: "syntax",
            value_ms: stats.syntax_ms,
            warn_ms: 1.0,
            hot_ms: 3.0,
        },
        PerfRow {
            label: "overlays",
            value_ms: stats.overlays_ms,
            warn_ms: 1.0,
            hot_ms: 3.0,
        },
        PerfRow {
            label: "lines",
            value_ms: stats.lines_ms,
            warn_ms: 1.0,
            hot_ms: 3.0,
        },
        PerfRow {
            label: "status",
            value_ms: stats.status_ms,
            warn_ms: 0.5,
            hot_ms: 1.0,
        },
        PerfRow {
            label: "input",
            value_ms: stats.input_ms,
            warn_ms: 0.5,
            hot_ms: 1.0,
        },
        PerfRow {
            label: "other",
            value_ms: stats.other_ms,
            warn_ms: 1.0,
            hot_ms: 3.0,
        },
    ]
}

fn draw_bar(
    view: &mut WindowView<'_>,
    row: u16,
    col: u16,
    width: u16,
    perf: &PerfRow,
    style: &UiStyle,
) -> minui::Result<()> {
    if width == 0 {
        return Ok(());
    }

    let color = if perf.value_ms >= perf.hot_ms {
        style.perf.hot
    } else if perf.value_ms >= perf.warn_ms {
        style.perf.warn
    } else {
        style.perf.good
    };
    let ratio = (perf.value_ms / perf.hot_ms.max(0.1)).clamp(0.0, 1.0);
    let width = width as usize;
    let filled = (((width as f32) * ratio).round() as usize).min(width);
    // Anything measurable shows at least a sliver.
    let filled = if perf.value_ms >= 0.05 {
        filled.max(1)
    } else {
        filled
    };

    view.write_str_styled(row, col, &BAR_TRACK.repeat(width), style.perf.bar_bg.into())?;
    if filled > 0 {
        view.write_str_styled(row, col, &BAR_FILLED.repeat(filled), color.into())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::perf_popup_layout;
    use crate::ui::UiStyle;
    use crate::ui::widgets::popup::{PopupLayout, popup_occludes_cursor};

    #[test]
    fn perf_popup_layout_anchors_to_top_right() {
        let layout = perf_popup_layout(100, 40, &UiStyle::default());
        assert_eq!(layout.y, 0);
        assert_eq!(layout.x + layout.inner_w + 2, 100);
        assert_eq!(layout.inner_w, 42);
        assert_eq!(layout.inner_h, 12);
    }

    #[test]
    fn perf_popup_occludes_cursor_inside_frame_bounds() {
        let layout = PopupLayout {
            x: 20,
            y: 0,
            inner_w: 10,
            inner_h: 5,
        };

        assert!(popup_occludes_cursor(layout, 20, 0));
        assert!(popup_occludes_cursor(layout, 31, 6));
        assert!(!popup_occludes_cursor(layout, 19, 0));
        assert!(!popup_occludes_cursor(layout, 32, 6));
        assert!(!popup_occludes_cursor(layout, 31, 7));
    }
}
