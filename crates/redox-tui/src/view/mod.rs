//! Draws the editor frame: the active surface, its popups, and the terminal cursor.

pub(crate) mod buffer;
pub(crate) mod cells;
pub(crate) mod gutter;
pub(crate) mod line;
pub(crate) mod panes;
pub(crate) mod popups;
pub(crate) mod surfaces;

use std::time::Instant;

use minui::prelude::{render::Window, widgets::Widget};
use minui::widgets::WindowView;

use crate::app::state::mouse::{ChromeMouse, ChromeRect};
use crate::app::state::sidebar::PanelOverlay;
use crate::app::state::{CompletionPreview, DockedPanel};
use crate::app::{EditorState, FramePerfSample};
use crate::config::SidebarPosition;
use crate::ui::helpers::{PartialWindow, proportional_size};
use crate::ui::render::LineViewport;
use crate::ui::style::dim_foreground_color;
use crate::ui::text_style::TextStyle;
use crate::ui::widgets::panel::PanelSide;
use crate::ui::widgets::popup::{MousePopup, PopupLayout, PopupMouseLayout, popup_occludes_cursor};
use crate::ui::widgets::sidebar::draw_sidebar;
use crate::ui::widgets::tabline::draw_tabline;
use crate::ui::widgets::undo_tree::draw_undo_tree_panel;
use crate::ui::{
    STATUS_BAR_HEIGHT_CELLS, UiStyle, build_editor_status_bar, draw_code_actions_popup,
    draw_command_line_popup, draw_completion_popup, draw_completion_preview,
    draw_diagnostics_popup, draw_finder_popup, draw_lsp_marketplace_popup, draw_perf_popup_view,
    draw_pin_selector_popup, draw_symbol_info_popup, draw_which_key_popup,
    lsp_marketplace_popup_inner_size, perf_popup_layout,
};
use crate::view::buffer::draw_active_buffer;
use crate::view::cells::clipped_cell_width;
use crate::view::gutter::{left_panes_show_marker_column, pane_gutter_layout};
use crate::view::line::{clear_inline_diagnostic, draw_inline_diagnostic_shifted};
use crate::view::panes::{
    CursorContext, active_split_cursor_context, draw_split_editor_view, start_pending_rain,
};
use crate::view::popups::{draw_notification_toast, finder_popup_inner_size};
use crate::view::surfaces::{
    draw_about_view, draw_dashboard_view, draw_explorer_view, draw_modal_list_view, draw_rain_view,
    draw_substitute_preview_view,
};

