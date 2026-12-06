use crate::ui::helpers::text_width;
use crate::ui::style::muted_text_color;
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::popup::write_clipped_line;
use minui::widgets::Widget;
use minui::{Style, Window};

use crate::app::AboutPopup;
use crate::ui::icons::{PopupKind, popup_title};
use crate::ui::widgets::popup::{
    MousePopup, PopupChrome, PopupLayout, PopupMouseLayout, draw_popup_frame_at, popup_inner_size,
    popup_window_view, wrap_text_to_cells,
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

    let inner_w = layout.inner_w;
    let left = 2u16.min(inner_w.saturating_sub(1));
    let max_line_w = inner_w.saturating_sub(left);
    // Links share one label column; labels are muted so the links lead.
    let links = [
        ("GitHub", popup.repo_url.as_str()),
        ("Crates.io", popup.crates_url.as_str()),
        ("More of my work", popup.site_url.as_str()),
    ];
    let label_w = links
        .iter()
        .map(|(label, _)| text_width(label))
        .max()
        .unwrap_or(0);
    let [repo_line, crates_line, site_line] =
        links.map(|(label, url)| format!("{label:<label_w$}  {url}"));
    let muted_text = style
        .about
        .text
        .with_colors(muted_text_color(style.theme), style.about.text.bg);
    let content_height = about_content_height(
        max_line_w,
        &popup.message,
        &repo_line,
        &crates_line,
        &site_line,
    );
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
    for (index, (label, url)) in links.iter().enumerate() {
        // The last link, to other work, sits apart from the editor's own.
        if index == links.len() - 1 {
            row = row.saturating_add(1);
        }
        if row >= view.height {
            break;
        }
        let url_col = left.saturating_add(label_w as u16 + 2);
        write_clipped_line(&mut view, row, left, label, muted_text, max_line_w)?;
        write_clipped_line(
            &mut view,
            row,
            url_col,
            url,
            style.about.text,
            inner_w.saturating_sub(url_col),
        )?;
        row = row.saturating_add(1);
    }
    let status = build_editor_status_bar(state, style);
    status.draw(window)?;

    let mut mouse = PopupMouseLayout::new(MousePopup::About);
    mouse.add_frame(layout);
    Ok(mouse)
}

fn about_content_height(
    width: u16,
    message: &str,
    repo_line: &str,
    crates_line: &str,
    site_line: &str,
) -> u16 {
    [message, repo_line, crates_line, site_line]
        .into_iter()
        .map(|text| wrap_text_to_cells(text, width as usize).len())
        .fold(5u16, |height, lines| {
            height.saturating_add(lines.min(u16::MAX as usize) as u16)
        })
        .saturating_add(1)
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
