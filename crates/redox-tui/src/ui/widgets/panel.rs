//! Docked panels: the sidebar and the undo tree.
//!
//! Panels sit beside the editor, outside its split layout; "panes" are only
//! the editor's own splits. A panel draws on its own surface, with an edge
//! line on its editor side and one cell of the editor's background between
//! that line and the code. Panels don't dim when focus moves to the editor,
//! only behind popups and while the terminal has focus.

use minui::Window;

use crate::config::SidebarPosition;
use crate::ui::helpers::text_width;
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::popup::clip_text_to_cells;

const EDGE_LEFT: &str = "▏";
const EDGE_RIGHT: &str = "▕";

/// Which side of the editor a panel docks on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanelSide {
    Left,
    Right,
}

impl PanelSide {
    pub(crate) fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

impl From<SidebarPosition> for PanelSide {
    fn from(position: SidebarPosition) -> Self {
        match position {
            SidebarPosition::Left => Self::Left,
            SidebarPosition::Right => Self::Right,
        }
    }
}

/// A panel's frame colours. `surface.bg` fills the panel.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PanelStyle {
    pub(crate) surface: TextStyle,
    pub(crate) border: TextStyle,
    /// The cell between the edge and the code, in the editor's background.
    pub(crate) gap: TextStyle,
}

/// The columns inside a panel's frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PanelContent {
    pub(crate) x: u16,
    pub(crate) width: u16,
}

/// Columns a panel's frame takes from its width: the edge and the gap.
pub(crate) const PANEL_FRAME_COLUMNS: u16 = 2;

/// Where a panel's content goes in a `width`-wide window.
pub(crate) fn panel_content(width: u16, side: PanelSide) -> PanelContent {
    let x = match side {
        PanelSide::Left => 0,
        PanelSide::Right => PANEL_FRAME_COLUMNS,
    };
    PanelContent {
        x,
        width: width.saturating_sub(PANEL_FRAME_COLUMNS),
    }
}

/// The column of the edge line in a `width`-wide panel.
pub(crate) fn panel_edge_column(width: u16, side: PanelSide) -> u16 {
    match side {
        PanelSide::Left => width.saturating_sub(2),
        PanelSide::Right => 1,
    }
}

/// Fills the panel's surface and draws its edge and gap down every row.
/// Returns `None` when the window is too small to hold any content.
pub(crate) fn draw_panel_frame(
    window: &mut dyn Window,
    style: &PanelStyle,
    side: PanelSide,
) -> minui::Result<Option<PanelContent>> {
    let (width, height) = window.get_size();
    if width <= PANEL_FRAME_COLUMNS || height == 0 {
        return Ok(None);
    }
    let content = panel_content(width, side);
    // The edge glyph sits against the editor side of its cell, so its cell
    // already spaces it from the content; the gap cell spaces it from the code.
    let (edge, gap_x) = match side {
        PanelSide::Left => (EDGE_RIGHT, width - 1),
        PanelSide::Right => (EDGE_LEFT, 0),
    };
    let edge_x = panel_edge_column(width, side);
    let blank = " ".repeat(content.width as usize);
    for y in 0..height {
        window.write_str_styled(y, content.x, &blank, style.surface.into())?;
        window.write_str_styled(y, edge_x, edge, style.border.into())?;
        window.write_str_styled(y, gap_x, " ", style.gap.into())?;
    }
    Ok(Some(content))
}

/// Writes a header title on `row`, clipped to `room` cells, and returns the
/// cells it took.
pub(crate) fn draw_panel_title(
    window: &mut dyn Window,
    content: PanelContent,
    row: u16,
    title: &str,
    room: usize,
    style: TextStyle,
) -> minui::Result<usize> {
    let title = clip_text_to_cells(title, room.min(content.width as usize));
    window.write_str_styled(row, content.x, &title, style.into())?;
    Ok(text_width(&title))
}

/// Draws a rule across the content on `row`, as between a panel's sections.
pub(crate) fn draw_panel_rule(
    window: &mut dyn Window,
    content: PanelContent,
    row: u16,
    style: TextStyle,
) -> minui::Result<()> {
    window.write_str_styled(
        row,
        content.x,
        &"─".repeat(content.width as usize),
        style.into(),
    )
}
