use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use minui::{Event, MouseButton};
use redox_core::{BufferKind, Pos, TextBuffer};
use unicode_segmentation::UnicodeSegmentation;

use super::resize::{DockedPanel, ResizeTarget};
use super::{
    EditorMode, EditorState, PaneId, PaneRect, UndoTreeSection, char_col_at_or_before_cell,
};
use crate::input::InputAction;
use crate::input::cursor::CursorController;
use crate::ui::widgets::panel::PanelSide;
use crate::ui::widgets::popup::{MousePopup, MouseScroll, MouseTarget, PopupMouseLayout};
use crate::ui::{STATUS_BAR_HEIGHT_CELLS, STATUS_BAR_HEIGHT_ROWS};

mod popups;

const SCROLL_GESTURE_PAUSE: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
pub(crate) struct MouseState {
    pub enabled: bool,
    pub pending_key: Option<Event>,
    pub popups: Vec<PopupMouseLayout>,
    pub list_scroll: BTreeMap<(MousePopup, MouseScroll), usize>,
    invert_vertical: bool,
    invert_horizontal: bool,
    scroll_step_vertical: u16,
    scroll_step_horizontal: u16,
    scroll_filter: ScrollFilter,
    wheel_gesture: Option<WheelGesture>,
    drag: Option<(PaneId, Pos)>,
    resize_drag: Option<ResizeTarget>,
    origin: u16,
    /// Rows above the editor area, such as the tab bar.
    top: u16,
    width: u16,
    height: u16,
    last_click: Option<PopupClick>,
    chrome: ChromeMouse,
}

/// Screen areas outside the editor that take clicks: the sidebar and tab bar.
#[derive(Debug, Default, Clone)]
pub(crate) struct ChromeMouse {
    pub(crate) sidebar: Option<ChromeRect>,
    /// Whether the sidebar's rect ends in its gap cell; git signs can take it.
    pub(crate) sidebar_gap: bool,
    /// The undo tree panel, its frame included.
    pub(crate) undo_tree: Option<ChromeRect>,
    pub(crate) tabline: Option<(ChromeRect, crate::ui::widgets::tabline::TablineHits)>,
}

/// What a pointer event in the tab bar landed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TablineTarget {
    /// A tab, and whether on its close button.
    Tab(crate::ui::widgets::tabline::TabHit, bool),
    ScrollBack,
    ScrollForward,
    Empty,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChromeRect {
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) width: u16,
    pub(crate) height: u16,
}

impl ChromeRect {
    fn contains(self, x: u16, y: u16) -> bool {
        x >= self.x
            && y >= self.y
            && x < self.x.saturating_add(self.width)
            && y < self.y.saturating_add(self.height)
    }
}

#[derive(Debug)]
struct PopupClick {
    popup: MousePopup,
    target: MouseTarget,
    position: (u16, u16),
    time: Instant,
}

#[derive(Debug)]
struct WheelGesture {
    popup: Option<MousePopup>,
    last_event: Instant,
}

impl MouseState {
    pub(crate) fn scroll_distance(&self, horizontal: bool, delta: i8) -> isize {
        let (step, invert) = if horizontal {
            (self.scroll_step_horizontal, self.invert_horizontal)
        } else {
            (self.scroll_step_vertical, self.invert_vertical)
        };
        isize::from(delta) * step as isize * if invert { -1 } else { 1 }
    }

    fn accepts_wheel_context(&mut self, popup: Option<MousePopup>, now: Instant) -> bool {
        let gesture = self.wheel_gesture.get_or_insert(WheelGesture {
            popup,
            last_event: now,
        });
        let closed_popup_momentum = now.duration_since(gesture.last_event) < SCROLL_GESTURE_PAUSE
            && gesture.popup.is_some()
            && gesture.popup != popup;
        gesture.last_event = now;
        if closed_popup_momentum {
            return false;
        }
        gesture.popup = popup;
        true
    }
}

#[derive(Debug, Default)]
struct ScrollFilter {
    horizontal: bool,
    pending_delta: i8,
    last_event: Option<Instant>,
}

impl ScrollFilter {
    fn accepts(&mut self, horizontal: bool, delta: i8, now: Instant) -> bool {
        if delta == 0 {
            return false;
        }
        if self
            .last_event
            .is_some_and(|last| now.duration_since(last) >= SCROLL_GESTURE_PAUSE)
        {
            *self = Self::default();
        }
        self.last_event = Some(now);
        if horizontal == self.horizontal {
            self.pending_delta = 0;
            return true;
        }

        // Prefer vertical movement at gesture start. Require deliberate movement
        // to change axes, discarding noise instead of moving along the wrong axis.
        self.pending_delta += delta.signum();
        let threshold = if horizontal { 3 } else { 2 };
        if self.pending_delta.abs() < threshold {
            return false;
        }
        self.horizontal = horizontal;
        self.pending_delta = 0;
        true
    }
}

