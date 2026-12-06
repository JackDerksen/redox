use minui::{TabPolicy, Window, cell_width};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::{EditorState, STATUS_KEY_END, STATUS_KEY_START, StatusMessageStyle, status_key};
use crate::ui::UiStyle;
use crate::ui::style::{ToastStyle, dim_foreground_color};
use crate::ui::widgets::command_line::search_toast_layout;
use crate::ui::widgets::perf::{PerfPopupLayout, perf_popup_layout};
use crate::ui::widgets::popup::{
    PopupChrome, PopupLayout, clip_text_to_cells, draw_popup_frame_at, popup_window_view,
};

const TOAST_MARGIN_COLS: u16 = 1;
const TOAST_MARGIN_ROWS: u16 = 0;
const TOAST_HORIZONTAL_PADDING: u16 = 1;
const TOAST_VERTICAL_PADDING: u16 = 0;
const TOAST_MAX_TEXT_WIDTH: usize = 48;
/// A path that doesn't fit starts on the next line unless this much of the
/// current line is still free.
const TOAST_PATH_START_ROOM: usize = 12;
const TOAST_GAP_ROWS: u16 = 0;
const TOAST_TAB_POLICY: TabPolicy = TabPolicy::Fixed(4);

pub fn draw_status_toast(
    state: &EditorState,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<Option<PopupLayout>> {
    let recording = state.recording_macro_register();
    if recording.is_none() && state.status_msg.is_none() {
        return Ok(None);
    }
    let mut sources: Vec<ToastSource> = recording.map(recording_source).into_iter().collect();
    let mut error = false;
    if let Some(message) = &state.status_msg {
        let message = match home_dir() {
            Some(home) => abbreviate_home(message, home),
            None => std::borrow::Cow::Borrowed(message.as_str()),
        };
        sources.extend(toast_sources(&message, &state.status_msg_line_styles));
        error = state
            .status_msg_line_styles
            .contains(&StatusMessageStyle::Error);
    }

    let (term_w, term_h) = window.get_size();
    let perf_popup = status_toast_perf_popup_layout(state, term_w, term_h, style);
    let toast = if let Some(search) = search_toast_layout(state, term_w, term_h) {
        toast_layout_below(&sources, term_w, term_h, search)
    } else {
        toast_layout(&sources, term_w, term_h, perf_popup)
    };
    let Some(toast) = toast else {
        return Ok(None);
    };

    let toast_style = faded_toast_style(
        &style.toast,
        style.theme.bg,
        state.status_message_opacity(std::time::Instant::now()),
    );
    let border = if error {
        toast_style.error
    } else {
        toast_style.border
    };

    let layout = draw_popup_frame_at(
        window,
        toast.x,
        toast.y,
        toast.inner_w,
        toast.inner_h,
        "",
        PopupChrome::new(border, toast_style.text, toast_style.text),
    )?;
    let mut view = popup_window_view(window, layout);
    for (row, line) in toast.lines.iter().enumerate() {
        if row as u16 >= toast.inner_h {
            break;
        }
        write_toast_line(
            &mut view,
            row as u16 + TOAST_VERTICAL_PADDING,
            TOAST_HORIZONTAL_PADDING,
            line,
            &toast_style,
        )?;
    }
    Ok(Some(layout))
}

fn faded_toast_style(style: &ToastStyle, bg: minui::Color, opacity: f32) -> ToastStyle {
    let mut style = *style;
    if opacity >= 1.0 {
        return style;
    }
    let amount = 1.0 - opacity;
    for role in [
        &mut style.border,
        &mut style.error,
        &mut style.text,
        &mut style.muted,
        &mut style.key,
        &mut style.path,
    ] {
        role.fg = dim_foreground_color(role.fg, bg, amount);
        role.bg = dim_foreground_color(role.bg, bg, amount);
        role.format.underline_color = role
            .format
            .underline_color
            .map(|color| dim_foreground_color(color, bg, amount));
    }
    style
}

fn status_toast_perf_popup_layout(
    state: &EditorState,
    term_w: u16,
    term_h: u16,
    style: &UiStyle,
) -> Option<PerfPopupLayout> {
    let perf_popup_visible = state.perf_popup().is_some() && !state.mode.has_popup_overlay();
    perf_popup_visible.then(|| perf_popup_layout(term_w, term_h, style))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToastLayout {
    x: u16,
    y: u16,
    inner_w: u16,
    inner_h: u16,
    lines: Vec<ToastLine>,
}

/// What a part of a toast means, which decides its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastTone {
    Text,
    /// Secondary: asides in brackets, hints after a `;`, and prompts.
    Muted,
    /// A key, command, or register to type.
    Key,
    /// A path or file name, coloured whole.
    Path,
}

/// One line of a message before wrapping: its text without the marks around
/// keys, and the tone of each character.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ToastSource {
    text: String,
    tones: Vec<ToastTone>,
}

