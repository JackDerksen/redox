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
            '\x1b' => Event::Escape,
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

fn labels(state: &EditorState) -> Vec<String> {
    state
        .tab_entries()
        .into_iter()
        .map(|tab| tab.label)
        .collect()
}

/// The first cell of `text` in `row`, counted in characters.
fn find_cell(window: &TestWindow, row: u16, text: &str) -> usize {
    let line = window.row_text(row);
    let byte = line
        .find(text)
        .unwrap_or_else(|| panic!("{text} not in {line}"));
    line[..byte].chars().count()
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    crate::app::state::global_test_state_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn active_tab_is_italic_and_inactive_dirty_dots_are_grey() {
    let _lock = lock();
    let directory = project();
    let mut state = tabbed_state(directory.path(), "README.md");
    keys(&mut state, "ix\x1b");
    open(&mut state, directory.path(), "src/main.rs");
    keys(&mut state, "ix\x1b");
    let window = draw(&mut state, 80, 12);
    let style = UiStyle::default();
    let italic = |row: u16, column: usize| {
        window.styles[row as usize][column]
            .to_crossterm()
            .attributes
            .has(crossterm::style::Attribute::Italic)
    };
    let active = find_cell(&window, 0, "main.rs");
    let inactive = find_cell(&window, 0, "README.md");
    assert!(italic(0, active));
    assert!(!italic(0, inactive));
    let line: Vec<char> = window.row_text(0).chars().collect();
    let dots: Vec<usize> = (0..line.len()).filter(|x| line[*x] == '●').collect();
    assert_eq!(dots.len(), 2, "{}", window.row_text(0));
    // README's dot sits before main.rs; it takes the inactive grey.
    assert_eq!(
        window.foregrounds[0][dots[0]],
        Some(style.tabline.inactive.fg)
    );
    assert_eq!(
        window.foregrounds[0][dots[1]],
        Some(style.tabline.modified.fg)
    );
}

#[test]
fn tab_command_switches_by_number() {
    let _lock = lock();
    let directory = project();
    let mut state = tabbed_state(directory.path(), "README.md");
    open(&mut state, directory.path(), "src/main.rs");
    keys(&mut state, ":tab 1\n");
    assert_eq!(active_file_name(&state), "README.md");
    keys(&mut state, ":tab 2\n");
    assert_eq!(active_file_name(&state), "main.rs");
    keys(&mut state, ":tab 3\n");
    assert_eq!(active_file_name(&state), "main.rs");
}

#[test]
fn pinned_tabs_lead_the_bar_and_ask_before_closing_or_unpinning() {
    let _lock = lock();
    let directory = project();
    let mut state = tabbed_state(directory.path(), "README.md");
    state.configure_mouse(true, false, false, 3, 3);
    for file in ["src/main.rs", "src/app/mod.rs"] {
        open(&mut state, directory.path(), file);
    }
    keys(&mut state, ":tab pin\n");
    assert_eq!(labels(&state), ["mod.rs", "README.md", "main.rs"]);
    let window = draw(&mut state, 80, 12);
    let bar = window.row_text(0);
    // The pin takes the close marker's place.
    let pin = find_cell(&window, 0, "▪");
    assert!(pin > find_cell(&window, 0, "mod.rs"), "{bar}");
    assert!(pin < find_cell(&window, 0, "README.md"), "{bar}");
    assert_eq!(bar.matches('×').count(), 2, "{bar}");

    // Closing asks first; any key but `y` keeps the tab.
    keys(&mut state, ":bd\n");
    assert_eq!(labels(&state).len(), 3);
    assert!(
        state.status_msg.as_deref().is_some_and(
            |status| status.contains("closing pinned tab") && status.contains("mod.rs")
        ),
        "{:?}",
        state.status_msg
    );
    keys(&mut state, "j");
    assert!(state.status_msg.is_none());
    keys(&mut state, "y");
    assert_eq!(labels(&state).len(), 3, "y after cancelling yanks");

    // Clicking the pin asks to unpin, and `y` turns it back into `×`.
    keys(&mut state, "\x1b");
    let click = Event::MouseClick {
        x: pin as u16,
        y: 0,
        button: MouseButton::Left,
    };
    handle_editor_event(&mut state, &mut None, click);
    assert_eq!(labels(&state).len(), 3);
    assert!(
        state
            .status_msg
            .as_deref()
            .is_some_and(|status| status.contains("unpinning")),
        "{:?}",
        state.status_msg
    );
    keys(&mut state, "y");
    let bar = draw(&mut state, 80, 12).row_text(0);
    assert_eq!(bar.matches('×').count(), 3, "{bar}");
    assert!(!bar.contains('▪'), "{bar}");
    assert_eq!(labels(&state).len(), 3);

    // Enhanced keyboard reporting sends `y` with its modifiers; it still closes.
    keys(&mut state, ":tab 1\n:tab pin\n:bd\n");
    assert!(state.tab_prompt_is_pending());
    handle_editor_event(
        &mut state,
        &mut None,
        Event::KeyWithModifiers(minui::KeyWithModifiers {
            key: minui::prelude::input::KeyKind::Char('y'),
            mods: minui::KeyModifiers::default(),
        }),
    );
    assert_eq!(labels(&state), ["README.md", "main.rs"]);

    // `:tab 1` is the pinned tab, and `:tab pin` unpins it.
    open(&mut state, directory.path(), "src/app/mod.rs");
    keys(&mut state, ":tab pin\n:tab 2\n");
    assert_eq!(active_file_name(&state), "README.md");
    keys(&mut state, ":tab 1\n:tab pin\n:bd\n");
    assert_eq!(labels(&state), ["README.md", "main.rs"]);
}

#[test]
fn pin_icons_show_unsaved_changes() {
    let _lock = lock();
    let directory = project();
    let mut state = tabbed_state(directory.path(), "README.md");
    keys(&mut state, ":tab pin\n");
    let style = UiStyle {
        icons_enabled: true,
        ..UiStyle::default()
    };
    let draw_icons = |state: &mut EditorState| {
        let mut window = TestWindow::new(80, 12);
        draw_buffer_view(state, &style, &mut window, &mut FramePerfSample::default()).unwrap();
        window.row_text(0)
    };
    let bar = draw_icons(&mut state);
    assert!(bar.contains('\u{eba0}') && !bar.contains('×'), "{bar}");
    keys(&mut state, "ix\x1b");
    let bar = draw_icons(&mut state);
    assert!(bar.contains('\u{ebb2}') && !bar.contains('●'), "{bar}");
}

#[test]
fn mouse_scrolls_and_drags_tabs() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state = tabbed_state(directory.path(), "README.md");
    let mut clipboard = None;
    state.configure_mouse(true, false, false, 3, 3);
    for file in ["src/main.rs", "src/app/mod.rs"] {
        open(&mut state, directory.path(), file);
    }
    let window = draw(&mut state, 80, 12);
    let readme = find_cell(&window, 0, "README.md") as u16;
    let end = find_cell(&window, 0, "mod.rs") as u16 + 8;
    let mut send = |state: &mut EditorState, event| {
        handle_editor_event(state, &mut clipboard, event);
    };
    send(
        &mut state,
        Event::MouseClick {
            x: readme,
            y: 0,
            button: MouseButton::Left,
        },
    );
    draw(&mut state, 80, 12);
    send(
        &mut state,
        Event::MouseDrag {
            x: end,
            y: 3,
            button: MouseButton::Left,
        },
    );
    send(
        &mut state,
        Event::MouseRelease {
            x: end,
            y: 3,
            button: MouseButton::Left,
        },
    );
    assert_eq!(labels(&state), ["main.rs", "mod.rs", "README.md"]);
    assert_eq!(active_file_name(&state), "README.md");

    // A narrow bar scrolls with the wheel, without switching tabs.
    for index in 0..6 {
        let name = format!("long_file_name_{index}.txt");
        fs::write(root.join(&name), "").unwrap();
        open(&mut state, directory.path(), &name);
    }
    let window = draw(&mut state, 40, 12);
    let before = window.row_text(0);
    assert!(before.contains("long_file_name_5"), "{before}");
    send(
        &mut state,
        Event::MouseScroll {
            x: 10,
            y: 0,
            delta: -1,
        },
    );
    let after = draw(&mut state, 40, 12).row_text(0);
    assert_ne!(before, after);
    assert!(!after.contains("long_file_name_5"), "{after}");
    assert_eq!(active_file_name(&state), "long_file_name_5.txt");
    // Switching tabs brings the active tab back into view.
    keys(&mut state, ":bp\n");
    assert!(
        draw(&mut state, 40, 12)
            .row_text(0)
            .contains("long_file_name_4")
    );
}