impl EditorState {
    pub(crate) fn configure_mouse(
        &mut self,
        enabled: bool,
        invert_vertical: bool,
        invert_horizontal: bool,
        scroll_step_vertical: u16,
        scroll_step_horizontal: u16,
    ) {
        if self.mouse.enabled != enabled {
            self.mouse.drag = None;
            self.mouse.resize_drag = None;
            self.mouse.scroll_filter = ScrollFilter::default();
            self.mouse.wheel_gesture = None;
            self.mouse.last_click = None;
            self.mouse.list_scroll.clear();
        }
        self.mouse.enabled = enabled;
        self.mouse.invert_vertical = invert_vertical;
        self.mouse.invert_horizontal = invert_horizontal;
        self.mouse.scroll_step_vertical = scroll_step_vertical;
        self.mouse.scroll_step_horizontal = scroll_step_horizontal;
    }

    pub(crate) fn set_mouse_viewport(&mut self, origin: u16, top: u16, width: u16, height: u16) {
        if (origin, top, width, height)
            != (
                self.mouse.origin,
                self.mouse.top,
                self.mouse.width,
                self.mouse.height,
            )
        {
            self.mouse.drag = None;
            self.mouse.last_click = None;
            self.mouse.list_scroll.clear();
        }
        self.mouse.origin = origin;
        self.mouse.top = top;
        self.mouse.width = width;
        self.mouse.height = height;
    }

    pub(crate) fn handle_pane_resize_mouse(&mut self, event: &Event) -> bool {
        if !self.mouse.enabled || !crate::input::is_mouse_event(event) {
            self.mouse.resize_drag = None;
            return false;
        }
        match *event {
            Event::MouseClick { x, y, button } => {
                self.mouse.resize_drag = None;
                if button != MouseButton::Left {
                    return false;
                }
                let docked_left = self.sidebar_position() == crate::config::SidebarPosition::Left;
                // The edge and the gap cell beside it both grab the border.
                let gap = u16::from(self.mouse.chrome.sidebar_gap);
                let sidebar_border = self.mouse.chrome.sidebar.filter(|area| {
                    let edge = if docked_left {
                        area.x + area.width - 1 - gap
                    } else {
                        area.x
                    };
                    area.width > 2
                        && (edge..=edge + gap).contains(&x)
                        && y >= area.y
                        && y < area.y + area.height
                });
                // The undo tree always keeps its gap cell.
                let undo_tree_left = self.undo_tree_side() == PanelSide::Left;
                let undo_tree_border = self.mouse.chrome.undo_tree.filter(|area| {
                    let edge = if undo_tree_left {
                        area.x + area.width - 2
                    } else {
                        area.x
                    };
                    area.width > 2
                        && (edge..=edge + 1).contains(&x)
                        && y >= area.y
                        && y < area.y + area.height
                });
                let outer = |area: ChromeRect, docked_left: bool| {
                    if docked_left {
                        area.x
                    } else {
                        area.x + area.width
                    }
                };
                let target = if self.terminal.separator_contains(x, y) {
                    Some(ResizeTarget::Terminal)
                } else if let Some(area) = sidebar_border {
                    Some(ResizeTarget::Panel {
                        panel: DockedPanel::Sidebar,
                        outer: outer(area, docked_left),
                        docked_left,
                    })
                } else if let Some(area) = undo_tree_border {
                    Some(ResizeTarget::Panel {
                        panel: DockedPanel::UndoTree,
                        outer: outer(area, undo_tree_left),
                        docked_left: undo_tree_left,
                    })
                } else if self.mouse_editor_is_visible()
                    && !self
                        .mouse
                        .popups
                        .iter()
                        .any(|popup| self.mouse_popup_is_active(popup.kind))
                    // A panel drawn over the code in zen hides the dividers beneath it.
                    && ![self.mouse.chrome.sidebar, self.mouse.chrome.undo_tree]
                        .into_iter()
                        .flatten()
                        .any(|area| area.contains(x, y))
                    && x >= self.mouse.origin
                    && x < self.mouse.origin.saturating_add(self.mouse.width)
                    && y >= self.mouse.top
                {
                    self.resize_target_at(x - self.mouse.origin, y - self.mouse.top)
                } else {
                    None
                };
                if target.is_none() {
                    return false;
                }
                self.mouse.resize_drag = target;
                self.mouse.drag = None;
                self.mouse.last_click = None;
                self.mouse.scroll_filter = ScrollFilter::default();
                self.mouse.wheel_gesture = None;
                true
            }
            Event::MouseDrag {
                x,
                y,
                button: MouseButton::Left,
            }
            | Event::MouseRelease {
                x,
                y,
                button: MouseButton::Left,
            } => {
                let Some(target) = self.mouse.resize_drag.take() else {
                    return false;
                };
                let (column, row) = match target {
                    ResizeTarget::Terminal => (x.saturating_sub(self.mouse.origin), y),
                    ResizeTarget::Panel { .. } => (x, y),
                    ResizeTarget::Editor(_) => (
                        x.saturating_sub(self.mouse.origin),
                        y.saturating_sub(self.mouse.top),
                    ),
                };
                self.drag_pane_resize(&target, column, row);
                if matches!(event, Event::MouseDrag { .. }) {
                    self.mouse.resize_drag = Some(target);
                }
                true
            }
            Event::MouseRelease { .. } => {
                self.mouse.resize_drag = None;
                false
            }
            _ => self.mouse.resize_drag.is_some(),
        }
    }