/// A wrapped line, with the tone of each character.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToastLine {
    text: String,
    tones: Vec<ToastTone>,
}

fn toast_sources(message: &str, line_styles: &[StatusMessageStyle]) -> Vec<ToastSource> {
    message
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let base = match line_styles.get(index) {
                Some(StatusMessageStyle::Dim) => ToastTone::Muted,
                _ => ToastTone::Text,
            };
            classify_toast_line(line, base)
        })
        .collect()
}

fn recording_source(register: &str) -> ToastSource {
    classify_toast_line(
        &format!(
            "recording {} ({} to stop)",
            status_key(&format!("@{register}")),
            status_key("Q")
        ),
        ToastTone::Text,
    )
}

/// Gives each character of a line its tone: keys a message marks with
/// `status_key` and paths stand out, while asides in brackets and the hint
/// after a `;` step back.
fn classify_toast_line(line: &str, base: ToastTone) -> ToastSource {
    let mut source = ToastSource::default();
    let mut depth = 0usize;
    let mut hint = false;
    let mut key = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        let tone = match ch {
            STATUS_KEY_START | STATUS_KEY_END => {
                key = ch == STATUS_KEY_START;
                continue;
            }
            _ if key => ToastTone::Key,
            _ => {
                if ch == '(' {
                    depth += 1;
                }
                let tone = if depth > 0 || hint {
                    ToastTone::Muted
                } else {
                    base
                };
                if ch == ')' {
                    depth = depth.saturating_sub(1);
                }
                if ch == ';' && depth == 0 && chars.peek() == Some(&' ') {
                    hint = true;
                }
                tone
            }
        };
        source.text.push(ch);
        source.tones.push(tone);
    }
    mark_paths(&source.text, &mut source.tones);
    source
}