pub(crate) fn draw_buffer_view(
    state: &mut EditorState,
    style: &UiStyle,
    window: &mut dyn Window,
    perf: &mut FramePerfSample,
) -> minui::Result<()> {
    state.sync_focus(Instant::now());
    let (width, height) = window.get_size();
    let viewport_width = if state.zen.enabled {
        proportional_size(width, state.zen.width_percent, state.zen.min_width)
    } else {
        width
    };
    let origin = (width - viewport_width) / 2;
    if viewport_width != width {
        fill_background(
            window,
            width,
            height,
            TextStyle::new(style.zen_margin, style.zen_margin),
        )?;
    }
    let mut viewport = WindowView {
        window,
        x_offset: origin,
        y_offset: 0,
        scroll_x: 0,
        scroll_y: 0,
        width: viewport_width,
        height,
    };
    if let Err(error) = state.terminal.layout(
        origin,
        viewport_width,
        height,
        state.minimum_editor_height(),
    ) {
        state.set_status_error(format!("could not resize terminal: {error:#}"));
    }
    let editor_height = height.saturating_sub(state.terminal.height(height));
    state.sync_sidebar();
    state.sync_undo_tree();
    // In zen a panel shows only while it has focus, over the code, so the
    // centred text never moves.
    let floating = state.zen.enabled;
    let sidebar_width = state.sidebar_width(viewport_width);
    let docked_left = state.sidebar_position() == SidebarPosition::Left;
    // The undo tree docks opposite the sidebar and takes from what is left.
    let undo_tree_width = state.undo_tree_width(viewport_width - sidebar_width);
    let undo_tree_left = state.undo_tree_side() == PanelSide::Left;
    let tabline_height = state.tabline_height().min(editor_height.saturating_sub(1));
    // Panels stop above the status bar, which runs the full width. The
    // dashboard has no status bar, so panels run to the bottom beside it.
    let status_bar_drawn = !dashboard_is_drawn(state);
    let sidebar_height = if status_bar_drawn {
        editor_height.saturating_sub(STATUS_BAR_HEIGHT_CELLS)
    } else {
        editor_height
    };
    // Git signs against a left sidebar's edge stand in for its gap cell, so
    // the code keeps its column whether or not the signs show.
    let sidebar_gap = u16::from(
        !(docked_left
            && !floating
            && sidebar_width > 0
            && status_bar_drawn
            && left_panes_show_marker_column(
                state,
                viewport_width - sidebar_width - undo_tree_width,
                sidebar_height.saturating_sub(tabline_height),
            )),
    );
    let left_width = if floating {
        0
    } else if docked_left {
        sidebar_width
    } else if undo_tree_left {
        undo_tree_width
    } else {
        0
    };
    let editor_x = if docked_left && !floating {
        sidebar_width.saturating_sub(1 - sidebar_gap)
    } else {
        left_width
    };
    // A right sidebar covers the code rather than narrowing the editor.
    let right_width = if floating || undo_tree_left {
        0
    } else {
        undo_tree_width
    };
    let editor_width = viewport_width - editor_x - right_width;
    let sidebar_x = if docked_left {
        0
    } else {
        viewport_width - sidebar_width
    };
    let undo_tree_x = if undo_tree_left {
        0
    } else {
        viewport_width - undo_tree_width
    };
    let overlay = if sidebar_width > 0 && (floating || !docked_left) {
        Some(PanelOverlay {
            panel: DockedPanel::Sidebar,
            side: PanelSide::from(state.sidebar_position()),
            width: sidebar_width,
            height: sidebar_height,
            skip_rows: tabline_height,
        })
    } else if floating && undo_tree_width > 0 {
        Some(PanelOverlay {
            panel: DockedPanel::UndoTree,
            side: state.undo_tree_side(),
            width: undo_tree_width,
            height: sidebar_height,
            skip_rows: tabline_height,
        })
    } else {
        None
    };
    let status_lead = if status_bar_drawn { editor_x } else { 0 };
    let status_trail = if status_bar_drawn { right_width } else { 0 };
    state.set_panel_layout(status_lead, status_trail, overlay);
    state.set_mouse_viewport(
        origin + editor_x,
        tabline_height,
        editor_width,
        editor_height - tabline_height,
    );
    let mut chrome = ChromeMouse::default();
    {
        let mut editor = WindowView {
            window: &mut viewport,
            x_offset: editor_x,
            y_offset: tabline_height,
            scroll_x: 0,
            scroll_y: 0,
            width: editor_width,
            height: editor_height - tabline_height,
        };
        draw_editor_area(state, style, &mut editor, perf)?;
        if state.terminal.is_visible() {
            // Keep the separator visible for dashboards and popups too.
            build_editor_status_bar(state, style).draw(&mut editor)?;
        }
    }
    // The tab bar runs between the panels; a right sidebar's header sits beside it.
    let (tab_x, tab_width) = if docked_left {
        (
            sidebar_width,
            viewport_width - sidebar_width - undo_tree_width,
        )
    } else {
        (
            undo_tree_width,
            viewport_width - undo_tree_width - sidebar_width,
        )
    };
    if tabline_height > 0 {
        let tabs = state.tab_entries();
        let tab_style =
            style.dimmed_by(style.dim_amount * state.popup_background_dimming(Instant::now()));
        let mut bar = WindowView {
            window: &mut viewport,
            x_offset: tab_x,
            y_offset: 0,
            scroll_x: 0,
            scroll_y: 0,
            width: tab_width,
            height: tabline_height,
        };
        // A left panel's gap spaces the first tab from it; otherwise the bar
        // keeps one blank cell of its own.
        let lead = u16::from(tab_x == 0);
        let hits = draw_tabline(&tabs, &tab_style, &mut bar, lead, state.tab_scroll())?;
        chrome.tabline = Some((
            ChromeRect {
                x: origin + tab_x,
                y: 0,
                width: tab_width,
                height: tabline_height,
            },
            hits,
        ));
    }
    let panel_style = style.dimmed_by(style.dim_amount * state.panel_dimming(Instant::now()));
    // Beside the tab bar, the gap after a panel's edge joins the bar.
    let fill_gap = |viewport: &mut WindowView<'_>, gap_x: u16| -> minui::Result<()> {
        for row in 0..tabline_height {
            viewport.write_str_styled(row, gap_x, " ", panel_style.tabline.fill.into())?;
        }
        Ok(())
    };
    // A panel over the code was drawn with the editor, under its popups,
    // unless nothing drew it.
    let overlay_undrawn = state.take_panel_overlay().is_some();
    if sidebar_width > 0 {
        // Over the code, only the rows beside the tab bar are left.
        let rows = if overlay_undrawn || (docked_left && !floating) {
            sidebar_height
        } else {
            tabline_height
        };
        if rows > 0 {
            let mut sidebar = PartialWindow {
                view: WindowView {
                    window: &mut viewport,
                    x_offset: sidebar_x,
                    y_offset: 0,
                    scroll_x: 0,
                    scroll_y: 0,
                    // Without its gap cell, the sidebar's last column is clipped.
                    width: sidebar_width - 1 + sidebar_gap,
                    height: rows,
                },
                size: (sidebar_width, sidebar_height),
            };
            draw_sidebar(state, &panel_style, &mut sidebar)?;
        }
        fill_gap(
            &mut viewport,
            if docked_left {
                sidebar_x + sidebar_width - 1
            } else {
                sidebar_x
            },
        )?;
        chrome.sidebar_gap = sidebar_gap == 1;
        chrome.sidebar = Some(ChromeRect {
            x: origin + sidebar_x,
            y: 0,
            width: sidebar_width - 1 + sidebar_gap,
            height: sidebar_height,
        });
    }
    if undo_tree_width > 0 {
        if !floating || overlay_undrawn {
            let mut panel = WindowView {
                window: &mut viewport,
                x_offset: undo_tree_x,
                y_offset: 0,
                scroll_x: 0,
                scroll_y: 0,
                width: undo_tree_width,
                height: sidebar_height,
            };
            draw_undo_tree_panel(state, &panel_style, &mut panel)?;
        }
        fill_gap(
            &mut viewport,
            if undo_tree_left {
                undo_tree_width - 1
            } else {
                undo_tree_x
            },
        )?;
        chrome.undo_tree = Some(ChromeRect {
            x: origin + undo_tree_x,
            y: 0,
            width: undo_tree_width,
            height: sidebar_height,
        });
    }
    if status_lead > 0 {
        // The status bar's start, under a left panel.
        let mut lead = PartialWindow {
            view: WindowView {
                window: &mut viewport,
                x_offset: 0,
                y_offset: 0,
                scroll_x: 0,
                scroll_y: 0,
                width: editor_x,
                height: editor_height,
            },
            size: (viewport_width, editor_height),
        };
        build_editor_status_bar(state, style)
            .with_lead(0)
            .with_trail(0)
            .draw(&mut lead)?;
    }
    if status_trail > 0 {
        // The status bar's end, under a right panel.
        let mut end = PartialWindow {
            view: WindowView {
                window: &mut viewport,
                x_offset: viewport_width - status_trail,
                y_offset: 0,
                scroll_x: viewport_width - status_trail,
                scroll_y: 0,
                width: status_trail,
                height: editor_height,
            },
            size: (viewport_width, editor_height),
        };
        build_editor_status_bar(state, style)
            .with_lead(0)
            .with_trail(0)
            .draw(&mut end)?;
    }
    state.set_panel_layout(0, 0, None);
    state.set_mouse_chrome(chrome);
    if state.terminal.is_focused() {
        hide_cursor(&mut viewport);
    }
    state.terminal.draw(
        &mut viewport,
        style,
        style.dim_amount * state.terminal_focus_dimming(Instant::now()),
    )
}

