//! The buffer tab bar.

use std::fs;
use std::path::Path;

use minui::MouseButton;
use minui::prelude::input::Event;
use redox_core::EditorSession;

use super::TestWindow;
use crate::app::{EditorState, FramePerfSample};
use crate::config::TablineConfig;
use crate::event_loop::handle_editor_event;
use crate::ui::UiStyle;
use crate::view::draw_buffer_view;

fn project() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join("src/app")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join("src/app/mod.rs"), "pub mod state;\n").unwrap();
    fs::write(root.join("README.md"), "# Project\nsecond line\n").unwrap();
    directory
}

fn tabbed_state(root: &Path, file: &str) -> EditorState {
    let root = fs::canonicalize(root).unwrap();
    let mut state = EditorState::new(EditorSession::open_initial_file(root.join(file)).unwrap());
    state.tabline = TablineConfig {
        enabled: true,
        hide_single_buffer: false,
    };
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

fn open(state: &mut EditorState, root: &Path, file: &str) {
    let path = fs::canonicalize(root).unwrap().join(file);
    keys(state, &format!(":e {}\n", path.display()));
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
fn tabline_sits_above_the_editor() {
    let _lock = crate::app::state::global_test_state_lock().lock().unwrap();
    let directory = project();
    let mut state = tabbed_state(directory.path(), "README.md");
    open(&mut state, directory.path(), "src/main.rs");
    let window = draw(&mut state, 80, 12);
    let bar = window.row_text(0);
    assert!(
        bar.contains("README.md") && bar.contains("main.rs"),
        "{bar}"
    );
    assert!(window.row_text(1).contains("fn main()"));

    state.tabline.hide_single_buffer = true;
    keys(&mut state, ":bd\n");
    let window = draw(&mut state, 80, 12);
    assert!(window.row_text(0).contains("# Project"));
}

#[test]
fn mouse_switches_tabs_and_keeps_editor_clicks_aligned() {
    let _lock = crate::app::state::global_test_state_lock().lock().unwrap();
    let directory = project();
    let mut state = tabbed_state(directory.path(), "README.md");
    let mut clipboard = None;
    state.configure_mouse(true, false, false, 3, 3);
    open(&mut state, directory.path(), "src/main.rs");
    let click = |x, y| Event::MouseClick {
        x,
        y,
        button: MouseButton::Left,
    };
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

#[test]
fn buffer_cycling_follows_tab_order() {
    let _lock = crate::app::state::global_test_state_lock().lock().unwrap();
    let directory = project();
    let mut state = tabbed_state(directory.path(), "README.md");
    for file in ["src/main.rs", "src/app/mod.rs"] {
        open(&mut state, directory.path(), file);
    }
    let order: Vec<String> = state
        .tab_entries()
        .into_iter()
        .map(|tab| tab.label)
        .collect();
    assert_eq!(order, ["README.md", "main.rs", "mod.rs"]);
    keys(&mut state, ":bn\n");
    assert_eq!(active_file_name(&state), "README.md");
    keys(&mut state, ":bn\n");
    assert_eq!(active_file_name(&state), "main.rs");
    keys(&mut state, ":bp\n");
    assert_eq!(active_file_name(&state), "README.md");
}

#[test]
fn documented_tab_bindings_load_and_cycle() {
    let _lock = crate::app::state::global_test_state_lock().lock().unwrap();
    let config: crate::config::Config = toml::from_str(
        "[tabline]\nenabled = true\n\n[[bind]]\nmode = \"normal\"\nkeys = \"]b\"\ncommand = \"bn\"\ndesc = \"Next tab\"\n\n[[bind]]\nmode = \"normal\"\nkeys = \"[b\"\ncommand = \"bp\"\ndesc = \"Previous tab\"\n",
    )
    .unwrap();
    let input = crate::event_loop::configured_input(&config).unwrap();
    let directory = project();
    let mut state = tabbed_state(directory.path(), "README.md");
    state.configure(input, 1000, 3, false, std::time::Duration::ZERO);
    open(&mut state, directory.path(), "src/main.rs");
    keys(&mut state, "]b");
    assert_eq!(active_file_name(&state), "README.md");
    keys(&mut state, "[b");
    assert_eq!(active_file_name(&state), "main.rs");
}
