//! The undo tree panel, docked opposite the sidebar.

use std::fs;
use std::path::{Path, PathBuf};

use minui::prelude::input::Event;
use minui::{KeyKind, KeyModifiers, KeyWithModifiers, MouseButton};
use redox_core::EditorSession;

use super::TestWindow;
use super::support::{draw, keys, lock};
use crate::app::EditorState;
use crate::config::{ExplorerConfig, ExplorerLayout, SidebarPosition, TablineConfig};
use crate::event_loop::handle_editor_event;
use crate::input::InputAction;
use crate::ui::UiStyle;

fn project() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("alpha.txt"), "alpha\n").unwrap();
    fs::write(directory.path().join("beta.txt"), "beta\n").unwrap();
    directory
}

fn root(directory: &Path) -> PathBuf {
    fs::canonicalize(directory).unwrap()
}

fn panel_state(directory: &Path, position: SidebarPosition) -> EditorState {
    let root = root(directory);
    let mut state =
        EditorState::new(EditorSession::open_initial_file(root.join("alpha.txt")).unwrap());
    state.configure_explorer(ExplorerConfig {
        style: ExplorerLayout::Sidebar,
        sidebar_width: 20,
        sidebar_position: position,
        ..ExplorerConfig::default()
    });
    state.tabline = TablineConfig {
        enabled: true,
        hide_single_buffer: false,
    };
    state.set_sidebar_root_for_test(root);
    state.resize_sidebar(20);
    state
}

/// Ctrl with `direction`, which moves focus between splits and panels.
fn ctrl(state: &mut EditorState, direction: char) {
    handle_editor_event(
        state,
        &mut None,
        Event::KeyWithModifiers(KeyWithModifiers {
            key: KeyKind::Char(direction),
            mods: KeyModifiers::ctrl(),
        }),
    );
}

fn mouse(state: &mut EditorState, event: Event) {
    handle_editor_event(state, &mut None, event);
}

/// Pastes `word` `count` times into the active buffer, one undo step each.
fn edit(state: &mut EditorState, word: &str, count: usize) {
    for _ in 0..count {
        state.apply_input(InputAction::Paste(format!("{word}\n")), 100, 20);
    }
}