pub(crate) fn draw_editor_area(
    state: &mut EditorState,
    style: &UiStyle,
    window: &mut dyn Window,
    perf: &mut FramePerfSample,
) -> minui::Result<()> {
    // MinUI preserves the previous frame's cursor unless we request a new state.
    // Visible editor and popup cursors override this fallback during drawing.
    hide_cursor(window);
    state.mouse.popups.clear();
    let zen_style;
    let style = if state.zen.enabled && state.zen.hide_color_column {
        let mut without_color_column = *style;
        without_color_column.layout.color_column = None;
        zen_style = without_color_column;
        &zen_style
    } else {
        style
    };
    draw_editor_view(state, style, window, perf)?;
    for popup in &mut state.mouse.popups {
        popup.cache_interactions();
    }
    Ok(())
}

pub(crate) fn draw_editor_view(
    state: &mut EditorState,
    style: &UiStyle,
    window: &mut dyn Window,
    perf: &mut FramePerfSample,
) -> minui::Result<()> {
    let (vw, vh) = window.get_size();
    let which_key_popup = state.which_key_popup(Instant::now());
    let background_style = style.dimmed_by(
        style.dim_amount * state.pane_focus_dimming(state.active_pane_id(), Instant::now()),
    );
    fill_background(window, vw, vh, background_style.editor_text)?;
    let text_h = vh.saturating_sub(STATUS_BAR_HEIGHT_CELLS);

    if let Some(selected) = state.dashboard_selection()
        && dashboard_is_drawn(state)
    {
        return draw_dashboard_view(state, style, &background_style, window, selected);
    }
    if let Some(popup) = state.explorer_popup() {
        return draw_explorer_view(state, style, window, popup, text_h);
    }
    if let Some(popup) = state.about_popup() {
        return draw_about_view(state, style, window, popup, text_h);
    }
    if let Some(popup) = state.lsp_marketplace_popup() {
        let inner_size = lsp_marketplace_popup_inner_size(vw, vh, style);
        return draw_modal_list_view(state, style, window, inner_size, |window| {
            draw_lsp_marketplace_popup(&popup, style, window)
        });
    }
    if let Some(popup) = state.diagnostics_popup() {
        let inner_size = finder_popup_inner_size(vw, vh, style);
        return draw_modal_list_view(state, style, window, inner_size, |window| {
            draw_diagnostics_popup(&popup, style, window)
        });
    }
    if let Some(popup) = state.code_actions_popup() {
        let inner_size = finder_popup_inner_size(vw, vh, style);
        return draw_modal_list_view(state, style, window, inner_size, |window| {
            draw_code_actions_popup(&popup, style, window)
        });
    }

    let active_cursor_line = state.active_cursor_pos().line;
    let gutter = pane_gutter_layout(state, state.active_pane_id());
    let text_w = vw.saturating_sub(gutter.content_x);
    state.set_editor_area_size(vw as usize, text_h as usize);

    let cursor = if state.panes().len() > 1 {
        draw_split_editor_view(state, style, window, (vw, text_h))?;
        EditorCursor {
            context: active_split_cursor_context(state, vw, text_h),
            suppressed: state.active_rain_animation().is_some(),
        }
    } else {
        state.set_viewport_size(text_w as usize, vh as usize);
        start_pending_rain(state, style, text_w, text_h);
        if state.active_rain_animation().is_some() {
            return draw_rain_view(
                state,
                style,
                &background_style,
                window,
                &gutter,
                (text_w, text_h),
                active_cursor_line,
            );
        }
        if state
            .substitute_preview()
            .is_some_and(|preview| preview.buffer.is_some())
        {
            return draw_substitute_preview_view(state, style, &background_style, window, text_h);
        }
        EditorCursor {
            context: draw_active_buffer(
                state,
                &background_style,
                window,
                &gutter,
                (text_w, text_h),
                active_cursor_line,
                perf,
            )?,
            suppressed: false,
        }
    };
    draw_editor_overlays(
        state,
        style,
        &background_style,
        window,
        which_key_popup.as_ref(),
        cursor,
        perf,
    )
}