    fn mouse_editor_is_visible(&self) -> bool {
        matches!(
            self.mode,
            EditorMode::Normal
                | EditorMode::Insert
                | EditorMode::Visual
                | EditorMode::VisualLine
                | EditorMode::VisualBlock
        ) && !self.active_buffer_is_surface()
            && self.dashboard_selection().is_none()
            && !self.rain_is_active()
    }

    pub(crate) fn set_mouse_chrome(&mut self, chrome: ChromeMouse) {
        self.mouse.chrome = chrome;
    }

    /// Handles the pointer over the sidebar and tab bar. Popups over the editor
    /// keep the pointer while open, and editor drags continue across them.
    pub(crate) fn handle_chrome_mouse(&mut self, event: &Event) -> bool {
        if !self.mouse.enabled || !crate::input::is_mouse_event(event) {
            return false;
        }
        if let Some(id) = self.tab_drag() {
            // A tab drag follows the pointer anywhere until the button is released.
            match *event {
                Event::MouseDrag { x, .. } => {
                    self.drag_tab_to(id, x);
                    return true;
                }
                Event::MouseRelease { .. } => {
                    self.end_tab_drag();
                    return true;
                }
                _ => self.end_tab_drag(),
            }
        }
        if self.mouse.drag.is_some()
            || self.mouse.resize_drag.is_some()
            || self
                .mouse
                .popups
                .iter()
                .any(|popup| self.mouse_popup_is_active(popup.kind))
            || !matches!(
                self.mode,
                EditorMode::Normal
                    | EditorMode::Insert
                    | EditorMode::Visual
                    | EditorMode::VisualLine
                    | EditorMode::VisualBlock
            )
        {
            return false;
        }
        let (x, y) = match *event {
            Event::MouseClick { x, y, .. }
            | Event::MouseDrag { x, y, .. }
            | Event::MouseRelease { x, y, .. }
            | Event::MouseMove { x, y }
            | Event::MouseScroll { x, y, .. }
            | Event::MouseScrollHorizontal { x, y, .. } => (x, y),
            _ => return false,
        };
        let sidebar = self.mouse.chrome.sidebar.filter(|area| area.contains(x, y));
        let undo_tree = self
            .mouse
            .chrome
            .undo_tree
            .filter(|area| area.contains(x, y));
        let tabline = self
            .mouse
            .chrome
            .tabline
            .as_ref()
            .filter(|(area, _)| area.contains(x, y))
            .map(|(area, hits)| {
                let local = x - area.x;
                if hits
                    .scroll_back
                    .as_ref()
                    .is_some_and(|r| r.contains(&local))
                {
                    return TablineTarget::ScrollBack;
                }
                if hits
                    .scroll_forward
                    .as_ref()
                    .is_some_and(|r| r.contains(&local))
                {
                    return TablineTarget::ScrollForward;
                }
                hits.tabs
                    .iter()
                    .find(|hit| local >= hit.x && local < hit.x + hit.width)
                    .map_or(TablineTarget::Empty, |hit| {
                        TablineTarget::Tab(*hit, local == hit.close_x)
                    })
            });
        if let Some(area) = undo_tree {
            self.handle_undo_tree_mouse(event, area, x, y);
            return true;
        }
        if sidebar.is_none() && tabline.is_none() {
            if matches!(event, Event::MouseClick { .. }) {
                self.unfocus_sidebar();
                self.unfocus_undo_tree();
            }
            return false;
        }
        self.mouse.last_click = None;
        match *event {
            Event::MouseClick { button, .. } => {
                if let Some(area) = sidebar {
                    self.unfocus_undo_tree();
                    if button == MouseButton::Left {
                        let row = y - area.y;
                        if row < crate::app::state::sidebar::SIDEBAR_HEADER_ROWS {
                            self.focus_sidebar();
                        } else {
                            let index = self.sidebar_scroll_offset()
                                + usize::from(
                                    row - crate::app::state::sidebar::SIDEBAR_HEADER_ROWS,
                                );
                            self.click_sidebar_row(index);
                        }
                    }
                } else if let Some(TablineTarget::ScrollBack | TablineTarget::ScrollForward) =
                    tabline
                {
                    // Each click on a `‹` or `›` marker shows one more tab that way.
                    if button == MouseButton::Left {
                        let step = if tabline == Some(TablineTarget::ScrollBack) {
                            -1
                        } else {
                            1
                        };
                        self.scroll_tabs_from_bar(step);
                    }
                } else if let Some(TablineTarget::Tab(hit, on_close)) = tabline {
                    if self.mode != EditorMode::Normal {
                        let (width, height) = self.viewport_size();
                        self.apply_input(InputAction::SetMode(EditorMode::Normal), width, height);
                    }
                    match button {
                        // A pin sits where `×` would; clicking it offers to unpin.
                        MouseButton::Left if on_close && self.tab_is_pinned(hit.id) => {
                            self.request_tab_unpin(hit.id);
                        }
                        MouseButton::Left if on_close => self.close_tab(hit.id),
                        MouseButton::Left => {
                            self.unfocus_sidebar();
                            self.unfocus_undo_tree();
                            self.switch_to_tab(hit.id);
                            self.begin_tab_drag(hit.id);
                        }
                        MouseButton::Middle => self.close_tab(hit.id),
                        _ => {}
                    }
                }
            }
            Event::MouseScroll { delta, .. } if sidebar.is_some() => {
                let distance = self.mouse.scroll_distance(false, delta);
                self.scroll_sidebar(distance);
            }
            Event::MouseScroll { delta, .. } | Event::MouseScrollHorizontal { delta, .. }
                if tabline.is_some() =>
            {
                let horizontal = matches!(event, Event::MouseScrollHorizontal { .. });
                let distance = self.mouse.scroll_distance(horizontal, delta);
                self.scroll_tabs_from_bar(distance.signum());
            }
            _ => {}
        }
        self.request_redraw();
        true
    }