#[test]
fn pinned_tabs_persist_in_the_project() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let state_file = root.join(".redox/tabs.json");
    let project = crate::project::Project::in_tree(root.clone());
    let mut state = tabbed_state(&root, "README.md");
    state.attach_project(project.clone());
    for file in ["src/main.rs", "src/app/mod.rs"] {
        open(&mut state, &root, file);
    }
    // Nothing is written before the first pin.
    assert!(!root.join(".redox").exists());
    keys(&mut state, ":tab pin\n:tab 3\n:tab pin\n");
    assert_eq!(labels(&state), ["mod.rs", "main.rs", "README.md"]);
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(
        saved["pinned"],
        serde_json::json!(["src/app/mod.rs", "src/main.rs"])
    );
    // The new `.redox` keeps itself out of git, and the session goes there too.
    assert!(root.join(".redox/.gitignore").exists());
    assert_eq!(
        state.previous_session_path(),
        root.join(".redox/session.json")
    );

    // The next launch in the project reopens them, pinned, behind the file.
    let mut next = tabbed_state(&root, "README.md");
    next.attach_project(project);
    assert_eq!(labels(&next), ["mod.rs", "main.rs", "README.md"]);
    assert_eq!(active_file_name(&next), "README.md");
    keys(&mut next, ":tab 2\n");
    assert_eq!(active_file_name(&next), "main.rs");

    // Closing a pinned tab forgets its pin; unpinning does too.
    keys(&mut next, ":bd\ny");
    keys(&mut next, ":tab 1\n:tab pin\n");
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(saved["pinned"], serde_json::json!([]));
}