/// The active buffer's cursor as the overlays see it.
pub(crate) struct EditorCursor {
    /// Where cursor-anchored popups attach, when the cursor is on screen.
    pub(crate) context: Option<CursorContext>,
    /// Rain and the undo tree own the pane, so the cursor stays hidden.
    pub(crate) suppressed: bool,
}

/// Draws the status bar and the popups layered over the buffer, then places the cursor.
pub(crate) fn draw_editor_overlays(
    state: &mut EditorState,
    style: &UiStyle,
    background_style: &UiStyle,
    window: &mut dyn Window,
    which_key_popup: Option<&crate::input::WhichKeyPopup>,
    cursor: EditorCursor,
    perf: &mut FramePerfSample,
) -> minui::Result<()> {
    let (vw, vh) = window.get_size();
    let status_start = Instant::now();
    build_editor_status_bar(state, style).draw(window)?;
    perf.status += status_start.elapsed();
    draw_panel_overlay(state, style, window)?;

    let perf_popup_layout = if let Some(popup) = state.perf_popup()
        && !matches!(
            state.mode,
            crate::app::EditorMode::Command
                | crate::app::EditorMode::Search
                | crate::app::EditorMode::Finder
                | crate::app::EditorMode::TodoList
                | crate::app::EditorMode::PinSelect
        ) {
        let layout = perf_popup_layout(vw, vh, style);
        draw_perf_popup_view(style, window, popup)?;
        let mut mouse = PopupMouseLayout::new(MousePopup::Perf);
        mouse.add_frame(layout);
        state.mouse.popups.push(mouse);
        Some(layout)
    } else {
        None
    };

    let mut cursor_spec = None;
    let mut hide_editor_cursor = false;
    if matches!(
        state.mode,
        crate::app::EditorMode::Command | crate::app::EditorMode::Search
    ) {
        let mouse = draw_command_line_popup(state, style, window)?;
        state.mouse.popups.extend(mouse);
    } else if let Some(popup) = state.finder_popup() {
        let mouse = draw_finder_popup(&popup, style, window)?;
        state.mouse.popups.push(mouse);
    } else if let Some(popup) = state.todo_popup() {
        let mouse = crate::ui::widgets::draw_todo_popup(&popup, style, window)?;
        state.mouse.popups.push(mouse);
    } else if let Some(popup) = state.pin_selector_popup() {
        let mouse = draw_pin_selector_popup(&popup, style, window)?;
        state.mouse.popups.push(mouse);
    } else if let Some(popup) = state.completion_popup() {
        if let Some(context) = &cursor.context {
            let preview = state.completion_preview();
            let rows =
                state.completion_rows(preview.as_ref().map_or(0, CompletionPreview::extra_rows));
            if let Some(preview) = preview {
                if preview.suggestion.is_some() {
                    draw_assist_preview(
                        state,
                        style,
                        background_style,
                        window,
                        context,
                        preview,
                        rows.preview,
                    )?;
                } else {
                    draw_completion_preview_at(
                        state,
                        style,
                        background_style,
                        window,
                        context,
                        &preview,
                    )?;
                }
            }
            let top = context.bottom.saturating_sub(context.height);
            let mouse = draw_completion_popup(&popup, style, window, context.x, top, rows)?;
            state.mouse.popups.extend(mouse);
            cursor_spec = (!panel_is_focused(state)).then(|| context.spec());
        }
    } else if cursor.suppressed {
        hide_editor_cursor = true;
    } else if let Some(context) = &cursor.context {
        if let Some(preview) = state.assist_preview() {
            let room = context.bottom.saturating_sub(context.y + 1) as usize;
            draw_assist_preview(
                state,
                style,
                background_style,
                window,
                context,
                preview,
                room,
            )?;
        } else if let Some(fix) = state.assist_fix_view() {
            draw_assist_fix(state.active_cursor_pos().line, style, window, context, &fix)?;
        }
        state.clamp_symbol_info_scroll(vw);
        if let Some(popup) = state.symbol_info_popup(vw) {
            let mouse = draw_symbol_info_popup(&popup, style, window, context.x, context.y)?;
            state.mouse.popups.extend(mouse);
        }
        // A focused panel draws its own cursor, or none.
        cursor_spec = (!panel_is_focused(state)).then(|| context.spec());
    }

    let which_key_layout = if let Some(popup) = which_key_popup {
        draw_which_key_popup(popup, style, window)?.map(|(layout, mouse)| {
            state.mouse.popups.push(mouse);
            layout
        })
    } else {
        None
    };
    let toast_layout = draw_notification_toast(state, style, window)?;
    if hide_editor_cursor {
        hide_cursor(window);
    } else if let Some(cursor) = cursor_spec {
        request_cursor_unless_covered(
            window,
            cursor,
            &[perf_popup_layout, toast_layout],
            which_key_layout,
        );
    }
    Ok(())
}