    /// Handles the pointer over the undo tree panel: a click focuses it and
    /// selects the row's change without restoring it, and the wheel scrolls
    /// the section under the pointer.
    fn handle_undo_tree_mouse(&mut self, event: &Event, area: ChromeRect, x: u16, y: u16) {
        self.mouse.last_click = None;
        let Some(layout) = self.undo_tree_layout() else {
            return;
        };
        let row = y.saturating_sub(area.y);
        let column = x.saturating_sub(area.x);
        let on_content =
            column >= layout.content.x && column < layout.content.x + layout.content.width;
        let section = layout.section_at(row);
        match *event {
            Event::MouseClick {
                button: MouseButton::Left,
                ..
            } => {
                self.close_completion();
                if section == UndoTreeSection::Tree && on_content {
                    let index = self.undo_tree_scroll_offset() + usize::from(row - layout.tree_top);
                    self.click_undo_tree_row(index);
                } else {
                    self.focus_undo_tree();
                }
            }
            Event::MouseScroll { delta, .. } => {
                let distance = self.mouse.scroll_distance(false, delta);
                self.scroll_undo_tree(section, distance, 0);
            }
            Event::MouseScrollHorizontal { delta, .. } => {
                let distance = self.mouse.scroll_distance(true, delta);
                self.scroll_undo_tree(section, 0, distance);
            }
            _ => {}
        }
        self.request_redraw();
    }

    /// Scrolls the tab bar one tab from the first one drawn last frame.
    fn scroll_tabs_from_bar(&mut self, tabs: isize) {
        let Some(first_id) = self
            .mouse
            .chrome
            .tabline
            .as_ref()
            .and_then(|(_, hits)| hits.tabs.first())
            .map(|hit| hit.id)
        else {
            return;
        };
        let first = self
            .tab_entries()
            .iter()
            .position(|tab| tab.id == first_id)
            .unwrap_or(0);
        self.scroll_tabs(first, tabs);
    }

