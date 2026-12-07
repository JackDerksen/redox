//! Small shared UI helpers for editor rendering paths.

use minui::{Color, ColorPair, TabPolicy, cell_width};
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation;

const TEXT_TAB_POLICY: TabPolicy = TabPolicy::Fixed(4);

pub(crate) fn animation_progress(elapsed: Duration, duration: Duration) -> f32 {
    if duration.is_zero() {
        1.0
    } else {
        (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
    }
}

pub(crate) fn smoothstep(progress: f32) -> f32 {
    progress * progress * (3.0 - 2.0 * progress)
}

/// Size a region proportionally, keeping its minimum within the available space.
pub fn proportional_size(available: u16, percent: u16, minimum: u16) -> u16 {
    ((u32::from(available) * u32::from(percent.min(100)) / 100) as u16)
        .max(minimum)
        .min(available)
}

pub fn clip_path_with_filename(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }

    let trimmed = text.trim();
    let path = trimmed
        .split_once(" [loading ")
        .map(|(path, _)| path)
        .unwrap_or(trimmed);
    let filename = path
        .rsplit_once(['/', '\\'])
        .map(|(_, name)| name)
        .unwrap_or(path);
    let filename_len = filename.chars().count();

    if filename_len > max_chars {
        return filename.chars().take(max_chars).collect();
    }

    if max_chars <= filename_len.saturating_add(2) {
        return filename.to_owned();
    }

    if path.chars().count() <= max_chars {
        return path.to_owned();
    }

    let Some((root, separator)) = path_root_component(path) else {
        return filename.to_owned();
    };
    let root_len = root.chars().count();
    let suffix_budget = max_chars.saturating_sub(root_len.saturating_add(3));
    if suffix_budget <= filename_len {
        return filename.to_owned();
    }

    let suffix = path_suffix_components(
        &path[root.len() + separator.len()..],
        separator,
        suffix_budget,
    );
    format!("{root}{separator}…{separator}{suffix}")
}

/// Apply the column background using cell positions relative to the text viewport.
pub fn apply_color_column(
    colors: ColorPair,
    color_column: Option<(usize, Color)>,
    start_cell: usize,
    end_cell: usize,
) -> ColorPair {
    let Some((column, bg)) = color_column else {
        return colors;
    };
    if start_cell <= column && column < end_cell {
        ColorPair::new(colors.fg, bg)
    } else {
        colors
    }
}

fn path_root_component(path: &str) -> Option<(&str, &str)> {
    let mut separators = path.match_indices(['/', '\\']);
    let (first_idx, separator) = separators.next()?;

    if first_idx == 0 {
        let (second_idx, _) = separators.next()?;
        return Some((&path[..second_idx], separator));
    }

    Some((&path[..first_idx], separator))
}

fn path_suffix_components(path_after_root: &str, separator: &str, max_chars: usize) -> String {
    let components: Vec<&str> = path_after_root
        .split(['/', '\\'])
        .filter(|component| !component.is_empty())
        .collect();
    let Some(filename) = components.last() else {
        return path_after_root.to_owned();
    };

    let mut suffix = (*filename).to_owned();
    let mut suffix_len = suffix.chars().count();
    for component in components[..components.len().saturating_sub(1)]
        .iter()
        .rev()
    {
        let component_len = component.chars().count();
        let candidate_len = suffix_len
            .saturating_add(separator.chars().count())
            .saturating_add(component_len);
        if candidate_len > max_chars {
            break;
        }
        suffix = format!("{component}{separator}{suffix}");
        suffix_len = candidate_len;
    }

    suffix
}

#[inline]
pub(crate) fn cell_width_for_char(ch: char, tab_policy: TabPolicy) -> usize {
    let mut utf8_buffer = [0_u8; 4];
    cell_width(ch.encode_utf8(&mut utf8_buffer), tab_policy) as usize
}

/// Display width of `text`, counting every grapheme as at least one cell.
pub(crate) fn text_width(text: &str) -> usize {
    text.graphemes(true)
        .map(|grapheme| (cell_width(grapheme, TEXT_TAB_POLICY) as usize).max(1))
        .sum()
}

/// The longest suffix of `text` that fits in `max_cells`.
pub(crate) fn clip_text_right_to_cells(text: &str, max_cells: usize) -> String {
    if max_cells == 0 || text.is_empty() {
        return String::new();
    }

    let graphemes = text.graphemes(true).collect::<Vec<_>>();
    let mut used = 0usize;
    let mut start = graphemes.len();
    while start > 0 {
        let grapheme_width = text_width(graphemes[start - 1]);
        if used + grapheme_width > max_cells {
            break;
        }
        used += grapheme_width;
        start -= 1;
    }
    graphemes[start..].concat()
}

/// Display width of the first `char_col` characters of `line`.
pub(crate) fn visual_column(line: &str, char_col: usize) -> usize {
    let mut chars_seen = 0usize;
    let mut width = 0usize;
    for grapheme in line.graphemes(true) {
        let next = chars_seen + grapheme.chars().count();
        if char_col < next {
            return width;
        }
        width += cell_width(grapheme, TEXT_TAB_POLICY) as usize;
        chars_seen = next;
        if chars_seen == char_col {
            return width;
        }
    }
    width
}

/// A clipped view that reports a larger size than it paints, so a widget lays
/// itself out for the whole area while only part of it is drawn here.
pub(crate) struct PartialWindow<'a> {
    pub(crate) view: minui::widgets::WindowView<'a>,
    pub(crate) size: (u16, u16),
}