fn source_name(state: &EditorState) -> String {
    let id = state.undo_tree_source().expect("undo tree is open");
    state
        .session
        .meta(id)
        .and_then(|meta| meta.path.as_deref()?.file_name())
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn column_of(window: &TestWindow, row: u16, needle: &str) -> Option<usize> {
    let text = window.row_text(row);
    let byte = text.find(needle)?;
    Some(text[..byte].chars().count())
}

#[test]
fn undo_tree_docks_opposite_the_sidebar_on_the_panel_surface() {
    let _lock = lock();
    let directory = project();
    let style = UiStyle::default();
    for (position, panel_left) in [
        (SidebarPosition::Left, false),
        (SidebarPosition::Right, true),
    ] {
        let mut state = panel_state(directory.path(), position);
        edit(&mut state, "one", 2);
        keys(&mut state, " e\x1b");
        keys(&mut state, " u");
        assert!(state.undo_tree_is_focused());
        assert_eq!(state.panes().len(), 1, "the panel is not a split");
        let window = draw(&mut state, 100, 20);
        let width = state.undo_tree_width(100 - state.sidebar_width(100));
        assert_eq!(width, 32);
        let panel_x = if panel_left { 0 } else { 100 - width as usize };
        let header = window.row_text(0);
        let title = column_of(&window, 0, "Undo tree").expect("undo tree title");
        assert!(
            (panel_x..panel_x + width as usize).contains(&title),
            "{position:?}: {header}"
        );
        assert!(header.contains("· alpha.txt"), "{header}");

        // The panel's surface, edge, and gap match the sidebar's frame.
        let (edge_x, gap_x, edge) = if panel_left {
            (width as usize - 2, width as usize - 1, '▕')
        } else {
            (panel_x + 1, panel_x, '▏')
        };
        let content_x = if panel_left { 1 } else { panel_x + 3 };
        // Row 1 is the selected change, on its own background.
        for row in 2..18 {
            assert_eq!(window.cells[row][edge_x], edge, "{position:?} row {row}");
            assert_eq!(
                window.backgrounds[row][content_x],
                Some(style.undo_tree.text.bg),
                "{position:?} row {row}"
            );
            assert_eq!(style.undo_tree.text.bg, style.sidebar.text.bg);
        }
        assert_eq!(
            window.backgrounds[5][gap_x],
            Some(style.editor_text.bg),
            "{position:?}"
        );
        // The panel stops above the status bar, which runs the full width.
        assert_ne!(window.cells[19][edge_x], edge, "{position:?}");
        // Neither the editor nor the panel dims while the other has focus.
        keys(&mut state, "\x1b");
        assert!(!state.undo_tree_is_focused());
        let unfocused = draw(&mut state, 100, 20);
        for row in 1..18 {
            assert_eq!(
                unfocused.backgrounds[row][content_x],
                window.backgrounds[row][content_x]
            );
            assert_eq!(
                unfocused.foregrounds[row][edge_x],
                window.foregrounds[row][edge_x]
            );
        }
        assert!(state.undo_tree_is_visible());
    }
}

#[test]
fn zen_shows_the_undo_tree_over_the_code_only_while_it_has_focus() {
    let _lock = lock();
    let directory = project();
    let mut state = panel_state(directory.path(), SidebarPosition::Left);
    state.zen.enabled = true;
    state.zen.width_percent = 60;
    state.zen.min_width = 1;
    edit(&mut state, "one", 2);
    keys(&mut state, " u");
    assert!(state.undo_tree_is_focused());
    let window = draw(&mut state, 100, 20);
    // The zen area is columns 20 to 80; the panel covers its right side.
    let width = state.undo_tree_width(60) as usize;
    assert!(width > 0);
    let panel_x = 80 - width;
    let title = column_of(&window, 0, "Undo tree").expect("undo tree title");
    assert!((panel_x..80).contains(&title), "{}", window.row_text(0));
    for row in 2..18 {
        assert_eq!(window.cells[row][panel_x + 1], '▏', "row {row}");
    }
    assert_ne!(window.cells[19][panel_x + 1], '▏');

    // Back in the editor, the panel hides but stays open.
    ctrl(&mut state, 'h');
    assert!(!state.undo_tree_is_focused());
    assert!(state.undo_tree_is_visible());
    assert_eq!(state.undo_tree_width(60), 0);
    let hidden = draw(&mut state, 100, 20);
    for row in 2..18 {
        assert_ne!(hidden.cells[row][panel_x + 1], '▏', "row {row}");
    }
    let code = column_of(&hidden, 0, "one").expect("code");
    assert!((20..panel_x).contains(&code), "{}", hidden.row_text(0));
    assert_eq!(hidden.cursor.expect("editor cursor").x as usize, code);
}

#[test]
fn undo_tree_follows_tab_switches_and_files_opened_from_the_sidebar() {
    let _lock = lock();
    let directory = project();
    let root = root(directory.path());
    let mut state = panel_state(directory.path(), SidebarPosition::Left);
    edit(&mut state, "alpha", 3);
    keys(
        &mut state,
        &format!(":e {}\n", root.join("beta.txt").display()),
    );
    edit(&mut state, "beta", 1);
    keys(
        &mut state,
        &format!(":e {}\n", root.join("alpha.txt").display()),
    );

    keys(&mut state, " u");
    draw(&mut state, 100, 20);
    assert_eq!(source_name(&state), "alpha.txt");
    let alpha_rows = state.undo_tree_frame_rows_for_test();
    assert_eq!(alpha_rows, 4, "three edits and the original");
    keys(&mut state, "\x1b");

    // Switching tabs shows that tab's history, and the panel stays open.
    let beta = state
        .tab_entries()
        .into_iter()
        .find(|tab| tab.label == "beta.txt")
        .unwrap()
        .id;
    state.switch_to_tab(beta);
    let window = draw(&mut state, 100, 20);
    assert!(state.undo_tree_is_visible());
    assert_eq!(source_name(&state), "beta.txt");
    assert_eq!(state.undo_tree_frame_rows_for_test(), 2);
    assert!(window.row_text(0).contains("· beta.txt"));

    // So does opening a file from the sidebar.
    keys(&mut state, " e");
    state.sidebar_open_file(&root.join("alpha.txt"));
    draw(&mut state, 100, 20);
    assert!(state.undo_tree_is_visible());
    assert_eq!(source_name(&state), "alpha.txt");
    assert_eq!(state.undo_tree_frame_rows_for_test(), alpha_rows);

    // Closing a buffer hands the panel the next one.
    keys(&mut state, ":bd!\n");
    draw(&mut state, 100, 20);
    assert!(state.undo_tree_is_visible());
    assert_eq!(source_name(&state), "beta.txt");

    // Only the toggle closes it.
    keys(&mut state, " u");
    assert!(state.undo_tree_is_focused());
    keys(&mut state, " u");
    assert!(!state.undo_tree_is_visible());
}

#[test]
fn undo_tree_keys_select_and_restore_while_focused() {
    let _lock = lock();
    let directory = project();
    let mut state = panel_state(directory.path(), SidebarPosition::Left);
    edit(&mut state, "line", 1);
    let after_first = state.session.active_buffer().to_string();
    edit(&mut state, "line", 2);
    keys(&mut state, " u");
    draw(&mut state, 100, 20);
    // `jj` moves the selection, not the editor's cursor; Enter restores.
    let cursor = state.active_cursor_pos();
    keys(&mut state, "jj");
    assert_eq!(state.active_cursor_pos(), cursor);
    keys(&mut state, "\n");
    assert_eq!(state.session.active_buffer().to_string(), after_first);
    assert!(state.undo_tree_is_focused());
    // Ctrl-h and Ctrl-l move between the editor and the panel on its right.
    ctrl(&mut state, 'h');
    assert!(!state.undo_tree_is_focused());
    ctrl(&mut state, 'l');
    assert!(state.undo_tree_is_focused());
    // `:q` in the panel closes it.
    keys(&mut state, ":q\n");
    assert!(!state.undo_tree_is_visible());
    assert!(!state.should_quit);
}

#[test]
fn undo_tree_mouse_selects_scrolls_and_resizes_the_panel() {
    let _lock = lock();
    let directory = project();
    let mut state = panel_state(directory.path(), SidebarPosition::Left);
    state.configure_mouse(true, false, false, 3, 3);
    edit(&mut state, "line", 30);
    let text = state.session.active_buffer().to_string();
    keys(&mut state, " u\x1b");
    let window = draw(&mut state, 100, 30);
    let width = state.undo_tree_width(100 - state.sidebar_width(100));
    let panel_x = 100 - width;
    assert!(
        window.row_text(1).contains("current"),
        "{}",
        window.row_text(1)
    );

    // A click on a row focuses the panel and selects without restoring.
    let click = |x, y| Event::MouseClick {
        x,
        y,
        button: MouseButton::Left,
    };
    let release = |x, y| Event::MouseRelease {
        x,
        y,
        button: MouseButton::Left,
    };
    mouse(&mut state, click(panel_x + 6, 3));
    mouse(&mut state, release(panel_x + 6, 3));
    assert!(state.undo_tree_is_focused());
    let window = draw(&mut state, 100, 30);
    assert!(window.row_text(3).contains("28"), "{}", window.row_text(3));
    assert_eq!(state.session.active_buffer().to_string(), text);

    // The wheel over the tree scrolls it.
    mouse(
        &mut state,
        Event::MouseScroll {
            x: panel_x + 6,
            y: 4,
            delta: 1,
        },
    );
    draw(&mut state, 100, 30);
    assert_eq!(state.undo_tree_scroll_offset(), 3);

    // A click in the editor hands focus back.
    mouse(&mut state, click(40, 5));
    mouse(&mut state, release(40, 5));
    assert!(!state.undo_tree_is_focused());

    // Dragging the edge resizes the panel, like the sidebar's.
    draw(&mut state, 100, 30);
    let edge = panel_x + 1;
    mouse(&mut state, click(edge, 5));
    mouse(
        &mut state,
        Event::MouseDrag {
            x: edge - 8,
            y: 5,
            button: MouseButton::Left,
        },
    );
    mouse(&mut state, release(edge - 8, 5));
    assert_eq!(
        state.undo_tree_width(100 - state.sidebar_width(100)),
        width + 8
    );
}