    /// Moves the dragged tab to where the pointer is, between the centres of
    /// the tabs drawn last frame.
    fn drag_tab_to(&mut self, id: redox_core::BufferId, x: u16) {
        let Some((area, hits)) = self.mouse.chrome.tabline.as_ref() else {
            return;
        };
        let local = x.saturating_sub(area.x);
        let others: Vec<_> = hits.tabs.iter().filter(|hit| hit.id != id).collect();
        let passed = others
            .iter()
            .filter(|hit| hit.x + hit.width / 2 < local)
            .count();
        let before = match others.get(passed) {
            Some(hit) => Some(hit.id),
            // Past the last tab drawn: before whatever follows it, if anything.
            None => others.last().and_then(|last| {
                let order: Vec<_> = self
                    .tab_entries()
                    .into_iter()
                    .map(|tab| tab.id)
                    .filter(|other| *other != id)
                    .collect();
                let after = order.iter().position(|other| *other == last.id)? + 1;
                order.get(after).copied()
            }),
        };
        self.move_tab(id, before);
    }

    /// Shifts a pointer event into editor-area rows, below the tab bar.
    fn editor_local_event(&self, event: &Event) -> Event {
        let top = self.mouse.top;
        match *event {
            Event::MouseClick { x, y, button } => Event::MouseClick {
                x,
                y: y.saturating_sub(top),
                button,
            },
            Event::MouseDrag { x, y, button } => Event::MouseDrag {
                x,
                y: y.saturating_sub(top),
                button,
            },
            Event::MouseRelease { x, y, button } => Event::MouseRelease {
                x,
                y: y.saturating_sub(top),
                button,
            },
            Event::MouseMove { x, y } => Event::MouseMove {
                x,
                y: y.saturating_sub(top),
            },
            Event::MouseScroll { x, y, delta } => Event::MouseScroll {
                x,
                y: y.saturating_sub(top),
                delta,
            },
            Event::MouseScrollHorizontal { x, y, delta } => Event::MouseScrollHorizontal {
                x,
                y: y.saturating_sub(top),
                delta,
            },
            ref other => other.clone(),
        }
    }

    pub(crate) fn handle_mouse_input(&mut self, event: &Event) -> bool {
        let localized = self.editor_local_event(event);
        let event = &localized;
        let is_mouse = crate::input::is_mouse_event(event);
        if !is_mouse {
            self.mouse.last_click = None;
            self.mouse.list_scroll.clear();
        }
        if self.mouse.enabled && is_mouse {
            let is_wheel = matches!(
                event,
                Event::MouseScroll { .. } | Event::MouseScrollHorizontal { .. }
            );
            let popup_index = self.mouse.popups.iter().rposition(|popup| {
                self.mouse_popup_is_active(popup.kind)
                    && !(is_wheel && popup.kind == MousePopup::Perf)
            });
            if is_wheel
                && !self.mouse.accepts_wheel_context(
                    popup_index.map(|index| self.mouse.popups[index].kind),
                    Instant::now(),
                )
            {
                return true;
            }
            if let Some(popup_index) = popup_index {
                self.handle_popup_mouse(event, popup_index);
                return true;
            }
        }
        if !self.mouse.enabled || !self.mouse_editor_is_visible() {
            self.mouse.drag = None;
            self.mouse.scroll_filter = ScrollFilter::default();
            return is_mouse;
        }

        match *event {
            Event::MouseClick { x, y, button } => {
                self.mouse.drag = None;
                self.mouse.scroll_filter = ScrollFilter::default();
                if button != MouseButton::Left {
                    return true;
                }
                let Some((pane, position)) = self.mouse_position(x, y, None) else {
                    return true;
                };
                let was_insert = self.mode == EditorMode::Insert;
                let (width, height) = self.viewport_size();
                let scroll =
                    self.with_active_buffer_view_mut(|_, view| view.cursor.viewport_scroll());
                self.apply_input(InputAction::SetMode(EditorMode::Normal), width, height);
                self.with_active_buffer_view_mut(|_, view| {
                    view.cursor.scroll_x_cells = scroll.0;
                    view.cursor.scroll_y_lines = scroll.1;
                });
                self.activate_pane(pane);
                if let Some(rect) = self
                    .pane_rects(
                        self.mouse.width,
                        self.mouse.height.saturating_sub(STATUS_BAR_HEIGHT_CELLS),
                    )
                    .into_iter()
                    .find(|rect| rect.pane_id == pane)
                {
                    self.viewport_width_cells = rect
                        .width
                        .saturating_sub(crate::view::gutter::pane_content_x(self, pane))
                        as usize;
                    self.viewport_height_rows = rect.height as usize + STATUS_BAR_HEIGHT_ROWS;
                }
                self.close_completion();
                self.close_active_snippet();
                self.with_active_buffer_view_mut(|buffer, view| {
                    view.cursor.place_cursor(position);
                    if !was_insert {
                        view.cursor.clamp_for_normal_mode(buffer);
                    }
                });
                if was_insert {
                    self.mode = EditorMode::Insert;
                }
                self.mouse.drag = Some((pane, position));
                self.clear_status();
                self.input.reset_prefixes();
                self.sync_active_pane_view();
            }
            Event::MouseDrag {
                x,
                y,
                button: MouseButton::Left,
            } => self.drag_mouse_to(x, y),
            Event::MouseRelease {
                x,
                y,
                button: MouseButton::Left,
            } => {
                if self.mode == EditorMode::Visual {
                    self.drag_mouse_to(x, y);
                }
                self.mouse.drag = None;
            }
            Event::MouseScroll { x, y, delta } => {
                if self
                    .mouse
                    .scroll_filter
                    .accepts(false, delta, Instant::now())
                {
                    self.scroll_mouse_at(x, y, self.mouse.scroll_distance(false, delta), 0);
                }
            }
            Event::MouseScrollHorizontal { x, y, delta } => {
                if self
                    .mouse
                    .scroll_filter
                    .accepts(true, delta, Instant::now())
                {
                    self.scroll_mouse_at(x, y, 0, self.mouse.scroll_distance(true, delta));
                }
            }
            Event::MouseMove { .. } | Event::MouseRelease { .. } | Event::MouseDrag { .. } => {}
            _ => {
                self.mouse.drag = None;
                self.mouse.scroll_filter = ScrollFilter::default();
                return false;
            }
        }
        true
    }