/// Colours each path whole, so it reads as one thing.
fn mark_paths(text: &str, tones: &mut [ToastTone]) {
    let chars: Vec<char> = text.chars().collect();
    let mut start = 0;
    while start < chars.len() {
        let in_token = |index: usize| {
            !is_toast_token_delimiter(chars[index])
                && (tones[index] == ToastTone::Key) == (tones[start] == ToastTone::Key)
        };
        if !in_token(start) {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < chars.len() && in_token(end) {
            end += 1;
        }
        // A full stop that ends a sentence is not part of the path.
        let mut path_end = end;
        while path_end > start && chars[path_end - 1] == '.' {
            path_end -= 1;
        }
        if tones[start] != ToastTone::Key && looks_like_path(&chars[start..path_end]) {
            tones[start..path_end].fill(ToastTone::Path);
        }
        start = end;
    }
}

/// Anything with a `/`, such as `src/app/` or `~/notes.md`, other than a
/// count like `1/3`, and a file name with an extension, such as `Cargo.toml`
/// or `.gitignore`.
fn looks_like_path(token: &[char]) -> bool {
    if token.contains(&'/') {
        return !token.iter().all(|ch| ch.is_ascii_digit() || *ch == '/');
    }
    let Some(dot) = token.iter().rposition(|ch| *ch == '.') else {
        return false;
    };
    let (stem, extension) = (&token[..dot], &token[dot + 1..]);
    (1..=10).contains(&extension.len())
        && extension.iter().all(char::is_ascii_alphanumeric)
        && extension.iter().any(char::is_ascii_alphabetic)
        && (stem.is_empty() || stem.iter().any(|ch| ch.is_alphabetic()))
        && stem
            .iter()
            .all(|ch| ch.is_alphanumeric() || "-_.+@".contains(*ch))
}

/// The tones of one wrapped line. Wrapping only drops and adds spaces, so
/// the other characters pair up with the source's in order: `source` goes on
/// from where the line before left it.
fn wrapped_tones(
    line: &str,
    source: &mut impl Iterator<Item = (char, ToastTone)>,
) -> Vec<ToastTone> {
    let mut tones = Vec::with_capacity(line.len());
    let mut previous = ToastTone::Text;
    for ch in line.chars() {
        if ch.is_whitespace() {
            tones.push(previous);
            continue;
        }
        let tone = source
            .find(|(source_ch, _)| *source_ch == ch)
            .map_or(ToastTone::Text, |(_, tone)| tone);
        previous = tone;
        tones.push(tone);
    }
    tones
}

fn toast_layout(
    sources: &[ToastSource],
    term_w: u16,
    term_h: u16,
    perf_popup: Option<PerfPopupLayout>,
) -> Option<ToastLayout> {
    if term_w <= 2 || term_h <= 2 {
        return None;
    }

    if let Some(perf) = perf_popup {
        if let Some(layout) = toast_layout_below(sources, term_w, term_h, perf) {
            return Some(layout);
        }
        if let Some(layout) = toast_layout_left_of_perf(sources, term_h, perf) {
            return Some(layout);
        }
    }

    let y = TOAST_MARGIN_ROWS;
    let popup_max_w = term_w.saturating_sub(TOAST_MARGIN_COLS);
    let popup_max_h = term_h.saturating_sub(y).saturating_sub(TOAST_MARGIN_ROWS);
    let (lines, inner_w, inner_h) = build_toast_body(sources, popup_max_w, popup_max_h)?;
    let popup_w = inner_w.saturating_add(2);
    let x = term_w.saturating_sub(popup_w.saturating_add(TOAST_MARGIN_COLS));

    Some(ToastLayout {
        x,
        y,
        inner_w,
        inner_h,
        lines,
    })
}

fn toast_layout_below(
    sources: &[ToastSource],
    term_w: u16,
    term_h: u16,
    popup: PopupLayout,
) -> Option<ToastLayout> {
    let y = popup
        .y
        .saturating_add(popup.outer_h())
        .saturating_add(TOAST_GAP_ROWS);
    let popup_max_w = term_w.saturating_sub(TOAST_MARGIN_COLS);
    let popup_max_h = term_h.saturating_sub(y).saturating_sub(TOAST_MARGIN_ROWS);
    let (lines, inner_w, inner_h) = build_toast_body(sources, popup_max_w, popup_max_h)?;
    let popup_w = inner_w.saturating_add(2);
    let x = term_w.saturating_sub(popup_w.saturating_add(TOAST_MARGIN_COLS));

    Some(ToastLayout {
        x,
        y,
        inner_w,
        inner_h,
        lines,
    })
}

fn toast_layout_left_of_perf(
    sources: &[ToastSource],
    term_h: u16,
    perf_popup: PerfPopupLayout,
) -> Option<ToastLayout> {
    let y = perf_popup.y;
    let popup_max_w = perf_popup.x.saturating_sub(TOAST_MARGIN_COLS);
    let popup_max_h = term_h.saturating_sub(y).saturating_sub(TOAST_MARGIN_ROWS);
    let (lines, inner_w, inner_h) = build_toast_body(sources, popup_max_w, popup_max_h)?;
    let popup_w = inner_w.saturating_add(2);
    let x = perf_popup.x.saturating_sub(popup_w);

    Some(ToastLayout {
        x,
        y,
        inner_w,
        inner_h,
        lines,
    })
}

fn build_toast_body(
    sources: &[ToastSource],
    popup_max_w: u16,
    popup_max_h: u16,
) -> Option<(Vec<ToastLine>, u16, u16)> {
    if popup_max_w <= 2 {
        return None;
    }
    if popup_max_h <= 2 {
        return None;
    }
    let inner_max_w = popup_max_w.saturating_sub(2);
    let text_max_w = (inner_max_w
        .saturating_sub(TOAST_HORIZONTAL_PADDING.saturating_mul(2))
        .max(1) as usize)
        .min(TOAST_MAX_TEXT_WIDTH);

    let mut lines = Vec::new();
    for source in sources {
        let mut source_chars = source.text.chars().zip(source.tones.iter().copied());
        for text in wrap_toast_line_to_cells(&source.text, text_max_w) {
            let tones = wrapped_tones(&text, &mut source_chars);
            lines.push(ToastLine { text, tones });
        }
    }
    let inner_max_h = popup_max_h.saturating_sub(2);
    let text_max_h = inner_max_h
        .saturating_sub(TOAST_VERTICAL_PADDING.saturating_mul(2))
        .max(1) as usize;
    if lines.len() > text_max_h {
        lines.truncate(text_max_h);
        if let Some(last_line) = lines.last_mut() {
            last_line.text = clip_text_to_cells(&last_line.text, text_max_w.saturating_sub(1));
            last_line.tones.truncate(last_line.text.chars().count());
            last_line.text.push('…');
            last_line.tones.push(ToastTone::Muted);
        }
    }

    let widest_line = lines
        .iter()
        .map(|line| text_cell_width(&line.text))
        .max()
        .unwrap_or(0);
    let inner_w = widest_line as u16 + TOAST_HORIZONTAL_PADDING.saturating_mul(2);
    let inner_h = lines.len() as u16 + TOAST_VERTICAL_PADDING.saturating_mul(2);
    Some((lines, inner_w, inner_h))
}

fn wrap_toast_line_to_cells(line: &str, max_cells: usize) -> Vec<String> {
    let indent_len = line
        .char_indices()
        .find_map(|(idx, ch)| (!ch.is_whitespace()).then_some(idx))
        .unwrap_or(line.len());
    let indent = &line[..indent_len];
    if indent.is_empty() {
        return wrap_toast_text(line, max_cells);
    }

    let indent_w = text_cell_width(indent);
    let content_max_w = max_cells.saturating_sub(indent_w).max(1);
    let content = &line[indent_len..];
    let wrapped = wrap_toast_text(content, content_max_w);
    wrapped
        .into_iter()
        .map(|line| format!("{indent}{line}"))
        .collect()
}

/// Wraps at spaces, and inside a path after a `/`, so names stay whole
/// unless one is wider than the toast. Words that share a line keep the
/// spaces between them, such as those in a recorded macro.
fn wrap_toast_text(text: &str, max_cells: usize) -> Vec<String> {
    let max_cells = max_cells.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut line_w = 0;
    let mut break_line = |line: &mut String, line_w: &mut usize| {
        lines.push(line.trim_end().to_string());
        line.clear();
        *line_w = 0;
    };
    let mut rest = text;
    loop {
        let after_spaces = rest.trim_start_matches(' ');
        let spaces = rest.len() - after_spaces.len();
        let word_end = after_spaces.find(' ').unwrap_or(after_spaces.len());
        let word = &after_spaces[..word_end];
        rest = &after_spaces[word_end..];
        if word.is_empty() {
            break;
        }
        let word_w = text_cell_width(word);
        // A line starts at its first word.
        let gap = if line.is_empty() { 0 } else { spaces };
        if line_w + gap + word_w <= max_cells {
            line.push_str(&" ".repeat(gap));
            line.push_str(word);
            line_w += gap + word_w;
            continue;
        }
        let breakable = word.contains('/') || word_w > max_cells;
        let room = max_cells.saturating_sub(line_w + gap);
        if breakable && room >= TOAST_PATH_START_ROOM.min(max_cells) {
            line.push_str(&" ".repeat(gap));
            line_w += gap;
        } else if !line.is_empty() {
            break_line(&mut line, &mut line_w);
        }
        for piece in word.split_inclusive('/') {
            let piece_w = text_cell_width(piece);
            if line_w + piece_w > max_cells && !line.trim_end().is_empty() {
                break_line(&mut line, &mut line_w);
            }
            if line_w + piece_w <= max_cells {
                line.push_str(piece);
                line_w += piece_w;
                continue;
            }
            for grapheme in piece.graphemes(true) {
                let width = text_cell_width(grapheme);
                if line_w + width > max_cells && !line.is_empty() {
                    break_line(&mut line, &mut line_w);
                }
                line.push_str(grapheme);
                line_w += width;
            }
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line.trim_end().to_string());
    }
    lines
}

fn home_dir() -> Option<&'static str> {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| std::env::var("HOME").ok().filter(|home| home.len() > 1))
        .as_deref()
}

