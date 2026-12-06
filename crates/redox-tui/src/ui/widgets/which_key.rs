use minui::{Window, cell_width};

use crate::input::{WhichKeyEntry, WhichKeyPopup};
use crate::ui::widgets::popup::{
    MousePopup, MouseRect, MouseTarget, PopupChrome, PopupMouseLayout, clip_text_to_cells,
    draw_popup_frame_with_meta,
};
use crate::ui::{STATUS_BAR_HEIGHT_CELLS, UiStyle};

// Credit to https://github.com/folke/which-key.nvim for the inspiration here.

const HORIZONTAL_MARGIN: u16 = 1;
/// Columns between the frame and the entries on either side.
const CONTENT_PADDING: u16 = 1;
const MAX_COLUMNS: usize = 3;
const MIN_COLUMN_WIDTH: usize = 28;
const MAX_BODY_ROWS: usize = 9;
const KEY_WIDTH: usize = 18;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhichKeyLayout {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl WhichKeyLayout {
    pub fn occludes(self, x: u16, y: u16) -> bool {
        x >= self.x
            && x < self.x.saturating_add(self.width)
            && y >= self.y
            && y < self.y.saturating_add(self.height)
    }
}

pub(crate) fn draw_which_key_popup(
    popup: &WhichKeyPopup,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<Option<(WhichKeyLayout, PopupMouseLayout)>> {
    let (term_w, term_h) = window.get_size();
    let text_bottom = term_h.saturating_sub(STATUS_BAR_HEIGHT_CELLS);
    let width = term_w.saturating_sub(HORIZONTAL_MARGIN.saturating_mul(2));
    if popup.entries.is_empty() || width < 24 || text_bottom < 3 {
        return Ok(None);
    }

    let inner_w = width.saturating_sub(2);
    let content_width = inner_w.saturating_sub(CONTENT_PADDING * 2) as usize;
    let columns = (content_width / MIN_COLUMN_WIDTH)
        .clamp(1, MAX_COLUMNS)
        .min(popup.entries.len());
    let available_body_rows = (text_bottom as usize)
        .saturating_sub(2)
        .clamp(1, MAX_BODY_ROWS);
    let capacity = columns.saturating_mul(available_body_rows);
    let entries = visible_entries(&popup.entries, capacity);
    let body_rows = entries.len().div_ceil(columns).max(1);
    let height = body_rows as u16 + 2;
    let x = HORIZONTAL_MARGIN;
    let y = text_bottom.saturating_sub(height);
    let layout = WhichKeyLayout {
        x,
        y,
        width,
        height,
    };
    // The keys typed so far title the frame; the ellipsis says more can follow.
    let title = format!("{} …", popup.prefix);
    let frame = draw_popup_frame_with_meta(
        window,
        x,
        y,
        inner_w,
        body_rows as u16,
        &title,
        None,
        PopupChrome::new(
            style.which_key.edge,
            style.which_key.prefix,
            style.which_key.text,
        ),
    )?;
    let mut mouse = PopupMouseLayout::new(MousePopup::WhichKey);
    mouse.add_frame(frame);

    let column_width = (content_width / columns).max(1);
    let key_widths = column_key_widths(&entries, body_rows, column_width);
    for (index, entry) in entries.iter().enumerate() {
        let column = index / body_rows;
        let row = index % body_rows;
        let entry_x = x
            .saturating_add(1 + CONTENT_PADDING)
            .saturating_add((column.saturating_mul(column_width)) as u16);
        let entry_y = y.saturating_add(1 + row as u16);
        if entry.key != "…" {
            mouse.clicks.push((
                MouseRect {
                    x: entry_x,
                    y: entry_y,
                    width: column_width
                        .min(width.saturating_sub(entry_x.saturating_sub(x)) as usize)
                        as u16,
                    height: 1,
                },
                MouseTarget::Key(entry.key.clone()),
            ));
        }
        draw_entry(
            window,
            entry,
            style,
            (entry_x, entry_y),
            column_width,
            key_widths[column],
        )?;
    }

    Ok(Some((layout, mouse)))
}

fn column_key_widths(
    entries: &[WhichKeyEntry],
    body_rows: usize,
    column_width: usize,
) -> Vec<usize> {
    let max_key_width = KEY_WIDTH.min(column_width.saturating_sub(3));
    entries
        .chunks(body_rows.max(1))
        .map(|column| {
            column
                .iter()
                .map(|entry| cell_width(&entry.key, minui::TabPolicy::Fixed(4)) as usize)
                .max()
                .unwrap_or_default()
                .min(max_key_width)
        })
        .collect()
}

fn visible_entries(entries: &[WhichKeyEntry], capacity: usize) -> Vec<WhichKeyEntry> {
    if entries.len() <= capacity {
        return entries.to_vec();
    }
    if capacity < 2 {
        // An overflow row needs a binding beside it to be worth the space.
        return entries[..capacity].to_vec();
    }

    let mut visible = entries[..capacity].to_vec();
    let hidden = entries.len().saturating_sub(capacity).saturating_add(1);
    visible[capacity - 1] = WhichKeyEntry {
        key: "…".to_string(),
        description: format!("{hidden} more"),
    };
    visible
}

fn draw_entry(
    window: &mut dyn Window,
    entry: &WhichKeyEntry,
    style: &UiStyle,
    (x, y): (u16, u16),
    width: usize,
    key_width: usize,
) -> minui::Result<()> {
    if width < 4 {
        return Ok(());
    }
    let key = clip_text_to_cells(&entry.key, key_width);
    window.write_str_styled(y, x, &key, style.which_key.key.into())?;

    let key_cells = cell_width(&key, minui::TabPolicy::Fixed(4));
    let key_padding = key_width.saturating_sub(key_cells as usize);
    if key_padding > 0 {
        window.write_str_styled(
            y,
            x.saturating_add(key_cells as u16),
            &" ".repeat(key_padding),
            style.which_key.key.into(),
        )?;
    }
    let arrow_x = x.saturating_add(key_width as u16);
    window.write_str_styled(y, arrow_x, " → ", style.which_key.arrow.into())?;

    let description_width = width.saturating_sub(key_width).saturating_sub(3);
    let description = clip_text_to_cells(&entry.description, description_width);
    window.write_str_styled(
        y,
        arrow_x.saturating_add(3),
        &description,
        style.which_key.text.into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str) -> WhichKeyEntry {
        WhichKeyEntry {
            key: key.to_string(),
            description: format!("{key} action"),
        }
    }

    #[test]
    fn one_row_keeps_a_real_binding() {
        let entries = [entry("a"), entry("b"), entry("c")];
        let visible = visible_entries(&entries, 1);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].key, "a");
    }

    #[test]
    fn overflow_row_counts_every_hidden_binding() {
        let entries = [entry("a"), entry("b"), entry("c"), entry("d")];
        let visible = visible_entries(&entries, 2);
        assert_eq!(visible[0].key, "a");
        assert_eq!(visible[1].key, "…");
        assert_eq!(visible[1].description, "3 more");
    }
}