    fn handle_popup_mouse(&mut self, event: &Event, popup_index: usize) {
        let popup = &mut self.mouse.popups[popup_index];
        let kind = popup.kind;
        self.mouse.drag = None;
        match *event {
            Event::MouseClick {
                button: MouseButton::Left,
                x,
                y,
            } => {
                let pointer = x.checked_sub(self.mouse.origin).map(|x| (x, y));
                self.mouse.scroll_filter = ScrollFilter::default();
                let hit = pointer.and_then(|(x, y)| popup.hit_click(x, y));
                if hit.is_none() {
                    self.mouse.last_click = None;
                    self.mouse.list_scroll.clear();
                    self.dismiss_mouse_popup(kind);
                } else if let Some(Some(target)) = hit {
                    let position = pointer.expect("inside popup has coordinates");
                    let now = Instant::now();
                    let activate = self.mouse.last_click.as_ref().is_some_and(|last| {
                        last.popup == kind
                            && last.target == target
                            && last.position.0.abs_diff(position.0) <= 1
                            && last.position.1.abs_diff(position.1) <= 1
                            && now.duration_since(last.time) <= Duration::from_millis(400)
                    });
                    self.mouse.last_click = (!activate).then(|| PopupClick {
                        popup: kind,
                        target: target.clone(),
                        position,
                        time: now,
                    });
                    self.click_mouse_popup(kind, &target, activate);
                } else {
                    self.mouse.last_click = None;
                }
            }
            Event::MouseClick {
                button: MouseButton::Right,
                x,
                y,
            } => {
                self.mouse.last_click = None;
                let hit = x
                    .checked_sub(self.mouse.origin)
                    .and_then(|x| popup.hit_click(x, y));
                if let Some(Some(MouseTarget::Link(url))) = hit {
                    self.copy_about_link(&url);
                }
            }
            Event::MouseScroll { x, y, delta } | Event::MouseScrollHorizontal { x, y, delta } => {
                self.mouse.last_click = None;
                let horizontal = matches!(event, Event::MouseScrollHorizontal { .. });
                let region = x.checked_sub(self.mouse.origin).and_then(|x| {
                    let local = if horizontal {
                        Event::MouseScrollHorizontal { x, y, delta }
                    } else {
                        Event::MouseScroll { x, y, delta }
                    };
                    popup.hit_scroll(&local)
                });
                if let Some((rect, region)) = region
                    && self
                        .mouse
                        .scroll_filter
                        .accepts(horizontal, delta, Instant::now())
                {
                    let distance = self.mouse.scroll_distance(horizontal, delta);
                    let (rows, columns) = if horizontal {
                        (0, distance)
                    } else {
                        (distance, 0)
                    };
                    self.scroll_mouse_popup(kind, region, rows, columns, rect);
                }
            }
            Event::MouseDrag { .. } => self.mouse.last_click = None,
            _ => {}
        }
    }

