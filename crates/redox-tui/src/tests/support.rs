//! Helpers shared by the end-to-end chrome, sidebar, and undo tree tests.

use std::path::Path;

use minui::prelude::input::Event;

use super::TestWindow;
use crate::app::{EditorState, FramePerfSample};
use crate::event_loop::handle_editor_event;
use crate::ui::UiStyle;
use crate::view::draw_buffer_view;

pub(super) fn lock() -> std::sync::MutexGuard<'static, ()> {
    crate::app::state::global_test_state_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn draw(state: &mut EditorState, width: u16, height: u16) -> TestWindow {
    let mut window = TestWindow::new(width, height);
    draw_buffer_view(
        state,
        &UiStyle::default(),
        &mut window,
        &mut FramePerfSample::default(),
    )
    .unwrap();
    window
}

/// Types `text`; `\n` is Enter and `\x1b` is Escape.
pub(super) fn keys(state: &mut EditorState, text: &str) {
    let mut clipboard = None;
    for character in text.chars() {
        let event = match character {
            '\n' => Event::Enter,
            '\x1b' => Event::Escape,
            character => Event::Character(character),
        };
        handle_editor_event(state, &mut clipboard, event);
    }
}

pub(super) fn active_file_name(state: &EditorState) -> String {
    state
        .session
        .active_meta()
        .path
        .as_deref()
        .and_then(Path::file_name)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}