fn panel_is_focused(state: &EditorState) -> bool {
    state.sidebar_is_focused() || state.undo_tree_is_focused()
}

/// The dashboard fills the editor area, with no status bar.
fn dashboard_is_drawn(state: &EditorState) -> bool {
    state.dashboard_selection().is_some()
        && matches!(
            state.mode,
            crate::app::EditorMode::Normal
                | crate::app::EditorMode::Finder
                | crate::app::EditorMode::PinSelect
        )
}

/// Draws the panel that covers the code: a right sidebar's body, or in zen
/// the panel with focus. It goes after the code and before any popups. Only
/// the first call in a frame draws.
pub(crate) fn draw_panel_overlay(
    state: &mut EditorState,
    style: &UiStyle,
    window: &mut dyn Window,
) -> minui::Result<()> {
    let Some(overlay) = state.take_panel_overlay() else {
        return Ok(());
    };
    let (vw, vh) = window.get_size();
    if overlay.width > vw {
        return Ok(());
    }
    let dimming = state.panel_dimming(Instant::now());
    let panel_style = style.dimmed_by(style.dim_amount * dimming);
    let visible = overlay.height.saturating_sub(overlay.skip_rows).min(vh);
    let x_offset = match overlay.side {
        PanelSide::Left => 0,
        PanelSide::Right => vw - overlay.width,
    };
    let mut panel = PartialWindow {
        view: WindowView {
            window,
            x_offset,
            y_offset: 0,
            scroll_x: 0,
            scroll_y: overlay.skip_rows,
            width: overlay.width,
            height: visible,
        },
        size: (overlay.width, overlay.height),
    };
    match overlay.panel {
        DockedPanel::Sidebar => draw_sidebar(state, &panel_style, &mut panel),
        DockedPanel::UndoTree => draw_undo_tree_panel(state, &panel_style, &mut panel),
    }
}

