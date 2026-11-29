//! Draws the buffer tab bar above the editor.

use minui::{Color, Window};
use redox_core::BufferId;

use crate::app::state::tabline::TabEntry;
use crate::ui::UiStyle;
use crate::ui::helpers::text_width;
use crate::ui::icons::{DIAGNOSTIC_ERROR, DIAGNOSTIC_WARNING, file_icon};
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::popup::clip_text_to_cells;

const ACTIVE_INDICATOR: &str = "▎";
const MODIFIED_MARKER: &str = "●";
const CLOSE_MARKER: &str = "×";
const OVERFLOW_LEFT: &str = "‹ ";
const OVERFLOW_RIGHT: &str = " ›";
/// Longest label drawn before clipping, so one long name cannot fill the bar.
const MAX_LABEL_CELLS: usize = 32;

/// A clickable tab, in columns of the tab bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TabHit {
    pub(crate) id: BufferId,
    pub(crate) x: u16,
    pub(crate) width: u16,
    pub(crate) close_x: u16,
}

struct TabPart {
    text: String,
    colors: TextStyle,
}

struct TabLayout {
    entry_index: usize,
    parts: Vec<TabPart>,
    width: u16,
    close_offset: u16,
}

/// Draws `tabs` across the first row of `window` and returns their click targets.
pub(crate) fn draw_tabline(
    tabs: &[TabEntry],
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<Vec<TabHit>> {
    let (width, height) = window.get_size();
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let fill = style.tabline.fill;
    window.write_str_styled(0, 0, &" ".repeat(width as usize), fill.into())?;
    if tabs.is_empty() {
        return Ok(Vec::new());
    }

    let layouts: Vec<TabLayout> = tabs
        .iter()
        .enumerate()
        .map(|(index, tab)| layout_tab(index, tab, style))
        .collect();
    let active = tabs.iter().position(|tab| tab.active).unwrap_or(0);
    let (first, last) = visible_range(&layouts, active, width);

    let mut hits = Vec::new();
    let mut x = 0u16;
    if first > 0 {
        window.write_str_styled(0, x, OVERFLOW_LEFT, fill.into())?;
        x += text_width(OVERFLOW_LEFT) as u16;
    }
    for layout in &layouts[first..last] {
        let start = x;
        for part in &layout.parts {
            let room = width.saturating_sub(x) as usize;
            if room == 0 {
                break;
            }
            let text = clip_text_to_cells(&part.text, room);
            window.write_str_styled(0, x, &text, part.colors.into())?;
            x = x.saturating_add(text_width(&text) as u16);
        }
        hits.push(TabHit {
            id: tabs[layout.entry_index].id,
            x: start,
            width: x - start,
            close_x: start + layout.close_offset,
        });
    }
    if last < layouts.len() {
        let marker_x = width.saturating_sub(text_width(OVERFLOW_RIGHT) as u16);
        window.write_str_styled(0, marker_x, OVERFLOW_RIGHT, fill.into())?;
    }
    Ok(hits)
}

fn layout_tab(entry_index: usize, tab: &TabEntry, style: &UiStyle) -> TabLayout {
    let base = if tab.active {
        style.tabline.active
    } else {
        style.tabline.inactive
    };
    let plain = TextStyle {
        format: Default::default(),
        ..base
    };
    let over = |overlay: TextStyle| TextStyle {
        fg: if overlay.fg == Color::Transparent {
            base.fg
        } else {
            overlay.fg
        },
        bg: if overlay.bg == Color::Transparent {
            base.bg
        } else {
            overlay.bg
        },
        format: overlay.format,
    };

    let mut parts = Vec::new();
    let indicator = if tab.active {
        TabPart {
            text: ACTIVE_INDICATOR.to_string(),
            colors: over(TextStyle {
                bg: Color::Transparent,
                ..style.tabline.indicator
            }),
        }
    } else {
        TabPart {
            text: " ".to_string(),
            colors: plain,
        }
    };
    parts.push(indicator);
    if style.icons_enabled
        && let Some(path) = &tab.path
    {
        parts.push(TabPart {
            text: format!(" {} ", file_icon(path)),
            colors: plain,
        });
    } else {
        parts.push(TabPart {
            text: " ".to_string(),
            colors: plain,
        });
    }
    parts.push(TabPart {
        text: clip_text_to_cells(&tab.label, MAX_LABEL_CELLS),
        colors: base,
    });
    if tab.errors > 0 || tab.warnings > 0 {
        let (icon, count, color) = if tab.errors > 0 {
            (
                if style.icons_enabled {
                    DIAGNOSTIC_ERROR
                } else {
                    "!"
                },
                tab.errors,
                style.diagnostic_inline.error.fg,
            )
        } else {
            (
                if style.icons_enabled {
                    DIAGNOSTIC_WARNING
                } else {
                    "△"
                },
                tab.warnings,
                style.diagnostic_inline.warning.fg,
            )
        };
        parts.push(TabPart {
            text: format!(" {icon}{count}"),
            colors: TextStyle::new(color, base.bg),
        });
    }
    parts.push(TabPart {
        text: " ".to_string(),
        colors: plain,
    });
    let close_offset: u16 = parts.iter().map(|part| text_width(&part.text) as u16).sum();
    parts.push(if tab.dirty {
        TabPart {
            text: MODIFIED_MARKER.to_string(),
            colors: over(TextStyle {
                bg: Color::Transparent,
                ..style.tabline.modified
            }),
        }
    } else {
        TabPart {
            text: CLOSE_MARKER.to_string(),
            colors: plain,
        }
    });
    parts.push(TabPart {
        text: " ".to_string(),
        colors: plain,
    });
    let width = parts.iter().map(|part| text_width(&part.text) as u16).sum();
    TabLayout {
        entry_index,
        parts,
        width,
        close_offset,
    }
}

/// The tabs to draw so the active one is always visible.
fn visible_range(layouts: &[TabLayout], active: usize, width: u16) -> (usize, usize) {
    let markers = text_width(OVERFLOW_LEFT) as u16 + text_width(OVERFLOW_RIGHT) as u16;
    let fits = |first: usize, last: usize| {
        let used: u16 = layouts[first..last]
            .iter()
            .map(|layout| layout.width)
            .fold(0u16, u16::saturating_add);
        let reserve = if first > 0 || last < layouts.len() {
            markers
        } else {
            0
        };
        used.saturating_add(reserve) <= width
    };
    let mut first = 0;
    while first < active && !fits(first, active + 1) {
        first += 1;
    }
    let mut last = active + 1;
    while last < layouts.len() && fits(first, last + 1) {
        last += 1;
    }
    (first, last.min(layouts.len()))
}
