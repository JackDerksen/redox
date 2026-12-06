use crate::ui::helpers::text_width;
use crate::ui::text_style::TextStyle;
use minui::Window;
use minui::widgets::WindowView;

use crate::app::{LspEntryStatusKind, LspMarketplacePopup};
use crate::ui::UiStyle;
use crate::ui::icons::{PopupKind, popup_title};
use crate::ui::widgets::popup::{
    LIST_BADGE_COL, LIST_TEXT_COL, MousePopup, MouseRect, MouseScroll, MouseTarget, PopupChrome,
    PopupMouseLayout, anchored_popup_origin, clip_text_to_cells, clip_with_ellipsis,
    draw_list_row_background, draw_popup_frame_with_meta, draw_popup_scrollbar,
    draw_popup_view_divider, popup_inner_size, popup_window_view,
};

const LSP_TITLE: &str = "Language tools"; // Maybe someday this will become a paid DLC
const HEADER_ROWS: u16 = 1;
const COLUMN_GAP: u16 = 2;
const ROW_END_PADDING: u16 = 1;
const INSTALL_KEY: &str = "i";
const UNINSTALL_KEY: &str = "u";
/// The widest key hint, which every row leaves room for so columns stay put.
const WIDEST_HINT: &str = "u uninstall";
const MIN_STATUS_WIDTH: u16 = 14;