impl minui::Window for PartialWindow<'_> {
    fn write_str(&mut self, y: u16, x: u16, s: &str) -> minui::Result<()> {
        self.view.write_str(y, x, s)
    }

    fn write_str_colored(
        &mut self,
        y: u16,
        x: u16,
        s: &str,
        colors: ColorPair,
    ) -> minui::Result<()> {
        self.view.write_str_colored(y, x, s, colors)
    }

    fn write_str_styled(
        &mut self,
        y: u16,
        x: u16,
        text: &str,
        style: minui::Style,
    ) -> minui::Result<()> {
        self.view.write_str_styled(y, x, text, style)
    }

    fn flush(&mut self) -> minui::Result<()> {
        self.view.flush()
    }

    fn request_cursor(&mut self, cursor: minui::window::CursorSpec) {
        let (x, y) = (cursor.x, cursor.y);
        let visible_x = x >= self.view.scroll_x && x - self.view.scroll_x < self.view.width;
        let visible_y = y >= self.view.scroll_y && y - self.view.scroll_y < self.view.height;
        if visible_x && visible_y {
            self.view.request_cursor(cursor);
        }
    }

    fn clear_cursor_request(&mut self) {
        self.view.clear_cursor_request();
    }

    fn set_cursor_position(&mut self, x: u16, y: u16) -> minui::Result<()> {
        self.view.set_cursor_position(x, y)
    }

    fn show_cursor(&mut self, show: bool) -> minui::Result<()> {
        self.view.show_cursor(show)
    }

    fn get_size(&self) -> (u16, u16) {
        self.size
    }

    fn clear_screen(&mut self) -> minui::Result<()> {
        self.view.clear_screen()
    }

    fn clear_line(&mut self, y: u16) -> minui::Result<()> {
        self.view.clear_line(y)
    }

    fn clear_area(&mut self, y1: u16, x1: u16, y2: u16, x2: u16) -> minui::Result<()> {
        self.view.clear_area(y1, x1, y2, x2)
    }
}

/// Opens a gap in what is drawn through it: rows below `after` land `rows`
/// lower, and whatever falls past `height` is dropped. The lines of a
/// multi-line suggestion go in the gap, so the code under the cursor sits
/// where it will once the suggestion is accepted.
pub(crate) struct RowGapWindow<'a> {
    pub(crate) window: &'a mut dyn minui::Window,
    pub(crate) after: u16,
    pub(crate) rows: u16,
    pub(crate) height: u16,
}

impl RowGapWindow<'_> {
    fn row(&self, y: u16) -> Option<u16> {
        let y = if y > self.after {
            y.checked_add(self.rows)?
        } else {
            y
        };
        (y < self.height).then_some(y)
    }
}

impl minui::Window for RowGapWindow<'_> {
    fn write_str(&mut self, y: u16, x: u16, s: &str) -> minui::Result<()> {
        self.write_str_styled(y, x, s, minui::Style::new())
    }

    fn write_str_colored(
        &mut self,
        y: u16,
        x: u16,
        s: &str,
        colors: ColorPair,
    ) -> minui::Result<()> {
        self.write_str_styled(y, x, s, colors.into())
    }

    fn write_str_styled(
        &mut self,
        y: u16,
        x: u16,
        text: &str,
        style: minui::Style,
    ) -> minui::Result<()> {
        match self.row(y) {
            Some(y) => self.window.write_str_styled(y, x, text, style),
            None => Ok(()),
        }
    }

    fn flush(&mut self) -> minui::Result<()> {
        self.window.flush()
    }

    fn request_cursor(&mut self, cursor: minui::window::CursorSpec) {
        if let Some(y) = self.row(cursor.y) {
            self.window
                .request_cursor(minui::window::CursorSpec { y, ..cursor });
        }
    }

    fn clear_cursor_request(&mut self) {
        self.window.clear_cursor_request();
    }

    fn set_cursor_position(&mut self, x: u16, y: u16) -> minui::Result<()> {
        match self.row(y) {
            Some(y) => self.window.set_cursor_position(x, y),
            None => Ok(()),
        }
    }

    fn show_cursor(&mut self, show: bool) -> minui::Result<()> {
        self.window.show_cursor(show)
    }

    fn get_size(&self) -> (u16, u16) {
        self.window.get_size()
    }

    fn clear_screen(&mut self) -> minui::Result<()> {
        self.window.clear_screen()
    }

    fn clear_line(&mut self, y: u16) -> minui::Result<()> {
        match self.row(y) {
            Some(y) => self.window.clear_line(y),
            None => Ok(()),
        }
    }

    fn clear_area(&mut self, y1: u16, x1: u16, y2: u16, x2: u16) -> minui::Result<()> {
        for y in y1..=y2 {
            if let Some(y) = self.row(y) {
                self.window.clear_area(y, x1, y, x2)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod row_gap_tests {
    use super::RowGapWindow;
    use crate::tests::TestWindow;
    use minui::Window;

    #[test]
    fn rows_below_the_gap_move_down_and_the_overflow_is_dropped() {
        let mut inner = TestWindow::new(4, 6);
        let mut window = RowGapWindow {
            window: &mut inner,
            after: 1,
            rows: 2,
            height: 5,
        };
        for row in 0..5 {
            window
                .write_str_styled(row, 0, &row.to_string(), minui::Style::new())
                .unwrap();
        }
        let drawn: Vec<String> = (0..6)
            .map(|row| inner.row_text(row).trim().to_string())
            .collect();
        assert_eq!(drawn, ["0", "1", "", "", "2", ""]);
    }
}
