//! Draws the docked project tree beside the editor.

use std::path::Path;

use minui::{Color, Window};

use crate::app::EditorState;
use crate::app::state::sidebar::{SIDEBAR_HEADER_ROWS, SidebarRow};
use crate::ui::UiStyle;
use crate::ui::helpers::text_width;
use crate::ui::icons::{DIAGNOSTIC_ERROR, DIAGNOSTIC_WARNING, file_icon, folder_icon};
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::popup::clip_text_to_cells;

const GIT_STATUS_DOT: &str = "●";
const ERROR_FALLBACK: &str = "!";
const WARNING_FALLBACK: &str = "△";

/// Draws the sidebar into `window`; its last column is the border.
pub(crate) fn draw_sidebar(
    state: &mut EditorState,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<()> {
    let (width, height) = window.get_size();
    if width < 2 || height == 0 {
        return Ok(());
    }
    let content_w = width - 1;
    let current = state.current_editor_file();
    let diagnostics = state.open_file_diagnostics();
    let tree_h = height.saturating_sub(SIDEBAR_HEADER_ROWS) as usize;
    let (root, rows, scroll, selected, focused) = {
        let frame = state.sidebar_frame(tree_h);
        let end = (frame.scroll + tree_h).min(frame.rows.len());
        (
            frame.root.to_path_buf(),
            frame.rows[frame.scroll.min(end)..end].to_vec(),
            frame.scroll,
            frame.selected,
            frame.focused,
        )
    };

    let base = style.explorer.file;
    let blank = " ".repeat(content_w as usize);
    for y in 0..height {
        window.write_str_styled(y, 0, &blank, base.into())?;
        window.write_str_styled(y, content_w, "│", style.sidebar.border.into())?;
    }

    let mut title = format!(" {}", home_relative(&root));
    if text_width(&title) > content_w as usize
        && let Some(name) = root.file_name()
    {
        title = format!(" {}", name.to_string_lossy());
    }
    let title = clip_text_to_cells(&title, content_w as usize);
    window.write_str_styled(0, 0, &title, style.sidebar.title.into())?;

    for (offset, row) in rows.iter().enumerate() {
        let y = SIDEBAR_HEADER_ROWS + offset as u16;
        let is_selected = focused && scroll + offset == selected;
        let is_current = !row.is_dir && current.as_deref() == Some(row.path.as_path());
        let git_status = state.sidebar_git_status(&row.path);
        let row_diagnostics = diagnostics.get(&row.path).copied();
        draw_row(
            window,
            style,
            RowDraw {
                row,
                y,
                width: content_w,
                selected: is_selected,
                current: is_current,
                git: git_status.map(|status| style.git.file_status(status)),
                diagnostics: row_diagnostics,
            },
        )?;
    }
    Ok(())
}

struct RowDraw<'a> {
    row: &'a SidebarRow,
    y: u16,
    width: u16,
    selected: bool,
    current: bool,
    git: Option<TextStyle>,
    diagnostics: Option<(usize, usize)>,
}

fn draw_row(window: &mut dyn Window, style: &UiStyle, draw: RowDraw<'_>) -> minui::Result<()> {
    let RowDraw {
        row,
        y,
        width,
        selected,
        current,
        git,
        diagnostics,
    } = draw;
    let background = if selected && style.sidebar.selected.bg != Color::Transparent {
        style.sidebar.selected.bg
    } else {
        style.explorer.file.bg
    };
    let on_row = |text: TextStyle| TextStyle {
        bg: background,
        ..text
    };
    if selected {
        window.write_str_styled(
            y,
            0,
            &" ".repeat(width as usize),
            on_row(style.explorer.file).into(),
        )?;
    }

    let mut writer = RowWriter {
        window,
        y,
        x: 1,
        limit: width,
    };
    for continues in &row.guides {
        writer.write(
            if *continues { "│ " } else { "  " },
            on_row(style.sidebar.guide),
        )?;
    }
    if row.depth > 0 {
        writer.write(
            if row.is_last { "└ " } else { "│ " },
            on_row(style.sidebar.guide),
        )?;
    }

    let mut name_style = if row.is_dir {
        style.explorer.directory
    } else if row.hidden {
        style.explorer.hidden
    } else {
        style.explorer.file
    };
    if row.is_dir && row.hidden {
        name_style = TextStyle {
            fg: style.explorer.hidden.fg,
            ..name_style
        };
    }
    if current {
        name_style = TextStyle {
            fg: style.sidebar.current.fg,
            bg: name_style.bg,
            format: name_style.format.merge(style.sidebar.current.format),
        };
    }
    if selected {
        if style.sidebar.selected.fg != Color::Transparent {
            name_style.fg = style.sidebar.selected.fg;
        }
        name_style.format = name_style.format.merge(style.sidebar.selected.format);
    }
    let glyph = match (row.is_dir, style.icons_enabled) {
        (true, true) => folder_icon(row.expanded),
        (true, false) if row.expanded => "▾",
        (true, false) => "▸",
        (false, true) => file_icon(&row.path),
        (false, false) => " ",
    };
    let glyph_style = if row.is_dir {
        TextStyle {
            format: Default::default(),
            ..name_style
        }
    } else {
        style.explorer.file
    };
    writer.write(glyph, on_row(glyph_style))?;
    writer.write(" ", on_row(name_style))?;

    let mut markers: Vec<(String, TextStyle)> = Vec::new();
    if let Some((errors, warnings)) = diagnostics {
        let (icon, count, color) = if errors > 0 {
            (
                if style.icons_enabled {
                    DIAGNOSTIC_ERROR
                } else {
                    ERROR_FALLBACK
                },
                errors,
                style.diagnostic_inline.error.fg,
            )
        } else {
            (
                if style.icons_enabled {
                    DIAGNOSTIC_WARNING
                } else {
                    WARNING_FALLBACK
                },
                warnings,
                style.diagnostic_inline.warning.fg,
            )
        };
        markers.push((format!("{icon}{count}"), TextStyle::new(color, background)));
    }
    if let Some(git) = git {
        markers.push((
            GIT_STATUS_DOT.to_string(),
            TextStyle::new(git.fg, background),
        ));
    }
    let markers_w: usize = markers
        .iter()
        .map(|(text, _)| text_width(text) + 1)
        .sum::<usize>();

    let name_room = (writer.limit as usize)
        .saturating_sub(writer.x as usize)
        .saturating_sub(markers_w + 1);
    let name = clip_text_to_cells(&row.name, name_room);
    writer.write(&name, on_row(name_style))?;

    let mut x = width.saturating_sub(markers_w as u16);
    if x > writer.x {
        for (text, colors) in markers {
            writer.window.write_str_styled(y, x, &text, colors.into())?;
            x = x.saturating_add(text_width(&text) as u16 + 1);
        }
    }
    Ok(())
}

/// Writes left to right, clipping at the row's right edge.
struct RowWriter<'a> {
    window: &'a mut dyn Window,
    y: u16,
    x: u16,
    limit: u16,
}

impl RowWriter<'_> {
    fn write(&mut self, text: &str, colors: TextStyle) -> minui::Result<()> {
        let room = self.limit.saturating_sub(self.x) as usize;
        if room == 0 {
            return Ok(());
        }
        let text = clip_text_to_cells(text, room);
        let width = text_width(&text) as u16;
        self.window
            .write_str_styled(self.y, self.x, &text, colors.into())?;
        self.x = self.x.saturating_add(width);
        Ok(())
    }
}

fn home_relative(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from)
        && let Ok(relative) = path.strip_prefix(&home)
    {
        if relative.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", relative.display());
    }
    path.display().to_string()
}