/// Draws the inline completion ghost text at the cursor, shifting any inline diagnostic on the
/// cursor line past it.
pub(crate) fn draw_completion_preview_at(
    state: &EditorState,
    style: &UiStyle,
    background_style: &UiStyle,
    window: &mut dyn Window,
    context: &CursorContext,
    preview: &CompletionPreview<'_>,
) -> minui::Result<()> {
    // Stop at the active pane's right edge so a long preview never draws over a neighbour.
    let available_width = context
        .content_x
        .saturating_add(context.text_w)
        .saturating_sub(context.x);
    let preview_width = clipped_cell_width(&preview.text, available_width as usize);
    let active_cursor_line = state.active_cursor_pos().line;
    let inline_diagnostic = state
        .active_diagnostic_lines(active_cursor_line, 1)
        .remove(&active_cursor_line);
    let source_line = inline_diagnostic.as_ref().map(|_| {
        state
            .session
            .active_buffer()
            .line_string(active_cursor_line)
    });
    if let Some(source_line) = source_line.as_deref() {
        clear_inline_diagnostic(
            window,
            context.y,
            context.content_x,
            source_line,
            context.scroll_x,
            context.text_w as usize,
            background_style,
        )?;
    }
    draw_completion_preview(
        window,
        style,
        context.x,
        context.y,
        available_width,
        &preview.text,
        &preview.suffix,
    )?;
    if let Some((diagnostic, source_line)) = inline_diagnostic.as_ref().zip(source_line.as_deref())
    {
        draw_inline_diagnostic_shifted(
            window,
            LineViewport {
                row: context.y,
                column: context.content_x,
                scroll_x: context.scroll_x,
                width: context.text_w as usize,
            },
            source_line,
            background_style,
            diagnostic,
            preview_width,
        )?;
    }
    Ok(())
}