    fn mouse_position(
        &self,
        column: u16,
        row: u16,
        drag_pane: Option<PaneId>,
    ) -> Option<(PaneId, Pos)> {
        let rect = if let Some(pane) = drag_pane {
            self.pane_rects(
                self.mouse.width,
                self.mouse.height.saturating_sub(STATUS_BAR_HEIGHT_CELLS),
            )
            .into_iter()
            .find(|rect| rect.pane_id == pane)?
        } else {
            self.mouse_pane_at(column, row)?
        };
        let column = column.saturating_sub(self.mouse.origin);
        let pane = self.panes.iter().find(|pane| pane.id == rect.pane_id)?;
        if !pane.options.accessible || rect.width == 0 || rect.height == 0 {
            return None;
        }
        let active = pane.id == self.active_pane_id();
        let buffer_id = if active {
            self.session.active_id()
        } else {
            pane.buffer_id
        };
        if self.session.meta(buffer_id)?.kind != BufferKind::File {
            return None;
        }
        let buffer = self.session.buffer(buffer_id)?;
        let cursor = if active {
            &self.views.get(&buffer_id)?.cursor
        } else {
            &pane.view.cursor
        };
        let gutter = if pane.options.has_line_numbers && !(self.zen.enabled && self.zen.hide_gutter)
        {
            crate::view::gutter::line_number_gutter_width(
                buffer.len_lines(),
                u16::from(crate::view::gutter::marker_column_visible(
                    buffer,
                    self.git_diff_for_buffer(buffer_id),
                )),
            )
            .saturating_add(crate::GUTTER_CONTENT_PADDING)
        } else {
            0
        };
        if rect.width <= gutter {
            return None;
        }
        let mut row_offset = row
            .clamp(rect.y, rect.y + rect.height - 1)
            .saturating_sub(rect.y) as usize;
        // A multi-line suggestion or a fix pushes the lines under it down.
        if active
            && let Some(gap_row) =
                (cursor.cursor.line + self.assist_ghost_below()).checked_sub(cursor.scroll_y_lines)
        {
            row_offset = super::assist::line_offset_around_ghost_rows(
                row_offset,
                gap_row,
                self.assist_ghost_rows(),
            );
        }
        let line = buffer.clamp_line(cursor.scroll_y_lines.saturating_add(row_offset));
        let cell = cursor.scroll_x_cells.saturating_add(
            column
                .clamp(rect.x, rect.x + rect.width - 1)
                .saturating_sub(rect.x + gutter) as usize,
        );
        let position = Pos::new(
            line,
            char_col_at_or_before_cell(&buffer.line_string(line), cell),
        );
        Some((pane.id, position))
    }

    fn drag_mouse_to(&mut self, column: u16, row: u16) {
        let Some((pane, anchor)) = self.mouse.drag else {
            return;
        };
        let rect = self
            .pane_rects(
                self.mouse.width,
                self.mouse.height.saturating_sub(STATUS_BAR_HEIGHT_CELLS),
            )
            .into_iter()
            .find(|rect| rect.pane_id == pane);
        if let Some(PaneRect {
            x,
            y,
            width,
            height,
            ..
        }) = rect
        {
            let horizontal = if column < self.mouse.origin + x {
                -1
            } else if column >= self.mouse.origin + x + width {
                1
            } else {
                0
            };
            let vertical = if row < y {
                -1
            } else if row >= y + height {
                1
            } else {
                0
            };
            self.scroll_mouse(vertical, horizontal);
        }
        let Some((_, position)) = self.mouse_position(column, row, Some(pane)) else {
            return;
        };
        if position == anchor && self.mode != EditorMode::Visual {
            return;
        }
        let (width, height) = self.viewport_size();
        if self.mode != EditorMode::Visual {
            self.apply_input(InputAction::SetMode(EditorMode::Visual), width, height);
        }
        self.with_active_buffer_view_mut(|buffer, view| {
            // Visual selections include their upper endpoint. Keep the entire
            // grapheme, including combining marks and joined emoji.
            let end_of_grapheme = |position: Pos| {
                let text = buffer.line_string(position.line);
                let mut column = 0;
                for grapheme in text.graphemes(true) {
                    let next = column + grapheme.chars().count();
                    if position.col < next {
                        return Pos::new(position.line, next - 1);
                    }
                    column = next;
                }
                position
            };
            if position < anchor {
                view.visual_anchor = Some(end_of_grapheme(anchor));
                view.cursor.place_cursor(position);
            } else {
                view.visual_anchor = Some(anchor);
                view.cursor.place_cursor(end_of_grapheme(position));
            }
        });
        self.sync_active_pane_view();
    }