pub fn draw_lsp_marketplace_popup(
    popup: &LspMarketplacePopup,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<PopupMouseLayout> {
    let (term_w, term_h) = window.get_size();
    let (inner_w, inner_h) = lsp_marketplace_popup_inner_size(term_w, term_h, style);
    let (x, y) = anchored_popup_origin(term_w, term_h, inner_w, inner_h);
    let title = popup_title(PopupKind::LanguageTools, LSP_TITLE, style.icons_enabled);
    let installed_count = popup.entries.iter().filter(|entry| entry.installed).count();
    let summary = format!(
        "{} tools · {} enabled",
        popup.entries.len(),
        installed_count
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
    let mut mouse = PopupMouseLayout::new(MousePopup::LanguageTools);
    mouse.add_frame(layout);
    let mut view = popup_window_view(window, layout);

    let columns = Columns::new(
        view.width,
        widest(
            popup
                .entries
                .iter()
                .map(|entry| entry.language_label.as_str()),
        ),
        widest(popup.entries.iter().map(|entry| entry.tool_label.as_str())),
    );
    draw_column_header(&mut view, style, &columns)?;
    mouse.scrolls.push((
        MouseRect {
            x: view.x_offset,
            y: view.y_offset.saturating_add(HEADER_ROWS),
            width: view.width,
            height: view.height.saturating_sub(HEADER_ROWS),
        },
        MouseScroll::List,
    ));
    let rows = draw_marketplace_entries(&mut view, popup, style, &columns, &mut mouse)?;
    draw_popup_scrollbar(
        window,
        layout,
        (HEADER_ROWS, inner_h.saturating_sub(HEADER_ROWS)),
        rows,
        style,
    )?;
    Ok(mouse)
}

pub fn lsp_marketplace_popup_inner_size(term_w: u16, term_h: u16, style: &UiStyle) -> (u16, u16) {
    popup_inner_size(
        term_w,
        term_h,
        style.lsp_marketplace.width_percent,
        style.lsp_marketplace.height_percent,
        style.lsp_marketplace.min_width,
        style.lsp_marketplace.min_height,
    )
}

/// Where each column of the table starts, and how wide it is.
#[derive(Debug, Clone, Copy)]
struct Columns {
    language: u16,
    language_w: u16,
    tool: u16,
    tool_w: u16,
    status: u16,
    status_w: u16,
    /// Where the key and what it does start, unless the popup is too narrow,
    /// when the key alone takes the row's badge column.
    hint: Option<u16>,
}

impl Columns {
    /// Fits the language and tool columns to their widest entries where the
    /// popup allows, and gives the status what is left.
    fn new(width: u16, preferred_language_w: u16, preferred_tool_w: u16) -> Self {
        let hint_w = text_width(WIDEST_HINT) as u16;
        let fixed = LIST_TEXT_COL + COLUMN_GAP * 2 + ROW_END_PADDING;
        let with_hint = width.saturating_sub(fixed + COLUMN_GAP + hint_w);
        // Narrow popups drop the hint before squeezing the table.
        let (available, hint_w) = if with_hint > 36 {
            (with_hint, hint_w)
        } else {
            (width.saturating_sub(fixed), 0)
        };
        let language_w = preferred_language_w
            .max(text_width("Language") as u16)
            .min(available / 4);
        let tool_w = preferred_tool_w
            .max(text_width("Tool") as u16)
            .min(available.saturating_sub(language_w + MIN_STATUS_WIDTH));
        let status_w = available.saturating_sub(language_w + tool_w);
        let language = LIST_TEXT_COL;
        let tool = language + language_w + COLUMN_GAP;
        let status = tool + tool_w + COLUMN_GAP;
        Self {
            language,
            language_w,
            tool,
            tool_w,
            status,
            status_w,
            hint: (hint_w > 0).then(|| width.saturating_sub(hint_w + ROW_END_PADDING)),
        }
    }
}

fn draw_column_header(
    view: &mut WindowView<'_>,
    style: &UiStyle,
    columns: &Columns,
) -> minui::Result<()> {
    if view.height == 0 {
        return Ok(());
    }
    let header = style.finder.dim;
    for (col, width, label) in [
        (columns.language, columns.language_w, "Language"),
        (columns.tool, columns.tool_w, "Tool"),
        (columns.status, columns.status_w, "Status"),
    ] {
        view.write_str_styled(
            0,
            col,
            &clip_text_to_cells(label, usize::from(width)),
            header.into(),
        )?;
    }
    Ok(())
}

/// Draws the tools below the header, enabled ones first with a divider before
/// the rest. Returns the scrollbar's window over the rows.
fn draw_marketplace_entries(
    view: &mut WindowView<'_>,
    popup: &LspMarketplacePopup,
    style: &UiStyle,
    columns: &Columns,
    mouse: &mut PopupMouseLayout,
) -> minui::Result<(usize, usize, usize)> {
    let mut row = HEADER_ROWS;
    let visible_rows = view.height.saturating_sub(row) as usize;
    let installed_count = popup.entries.iter().filter(|entry| entry.installed).count();
    let has_separator = installed_count > 0 && installed_count < popup.entries.len();
    let selected_virtual = popup
        .selected
        .saturating_add((has_separator && popup.selected >= installed_count) as usize);
    let total_virtual_rows = popup.entries.len().saturating_add(has_separator as usize);
    let mut start = popup.scroll.min(total_virtual_rows);
    if selected_virtual < start {
        start = selected_virtual;
    }
    if visible_rows > 0 && selected_virtual >= start.saturating_add(visible_rows) {
        start = selected_virtual
            .saturating_add(1)
            .saturating_sub(visible_rows);
    }
    let end = start.saturating_add(visible_rows).min(total_virtual_rows);

    for virtual_idx in start..end {
        if row >= view.height {
            break;
        }
        if has_separator && virtual_idx == installed_count {
            draw_popup_view_divider(view, row, style.finder.border)?;
            row = row.saturating_add(1);
            continue;
        }
        let idx = if has_separator && virtual_idx > installed_count {
            virtual_idx.saturating_sub(1)
        } else {
            virtual_idx
        };
        let Some(entry) = popup.entries.get(idx) else {
            continue;
        };
        mouse.clicks.push((
            MouseRect {
                x: view.x_offset,
                y: view.y_offset.saturating_add(row),
                width: view.width,
                height: 1,
            },
            MouseTarget::Entry {
                index: idx,
                identity: format!("{}:{}", entry.language_label, entry.tool_label),
            },
        ));

        let selected = idx == popup.selected;
        let base = draw_list_row_background(view, row, selected, true, style)?;
        let on_row = |colors: TextStyle| colors.with_colors(colors.fg, base.bg);
        let muted = on_row(style.finder.dim);
        view.write_str_styled(
            row,
            columns.language,
            &clip_text_to_cells(&entry.language_label, usize::from(columns.language_w)),
            muted.into(),
        )?;

        // The tool's kind, such as "(LSP)", is muted after its name.
        let (name, kind) = match entry.tool_label.rsplit_once(" (") {
            Some((name, kind)) => (name, format!(" ({kind}")),
            None => (entry.tool_label.as_str(), String::new()),
        };
        let name = clip_with_ellipsis(name, usize::from(columns.tool_w));
        let name_w = text_width(&name) as u16;
        view.write_str_styled(row, columns.tool, &name, base.into())?;
        let kind_w = columns.tool_w.saturating_sub(name_w);
        if !kind.is_empty() && kind_w > 0 {
            view.write_str_styled(
                row,
                columns.tool + name_w,
                &clip_text_to_cells(&kind, usize::from(kind_w)),
                muted.into(),
            )?;
        }

        let status = match entry.status_kind {
            LspEntryStatusKind::Ready => base,
            LspEntryStatusKind::Pending => on_row(style.popup.marker),
            LspEntryStatusKind::Missing => style.italic(muted),
            LspEntryStatusKind::Informational => muted,
        };
        view.write_str_styled(
            row,
            columns.status,
            &clip_with_ellipsis(&entry.status_label, usize::from(columns.status_w)),
            status.into(),
        )?;

        if selected && let Some((key, action)) = key_hint(&entry.action_label) {
            match columns.hint {
                Some(hint) => {
                    view.write_str_styled(row, hint, key, style.bold(base).into())?;
                    view.write_str_styled(
                        row,
                        hint + text_width(key) as u16 + 1,
                        action,
                        muted.into(),
                    )?;
                }
                None => view.write_str_styled(row, LIST_BADGE_COL, key, style.bold(base).into())?,
            }
        }
        row = row.saturating_add(1);
    }

    Ok((start, visible_rows, total_virtual_rows))
}

/// The key that acts on an entry and what it does, unless the entry is busy.
fn key_hint(action_label: &str) -> Option<(&'static str, &'static str)> {
    match action_label {
        INSTALL_KEY => Some((INSTALL_KEY, "install")),
        UNINSTALL_KEY => Some((UNINSTALL_KEY, "uninstall")),
        _ => None,
    }
}

fn widest<'a>(labels: impl Iterator<Item = &'a str>) -> u16 {
    labels
        .map(text_width)
        .max()
        .unwrap_or(0)
        .min(u16::MAX as usize) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_leave_room_for_the_key_hint_in_order() {
        let columns = Columns::new(76, 8, 33);
        assert_eq!(columns.language, LIST_TEXT_COL);
        assert_eq!(columns.tool_w, 33);
        assert!(columns.tool >= columns.language + columns.language_w + COLUMN_GAP);
        assert!(columns.status >= columns.tool + columns.tool_w + COLUMN_GAP);
        let hint = columns.hint.expect("a 76-cell table keeps the hint");
        assert!(hint >= columns.status + columns.status_w + COLUMN_GAP);
        assert_eq!(hint + text_width(WIDEST_HINT) as u16 + ROW_END_PADDING, 76);
    }

    #[test]
    fn narrow_columns_leave_only_the_key() {
        let columns = Columns::new(36, 8, 33);
        assert_eq!(columns.hint, None);
        assert!(columns.status + columns.status_w <= 36);
    }

    #[test]
    fn busy_entries_have_no_key_hint() {
        assert_eq!(key_hint("u"), Some(("u", "uninstall")));
        assert_eq!(key_hint("i"), Some(("i", "install")));
        assert_eq!(key_hint("…"), None);
    }
}