fn mark_hidden_lines(line: &mut String, hidden: usize, scroll: usize, width: usize) {
    use crate::ui::helpers::text_width;
    use crate::ui::widgets::popup::clip_text_to_cells;

    let scroll = scroll.min(u16::MAX as usize);
    let plural = if hidden == 1 { "" } else { "s" };
    let mut label = format!("… +{hidden} line{plural}");
    if text_width(&label) > width {
        label = format!("+{hidden}");
    }
    if text_width(&label) > width {
        label = "…".into();
    }
    let available = width.saturating_sub(text_width(&label));
    let end = scroll.saturating_add(available.saturating_sub(1));
    let clipped = clip_text_to_cells(line.trim_end(), end);
    let used = text_width(&clipped);
    *line = clipped;
    line.extend(std::iter::repeat_n(' ', scroll.saturating_sub(used)));
    if used > scroll && available > 0 {
        line.push(' ');
    }
    line.push_str(&label);
}

fn draw_assist_preview(
    state: &EditorState,
    style: &UiStyle,
    background_style: &UiStyle,
    window: &mut dyn Window,
    context: &CursorContext,
    mut preview: CompletionPreview<'_>,
    room: usize,
) -> minui::Result<()> {
    let mut lines = preview.ghost_lines(room);
    let hidden = preview.extra_rows().saturating_sub(lines.len());
    let edge = context.content_x.saturating_add(context.text_w);
    if hidden > 0 {
        if let Some(last) = lines.last_mut() {
            mark_hidden_lines(last, hidden, context.scroll_x, context.text_w as usize);
        } else {
            mark_hidden_lines(
                &mut preview.text,
                hidden,
                0,
                edge.saturating_sub(context.x) as usize,
            );
        }
    }
    let now = Instant::now();
    let ghost = |row| {
        let base = style.completion_ghost;
        let accent = state.assist_row_accent(row, now);
        base.with_colors(
            dim_foreground_color(base.fg, style.theme.light_blue, accent * 0.45),
            base.bg,
        )
    };
    // A block can start on the next row, leaving the old closer uncovered.
    let consumed = preview
        .suggestion
        .map_or(0, |s| s.consumed())
        .min(edge.saturating_sub(context.x) as usize);
    for x in context.x..context.x + consumed as u16 {
        window.write_str_styled(context.y, x, " ", style.editor_text.into())?;
    }
    let preview_style = UiStyle {
        completion_ghost: ghost(0),
        ..*style
    };
    draw_completion_preview_at(
        state,
        &preview_style,
        background_style,
        window,
        context,
        &preview,
    )?;
    // Spaces the suggestion replaces sit just left of the cursor.
    let replaced = preview.suggestion.map_or(0, |s| s.replaced()) as u16;
    for x in context.x.saturating_sub(replaced)..context.x {
        if x >= context.content_x {
            window.write_str_styled(context.y, x, "·", style.completion_deleted.into())?;
        }
    }

    // The view scrolls and clips each line the way the code around it is.
    let mut text_area = WindowView {
        window,
        x_offset: context.content_x,
        y_offset: 0,
        scroll_x: u16::try_from(context.scroll_x).unwrap_or(u16::MAX),
        scroll_y: 0,
        width: context.text_w,
        height: context.bottom,
    };
    for (index, (row, line)) in (context.y + 1..).zip(&lines).enumerate() {
        text_area.write_str_styled(row, 0, line, ghost(index + 1).into())?;
    }
    Ok(())
}