/// Writes paths in the home directory from `~`, as the sidebar does.
fn abbreviate_home<'a>(message: &'a str, home: &str) -> std::borrow::Cow<'a, str> {
    let home = home.trim_end_matches('/');
    if home.is_empty() || !message.contains(home) {
        return std::borrow::Cow::Borrowed(message);
    }
    let mut abbreviated = String::with_capacity(message.len());
    let mut copied = 0;
    for (index, _) in message.match_indices(home) {
        let before = message[..index].chars().next_back();
        let after = message[index + home.len()..].chars().next();
        let starts = before.is_none_or(|ch| ch.is_whitespace() || "'\"`(<=".contains(ch));
        let ends = after.is_none_or(|ch| ch.is_whitespace() || "/'\"`)>:,;".contains(ch));
        if index >= copied && starts && ends {
            abbreviated.push_str(&message[copied..index]);
            abbreviated.push('~');
            copied = index + home.len();
        }
    }
    if copied == 0 {
        return std::borrow::Cow::Borrowed(message);
    }
    abbreviated.push_str(&message[copied..]);
    std::borrow::Cow::Owned(abbreviated)
}

fn write_toast_line(
    window: &mut dyn Window,
    row: u16,
    col: u16,
    line: &ToastLine,
    style: &ToastStyle,
) -> minui::Result<()> {
    let mut col = col;
    let mut segment = String::new();
    let mut segment_tone = None;
    for (ch, &tone) in line.text.chars().zip(&line.tones) {
        if let Some(previous) = segment_tone.filter(|previous| *previous != tone) {
            col = write_toast_segment(window, row, col, &segment, previous, style)?;
            segment.clear();
        }
        segment_tone = Some(tone);
        segment.push(ch);
    }
    if let Some(tone) = segment_tone {
        write_toast_segment(window, row, col, &segment, tone, style)?;
    }
    Ok(())
}