    fn mouse_pane_at(&self, column: u16, row: u16) -> Option<PaneRect> {
        let column = column.checked_sub(self.mouse.origin)?;
        self.pane_rects(
            self.mouse.width,
            self.mouse.height.saturating_sub(STATUS_BAR_HEIGHT_CELLS),
        )
        .into_iter()
        .find(|rect| {
            minui::widgets::WidgetArea::new(rect.x, rect.y, rect.width, rect.height)
                .contains_point(column, row)
        })
    }

    fn scroll_mouse_at(&mut self, column: u16, row: u16, rows: isize, columns: isize) {
        let Some(rect) = self.mouse_pane_at(column, row) else {
            return;
        };
        let Some(pane_index) = self.panes.iter().position(|pane| pane.id == rect.pane_id) else {
            return;
        };
        let pane = &self.panes[pane_index];
        let active = rect.pane_id == self.active_pane_id();
        let buffer_id = if active {
            self.session.active_id()
        } else {
            pane.buffer_id
        };
        if pane.options.accessible
            && self
                .session
                .meta(buffer_id)
                .is_some_and(|meta| meta.kind == BufferKind::File)
        {
            if active {
                self.scroll_mouse(rows, columns);
            } else if let Some(buffer) = self.session.buffer(buffer_id) {
                let cursor = &mut self.panes[pane_index].view.cursor;
                cursor.set_scrolloff_rows(self.scrolloff_rows);
                scroll_mouse_view(buffer, cursor, rows, columns, rect.height as usize);
            }
        }
    }

    fn scroll_mouse(&mut self, rows: isize, columns: isize) {
        let (_, height) = self.viewport_size();
        self.with_active_buffer_view_mut(|buffer, view| {
            scroll_mouse_view(
                buffer,
                &mut view.cursor,
                rows,
                columns,
                height.saturating_sub(STATUS_BAR_HEIGHT_ROWS),
            );
        });
        self.close_completion();
        self.sync_active_pane_view();
    }
}

fn scroll_mouse_view(
    buffer: &TextBuffer,
    cursor: &mut CursorController,
    rows: isize,
    columns: isize,
    height: usize,
) {
    if height == 0 {
        return;
    }
    cursor.scroll_y_lines = cursor
        .scroll_y_lines
        .saturating_add_signed(rows)
        .min(buffer.len_lines().saturating_sub(1));
    if columns != 0 {
        let first = cursor.scroll_y_lines;
        let last = first.saturating_add(height).min(buffer.len_lines());
        let max_width = (first..last)
            .map(|line| cursor.line_cell_width(buffer, line))
            .max()
            .unwrap_or(0);
        cursor.scroll_x_cells = cursor
            .scroll_x_cells
            .saturating_add_signed(columns)
            .min(max_width);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_momentum_is_discarded_until_the_gesture_pauses() {
        let start = Instant::now();
        let mut mouse = MouseState::default();
        for (millis, popup, accepted) in [
            (0, Some(MousePopup::Command), true),
            (50, None, false),
            (200, None, false),
            (400, Some(MousePopup::Finder), false),
            (650, Some(MousePopup::Finder), true),
            (660, Some(MousePopup::Finder), true),
            (670, Some(MousePopup::Command), false),
            (920, None, true),
            (930, None, true),
        ] {
            assert_eq!(
                mouse.accepts_wheel_context(popup, start + Duration::from_millis(millis)),
                accepted
            );
        }
    }

    #[test]
    fn scroll_filter_rejects_off_axis_noise_and_resets_after_a_pause() {
        let start = Instant::now();
        let mut filter = ScrollFilter::default();
        let vertical = false;
        let horizontal = true;
        for (millis, axis, delta, accepted) in [
            (0, horizontal, 1, false),
            (10, horizontal, -1, false),
            (20, vertical, 1, true),
            (30, horizontal, 1, false),
            (40, horizontal, 1, false),
            (50, vertical, -1, true),
            (60, horizontal, -1, false),
            (70, horizontal, -1, false),
            (80, horizontal, -1, true),
            (90, horizontal, 1, true),
            (100, vertical, 1, false),
            (110, horizontal, -1, true),
            (120, vertical, -1, false),
            (130, vertical, -1, true),
            (140, horizontal, 1, false),
            (150, horizontal, 1, false),
            (400, horizontal, 1, false),
            (410, horizontal, 1, false),
            (420, horizontal, 1, true),
            (430, vertical, 0, false),
            (670, vertical, 1, true),
        ] {
            assert_eq!(
                filter.accepts(axis, delta, start + Duration::from_millis(millis)),
                accepted,
                "event at {millis}ms"
            );
        }
    }
}