/// Draws a fix: the characters it removes from its lines in red, and its new
/// lines in the gap under them, with what it adds picked out and a note of
/// what Tab will do.
fn draw_assist_fix(
    cursor_line: usize,
    style: &UiStyle,
    window: &mut dyn Window,
    context: &CursorContext,
    fix: &crate::app::state::AssistFixView<'_>,
) -> minui::Result<()> {
    use minui::prelude::render::{TabPolicy, cell_width};

    let top = context.bottom.saturating_sub(context.height);
    let row_of = |line: usize| {
        let row = i64::from(context.y) + line as i64 - cursor_line as i64;
        (row >= i64::from(top) && row < i64::from(context.bottom)).then_some(row as u16)
    };
    // Draws `text` on `row`, styling each character by its flag, as the view
    // scrolls and clips the code there. A marked space shows as a dot, but
    // for the indent of a new line, which reads better left blank.
    let draw_line = |window: &mut dyn Window,
                     row: u16,
                     text: &str,
                     flags: &[bool],
                     marked: TextStyle,
                     plain: Option<TextStyle>|
     -> minui::Result<u16> {
        let mut cell = 0usize;
        let mut end_x = context.content_x;
        let mut indent = plain.is_some();
        for (c, &flag) in text
            .chars()
            .zip(flags.iter().chain(std::iter::repeat(&false)))
        {
            indent &= c.is_whitespace();
            let width = cell_width(c.encode_utf8(&mut [0; 4]), TabPolicy::Fixed(4)) as usize;
            let style = if flag { Some(marked) } else { plain };
            let visible = cell >= context.scroll_x
                && cell + width - context.scroll_x <= context.text_w as usize;
            if visible {
                let x = context.content_x + (cell - context.scroll_x) as u16;
                if let Some(style) = style {
                    let shown = if c.is_whitespace() && flag && !indent {
                        "·".repeat(width.max(1))
                    } else if c.is_whitespace() {
                        " ".repeat(width)
                    } else {
                        c.to_string()
                    };
                    window.write_str_styled(row, x, &shown, style.into())?;
                }
                end_x = x + width as u16;
            }
            cell += width;
        }
        Ok(end_x)
    };
    for (offset, (text, removed)) in fix.old.iter().zip(fix.removed).enumerate() {
        if let Some(row) = row_of(fix.start_line + offset) {
            draw_line(window, row, text, removed, style.completion_deleted, None)?;
        }
    }
    let Some(last_row) = row_of(fix.start_line + fix.old.len().saturating_sub(1)) else {
        return Ok(());
    };
    let mut label_at = None;
    for (offset, (text, added)) in fix.new.iter().zip(fix.added).enumerate() {
        let row = last_row + 1 + offset as u16;
        if row >= context.bottom {
            break;
        }
        let end_x = draw_line(
            window,
            row,
            text,
            added,
            style.completion_added,
            Some(style.completion_ghost),
        )?;
        label_at = Some((row, end_x));
    }
    if let Some((row, x)) = label_at {
        let right = context.content_x.saturating_add(context.text_w);
        let label = format!("  ⇥ {}", fix.label);
        let room = right.saturating_sub(x) as usize;
        if room > 0 {
            let label: String = label.chars().take(room).collect();
            window.write_str_styled(row, x, &label, style.completion_ghost.into())?;
        }
    }
    Ok(())
}

/// Shows `cursor` unless a floating popup is drawn over it.
pub(crate) fn request_cursor_unless_covered(
    window: &mut dyn Window,
    cursor: minui::window::CursorSpec,
    popups: &[Option<PopupLayout>],
    which_key: Option<crate::ui::widgets::which_key::WhichKeyLayout>,
) {
    let covered = popups
        .iter()
        .flatten()
        .any(|layout| popup_occludes_cursor(*layout, cursor.x, cursor.y))
        || which_key.is_some_and(|layout| layout.occludes(cursor.x, cursor.y));
    if covered {
        hide_cursor(window);
    } else {
        window.request_cursor(cursor);
    }
}

pub(crate) fn fill_background(
    window: &mut dyn Window,
    width: u16,
    height: u16,
    colors: TextStyle,
) -> minui::Result<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }

    let row = " ".repeat(width as usize);
    for y in 0..height {
        window.write_str_styled(y, 0, &row, colors.into())?;
    }
    Ok(())
}

pub(crate) fn hide_cursor(window: &mut dyn Window) {
    window.request_cursor(minui::window::CursorSpec {
        x: 0,
        y: 0,
        visible: false,
    });
}
