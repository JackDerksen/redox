//! The docked sidebar explorer.

use std::fs;
use std::path::Path;

use minui::MouseButton;
use minui::prelude::input::Event;
use redox_core::EditorSession;

use super::TestWindow;
use crate::app::{EditorState, FramePerfSample};
use crate::config::{ExplorerConfig, ExplorerLayout, TablineConfig};
use crate::event_loop::handle_editor_event;
use crate::ui::UiStyle;
use crate::view::draw_buffer_view;

fn project() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join("src/app")).unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join("src/app/mod.rs"), "pub mod state;\n").unwrap();
    fs::write(root.join("README.md"), "# Project\nsecond line\n").unwrap();
    fs::write(root.join(".env"), "KEY=value\n").unwrap();
    directory
}

fn sidebar_state(root: &Path, file: &str) -> EditorState {
    let root = fs::canonicalize(root).unwrap();
    let mut state = EditorState::new(EditorSession::open_initial_file(root.join(file)).unwrap());
    state.configure_explorer(ExplorerConfig {
        style: ExplorerLayout::Sidebar,
        sidebar_width: 24,
        ..ExplorerConfig::default()
    });
    state.tabline = TablineConfig {
        enabled: true,
        hide_single_buffer: false,
    };
    state.set_sidebar_root_for_test(root);
    state
}

fn draw(state: &mut EditorState, width: u16, height: u16) -> TestWindow {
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

/// Text of `row` from cell `from` to `to`, by character rather than byte.
fn cells(window: &TestWindow, row: u16, from: usize, to: usize) -> String {
    window
        .row_text(row)
        .chars()
        .skip(from)
        .take(to.saturating_sub(from))
        .collect()
}

fn keys(state: &mut EditorState, text: &str) {
    let mut clipboard = None;
    for character in text.chars() {
        let event = match character {
            '\n' => Event::Enter,
            character => Event::Character(character),
        };
        handle_editor_event(state, &mut clipboard, event);
    }
}

fn active_file_name(state: &EditorState) -> String {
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

#[test]
fn sidebar_and_tabline_frame_the_editor() {
    let _lock = crate::app::state::global_test_state_lock().lock().unwrap();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md");
    keys(&mut state, " e");
    assert!(state.sidebar_is_visible());
    assert!(state.sidebar_is_focused());

    let window = draw(&mut state, 80, 12);
    for row in 0..12 {
        println!("{}", window.row_text(row));
    }
    // The tab bar starts after the sidebar; the sidebar border runs full height.
    assert!(cells(&window, 0, 24, 80).contains("README.md"));
    for row in 0..11 {
        assert_eq!(cells(&window, row, 23, 24), "│", "row {row}");
    }
    // Directories first, then files, with the open file revealed.
    let tree: Vec<String> = (1..5).map(|row| cells(&window, row, 0, 23)).collect();
    assert!(tree[0].contains("▸ docs"), "{tree:?}");
    assert!(tree[1].contains("▸ src"), "{tree:?}");
    assert!(tree[2].contains(".env"), "{tree:?}");
    assert!(tree[3].contains("README.md"), "{tree:?}");
    // The editor sits below the tab bar and right of the sidebar.
    assert!(cells(&window, 1, 24, 80).contains("# Project"));
}

#[test]
fn sidebar_keys_navigate_expand_and_open_files() {
    let _lock = crate::app::state::global_test_state_lock().lock().unwrap();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md");
    keys(&mut state, " e");
    keys(&mut state, "gg");
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some("docs")
    );
    keys(&mut state, "jl");
    assert_eq!(
        state.sidebar_rows_for_test()[1],
        (0, "src".to_string(), true)
    );
    // `l` on an expanded directory steps into it; `h` returns to the parent.
    keys(&mut state, "l");
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some("app")
    );
    keys(&mut state, "h");
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some("src")
    );
    keys(&mut state, "jj");
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some("main.rs")
    );
    // Editing keys do nothing while the tree has focus.
    keys(&mut state, "dd");
    assert!(!state.session.active_meta().dirty);
    keys(&mut state, "\n");
    assert_eq!(active_file_name(&state), "main.rs");
    assert!(
        !state.sidebar_is_focused(),
        "opening a file focuses the editor"
    );
    assert_eq!(state.tab_entries().len(), 2);

    // `<leader>e` refocuses the sidebar, then closes it.
    keys(&mut state, " e");
    assert!(state.sidebar_is_focused());
    keys(&mut state, " e");
    assert!(!state.sidebar_is_visible());
}

#[test]
fn hidden_files_toggle_and_q_closes() {
    let _lock = crate::app::state::global_test_state_lock().lock().unwrap();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md");
    keys(&mut state, " e");
    let names = |state: &mut EditorState| -> Vec<String> {
        state
            .sidebar_rows_for_test()
            .into_iter()
            .map(|(_, name, _)| name)
            .collect()
    };
    assert!(names(&mut state).contains(&".env".to_string()));
    keys(&mut state, "H");
    assert!(!names(&mut state).contains(&".env".to_string()));
    keys(&mut state, "q");
    assert!(!state.sidebar_is_visible());
}

#[test]
fn mouse_opens_tree_files_switches_tabs_and_keeps_editor_clicks_aligned() {
    let _lock = crate::app::state::global_test_state_lock().lock().unwrap();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md");
    let mut clipboard = None;
    state.configure_mouse(true, false, false, 3, 3);
    keys(&mut state, " e");
    draw(&mut state, 80, 12);
    let click = |x, y| Event::MouseClick {
        x,
        y,
        button: MouseButton::Left,
    };
    // Row 2 is `src`; clicking toggles it open.
    handle_editor_event(&mut state, &mut clipboard, click(4, 2));
    let window = draw(&mut state, 80, 12);
    let main_row = (0..12)
        .find(|row| cells(&window, *row, 0, 23).contains("main.rs"))
        .expect("src expanded");
    handle_editor_event(&mut state, &mut clipboard, click(6, main_row));
    assert_eq!(active_file_name(&state), "main.rs");

    // The tab bar lists README.md then main.rs; click the first tab.
    let window = draw(&mut state, 80, 12);
    let bar: Vec<char> = window.row_text(0).chars().collect();
    let readme_x = (0..bar.len())
        .find(|x| {
            bar[*x..]
                .iter()
                .collect::<String>()
                .starts_with("README.md")
        })
        .unwrap() as u16;
    handle_editor_event(&mut state, &mut clipboard, click(readme_x, 0));
    assert_eq!(active_file_name(&state), "README.md");

    // An editor click on screen row 2 lands on buffer line 1, below the tab bar.
    draw(&mut state, 80, 12);
    handle_editor_event(&mut state, &mut clipboard, click(40, 2));
    assert_eq!(state.active_cursor_pos().line, 1);
}
