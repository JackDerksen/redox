use crate::ui::text_style::TextStyle;
pub(crate) use minui::widgets::WidgetArea as MouseRect;
use minui::widgets::WindowView;
use minui::{Event, RouteTarget, TabPolicy, UiScene, Window, cell_width};
use redox_core::Pos;
use std::path::PathBuf;
use unicode_segmentation::UnicodeSegmentation;

use crate::ui::UiStyle;
use crate::ui::helpers::{clip_text_right_to_cells, proportional_size, text_width};

const POPUP_TAB_POLICY: TabPolicy = TabPolicy::Fixed(4);
const POPUP_ANCHOR_WIDTH_PERCENT: u16 = 65;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MousePopup {
    Finder,
    Todos,
    Pinboard,
    Explorer,
    About,
    LanguageTools,
    Diagnostics,
    CodeActions,
    Completion,
    SymbolInfo,
    Command,
    Search,
    Perf,
    WhichKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MouseTarget {
    Entry {
        index: usize,
        identity: String,
    },
    FinderEntry(PathBuf),
    BufferPosition(Pos),
    InputCursor(usize),
    DiagnosticAction {
        index: usize,
        identity: String,
    },
    Key(String),
    /// A link's URL: a click opens it and a right-click copies it.
    Link(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MouseScroll {
    List,
    Preview,
    Details,
    Actions,
    Text,
}

impl From<PopupLayout> for MouseRect {
    fn from(layout: PopupLayout) -> Self {
        Self {
            x: layout.x,
            y: layout.y,
            width: layout.outer_w(),
            height: layout.outer_h(),
        }
    }
}

pub(crate) struct PopupMouseLayout {
    pub kind: MousePopup,
    pub frames: Vec<MouseRect>,
    pub clicks: Vec<(MouseRect, MouseTarget)>,
    pub scrolls: Vec<(MouseRect, MouseScroll)>,
    scene: UiScene,
}

impl std::fmt::Debug for PopupMouseLayout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PopupMouseLayout")
            .field("kind", &self.kind)
            .field("frames", &self.frames)
            .field("clicks", &self.clicks)
            .field("scrolls", &self.scrolls)
            .finish_non_exhaustive()
    }
}

impl PopupMouseLayout {
    pub(crate) fn new(kind: MousePopup) -> Self {
        Self {
            kind,
            frames: Vec::new(),
            clicks: Vec::new(),
            scrolls: Vec::new(),
            scene: UiScene::new(),
        }
    }

    pub(crate) fn cache_interactions(&mut self) {
        self.scene.begin_frame();
        for frame in &self.frames {
            self.scene.register(0, *frame);
        }
        let scroll_start = self.clicks.len() + 1;
        for (index, (area, _)) in self.scrolls.iter().enumerate() {
            self.scene.register_scrollable(scroll_start + index, *area);
        }
        for (index, (area, _)) in self.clicks.iter().enumerate() {
            let id = index + 1;
            self.scene.register(id, *area);
            if let Some(owner) = self
                .scrolls
                .iter()
                .rposition(|(scroll, _)| scroll.contains_point(area.x, area.y))
            {
                self.scene.set_owner(id, scroll_start + owner);
            }
        }
    }

    pub(crate) fn hit_click(&mut self, x: u16, y: u16) -> Option<Option<MouseTarget>> {
        let index = self.scene.hit_test(x, y)?.id;
        Some(
            index
                .checked_sub(1)
                .and_then(|index| self.clicks.get(index))
                .map(|(_, target)| target.clone()),
        )
    }

    pub(crate) fn hit_scroll(&mut self, event: &Event) -> Option<(MouseRect, MouseScroll)> {
        let RouteTarget::Id(id) = self.scene.route_wheel_event(event)? else {
            return None;
        };
        let index = id.checked_sub(self.clicks.len() + 1)?;
        self.scrolls.get(index).copied()
    }

    pub(crate) fn add_frame(&mut self, layout: PopupLayout) {
        self.frames.push(layout.into());
    }

    pub(crate) fn add_row(&mut self, layout: PopupLayout, row: u16, target: MouseTarget) {
        if row < layout.inner_h && layout.inner_w > 0 {
            self.clicks.push((
                MouseRect {
                    x: layout.x.saturating_add(1),
                    y: layout.y.saturating_add(1).saturating_add(row),
                    width: layout.inner_w,
                    height: 1,
                },
                target,
            ));
        }
    }

    pub(crate) fn add_input(&mut self, rect: MouseRect, text: &str, start_byte: usize) {
        let mut column = 0u16;
        let mut end_byte = start_byte;
        for (byte, grapheme) in text.grapheme_indices(true) {
            let width = cell_width(grapheme, POPUP_TAB_POLICY).max(1);
            if column.saturating_add(width) > rect.width {
                break;
            }
            self.clicks.push((
                MouseRect {
                    x: rect.x.saturating_add(column),
                    width,
                    ..rect
                },
                MouseTarget::InputCursor(start_byte + byte),
            ));
            column = column.saturating_add(width);
            end_byte = start_byte + byte + grapheme.len();
        }
        if column < rect.width {
            self.clicks.push((
                MouseRect {
                    x: rect.x.saturating_add(column),
                    width: rect.width - column,
                    ..rect
                },
                MouseTarget::InputCursor(end_byte),
            ));
        }
    }

    pub(crate) fn add_buffer_line(
        &mut self,
        rect: MouseRect,
        line: usize,
        text: &str,
        scroll_x: usize,
    ) {
        let mut cell = 0usize;
        let mut column = 0usize;
        let mut painted = 0u16;
        for grapheme in text.trim_end_matches(['\r', '\n']).graphemes(true) {
            if cell >= scroll_x.saturating_add(rect.width as usize) {
                break;
            }
            let end = cell.saturating_add(cell_width(grapheme, POPUP_TAB_POLICY).max(1) as usize);
            if end > scroll_x && cell < scroll_x.saturating_add(rect.width as usize) {
                let start = cell.saturating_sub(scroll_x).min(rect.width as usize) as u16;
                let width = end.saturating_sub(scroll_x).min(rect.width as usize) as u16 - start;
                self.clicks.push((
                    MouseRect {
                        x: rect.x.saturating_add(start),
                        width,
                        ..rect
                    },
                    MouseTarget::BufferPosition(Pos::new(line, column)),
                ));
                painted = start.saturating_add(width);
            }
            cell = end;
            column += grapheme.chars().count();
        }
        if painted < rect.width {
            self.clicks.push((
                MouseRect {
                    x: rect.x.saturating_add(painted),
                    width: rect.width - painted,
                    ..rect
                },
                MouseTarget::BufferPosition(Pos::new(line, column)),
            ));
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PopupChrome {
    pub border: TextStyle,
    pub title: TextStyle,
    pub fill: TextStyle,
}

impl PopupChrome {
    pub fn new(border: TextStyle, title: TextStyle, fill: TextStyle) -> Self {
        Self {
            border,
            title,
            fill,
        }
    }

    pub fn about(style: &UiStyle) -> Self {
        Self::new(style.about.border, style.about.title, style.about.text)
    }

    pub fn command_line(style: &UiStyle) -> Self {
        Self::new(
            style.command_line.border,
            style.command_line.title,
            style.command_line.text,
        )
    }

    pub fn explorer(style: &UiStyle) -> Self {
        Self::new(
            style.explorer.border,
            style.explorer.title,
            style.explorer.file,
        )
    }

    pub fn finder(style: &UiStyle) -> Self {
        Self::new(style.finder.border, style.finder.title, style.finder.text)
    }

    pub fn finder_preview(style: &UiStyle) -> Self {
        Self::new(
            style.finder.border,
            style.finder.preview_title,
            style.finder.text,
        )
    }

    pub fn finder_query(style: &UiStyle) -> Self {
        Self::new(
            style.command_line.border,
            style.finder.query_title,
            style.command_line.text,
        )
    }

    pub fn perf(style: &UiStyle) -> Self {
        Self::new(style.perf.border, style.perf.title, style.perf.text)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PopupLayout {
    pub inner_w: u16,
    pub inner_h: u16,
    pub x: u16,
    pub y: u16,
}

impl PopupLayout {
    pub fn outer_w(self) -> u16 {
        self.inner_w.saturating_add(2)
    }

    pub fn outer_h(self) -> u16 {
        self.inner_h.saturating_add(2)
    }

    pub fn occludes(self, x: u16, y: u16) -> bool {
        x >= self.x
            && x < self.x.saturating_add(self.outer_w())
            && y >= self.y
            && y < self.y.saturating_add(self.outer_h())
    }
}

pub fn popup_occludes_cursor(layout: PopupLayout, x: u16, y: u16) -> bool {
    layout.occludes(x, y)
}

pub fn popup_inner_size(
    term_w: u16,
    term_h: u16,
    width_percent: u16,
    height_percent: u16,
    min_width: u16,
    min_height: u16,
) -> (u16, u16) {
    let popup_w = centered_popup_width(term_w, width_percent, min_width);
    let popup_h = compute_popup_dim(term_h, height_percent, min_height);
    (popup_w.saturating_sub(2), popup_h.saturating_sub(2))
}

pub fn anchored_popup_origin(term_w: u16, term_h: u16, inner_w: u16, inner_h: u16) -> (u16, u16) {
    let popup_w = inner_w.saturating_add(2);
    let x = term_w.saturating_sub(popup_w) / 2;
    let y = popup_anchor_top_padding(term_h);
    clamp_popup_origin(term_w, term_h, inner_w, inner_h, x, y)
}

fn clamp_popup_origin(
    term_w: u16,
    term_h: u16,
    inner_w: u16,
    inner_h: u16,
    x: u16,
    y: u16,
) -> (u16, u16) {
    let popup_w = inner_w.saturating_add(2);
    let popup_h = inner_h.saturating_add(2);
    (
        x.min(term_w.saturating_sub(popup_w)),
        y.min(term_h.saturating_sub(popup_h)),
    )
}

pub fn draw_popup_frame_at(
    window: &mut dyn Window,
    x: u16,
    y: u16,
    inner_w: u16,
    inner_h: u16,
    title: &str,
    chrome: PopupChrome,
) -> minui::Result<PopupLayout> {
    draw_popup_frame_with_meta(window, x, y, inner_w, inner_h, title, None, chrome)
}

/// Columns between a frame's corner and its title or meta label: a rule cell and a space.
const FRAME_LABEL_INSET: u16 = 2;

/// Cells a frame's labels can take in its top border: its insets on both
/// sides, plus a space after the text.
pub fn frame_label_room(inner_w: u16) -> usize {
    inner_w
        .saturating_add(2)
        .saturating_sub(FRAME_LABEL_INSET * 2 + 2) as usize
}

/// Cells a frame's meta can take beside `title`. The title keeps up to half
/// the border, and the meta has the rest.
pub fn frame_meta_room(inner_w: u16, title: &str) -> usize {
    let label_room = frame_label_room(inner_w);
    let title_w = text_width(title).min(label_room / 2);
    label_room.saturating_sub(title_w + 2)
}

/// Draws a popup frame. The title sits at the top left, set off by a space on
/// either side; `meta`, such as a count, sits at the top right in its own style.
#[allow(clippy::too_many_arguments)]
pub fn draw_popup_frame_with_meta(
    window: &mut dyn Window,
    x: u16,
    y: u16,
    inner_w: u16,
    inner_h: u16,
    title: &str,
    meta: Option<(&str, TextStyle)>,
    chrome: PopupChrome,
) -> minui::Result<PopupLayout> {
    let popup_w = inner_w.saturating_add(2);
    let popup_h = inner_h.saturating_add(2);
    let horizontal = "─".repeat(popup_w.saturating_sub(2) as usize);
    window.write_str_styled(y, x, &format!("╭{}╮", horizontal), chrome.border.into())?;
    if popup_h > 1 {
        for row in (y + 1)..(y + popup_h.saturating_sub(1)) {
            window.write_str_styled(row, x, "│", chrome.border.into())?;
            window.write_str_styled(
                row,
                x + popup_w.saturating_sub(1),
                "│",
                chrome.border.into(),
            )?;
        }
    }
    if popup_h > 1 {
        window.write_str_styled(
            y + popup_h.saturating_sub(1),
            x,
            &format!("╰{}╯", horizontal),
            chrome.border.into(),
        )?;
    }

    let label_room = frame_label_room(inner_w);
    let meta = meta
        .filter(|(text, _)| !text.is_empty())
        .map(|(text, style)| {
            (
                clip_with_ellipsis(text, frame_meta_room(inner_w, title)),
                style,
            )
        })
        // Too narrow a frame leaves no room for it at all.
        .filter(|(text, _)| !text.is_empty());
    let meta_w = meta
        .as_ref()
        .map_or(0, |(text, _)| text_width(text).saturating_add(2));
    if !title.is_empty() && label_room > 0 {
        let room = label_room.saturating_sub(meta_w);
        let title_text = clip_with_ellipsis(title, room);
        if !title_text.is_empty() {
            let title_x = x + FRAME_LABEL_INSET;
            let title_w = text_width(&title_text) as u16;
            window.write_str_styled(y, title_x, " ", chrome.border.into())?;
            window.write_str_styled(
                y,
                title_x + 1,
                &title_text,
                minui::Style::from(chrome.title),
            )?;
            window.write_str_styled(y, title_x + 1 + title_w, " ", chrome.border.into())?;
        }
    }
    if let Some((text, style)) = meta {
        let text_w = text_width(&text) as u16;
        let meta_x = x
            .saturating_add(popup_w)
            .saturating_sub(FRAME_LABEL_INSET + 2 + text_w);
        window.write_str_styled(y, meta_x, " ", chrome.border.into())?;
        window.write_str_styled(
            y,
            meta_x + 1,
            &text,
            style.with_colors(style.fg, chrome.border.bg).into(),
        )?;
        window.write_str_styled(y, meta_x + 1 + text_w, " ", chrome.border.into())?;
    }

    if inner_w > 0 && inner_h > 0 {
        let blank_row = " ".repeat(inner_w as usize);
        for row in 0..inner_h {
            window.write_str_styled(y + 1 + row, x + 1, &blank_row, chrome.fill.into())?;
        }
    }

    Ok(PopupLayout {
        inner_w,
        inner_h,
        x,
        y,
    })
}

pub fn popup_window_view<'a>(window: &'a mut dyn Window, layout: PopupLayout) -> WindowView<'a> {
    WindowView {
        window,
        x_offset: layout.x + 1,
        y_offset: layout.y + 1,
        scroll_x: 0,
        scroll_y: 0,
        width: layout.inner_w,
        height: layout.inner_h,
    }
}

pub fn draw_popup_view_divider(
    view: &mut WindowView<'_>,
    inner_row: u16,
    colors: TextStyle,
) -> minui::Result<()> {
    if inner_row >= view.height {
        return Ok(());
    }
    view.window.write_str_styled(
        view.y_offset.saturating_add(inner_row),
        view.x_offset.saturating_sub(1),
        &popup_divider_text(view.width),
        colors.into(),
    )
}

fn popup_divider_text(inner_w: u16) -> String {
    format!("├{}┤", "─".repeat(inner_w as usize))
}

pub fn wrap_text_to_cells(text: &str, max_cells: usize) -> Vec<String> {
    minui::wrap_to_cells(
        text,
        max_cells.min(u16::MAX as usize) as u16,
        minui::TextWrapMode::WrapWords,
        POPUP_TAB_POLICY,
    )
}

pub fn selection_aware_color(base: TextStyle, selected: TextStyle, is_selected: bool) -> TextStyle {
    if is_selected {
        base.selected(selected)
    } else {
        base
    }
}

/// Writes `text` clipped to `width` cells.
pub fn write_clipped_line(
    view: &mut WindowView<'_>,
    row: u16,
    col: u16,
    text: &str,
    style: impl Into<minui::Style>,
    width: u16,
) -> minui::Result<()> {
    if width == 0 {
        return Ok(());
    }
    view.write_str_styled(
        row,
        col,
        &clip_text_to_cells(text, width as usize),
        style.into(),
    )
}

pub fn clip_text_to_cells(text: &str, max_cells: usize) -> String {
    if max_cells == 0 || text.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    let mut used = 0usize;
    for g in text.graphemes(true) {
        let gw = (cell_width(g, POPUP_TAB_POLICY) as usize).max(1);
        if used + gw > max_cells {
            break;
        }
        out.push_str(g);
        used += gw;
    }
    out
}

fn compute_popup_dim(total: u16, percent: u16, min: u16) -> u16 {
    let desired = proportional_size(total, percent, min);
    let floor = min.min(total);
    let ceiling = if total > 2 { total - 2 } else { total };
    desired.min(ceiling.max(floor))
}

fn centered_popup_width(total: u16, percent: u16, min: u16) -> u16 {
    let width = compute_popup_dim(total, percent, min);
    if total.saturating_sub(width).is_multiple_of(2) {
        return width;
    }

    let floor = min.min(total);
    let ceiling = if total > 2 { total - 2 } else { total }.max(floor);
    if width < ceiling {
        width + 1
    } else if width > floor {
        width - 1
    } else {
        width
    }
}

fn popup_anchor_top_padding(term_h: u16) -> u16 {
    let available_percent = 100u16.saturating_sub(POPUP_ANCHOR_WIDTH_PERCENT.min(100));
    ((u32::from(term_h) * u32::from(available_percent)) / 200) as u16
}

/// Clips `text` to `max_cells`, ending it with `…` when anything is cut.
pub fn clip_with_ellipsis(text: &str, max_cells: usize) -> String {
    if text_width(text) <= max_cells {
        return text.to_string();
    }
    if max_cells <= 1 {
        return clip_text_to_cells(text, max_cells);
    }
    let mut clipped = clip_text_to_cells(text, max_cells - 1)
        .trim_end()
        .to_string();
    clipped.push('…');
    clipped
}

/// Clips `text` to `max_cells` from the left, starting it with `…` when anything
/// is cut, so a path keeps its most specific end.
pub fn clip_with_leading_ellipsis(text: &str, max_cells: usize) -> String {
    if text_width(text) <= max_cells {
        return text.to_string();
    }
    if max_cells <= 1 {
        return clip_text_right_to_cells(text, max_cells);
    }
    format!(
        "…{}",
        clip_text_right_to_cells(text, max_cells - 1).trim_start()
    )
}

/// The marker beside a selected list row, matching the tab bar's active tab.
pub const SELECTED_ROW_MARKER: &str = "▎";
/// The column of a list row's badge, such as a pin or a severity, beside the
/// marker.
pub const LIST_BADGE_COL: u16 = 1;
/// The first column of a list row's text, after the badge and a space.
pub const LIST_TEXT_COL: u16 = 3;

/// Fills `row` with the selection band when `selected`, and draws its marker in
/// the first column. Returns the base style for the row's text.
pub fn draw_list_row_background(
    view: &mut WindowView<'_>,
    row: u16,
    selected: bool,
    active: bool,
    style: &UiStyle,
) -> minui::Result<TextStyle> {
    if !selected || row >= view.height {
        return Ok(style.finder.text);
    }
    let band = style.finder.text.selected(style.finder.selected);
    view.write_str_styled(row, 0, &" ".repeat(view.width as usize), band.into())?;
    let marker = if active {
        style.popup.marker
    } else {
        style.finder.dim
    };
    view.write_str_styled(
        row,
        0,
        SELECTED_ROW_MARKER,
        marker.with_colors(marker.fg, band.bg).into(),
    )?;
    Ok(band)
}

/// Draws a quiet, centred message in an empty list, such as "No matches".
pub fn draw_empty_state(
    view: &mut WindowView<'_>,
    top: u16,
    message: &str,
    style: &UiStyle,
) -> minui::Result<()> {
    if top >= view.height {
        return Ok(());
    }
    let message = clip_text_to_cells(message, view.width as usize);
    let col = view.width.saturating_sub(text_width(&message) as u16) / 2;
    let row = top + view.height.saturating_sub(top + 1) / 2;
    view.write_str_styled(row, col, &message, style.italic(style.finder.dim).into())
}

/// Draws a scrollbar thumb over the right border of `layout`, when `total`
/// rows don't all fit in the `visible` ones starting at `first`. `top` and
/// `height` place the track within the frame's inner rows.
pub fn draw_popup_scrollbar(
    window: &mut dyn Window,
    layout: PopupLayout,
    (top, height): (u16, u16),
    (first, visible, total): (usize, usize, usize),
    style: &UiStyle,
) -> minui::Result<()> {
    let Some((offset, length)) = scrollbar_thumb(height, first, visible, total) else {
        return Ok(());
    };
    let x = layout.x.saturating_add(layout.outer_w()).saturating_sub(1);
    let y = layout.y.saturating_add(1).saturating_add(top);
    let thumb = style
        .popup
        .scrollbar
        .with_colors(style.popup.scrollbar.fg, style.finder.border.bg);
    for row in offset..offset + length {
        window.write_str_styled(y + row, x, "┃", thumb.into())?;
    }
    Ok(())
}

/// The thumb's offset and length in a `track`-row scrollbar, or `None` when
/// everything fits.
pub fn scrollbar_thumb(
    track: u16,
    first: usize,
    visible: usize,
    total: usize,
) -> Option<(u16, u16)> {
    if track == 0 || visible == 0 || total <= visible {
        return None;
    }
    let track_f = f32::from(track);
    let length = ((visible as f32 / total as f32) * track_f)
        .round()
        .clamp(1.0, track_f) as u16;
    let max_first = total - visible;
    let travel = track - length;
    let offset =
        ((first.min(max_first) as f32 / max_first as f32) * f32::from(travel)).round() as u16;
    Some((offset.min(travel), length))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_with_no_room_leaves_the_corners_alone() {
        let mut window = crate::tests::TestWindow::new(4, 3);
        let style = UiStyle::default();
        draw_popup_frame_with_meta(
            &mut window,
            0,
            0,
            2,
            1,
            "",
            Some(("12", style.finder.dim)),
            PopupChrome::finder(&style),
        )
        .unwrap();
        assert_eq!(window.row_text(0), "╭──╮");
    }

    #[test]
    fn frame_titles_and_meta_sit_in_the_top_border_with_spaces() {
        let mut window = crate::tests::TestWindow::new(30, 4);
        let style = UiStyle::default();
        draw_popup_frame_with_meta(
            &mut window,
            0,
            0,
            28,
            2,
            "Diagnostics",
            Some(("12", style.finder.dim)),
            PopupChrome::finder(&style),
        )
        .unwrap();
        assert_eq!(
            window.row_text(0),
            format!("╭─ Diagnostics {} 12 ─╮", "─".repeat(9))
        );
        draw_popup_frame_with_meta(
            &mut window,
            0,
            0,
            28,
            2,
            "A very long title that cannot fit",
            Some(("3/9", style.finder.dim)),
            PopupChrome::finder(&style),
        )
        .unwrap();
        assert_eq!(window.row_text(0), "╭─ A very long title… ─ 3/9 ─╮");
    }

    #[test]
    fn scrollbar_thumbs_track_the_visible_window() {
        assert_eq!(scrollbar_thumb(10, 0, 10, 10), None);
        assert_eq!(scrollbar_thumb(10, 0, 5, 20), Some((0, 3)));
        assert_eq!(scrollbar_thumb(10, 15, 5, 20), Some((7, 3)));
        assert_eq!(scrollbar_thumb(10, 99, 5, 20), Some((7, 3)));
        assert_eq!(scrollbar_thumb(4, 50, 1, 1000), Some((0, 1)));
    }

    #[test]
    fn ellipses_keep_the_most_useful_end() {
        assert_eq!(clip_with_ellipsis("abcdef", 6), "abcdef");
        assert_eq!(clip_with_ellipsis("abcdef", 4), "abc…");
        assert_eq!(
            clip_with_leading_ellipsis("~/dev/redox/src/", 9),
            "…dox/src/"
        );
    }

    #[test]
    fn mouse_text_targets_preserve_graphemes_and_blank_space_after_scrolling() {
        let rect = MouseRect {
            x: 10,
            y: 4,
            width: 6,
            height: 1,
        };
        let target_at = |layout: &mut PopupMouseLayout, x| layout.hit_click(x, 4).flatten();
        let mut input = PopupMouseLayout::new(MousePopup::Command);
        input.frames.push(MouseRect {
            x: 9,
            y: 3,
            width: 8,
            height: 3,
        });
        input.scrolls.push((rect, MouseScroll::Text));
        input.add_input(rect, "界e\u{301}", 3);
        input.cache_interactions();
        assert_eq!(input.hit_click(0, 0), None);
        assert_eq!(input.hit_click(9, 3), Some(None));
        assert_eq!(
            input.hit_scroll(&Event::MouseScroll {
                x: 10,
                y: 4,
                delta: 1
            }),
            Some((rect, MouseScroll::Text))
        );
        assert_eq!(
            input.hit_scroll(&Event::MouseScroll {
                x: 9,
                y: 3,
                delta: 1
            }),
            None
        );
        assert_eq!(target_at(&mut input, 10), Some(MouseTarget::InputCursor(3)));
        assert_eq!(target_at(&mut input, 11), Some(MouseTarget::InputCursor(3)));
        assert_eq!(target_at(&mut input, 12), Some(MouseTarget::InputCursor(6)));
        assert_eq!(target_at(&mut input, 15), Some(MouseTarget::InputCursor(9)));

        let mut buffer = PopupMouseLayout::new(MousePopup::Explorer);
        buffer.add_buffer_line(rect, 7, "a界e\u{301}\n", 2);
        buffer.cache_interactions();
        assert_eq!(
            target_at(&mut buffer, 10),
            Some(MouseTarget::BufferPosition(Pos::new(7, 1)))
        );
        assert_eq!(
            target_at(&mut buffer, 11),
            Some(MouseTarget::BufferPosition(Pos::new(7, 2)))
        );
        assert_eq!(
            target_at(&mut buffer, 15),
            Some(MouseTarget::BufferPosition(Pos::new(7, 4)))
        );
    }
}