fn write_toast_segment(
    window: &mut dyn Window,
    row: u16,
    col: u16,
    segment: &str,
    tone: ToastTone,
    style: &ToastStyle,
) -> minui::Result<u16> {
    let role = match tone {
        ToastTone::Text => style.text,
        ToastTone::Muted => style.muted,
        ToastTone::Key => style.key,
        ToastTone::Path => style.path,
    };
    window.write_str_styled(row, col, segment, role.overlay(style.text.into()))?;
    Ok(col.saturating_add(text_cell_width(segment) as u16))
}

fn is_toast_token_delimiter(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, ',' | ';' | ':' | '(' | ')' | '"' | '\'')
}

fn text_cell_width(text: &str) -> usize {
    text.graphemes(true)
        .map(|g| (cell_width(g, TOAST_TAB_POLICY) as usize).max(1))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::{
        ToastTone, abbreviate_home, classify_toast_line, recording_source, toast_layout,
        toast_sources, wrap_toast_text,
    };
    use crate::app::{StatusMessageStyle, status_key};
    use crate::ui::widgets::perf::PerfPopupLayout;

    /// Runs of characters that share a tone.
    fn spans(text: &str, tones: &[ToastTone]) -> Vec<(String, ToastTone)> {
        assert_eq!(text.chars().count(), tones.len());
        let mut spans: Vec<(String, ToastTone)> = Vec::new();
        for (ch, &tone) in text.chars().zip(tones) {
            match spans.last_mut() {
                Some((run, run_tone)) if *run_tone == tone => run.push(ch),
                _ => spans.push((ch.to_string(), tone)),
            }
        }
        spans
    }

    fn classified(line: &str, base: ToastTone) -> Vec<(String, ToastTone)> {
        let source = classify_toast_line(line, base);
        spans(&source.text, &source.tones)
    }

    fn owned(spans: &[(&str, ToastTone)]) -> Vec<(String, ToastTone)> {
        spans
            .iter()
            .map(|(text, tone)| (text.to_string(), *tone))
            .collect()
    }

    #[test]
    fn toast_layout_anchors_to_top_right() {
        let layout = toast_layout(&toast_sources("written", &[]), 40, 20, None)
            .expect("toast layout should fit");
        assert_eq!(layout.y, 0);
        assert_eq!(layout.x + layout.inner_w + 2 + 1, 40);
    }

    #[test]
    fn toast_layout_prefers_height_for_long_messages() {
        let layout = toast_layout(
            &toast_sources("abcdefghijklmnopqrstuvwxyz", &[]),
            30,
            20,
            None,
        )
        .expect("toast layout should fit");
        assert_eq!(layout.inner_w, 27);
        assert!(layout.inner_h > 1);
        assert_eq!(
            layout
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["abcdefghijklmnopqrstuvwxy", "z"]
        );
    }

    #[test]
    fn toast_layout_respects_perf_popup_offset() {
        let layout = toast_layout(
            &toast_sources("written", &[]),
            40,
            20,
            Some(PerfPopupLayout {
                x: 20,
                y: 0,
                inner_w: 18,
                inner_h: 6,
            }),
        )
        .expect("toast layout should fit");
        assert_eq!(layout.y, 8);
    }

    #[test]
    fn toast_layout_falls_back_to_left_of_perf_when_below_does_not_fit() {
        let layout = toast_layout(
            &toast_sources("written", &[]),
            40,
            9,
            Some(PerfPopupLayout {
                x: 20,
                y: 0,
                inner_w: 18,
                inner_h: 6,
            }),
        )
        .expect("toast layout should fit");
        assert_eq!(layout.y, 0);
        assert_eq!(layout.x + layout.inner_w + 2, 20);
    }

    #[test]
    fn toast_layout_keeps_each_lines_tones_when_it_wraps() {
        let layout = toast_layout(
            &toast_sources(
                &format!("normal words\n   prompt {} words", status_key("y")),
                &[StatusMessageStyle::Normal, StatusMessageStyle::Dim],
            ),
            16,
            20,
            None,
        )
        .expect("toast layout should fit");

        let lines: Vec<_> = layout
            .lines
            .iter()
            .map(|line| spans(&line.text, &line.tones))
            .collect();
        use ToastTone::{Key, Muted, Text};
        assert_eq!(
            lines,
            [
                owned(&[("normal", Text)]),
                owned(&[("words", Text)]),
                owned(&[("   ", Text), ("prompt ", Muted), ("y", Key)]),
                owned(&[("   ", Text), ("words", Muted)]),
            ]
        );
    }

    #[test]
    fn toasts_colour_each_part_by_what_it_means() {
        use ToastTone::{Key, Muted, Path, Text};
        // The hint after a `;` steps back, and its keys stand out.
        assert_eq!(
            classified(
                &format!(
                    "explorer has unsaved changes; use {} to save or {} to discard",
                    status_key(":w"),
                    status_key("Esc")
                ),
                Text
            ),
            owned(&[
                ("explorer has unsaved changes;", Text),
                (" use ", Muted),
                (":w", Key),
                (" to save or ", Muted),
                ("Esc", Key),
                (" to discard", Muted),
            ])
        );
        // A path takes one colour, and an aside steps back.
        assert_eq!(
            classified(
                "could not open ~/dev/x/state.rs: Permission denied (os error 13)",
                Text
            ),
            owned(&[
                ("could not open ", Text),
                ("~/dev/x/state.rs", Path),
                (": Permission denied ", Text),
                ("(os error 13)", Muted),
            ])
        );
        // File names count as paths, but not counts, versions, or the full
        // stop that ends a sentence.
        assert_eq!(
            classified(" src/app/ and Cargo.toml, .gitignore", Text),
            owned(&[
                (" ", Text),
                ("src/app/", Path),
                (" and ", Text),
                ("Cargo.toml", Path),
                (", ", Text),
                (".gitignore", Path),
            ])
        );
        assert_eq!(
            classified("wrote notes.md.", Text),
            owned(&[("wrote ", Text), ("notes.md", Path), (".", Text)])
        );
        assert_eq!(
            classified("match 1/3 in 0.8.2", Text),
            owned(&[("match 1/3 in 0.8.2", Text)])
        );
        // A key may hold spaces.
        assert_eq!(
            classified(
                &format!("set {} first", status_key("[logging] enabled = true")),
                Text
            ),
            owned(&[
                ("set ", Text),
                ("[logging] enabled = true", Key),
                (" first", Text),
            ])
        );
        // Backticks are only text, such as those in a recorded macro or a
        // file name.
        assert_eq!(
            classified("i `hi` <Esc>", Text),
            owned(&[("i `hi` <Esc>", Text)])
        );
        assert_eq!(
            classified(" `report.md`", Text),
            owned(&[(" `report.md`", Text)])
        );
    }

    #[test]
    fn the_recording_register_is_written_as_a_key() {
        let source = recording_source("q");
        use ToastTone::{Key, Muted, Text};
        assert_eq!(
            spans(&source.text, &source.tones),
            owned(&[
                ("recording ", Text),
                ("@q", Key),
                (" ", Text),
                ("(", Muted),
                ("Q", Key),
                (" to stop)", Muted),
            ])
        );
    }

    #[test]
    fn long_paths_wrap_after_a_slash_rather_than_inside_a_name() {
        let message =
            "could not open ~/dev/redox/crates/redox-tui/src/app/state.rs: Permission denied";
        assert_eq!(
            wrap_toast_text(message, 48),
            [
                "could not open ~/dev/redox/crates/redox-tui/src/",
                "app/state.rs: Permission denied",
            ]
        );
        // With little room left, the path starts on its own line.
        assert_eq!(
            wrap_toast_text("removed the old directory ~/dev/redox/target/debug/", 30),
            ["removed the old directory", "~/dev/redox/target/debug/"]
        );
        // Words without a slash move to the next line whole.
        assert_eq!(
            wrap_toast_text("use :w to save or Esc to discard", 16),
            ["use :w to save", "or Esc to", "discard"]
        );
        assert_eq!(wrap_toast_text("", 10), [""]);
    }

    #[test]
    fn wrapping_keeps_the_spaces_between_words_on_a_line() {
        // A recorded macro shows the spaces it inserts.
        assert_eq!(wrap_toast_text("ia  b<Esc>", 20), ["ia  b<Esc>"]);
        // A new line starts at its first word.
        assert_eq!(
            wrap_toast_text("one  two   three", 9),
            ["one  two", "three"]
        );
        assert_eq!(
            wrap_toast_text("  lead  and trail  ", 20),
            ["lead  and trail"]
        );
    }

    #[test]
    fn long_messages_keep_their_tones_across_every_line() {
        let message = format!("{} then {}", "word ".repeat(40), status_key("q"));
        let layout = toast_layout(&toast_sources(&message, &[]), 30, 40, None)
            .expect("toast layout should fit");
        let last = layout.lines.last().expect("a line");
        assert_eq!(
            spans(&last.text, &last.tones).last(),
            Some(&("q".to_string(), ToastTone::Key))
        );
    }

    #[test]
    fn home_paths_are_written_from_a_tilde() {
        let home = "/Users/someone";
        assert_eq!(
            abbreviate_home("wrote /Users/someone/notes.md, 3 lines", home),
            "wrote ~/notes.md, 3 lines"
        );
        assert_eq!(abbreviate_home("cd '/Users/someone'", home), "cd '~'");
        // Only whole paths starting at the home directory change.
        assert_eq!(
            abbreviate_home("/Users/someoneelse/a /tmp/Users/someone/b", home),
            "/Users/someoneelse/a /tmp/Users/someone/b"
        );
    }
}
