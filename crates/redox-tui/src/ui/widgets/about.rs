use crate::ui::helpers::text_width;
use crate::ui::style::muted_text_color;
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::popup::write_clipped_line;
use minui::widgets::Widget;
use minui::{Style, Window};

use crate::app::AboutPopup;
use crate::ui::icons::{PopupKind, popup_title};
use crate::ui::widgets::popup::{
    MousePopup, MouseRect, MouseTarget, PopupChrome, PopupLayout, PopupMouseLayout,
    draw_popup_frame_at, popup_inner_size, popup_window_view, wrap_text_to_cells,
};
use crate::ui::{UiStyle, build_editor_status_bar};

pub(crate) fn draw_about_popup_view(
    state: &mut crate::app::EditorState,
    style: &UiStyle,
    window: &mut dyn Window,
    popup: AboutPopup,
    layout: PopupLayout,
) -> minui::Result<PopupMouseLayout> {
    let title = popup_title(PopupKind::About, &popup.title, style.icons_enabled);
    let muted_text = style
        .about
        .text
        .with_colors(muted_text_color(style.theme), style.about.text.bg);
    let layout = draw_popup_frame_at(
        window,
        layout.x,
        layout.y,
        layout.inner_w,
        layout.inner_h,
        &title,
        PopupChrome::about(style),
    )?;
    let mut view = popup_window_view(window, layout);
    let mut mouse = PopupMouseLayout::new(MousePopup::About);
    mouse.add_frame(layout);

    let inner_w = layout.inner_w;
    let left = 2u16.min(inner_w.saturating_sub(1));
    let max_line_w = inner_w.saturating_sub(left);
    // Links share one label column; labels are muted so the links lead.
    let links = popup.links;
    let label_w = links
        .iter()
        .map(|link| text_width(link.label))
        .max()
        .unwrap_or(0);
    // Addresses sit beside their labels when every one fits, and otherwise
    // below them, wrapped, so none is cut short.
    let aligned = links
        .iter()
        .all(|link| label_w + 2 + text_width(link.text) <= max_line_w as usize);
    let address_rows = links.map(|link| {
        if aligned {
            vec![link.text.to_string()]
        } else {
            wrap_text_to_cells(link.text, max_line_w as usize)
        }
    });
    let link_height = address_rows
        .iter()
        .map(|rows| rows.len() + usize::from(!aligned))
        .sum();
    let content_height = about_content_height(max_line_w, &popup.message, link_height);
    let top = layout.inner_h.saturating_sub(content_height) / 2;

    write_clipped_line(
        &mut view,
        top,
        left,
        "┏━┓",
        Style::from(style.about.logo_red),
        max_line_w,
    )?;
    write_clipped_line(
        &mut view,
        top.saturating_add(1),
        left,
        "Redox",
        Style::from(style.about.logo_white),
        max_line_w,
    )?;
    write_clipped_line(
        &mut view,
        top.saturating_add(1),
        left.saturating_add(6),
        &format!("v{}", popup.version),
        muted_text,
        inner_w.saturating_sub(left.saturating_add(7)),
    )?;
    write_clipped_line(
        &mut view,
        top.saturating_add(2),
        left,
        "  ┗━┛",
        Style::from(style.about.logo_blue),
        max_line_w,
    )?;

    let mut row = top.saturating_add(4);
    row = write_wrapped_block(
        &mut view,
        row,
        left,
        max_line_w,
        &popup.message,
        style.about.text,
    )?;
    row = row.saturating_add(1);
    for (index, (link, rows)) in links.iter().zip(&address_rows).enumerate() {
        // The last link, to other work, sits apart from the editor's own.
        if index == links.len() - 1 {
            row = row.saturating_add(1);
        }
        if row >= view.height {
            break;
        }
        let target = MouseTarget::Link(link.url.to_string());
        let mut click = |row: u16, col: u16, width: usize| {
            mouse.clicks.push((
                MouseRect {
                    x: layout.x + 1 + col,
                    y: layout.y + 1 + row,
                    width: (width as u16).min(inner_w.saturating_sub(col)),
                    height: 1,
                },
                target.clone(),
            ));
        };
        write_clipped_line(&mut view, row, left, link.label, muted_text, max_line_w)?;
        let url_col = if aligned {
            left.saturating_add(label_w as u16 + 2)
        } else {
            click(row, left, text_width(link.label));
            row = row.saturating_add(1);
            left
        };
        for line in rows {
            if row >= view.height {
                break;
            }
            write_clipped_line(
                &mut view,
                row,
                url_col,
                line,
                style.underlined(style.about.text),
                inner_w.saturating_sub(url_col),
            )?;
            // Beside its label, the label takes the click too.
            let start = if aligned { left } else { url_col };
            click(row, start, usize::from(url_col - start) + text_width(line));
            row = row.saturating_add(1);
        }
    }
    let status = build_editor_status_bar(state, style);
    status.draw(window)?;
    Ok(mouse)
}

fn about_content_height(width: u16, message: &str, link_height: usize) -> u16 {
    let message_height = wrap_text_to_cells(message, width as usize).len();
    (5 + message_height + link_height + 1).min(u16::MAX as usize) as u16
}

pub fn about_popup_inner_size(term_w: u16, term_h: u16, style: &UiStyle) -> (u16, u16) {
    popup_inner_size(
        term_w,
        term_h,
        style.about.width_percent,
        style.about.height_percent,
        style.about.min_width,
        style.about.min_height,
    )
}

fn write_wrapped_block(
    view: &mut minui::widgets::WindowView<'_>,
    start_row: u16,
    col: u16,
    width: u16,
    text: &str,
    color: TextStyle,
) -> minui::Result<u16> {
    if width == 0 {
        return Ok(start_row);
    }

    let mut row = start_row;
    let wrapped = wrap_text_to_cells(text, width as usize);
    for line in wrapped {
        if row >= view.height {
            break;
        }
        view.write_str_styled(row, col, &line, color.into())?;
        row = row.saturating_add(1);
    }
    Ok(row)
}
